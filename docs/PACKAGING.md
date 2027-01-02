# CHV Packaging

## Overview

CHV ships three host packages plus one optional guest package:

| Package | Purpose | Binaries |
|---------|---------|----------|
| `chvctl` | CLI tool for operators | `chvctl` |
| `chv-controlplane` | Control plane (API, Web UI, scheduler) | `chv-controlplane` |
| `chv-node` | Node services (agent, storage, networking) | `chv-agent`, `chv-stord`, `chv-nwd` |
| `chv-monitor-agent` | Optional in-guest monitoring agent (ADR-026) | `chv-monitor-agent` |

This split is structured for a management host plus separate nodes, but the
qualified topology is still single-host: control-plane → agent dispatch resolves
a local Unix-socket path and cannot reach a remote node. Multi-node operation is
code-supported and unqualified; do not read the package split as a support
claim for a distributed deployment.

`chvctl` is a separate package; it is not part of `chv-node`. `chv-node` has
no dependency on `chv-controlplane`: a node-only host installs `chv-node`
alone, while a single-host install gets both packages. On `.deb` it depends on
`wireguard-tools`, `dnsmasq-base`, `genisoimage`, and `qemu-utils`; on `.rpm`
`dnsmasq` and `qemu-img` are hard, and `wireguard-tools`/`genisoimage` are
recommendations (EPEL-only).

`chv-monitor-agent` is a **guest** package: it installs inside VMs, shares
nothing with the three host packages, and is never pulled in by them
(ADR-026 — installing the agent is an explicit per-VM operator decision,
and a VM without it is fully usable).

## File Layout

### `chvctl`

```
/usr/bin/chvctl
/usr/share/doc/chvctl/
```

### `chv-controlplane`

```
/usr/bin/chv-controlplane
/usr/share/chv/ui/                  # Web UI static assets
/usr/share/chv/migrations/          # Operational database migrations
/usr/share/chv/monitoring-migrations/  # Monitoring-store migrations (ADR-027)
/usr/share/chv/examples/chv-example.conf   # Example proxy-only edge config
/etc/chv/controlplane.toml          # Default config (noreplace)
/lib/systemd/system/chv-controlplane.service
```

