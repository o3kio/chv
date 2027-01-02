# Install CHV on RHEL, Rocky Linux, and AlmaLinux

This is the advanced package path for the RHEL 9 family. It installs the
packaged layout and stops there: you supply TLS, secrets, the bootstrap token,
the first admin, and any edge proxy. For a working host in one command, use the
[quickstart](quickstart.md) (`scripts/install.sh`) instead.

Tier: RPMs are built and lifecycle-tested in CI on `rockylinux:9`, but they are
**not end-to-end qualified on a real host**. Package install/upgrade/remove
mechanics are `[CI-VERIFIED]`; the manual TLS, auth, and edge configuration on
this page is `[CODE-SUPPORTED, UNQUALIFIED]`. See
[current release status](../release/current-status.md).

> **Read this first — advanced path.** These packages install the layout only:
> binaries, systemd units, example configs, `/usr/share/chv/ui`, and migrations.
> The postinst creates the `chv` and `chv-stord` users, the state and storage
> directories, and the `/etc/chv/encryption.key` credential key plus its
> `/etc/chv/encryption.env` pointer shim. It does **not** create TLS
> certificates, a real `jwt_secret` (the example ships `<replace-me>`),
> `/etc/chv/bootstrap.token`, or an admin user, and `[webui] enabled = false` by
> default. A package-only host therefore serves no UI and has no login.
> The manual path does not seed an admin login; provisioning the first admin is
> an operator step. The turnkey path is the [quickstart](quickstart.md)
> (`scripts/install.sh`). If you continue here, use the checklist below and the
> detailed steps in [`DEPLOYMENT.md` §6–§10](../DEPLOYMENT.md#6-tls-setup) plus
> [Serving the Web UI in package mode](../DEPLOYMENT.md#serving-the-web-ui-in-package-mode).
> The §11 nginx example targets the from-source `/opt/chv/ui` tree, not the
> package `/usr/share/chv/ui` tree.

## Supported versions

| OS | Version | Arch | Tier |
|---|---|---|---|
| RHEL | 9 | x86_64 | Package build target; not end-to-end qualified |
| Rocky Linux | 9 | x86_64 | Package build target; lifecycle-tested in CI; not end-to-end qualified |
| AlmaLinux | 9 | x86_64 | Package build target; not end-to-end qualified |

The packages target the RHEL 9 family; no other RPM envelope is qualified.
Only `amd64` (`x86_64`) packages and release tarballs are published. They are
not installable on a stock `arm64` host, and both installers fail closed before
installing anything. There is no arm64 package path.

RPM install, upgrade, remove, and reinstall are exercised by the container
lifecycle leg on `rockylinux:9`; see the
[package contract](../release/package-contract.md). That is not evidence that a
package-only host reaches a working stack on real hardware.

## Prerequisites

- Root or `sudo` access on a systemd-based host.
- `/dev/kvm` present and usable. The postinst adds the `chv` user to the `kvm`
  group when that group exists.
- Cloud Hypervisor **53.0** at `/usr/bin/cloud-hypervisor` (the packaged
  `chv_binary_path` default). The packages install neither the VMM nor the
  `ch-remote` client. A matching `ch-remote` 53.0 is useful for diagnostics,
  but the CHV services do not invoke it at runtime.
- Free ports: `8080` (HTTP/BFF), `8443` (gRPC), `8444` (legacy loopback agent
  console; must not be exposed), `9101` (stord metrics), `9102` (nwd metrics),
  `9103` (control-plane metrics), and `9901` (agent metrics). Ports `443`
  (HTTPS edge or binary `[http_tls]`) and optionally `80` (redirect) are
  needed if you serve the UI; the packages install no web server. Direct
  binary `[http_tls]` supports basic WebUI/API only; browser and `chvctl`
  serial console and boot-log access require the installed proxy-only nginx
  TLS edge (#1345), and the edge alone does not enable or qualify the managed
  relay. nginx is optional only for basic WebUI/API, not for console/boot-log.
  The shipped edge example defaults to TLS `:443` with a `:80` 301 redirect and
  HSTS. Remote serial console and boot-log use the existing control-plane → agent
  mTLS gRPC transport (`[agent.grpc]`, default `:9443`) on multi-host and the
  existing Unix socket on single-host, bridged by the BFF behind the TLS edge
  — **no new node port**. Only management mTLS `:9443` may be reachable from
  the control plane to nodes, restricted to the control-plane/management
  network; never open `8444` remotely for this feature.
- Space under `/var/lib/chv` for the database, volumes, and images, plus space
  for guest images and firmware. Packages install no guest images or firmware.
- No network, bridge, NAT, or firewall state is created at install time. The
  installer seeds a default network; a manual host starts with none.
- No CHV yum repository is published yet; the package source is the GitHub
  release assets. See [channels](channels.md) for stable, RC, and nightly
  artifact selection.

```bash
uname -m                                  # expect: x86_64
test -r /dev/kvm && test -w /dev/kvm && echo "kvm ok"
command -v cloud-hypervisor
cloud-hypervisor --version
ss -ltnp | grep -E ':(80|443|8080|8443|8444|9101|9102|9103|9901)\b' \
  || echo "ports free"

# Awareness only: CHV does not configure either subsystem.
getenforce 2>/dev/null || true
systemctl is-active firewalld 2>/dev/null || true
```

## Download and verify

Set `VERSION` to the release you want, without the leading `v`. Use the version
recommended by [current release status](../release/current-status.md).

```bash
VERSION="<version>"
# GitHub rewrites RC asset filenames: X.Y.Z-rc.N -> X.Y.Z.rc.N.
ASSET_VERSION="${VERSION/-rc./.rc.}"
BASE_URL="https://github.com/o3kio/chv/releases/download/v${VERSION}"

curl -fsSLO "${BASE_URL}/chv-controlplane-${ASSET_VERSION}-1.x86_64.rpm"
curl -fsSLO "${BASE_URL}/chv-node-${ASSET_VERSION}-1.x86_64.rpm"
curl -fsSLO "${BASE_URL}/chvctl-${ASSET_VERSION}-1.x86_64.rpm"
curl -fsSLO "${BASE_URL}/SHA256SUMS"
```

The installed package version keeps the prerelease form (`0.4.0~rc.N`); only
the GitHub asset filename uses `.rc.N`.

```bash
sha256sum -c --ignore-missing SHA256SUMS
```

`SHA256SUMS` lists the full package set — both `.deb` and `.rpm`, including the
guest `chv-monitor-agent` — so a plain `sha256sum -c SHA256SUMS` fails when you
downloaded only the three host packages. `--ignore-missing` checks the files you
actually have.

`SHA256SUMS.sig` (and the tarball's `.sha256.sig`) has been published since
`v0.4.0-rc.10`. Verify it only after importing the release key out of band
against a fingerprint you trust. Without a key, the checksum over TLS is an
integrity check, not proof of who published the files. Stable releases always
fail closed rather than publish unsigned, and RC releases do the same when
the repository's `CHV_REQUIRE_SIGNING` variable is set to `1`; nightly packages
are unsigned. [Current release status](../release/current-status.md) records
whether the current candidate is signed. Cosign signatures are supported by the
pipeline but are optional, so do not assume one is present. Full instructions,
including attestations and SBOMs, are in
[Verify Release Artifacts](../release/verify-release-artifacts.md).

## Install packages

Prefer `dnf` with explicit local paths; it resolves dependencies from enabled
repositories. Use the filenames, not a bare `chv-*.rpm` glob, which would also
match the guest `chv-monitor-agent` package.

```bash
sudo dnf install ./chv-controlplane-${ASSET_VERSION}-1.x86_64.rpm \
                 ./chv-node-${ASSET_VERSION}-1.x86_64.rpm \
                 ./chvctl-${ASSET_VERSION}-1.x86_64.rpm
```

If `dnf` cannot resolve dependencies or rejects the local files, install the
missing dependencies first and re-run the explicit-path `dnf install` below
(`dnf` resolves dependencies; `rpm -i` cannot fetch them):

```bash
# Example: openssl-libs is a hard dependency of chv-controlplane and chvctl;
# chv-node hard-depends on dnsmasq and qemu-img.
sudo dnf install -y openssl-libs dnsmasq qemu-img

# Prefer `dnf install ./<file>.rpm`: unlike `rpm -i`, it resolves
# dependencies (genisoimage/wireguard-tools are EPEL-only recommends).
sudo dnf install -y ./chv-controlplane-${ASSET_VERSION}-1.x86_64.rpm \
                   ./chv-node-${ASSET_VERSION}-1.x86_64.rpm \
                   ./chvctl-${ASSET_VERSION}-1.x86_64.rpm
```

`chv-node` hard-depends on `dnsmasq` and `qemu-img` on `.rpm`.
`wireguard-tools` and `genisoimage` are only recommendations because they are
EPEL-only on EL distributions. Install `wireguard-tools` before enabling the
network fabric, which is disabled by default in `chv-nwd`, and `genisoimage`
before creating VMs with NICs or user-data (the seed builder warns and skips
the ISO without it).

## Verify binaries

```bash
chvctl --version
chv-controlplane --version
chv-agent --version
chv-stord --version
chv-nwd --version
```

These read the installed binaries. They do not prove the services can start or
that the stack is configured.

## Configure before first start

### What exists after install

| Item | State after `dnf install` |
|---|---|
| Binaries | `/usr/bin/chv-controlplane`, `chv-agent`, `chv-stord`, `chv-nwd`, `chvctl` |
| Units | Installed under `/lib/systemd/system/`; **not enabled or started** |
| Configs | `/etc/chv/{controlplane,agent,stord,nwd}.toml` and `chv.yaml` (preserved on upgrade) |
| Credential encryption | `/etc/chv/encryption.key` (mode `0600`, owned by `chv`), minted once when `chv-controlplane` is installed; `/etc/chv/encryption.env` is a pointer shim |
| Users and directories | `chv` and `chv-stord`; `/var/lib/chv`, `/var/log/chv`, `/run/chv`, plus agent, cache, and storage subdirectories |
| UI and migrations | `/usr/share/chv/ui`, `/usr/share/chv/migrations`, `/usr/share/chv/monitoring-migrations` |
| Example edge | `/usr/share/chv/examples/chv-example.conf` (not enabled; TLS `:443` + `:80` redirect + HSTS by default, expects `/etc/chv/certs/edge.{crt,key}`) |
| Not created | TLS material, edge cert/key, `/etc/chv/webui.env`, `/etc/chv/bootstrap.token`, an admin user, a usable `jwt_secret`; `[webui] enabled = false` |

### Minimum checklist

Do not enable the full stack until these are done. Missing certificate paths
can stop the control plane at startup, and incomplete secrets or UI config
break enrollment, login, or the UI. Step 5 is the one exception: it starts the
control plane once to create the database schema, then stops it.

#### 1. TLS material

Provision a CA certificate/key and a control-plane gRPC server certificate/key
under `/etc/chv/certs/`, and point `[tls] ca_cert_path`, `ca_key_path`,
`server_cert_path`, and `server_key_path` at them. The
[DEPLOYMENT §6](../DEPLOYMENT.md#6-tls-setup) procedure covers the CA; you must
also supply the server certificate/key pair that
`docs/examples/controlplane.toml` references. For the D7 TLS default UI/API
front door, also provision an edge certificate/key at
`/etc/chv/certs/edge.crt` (`0644 root:root`) and `/etc/chv/certs/edge.key`
(`0600 root:root` for nginx, `0640 root:chv` for the binary listener) with
SANs covering the host name/IP and loopback. On the binary-served path add
`[http_tls]` with `server_cert_path`/`server_key_path`, bind
`http_bind = "0.0.0.0:443"`, and pin `CHV_COOKIE_SECURE=1` in
`/etc/chv/webui.env` (loaded by the optional `EnvironmentFile` in the unit). The agent does not need
a pre-issued client certificate: it receives one at enrollment and publishes it
as a managed generation under its `runtime_dir`
(`/var/lib/chv/agent/identity/<generation>/client.crt`, with `client.key`,
`ca.crt`, and the node-server pair). The `tls_cert_path` value
(`/run/chv/agent/agent.crt`) is the pre-placed enrollment path, carrying
`CN`/`DNS` = the node id, not where issued material lands; the old flat
`runtime_dir/agent.crt` layout is read only as a legacy fallback. The packages
create none of these files.

#### 2. Secrets

Set a real `jwt_secret` (at least 32 characters) to the **same** value in
`/etc/chv/controlplane.toml` and `/etc/chv/agent.toml`, or configure explicit
`[secrets]` keys.

The packaged examples still use the legacy `jwt_secret` master and leave
`[secrets]` commented. The shipped values — `<replace-me>` in the control plane
and `<same-as-controlplane>` in the agent — are placeholders and do not match.
They are below the 32-character minimum, so each daemon substitutes a random
secret; because the packaged units mount `/etc/chv` read-only, the shared
fallback file cannot be written, and the control plane and agent will not share
a key. Do not rely on auto-generation.

If you configure `[secrets]`, the control plane needs `user_jwt`, `console_jwt`,
and `agent_auth_token`; the agent needs the same `console_jwt` and
`agent_auth_token`. `agent_auth_token` is the legacy shared compatibility token;
per-node agent credentials (#1054) are issued automatically at enrollment and
persisted `0600` in the agent identity generation. For the managed serial
console/boot-log relay (#1348), the default package install does **not**
generate or configure signing keys: manually generate a CP-only Ed25519 private
key on the control plane (`[secrets] console_ticket_signing_key_path`) and copy
only its public verification key to each agent (`[secrets]
console_ticket_verify_key_path`); see
[OPERATIONS.md](../OPERATIONS.md#console-and-boot-log-ticket-signing-keys-1348).
Until then console/boot-log fail closed with typed
`CONSOLE_ROUTE_UNAVAILABLE`; legacy HS256 `console_jwt` is single-host
compatibility only, and legacy direct `:8444` mode requires explicit
default-off `console_legacy_direct_enabled = true` opt-in and must never be
exposed.

#### 3. Agent control-plane address

In `/etc/chv/agent.toml`, keep `control_plane_addr = "https://127.0.0.1:8443"`
for a single host. Change it only for a deliberate remote control plane, which
is outside the supported single-host envelope.

#### 4. Web UI opt-in

To have the control-plane binary serve the UI, set:

```toml
[webui]
enabled = true
dir = "/usr/share/chv/ui"
```

The package config already has the `dir`; `enabled` is `false` by default. With
`enabled = false`, `/` returns an API 404 and no UI is served, even through an
edge proxy. For the default TLS front door, either put the shipped nginx edge
in front (it terminates HTTPS `:443` and reaches loopback `:8080`) or configure
`[http_tls]` on the binary with `http_bind = "0.0.0.0:443"` and
`CHV_COOKIE_SECURE=1` in `/etc/chv/webui.env`; the binary emits HSTS when
`[http_tls]` is configured. Direct binary `[http_tls]` supports basic
WebUI/API only; browser and `chvctl` serial console and boot-log access require
the installed proxy-only nginx TLS edge (#1345), and the edge alone does not
enable or qualify the managed relay. nginx is optional only for basic
WebUI/API, not for console/boot-log. Serving plaintext is an explicit,
deliberate opt-out.

#### 5. Bootstrap token and admin

Create `/etc/chv/bootstrap.token` and register its hash per
[DEPLOYMENT §10](../DEPLOYMENT.md#10-bootstrap-token). On a fresh package host
the database does not exist until the control plane has started once: start it,
wait for `/health` so migrations finish, stop it, then perform the offline
insert.

The packages do not seed an admin login. `chvctl user create` exists, but the
`/v1/users/create` endpoint is admin-gated, so it cannot create the first admin
without an existing admin token; provisioning the first admin is an operator
step. The `install.sh` path seeds it by writing a bcrypt row directly to SQLite
and writing `/etc/chv/initial_admin_password` (`seed_admin_user()` in
`scripts/install.sh`); that is installer code, not a package API. If you need a
ready login, use the [quickstart](quickstart.md) instead.

#### 6. Edge proxy (optional for basic WebUI/API; required for console/boot-log)

Install the nginx edge if you need browser or `chvctl` serial console and
boot-log access; it is optional only for basic WebUI/API (#1345). The package
ships a proxy-only example at `/usr/share/chv/examples/chv-example.conf`; it
terminates HTTPS `:443` (TLSv1.2/1.3), redirects `:80` to HTTPS with 301,
emits HSTS, forwards `/` to `127.0.0.1:8080`, and proxies
`/ws/vms/{node_id}/{vm_id}/console` **unchanged** to the BFF on
`127.0.0.1:8080` (preserving `Upgrade`/`Connection` headers and long
read/send timeouts, rejecting `/internal/` with 404). Remote serial console
and boot-log ride the existing control-plane → agent mTLS gRPC
(`[agent.grpc]`, default `:9443`) on multi-host and the existing Unix socket
on single-host, bridged by the BFF behind the TLS edge — **no new node port**.
`console_bind = "127.0.0.1:8444"` remains loopback-default and must never be
exposed; only existing management mTLS `:9443` may be reachable from the
control plane to nodes, restricted to the control-plane/management network;
never open `8444` remotely for this feature. The managed relay remains
default-off and unqualified; the edge alone does not enable or qualify it, and
it is gated on hardened console-ticket signing keys and the owning node
advertising `console.rpc-v1` (the installer does not generate or configure those keys;
manually provision `console_ticket_signing_key_path` on the control plane and
`console_ticket_verify_key_path` on the agent per
[OPERATIONS.md](../OPERATIONS.md#console-and-boot-log-ticket-signing-keys-1348);
old agents fail closed with typed `CONSOLE_ROUTE_UNAVAILABLE` and never fall
back to `:8444`); multi-host console/boot-log through it is
`[CODE-SUPPORTED, UNQUALIFIED]` until live qualification evidence exists.
`agent_ws_address`, `?proxied=false`, and
`/etc/nginx/conf.d/chv-console-backends.conf` direct-to-agent mappings are
legacy/direct mode, preserved only behind explicit default-off
`console_legacy_direct_enabled = true` opt-in, and not required or configured
by default. If you keep legacy
mappings, map values must be `IP:port` literals (no nginx resolver is
configured; hostnames fail with 502 `no resolver defined`), and keys are PCRE
regexes over raw `$request_uri` (escape `.` for installer-minted node ids or
all PCRE metacharacters for hand-minted ids, validate with `nginx -t`, and use
canonical unencoded node ids); the package example has no active legacy map.
Provide `/etc/chv/certs/edge.{crt,key}` and pin `CHV_COOKIE_SECURE=1` in
`/etc/chv/webui.env`; do not set `[http_tls]` behind nginx. On the
RHEL family, place it in `/etc/nginx/conf.d/` rather than Debian's
`sites-available`. The
[DEPLOYMENT §11 nginx example](../DEPLOYMENT.md#11-web-ui-edge-binary-tls-or-nginx)
is proxy-only (the binary serves the UI from `/opt/chv/ui`) and is for the
from-source installer layout, not the package tree. See
[Serving the Web UI in package mode](../DEPLOYMENT.md#serving-the-web-ui-in-package-mode).
TLS termination at the edge is your responsibility (the example is TLS by
default; plaintext requires an explicit replacement configuration).

Do not expose `8080`, `8443`, `8444`, or the metrics listeners directly to an
untrusted network. They default to loopback for a reason. Only the existing
management mTLS `:9443` may be reachable from the control plane to nodes,
restricted to the control-plane/management network; never open `8444` remotely
for console or boot-log.

### firewalld and SELinux

CHV does not configure `firewalld`; the postinst does not modify firewall
rules. If `firewalld` is active, open only the ports you actually use. For the
default TLS edge (HTTPS `:443` with `:80` redirecting to it), for example:

```bash
sudo firewall-cmd --permanent --add-service=https
sudo firewall-cmd --permanent --add-service=http
sudo firewall-cmd --reload
```

Add `http` only if you keep the `:80` redirect or an explicit plaintext
opt-out; leave `8080`, `8443`, `8444`, and the metrics ports closed to
untrusted networks. For multi-host console/boot-log, restrict only the existing
management mTLS port (`[agent.grpc]`, default `:9443`) to the
control-plane/management network; never open `8444` remotely for this feature
(no new node port).

No SELinux policy ships with CHV (a known
[package-contract gap](../release/package-contract.md#gaps-and-future-work)).
On an enforcing host, `chv-nwd` (network namespaces, nftables, and
`CAP_NET_ADMIN`/`CAP_SYS_ADMIN`) and the daemons' paths may need an
operator-authored policy. If `auditd` is installed, inspect denials with
`ausearch -m avc -ts recent`; do not disable SELinux as a first step.

## Start services

```bash
sudo systemctl daemon-reload

# 1. Control plane: runs database migrations and opens SQLite.
sudo systemctl enable --now chv-controlplane

# 2. Storage and network daemons: provide the sockets the agent supervises.
sudo systemctl enable --now chv-stord chv-nwd

# 3. Agent: enrolls with the control plane and starts the local node.
sudo systemctl enable --now chv-agent
```

The `chv-agent` unit is ordered `After=` the other three and `Wants=` only
`chv-stord`/`chv-nwd`, so systemd enforces the same order without starting the
control plane implicitly. Starting them explicitly makes a first-run failure
easier to attribute.

## Verify

```bash
systemctl is-active chv-controlplane chv-agent chv-stord chv-nwd
systemctl --no-pager --full status chv-controlplane chv-agent chv-stord chv-nwd
# Use loopback HTTP when [http_tls] is unset (e.g. behind nginx); otherwise
# verify the binary TLS listener with the CHV CA (never -k):
curl -fsS http://127.0.0.1:8080/health
# curl -fsS --cacert /etc/chv/certs/ca.crt https://127.0.0.1/health

chv-controlplane --version
chv-agent --version
chv-stord --version
chv-nwd --version
```

The authenticated checks below work only if you provisioned an admin. A
freshly seeded admin is flagged `must_change_password`; rotate the password in
the UI on first login before relying on these checks.

```bash
command -v jq >/dev/null || sudo dnf install -y jq
read -rsp 'admin password: ' ADMIN_PW; echo
TOKEN=$(curl -fsS -X POST http://127.0.0.1:8080/api/v1/auth/login \
  -H 'Content-Type: application/json' \
  -d "$(jq -nc --arg u admin --arg p "$ADMIN_PW" '{username:$u,password:$p}')" \
  | jq -r .token)
curl -fsS -X POST http://127.0.0.1:8080/v1/nodes \
  -H "Authorization: Bearer ${TOKEN}" \
  -H 'Content-Type: application/json' -d '{}' | jq .
```

The API-only login (`/api/v1/auth/login`) returns a bearer token. The browser
login (`/v1/auth/login`) sets a cookie and never returns the JWT. `/v1/nodes`
is protected, so a request without a token returns 401. A package host with no
admin rejects the login; that is expected, not a misconfiguration.

If `[webui] enabled = true`, the control plane serves the UI on its configured
listener: loopback `http://127.0.0.1:8080/` when `[http_tls]` is unset, or
HTTPS on `:443` when `[http_tls]` is configured (the D7 default on the
binary-served/quick-install path). `https://<host>/` requires either
`[http_tls]` or the nginx TLS edge; verify with `--cacert /etc/chv/certs/ca.crt`
and never `-k`.

## Upgrade

Download the new packages with the same commands, then upgrade with
`dnf install` over the old versions (it resolves the node package's runtime
dependencies). Configs are preserved on upgrade; the package scripts do
**not** restart services, so restart them when you are ready. Database
migrations are forward-only. Back up `/var/lib/chv` and `/etc/chv` first. See
[upgrade](upgrade.md) for the full checklist and restart order.

```bash
sudo dnf install -y ./chv-controlplane-${ASSET_VERSION}-1.x86_64.rpm \
                   ./chv-node-${ASSET_VERSION}-1.x86_64.rpm \
                   ./chvctl-${ASSET_VERSION}-1.x86_64.rpm
```

## Remove

```bash
sudo rpm -e chv-node chv-controlplane chvctl
```

RPM has no separate purge mode. `rpm -e` removes package-owned binaries, units,
UI, and migrations. Unmodified config files are removed with the package;
locally modified ones are left as `*.rpmsave`. It does not remove
`/var/lib/chv`, `/var/log/chv`, the `chv` and `chv-stord` users, or generated
non-conffile files such as `/etc/chv/certs/`, `/etc/chv/encryption.key`,
`/etc/chv/encryption.env`, `/etc/chv/bootstrap.token`, and
`/etc/chv/initial_admin_password`.

Remove all three packages together. `preremove.sh` tears down CHV VMMs and host
network state even for a partial removal, so removing only one package leaves
the rest of the stack without its network. The portable destructive procedure
is in [uninstall](uninstall.md).

## Troubleshooting

### `dnf` reports dependency errors

Prefer the explicit-path `dnf install` command above; it can resolve
dependencies from enabled repositories. Otherwise install the missing
dependency and retry the `dnf install`. `openssl-libs` is a hard dependency of
`chv-controlplane` and `chvctl`; `chv-node` hard-depends on `dnsmasq` and
`qemu-img` and does **not** depend on `chv-controlplane`.

If you plan to use the network fabric, install `wireguard-tools` from EPEL
before enabling it; it is only a recommendation on the RPM packages.

### A unit fails to start

```bash
sudo journalctl -u chv-controlplane -n 100 --no-pager
sudo journalctl -u chv-agent -n 100 --no-pager
```

Most first-start failures are placeholder secrets, missing certificate paths,
or a port conflict.

### `/health` does not answer

```bash
ss -ltnp | grep -E ':(443|8080)\b'
sudo journalctl -u chv-controlplane -n 100 --no-pager
```

Check `http_bind`, `[http_tls]`, and certificate paths in `controlplane.toml`,
and that `/var/lib/chv` is writable by the `chv` user. If `[http_tls]` is set,
verify with `curl --cacert /etc/chv/certs/ca.crt https://127.0.0.1/health`
(never `-k`); the unit grants `CAP_NET_BIND_SERVICE` so non-root binds `:443`.

### The agent never enrolls

```bash
ls -l /etc/chv/bootstrap.token
ss -ltnp | grep 8443
sudo journalctl -u chv-agent -n 100 --no-pager
```

Check that the token hash is in `bootstrap_tokens` and unexpired, the CA paths
exist, and `control_plane_addr` points at the control plane.

### The UI returns 404

Check that `[webui] enabled = true`, that `dir` is
`/usr/share/chv/ui`, and that the edge or binary TLS listener is configured:

```bash
curl -sS --cacert /etc/chv/certs/ca.crt -o /dev/null -w '%{http_code}\n' https://127.0.0.1/
curl -sS -o /dev/null -w '%{http_code}\n' http://127.0.0.1:8080/
```

With `[webui] enabled = false`, there is no UI to serve. On a TLS default host
the `:80` request is expected to return a 301 to HTTPS, and curl must trust
`/etc/chv/certs/ca.crt` (or your supplied CA); never use `-k`.

### The edge is unreachable or SELinux denies a daemon

```bash
sudo firewall-cmd --list-all
sudo ausearch -m avc -ts recent 2>/dev/null || true
```

Open only the ports the edge uses, and address AVC denials with an
operator-authored policy rather than disabling SELinux.

More: the consolidated [troubleshooting guide](troubleshooting.md),
[`docs/DEPLOYMENT.md` § Operations & Troubleshooting](../DEPLOYMENT.md#operations--troubleshooting),
and [`docs/OPERATIONS.md`](../OPERATIONS.md).

## See also

- [Channels](channels.md) — stable, RC, nightly, and PR artifacts
- [Uninstall](uninstall.md) — complete removal and data cleanup
- [Upgrade](upgrade.md) — forward-only upgrade and restart order
- [Troubleshooting](troubleshooting.md) — install and bring-up failures
- [Verify Release Artifacts](../release/verify-release-artifacts.md)
- [Guest monitoring agent](guest-monitor-agent.md)
- [Deployment guide](../DEPLOYMENT.md)
- [Operations](../OPERATIONS.md)