> **How the packaged UI is served.** The package installs the static tree
> at `/usr/share/chv/ui/` but does not enable it. Since #447,
> `chv-controlplane` can serve that tree from its own HTTP listener when
> `[webui] enabled = true` is set in `/etc/chv/controlplane.toml`. The
> shipped default is `enabled = false` (fail-closed), so an unedited
> package install exposes the BFF API only. The packaged example nginx
> configuration (`/usr/share/chv/examples/chv-example.conf`) is a
> **proxy-only TLS** edge: it terminates HTTPS `:443` (TLSv1.2/1.3), redirects
> `:80` to HTTPS with 301, emits HSTS, forwards `/` to the control plane, and
> proxies `/ws/vms/{node_id}/{vm_id}/console` **unchanged** over `wss://` to
> the BFF on `127.0.0.1:8080` (preserving `Upgrade`/`Connection` headers and
> long read/send timeouts) while still serving `/internal/` as 404. It does not
> route console traffic to the agent on `:8444`; no per-node `$ws_backend` map
> entries are required. Remote serial console and boot-log ride the existing
> control-plane → agent mTLS gRPC transport (`[agent.grpc]`, default `:9443`)
> on multi-host and the existing Unix socket on single-host, bridged by the
> BFF behind the TLS edge — **no new node port**. `console_bind =
> "127.0.0.1:8444"` remains loopback-default and must never be exposed;
> `agent_ws_address`, `?proxied=false`, and
> `/etc/nginx/conf.d/chv-console-backends.conf` direct-to-agent mappings are
> legacy/direct mode, preserved only behind explicit default-off
> `console_legacy_direct_enabled = true` opt-in and not required or configured
> by default. Packages do **not** generate or configure console/boot-log
> signing keys: operators must manually provision
> `[secrets] console_ticket_signing_key_path` (CP-only Ed25519 private key) and
> `[secrets] console_ticket_verify_key_path` (public key on each agent), as
> documented in [OPERATIONS.md](OPERATIONS.md#console-and-boot-log-ticket-signing-keys-1348);
> until then console/boot-log fail closed with typed `CONSOLE_ROUTE_UNAVAILABLE`.
> Restrict only the
> existing management mTLS `:9443` to the control-plane/management network;
> never open `8444` remotely for this feature. Direct binary `[http_tls]`
> supports **basic WebUI/API only**; browser and `chvctl` serial console and
> boot-log access require the installed proxy-only nginx TLS edge (#1345),
> and the edge alone does not enable or qualify the managed relay, which
> remains default-off and unqualified. The example
> does not serve
> `/usr/share/chv/ui/` itself, does not set or override
> `Content-Security-Policy` (the binary emits the per-build inline-bootstrap
> hashes), and expects `/etc/chv/certs/edge.{crt,key}`.
> The binary-served `[webui]` path also supports `[http_tls]` on `:443`
> (D7 default) and emits HSTS when configured, and serves the same-origin BFF
> `/ws/vms/...` route on its existing listener. Basic WebUI/API access does
> not require nginx; browser and `chvctl` serial console and boot-log access
> require the installed proxy-only nginx TLS edge (#1345). The edge does not
> enable or qualify the managed relay, which remains default-off and
> unqualified. Multi-host console/boot-log through the managed bridge remains
> `[CODE-SUPPORTED, UNQUALIFIED]` until live qualification evidence exists.
> Serving the packaged tree this way is [CONTAINER-VERIFIED] (the container
> package-smoke leg — #549, passed 2026-10-08, updated for TLS and #1345's
> CSP/browser login-page assertions — `scripts/package/smoke-webui.sh`, wired
> into `package-pr.yml`) with TLS-edge, CSP-hash, and browser assertions.
> The operator's TLS, auth, and edge provisioning remains unqualified around
> that contract. The qualified UI
> path is still `scripts/install.sh`, which uses its own tree at
> `/opt/chv/ui/`, enables `[webui]` for it, and configures nginx as a
> proxy-only TLS edge.

### `chv-node`

```
/usr/bin/chv-agent
/usr/bin/chv-stord
/usr/bin/chv-nwd
/etc/chv/agent.toml          # Default configs (noreplace)
/etc/chv/stord.toml
/etc/chv/nwd.toml
/etc/chv/chv.yaml            # Reference-only unified config; do not edit
/usr/lib/tmpfiles.d/chv-node.conf
/lib/systemd/system/chv-agent.service
/lib/systemd/system/chv-stord.service
/lib/systemd/system/chv-nwd.service
```

The postinstall script also creates `/var/lib/chv`, `/var/log/chv`, and
`/run/chv` with the ownership described below.

`chv-node` declares its external runtime tools as dependencies: `dnsmasq-base`
on `.deb` (the `dhcp_mode = "chv"` server, without the distro service) or
`dnsmasq` on `.rpm`; `genisoimage` (cloud-init seed ISO); and
`qemu-utils`/`qemu-img` (qcow2 seed conversion and resize). `genisoimage` and
`wireguard-tools` are `recommends` on `.rpm` because they are EPEL-only. It
does **not**
package the VMM or the boot firmware: both are versioned external release
artifacts installed by `scripts/install.sh` (currently Cloud Hypervisor v53.0
and the Cloud Hypervisor edk2 UEFI firmware `ch-97eeb7b09` at
`/var/lib/chv/hypervisor-fw`). Firmware boot expects a UEFI image with an EFI
system partition and bootloader; BIOS-only images need direct-kernel boot. A
package-only host must install them before starting VMs; the postinstall
prints a warning when either is absent, and when the firmware file is the
small legacy rust-hypervisor-firmware artifact. See
[DEPLOYMENT.md](DEPLOYMENT.md#key-files--directories).

### `chv-monitor-agent`

```
/usr/bin/chv-monitor-agent
/lib/systemd/system/chv-monitor-agent.service
/usr/lib/tmpfiles.d/chv-monitor-agent.conf
/usr/share/chv-monitor-agent/README.md
/etc/chv-monitor/agent.toml          (config|noreplace)
/var/lib/chv-monitor/                (0700, created by postinstall)
/var/lib/chv-monitor/spool/          (0700)
```

The service runs as a dedicated `chv-monitor` system user (no capabilities,
`ProtectSystem=strict`, `ReadWritePaths=/var/lib/chv-monitor` only) and is
**disabled by default**: it needs `server_url` + `manager_ca_path` in
`/etc/chv-monitor/agent.toml` and a one-time claim at
`/var/lib/chv-monitor/claim` (owner `chv-monitor`, 0600) before `systemctl enable --now
chv-monitor-agent` does anything. See `docs/examples/monitor-agent.toml`
and ADR-026 for the enrollment flow and the security contract.

## Post-install behavior

`chv-controlplane` and `chv-node` run `packaging/scripts/postinstall.sh`;
`chvctl` has no maintainer scripts. The script:

- Creates the `chv` system user and group with home `/var/lib/chv` and shell
  `/usr/sbin/nologin`.
- Creates the reserved `chv-stord` system user and group. It is a seam for a
  future storage-isolation model; `chv-stord` currently runs as the `chv`
  user.
- Adds `chv` to the `kvm` and `chv-stord` groups, and `chv-stord` to the
  `disk` and `chv` groups.
- Creates the storage directories `/var/lib/chv/storage/localdisk` and
  `/var/lib/chv/storage/lvm` as `chv:chv-stord` mode `0770`.
- Mints `/etc/chv/encryption.key` (64 hex chars, mode `0600`, owned by the
  service user) when `chv-controlplane` is installed, and writes a
  pointer-only `/etc/chv/encryption.env`
  (`CHV_ENCRYPTION_KEY_FILE=/etc/chv/encryption.key`). A legacy
  `CHV_ENCRYPTION_KEY=...` env file is migrated verbatim. The key encrypts S3
  credentials and NetBox API tokens at rest. The file is never regenerated;
  losing it makes stored credentials unrecoverable.
- Reloads systemd.

The postinstall deliberately does **not**:

- generate or install TLS certificates or an edge cert/key (there is no CA,
  server cert, edge cert/key, or client cert under `/etc/chv/certs/`) or
  `/etc/chv/webui.env`;
- write a real `jwt_secret` (the packaged example contains
  `<replace-me>`), per-purpose `[secrets]`, or any admin credential;
- create `/etc/chv/bootstrap.token` or `/etc/chv/initial_admin_password`,
  or seed an `admin` user;
- start or enable any CHV unit;
- create bridges or networks, change firewall rules (including
  firewalld), or initialize storage pools and VMs.

A package-only host therefore has no login and no usable data plane until
the operator supplies TLS, secrets, an enrollment token, and an admin. The
all-in-one installers do all of this for you; see the
[quickstart](install/quickstart.md) for that path.

`chv-node` also ships a tmpfiles entry (`/usr/lib/tmpfiles.d/chv-node.conf`).
It recreates `/run/chv/agent`, `/run/chv/core`, `/run/netns`, and the
`/var/lib/chv/{agent,cache}` state directories at boot.
`/run/netns` is `root:chv` mode `0770` and is required by the hardened
`chv-nwd` unit.

The `chv-nwd` unit runs as `chv` with `CAP_NET_ADMIN`, `CAP_NET_RAW`,
`CAP_SYS_ADMIN`, and `CAP_NET_BIND_SERVICE` in its ambient and bounding
capability sets. `CAP_SYS_ADMIN` is required for `ip netns` mount operations;
`CAP_NET_BIND_SERVICE` lets the dnsmasq child bind UDP/67.

## Installation

The commands below are the short form. The distro guides cover prerequisites,
artifact naming, verification, and the full first-start sequence.

### Debian / Ubuntu (.deb)

```bash
# Control plane + node on the same host
sudo dpkg -i chv-controlplane_<version>_amd64.deb chv-node_<version>_amd64.deb

# CLI on any management machine
sudo dpkg -i chvctl_<version>_amd64.deb
```

If dependency warnings appear, run:
```bash
sudo apt-get install -f
```

Full guide: [Debian / Ubuntu](install/debian-ubuntu.md).

### RHEL / Rocky / AlmaLinux (.rpm)

```bash
# Control plane + node on the same host (dnf resolves the runtime deps)
sudo dnf install -y ./chv-controlplane-<version>-1.x86_64.rpm ./chv-node-<version>-1.x86_64.rpm

# CLI on any management machine
sudo dnf install -y ./chvctl-<version>-1.x86_64.rpm
```

Full guide: [RHEL / Rocky / AlmaLinux](install/rhel-rocky-alma.md).

Packages ship the layout only. For a working host in one step, use the
[quickstart](install/quickstart.md); the packages are an advanced building
block.

## Post-Install Steps

Do these in order. The shipped configs are placeholders; starting the units
first produces a failing deployment.

1. **Provision TLS, auth secrets, and configs.** The control plane and agent
   use mTLS and fail closed in `production = true` without usable material.
   Generate a CA and service certificates under `/etc/chv/certs/`, and set
   `jwt_secret` plus the per-purpose `[secrets]` values in
   `/etc/chv/controlplane.toml` and `/etc/chv/agent.toml`. The values that
   must match on both sides are called out in
   [DEPLOYMENT.md §6–§8](DEPLOYMENT.md#6-tls-setup). Also review
   `/etc/chv/controlplane.toml`, `agent.toml`, `stord.toml`, and `nwd.toml`;
   `/etc/chv/chv.yaml` is a reference only and the binaries read the
   per-daemon TOML files. Do not start with the example `<replace-me>`
   values. The packaged units make `/etc/chv` read-only, so the auto-generated
   `/etc/chv/jwt_secret` fallback cannot be shared between daemons here; set
   the matching values explicitly.

2. **Enable the Web UI (optional).** Set `[webui] enabled = true` in
   `/etc/chv/controlplane.toml`; the package default `dir` is
   `/usr/share/chv/ui`. For the D7 TLS default, either put the packaged
   proxy-only nginx edge in front (it terminates HTTPS `:443`, redirects `:80`,
   proxies `/` and `/ws/vms/{node_id}/{vm_id}/console` unchanged to loopback
   `:8080`, and rejects `/internal/` with 404; provide
   `/etc/chv/certs/edge.{crt,key}` and pin `CHV_COOKIE_SECURE=1` in
   `/etc/chv/webui.env`) for basic WebUI/API plus browser/`chvctl` serial
   console and boot-log access, or configure `[http_tls]` on the binary with
   `http_bind = "0.0.0.0:443"` and the same `/etc/chv/webui.env` for **basic
   WebUI/API only** (#1345; browser and `chvctl` serial console and boot-log
   require the installed proxy-only nginx TLS edge). The same-origin
   `/ws/vms/...` route exists on the listener, but the managed relay remains
   default-off/unqualified, is not enabled or qualified by the edge, and stays
   gated on manually provisioned hardened console-ticket signing keys (the
   package does not generate or configure them) and the owning node
   advertising `console.rpc-v1`. Do not use `[http_tls]`
   behind nginx. Without either, the binary serves plaintext on its configured
   `http_bind` (loopback `:8080` by default) — an explicit opt-out. Follow
   [Serving the Web UI in package mode](DEPLOYMENT.md#serving-the-web-ui-in-package-mode).

3. **Provision enrollment and a login.** Create `/etc/chv/bootstrap.token`
   and its `bootstrap_tokens` row per [DEPLOYMENT.md §10](DEPLOYMENT.md#10-bootstrap-token).
   On a fresh host the database does not exist yet: start the control plane,
   wait for `/health` so migrations finish, stop it, then do the offline insert.
   The packages do **not** seed an admin user or
   `/etc/chv/initial_admin_password`; a package-only host has no UI login
   until an `admin` row exists. `scripts/install.sh` and
   `scripts/quick-install.sh` seed it automatically, so use one of them if you
   want a working login without hand-seeding.

4. **Start services in order, then verify.**
   ```bash
   sudo systemctl daemon-reload
   sudo systemctl enable --now chv-controlplane
   sudo systemctl enable --now chv-stord chv-nwd
   sudo systemctl enable --now chv-agent

   systemctl status chv-controlplane chv-agent chv-stord chv-nwd
   curl -fsS http://127.0.0.1:8080/health
   # If [http_tls] is configured, verify with the CHV CA instead (never -k):
   # curl -fsS --cacert /etc/chv/certs/ca.crt https://127.0.0.1/health
   ```

   The control plane must be up before the agent enrolls, and `stord`/`nwd`
   must be up before the agent starts workloads. Services are not started or
   enabled by the package.

5. **Create networks after the services are healthy.** Use the CHV API or Web
   UI. `chv-nwd` creates each network's bridge (`br-<net_id>` when the name
   fits the 15-character interface limit, otherwise `br-<prefix><hash>`) when
   the control plane applies the topology. No pre-existing bridge is needed;
   the legacy `chvbr0` dev bridge is optional and is not created by the
   package.

## Upgrade

The canonical procedure, including backup advice and historical transition
notes, is [Upgrade CHV](install/upgrade.md). The short form:

### .deb upgrade
```bash
sudo dpkg -i chv-controlplane_<version>_amd64.deb chv-node_<version>_amd64.deb
sudo apt-get install -f

# Restart in order: control plane, then node daemons, then agent.
sudo systemctl restart chv-controlplane
sudo systemctl restart chv-stord chv-nwd
sudo systemctl restart chv-agent
```

### .rpm upgrade
```bash
# dnf resolves the node package's runtime dependencies on upgrade too.
sudo dnf install -y ./chv-controlplane-<version>-1.x86_64.rpm ./chv-node-<version>-1.x86_64.rpm

# Restart in order: control plane, then node daemons, then agent.
sudo systemctl restart chv-controlplane
sudo systemctl restart chv-stord chv-nwd
sudo systemctl restart chv-agent
```

Config files marked `config|noreplace` are preserved, services are **not**
restarted automatically, and database migrations are forward-only and applied
by `chv-controlplane` on startup. Back up `/var/lib/chv` and `/etc/chv` first;
downgrade and rollback are not qualified.

## Uninstall

The canonical path-by-path guide is [Uninstall CHV](install/uninstall.md). The
short form:

### .deb removal
```bash
sudo dpkg -r chvctl chv-controlplane chv-node
```

`dpkg -P` additionally removes the registered conffiles
(`/etc/chv/controlplane.toml`, `agent.toml`, `stord.toml`, `nwd.toml`, and
`chv.yaml`), but not `/var/lib/chv`, `/var/log/chv`, or generated files such as
certs, `encryption.key`, `encryption.env`, and `bootstrap.token`.

### .rpm removal
```bash
sudo rpm -e chvctl chv-controlplane chv-node
```

RPM has no separate purge operation. Modified conffiles are left as
`.rpmsave`; unmodified ones are removed with the package. `/var/lib/chv` and
`/var/log/chv` are preserved.

> **Data safety:** package removal does not delete the `/var/lib/chv/` or
> `/var/log/chv/` roots (teardown does clear `chv-nwd`'s durable network
> state), and the `chv` / `chv-stord` users are retained. A complete wipe
> requires explicit operator action; see
> [Uninstall CHV](install/uninstall.md#complete-removal-destructive).

## Known Gaps

- **No apt or dnf repository yet.** Packages are manual downloads from GitHub
  Releases; there is no repository metadata, so `apt install` / `dnf install`
  by package name does not work. See [Channels](install/channels.md).
- **Signing depends on configured release secrets.** Stable releases always
  fail closed without signing. RC builds follow the repository variable
  `CHV_REQUIRE_SIGNING`: when it is set to `1`, RC releases also fail closed
  rather than publish unsigned. Nightly packages are published without
  signatures. `SHA256SUMS.sig` and the tarball `.sha256.sig` have been
  published since `v0.4.0-rc.10`; [Current Release Status](release/current-status.md)
  records whether the current candidate is signed. `quick-install.sh` still
  verifies checksums only, so treat an unconfigured-key install as
  checksum-only. See [Verify Release Artifacts](release/verify-release-artifacts.md).
- **No SELinux policy.** `chv-nwd` uses network and namespace capabilities; an
  enforcing SELinux host may need a local policy module. None is shipped.
- **No firewalld configuration.** The packages neither open ports nor add
  firewall rules. `preremove.sh` removes CHV-owned NAT state on removal, but
  postinstall makes no firewall changes.
- **No auto-start.** Units are installed but not enabled or started, and no
  TLS material, `webui.env`, admin, or bootstrap token is created; see
  [Post-install behavior](#post-install-behavior).
- **No package-managed full purge.** `dpkg -P` removes registered conffiles,
  but `/var/lib/chv`, `/var/log/chv`, and generated secrets (certs including
  `edge.{crt,key}`, `encryption.key`, `encryption.env`, `webui.env`, bootstrap
  token) require explicit cleanup. RPM has no purge at all.

## Related install documentation

- [Install path router](install/README.md)
- [Quickstart](install/quickstart.md)
- [Debian / Ubuntu packages](install/debian-ubuntu.md)
- [RHEL / Rocky / AlmaLinux packages](install/rhel-rocky-alma.md)
- [Upgrade](install/upgrade.md)
- [Troubleshooting](install/troubleshooting.md)
- [Uninstall](install/uninstall.md)

## Building Packages Locally

Run the helper script:

```bash
./scripts/build-packages.sh
```

This requires:
- `nfpm` (https://nfpm.goreleaser.com/)
- Release binaries in `target/release/`
- UI build in `ui/build/`

Output packages are written to `dist/packages/`.
