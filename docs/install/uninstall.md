# Uninstall CHV

This guide explains how to remove CHV while preserving or deleting data, and
which path owns which files.

## Choose your uninstall path

| Path | Use when | Data outcome |
|---|---|---|
| [`scripts/install.sh --wipe`](#complete-removal-destructive) | You want to rebuild an all-in-one `install.sh` host. This is a destructive reset, **not a removal**. | Destroys deployment state and reinstalls; leaves users, packages, images, pre-migration DB backups, and Cloud Hypervisor binaries. |
| [`scripts/quick-install.sh --uninstall [--purge]`](#quick-install-removal-quick-installsh) | The host was installed by `quick-install.sh`. | Keeps `/etc/chv` and `/var/lib/chv`; `--purge` removes data and config. |
| [Package remove (`dpkg -r` / `rpm -e`)](#standard-removal-data-preserved) | A `.deb`/`.rpm` host; you intend to reinstall or keep the data. | Preserves data; Debian `-r` preserves conffiles, RPM saves modified configs as `.rpmsave`. |
| [Package purge (`dpkg -P`)](#package-purge-debian-only) | A Debian package host; you want the registered conffiles gone. | Removes registered conffiles; `/var/lib/chv`, logs, and generated files remain. |

`install.sh --wipe` is not a package uninstall. It tears down the deployment
and immediately installs again; it does not remove packages, sysusers, or
downloaded images.

## What each path removes

Users and groups are never removed automatically. `chv` and `chv-stord` survive
every path below, to avoid UID/GID reuse; delete them only as an explicit
final step.

### Installer paths

| Resource | `install.sh --wipe` | `quick-install.sh --uninstall` | `quick-install.sh --uninstall --purge` |
|---|---|---|---|
| Users/groups `chv`, `chv-stord` | Preserved | Preserved | Preserved |
| `/etc/chv` (configs, certs including edge cert/key, secrets, `webui.env`, bootstrap token, firmware provenance) | Removed | Preserved | Removed |
| `/var/lib/chv` (DB, VM/agent state, images) | Partly: agent VM state (`agent/vms`, `agent/*.img`), cache, storage, control-plane DB, monitoring DB, and agent certs removed; images, `hypervisor-fw`, and pre-migration DB backups preserved | Preserved | Removed |
| Core authority state (`core.db*`, lease, node-cache) | Removed | Preserved | Removed with `/var/lib/chv` |
| `/var/log/chv` | Removed | Preserved | Removed |
| `/opt/chv` (installer UI tree) | Removed (`/opt/chv/ui`; empty parent may remain) | Removed | Removed |
| `/usr/local/share/chv/migrations` (installer operational migrations) | Removed | Removed | Removed |
| `/usr/local/share/chv/monitoring-migrations` (installer monitoring migrations) | Removed | Not removed by script | Not removed by script |
| `/usr/share/chv` (package UI/migrations tree) | Not touched | Removed | Removed |
| nginx CHV site (`sites-available`/`sites-enabled`), `/etc/nginx/conf.d/chv-websocket-map.conf`, and `/etc/nginx/conf.d/chv-console-backends.conf` (legacy/deprecated drop-in; including operator per-node console mappings) | Removed | Removed | Removed |
| Host network state (bridges, netns, taps, nftables/NAT, `12-*.network`) | Removed | Removed | Removed |
| `/run/chv` | Removed | Not removed by script | Removed |

Both destructive installer cleanup paths remove
`/etc/nginx/conf.d/chv-console-backends.conf`. Back up any operator
`node_id` -> console-backend mappings in that drop-in before running
`install.sh --wipe` or `quick-install.sh --uninstall`; both paths discard them.

### Package paths

| Resource | `dpkg -r` | `dpkg -P` | `rpm -e` |
|---|---|---|---|
| Users/groups `chv`, `chv-stord` | Preserved | Preserved | Preserved |
| `/etc/chv/controlplane.toml`, `agent.toml`, `stord.toml`, `nwd.toml`, `chv.yaml` (registered conffiles) | Preserved | Removed | Modified files saved as `.rpmsave`; unmodified files removed |
| `/etc/chv` generated files (certs, `encryption.key`, `encryption.env`, bootstrap token, admin password, `firmware-provenance.json`) | Preserved | Preserved | Preserved |
| `/var/lib/chv` | Preserved (nwd network journal cleared) | Preserved (same) | Preserved (same) |
| Core authority state (`core.db*`, lease, node-cache) | Preserved | Preserved | Preserved |
| `/var/log/chv` | Preserved | Preserved | Preserved |
| `/opt/chv` | Not touched | Not touched | Not touched |
| `/usr/share/chv` | Removed | Removed | Removed |
| nginx CHV site and CHV nginx drop-ins (`/etc/nginx/conf.d/chv-*.conf`) | Not touched | Not touched | Not touched |
| Host network state (bridges, netns, taps, nftables/NAT, `12-*.network`) | Removed | Removed | Removed |
| `/run/chv` | Not removed by scripts | Not removed by scripts | Not removed by scripts |

`preremove.sh` clears `chv-nwd`'s durable network journal under
`/var/lib/chv/nwd` on package removal, which is why `/var/lib/chv` is
"preserved" but not byte-for-byte unchanged. On a host installed from packages,
`quick-install.sh --uninstall` runs `dpkg -r` / `rpm -e`, so that journal is
cleared there too; the tarball leg leaves it in place.

## Standard removal (data preserved)

Package removal preserves the persistent state roots (`/var/lib/chv`,
`/var/log/chv`) and, on Debian `dpkg -r`, the conffiles. This prevents
accidental data loss.

### Debian / Ubuntu

```bash
sudo dpkg -r chv-node chv-controlplane chvctl
sudo apt-get autoremove
```

### RHEL / Rocky / AlmaLinux

```bash
sudo rpm -e chv-node chv-controlplane chvctl
```

RPM has no separate purge operation. Erase removes an unmodified conffile; a
modified conffile is left as `<name>.rpmsave`. `/var/lib/chv`, `/var/log/chv`,
and generated files under `/etc/chv` remain.

### What is preserved

After standard removal, the following remain on disk:

| Path | Contents | Preserved? |
|------|----------|------------|
| `/var/lib/chv` | SQLite database, agent cache, storage volumes, images | ✅ Yes (the `chv-nwd` network journal is cleared) |
| `/etc/chv` conffiles | `*.toml` and `chv.yaml` | ✅ Yes on `dpkg -r`; RPM leaves modified files as `.rpmsave` |
| `/etc/chv` generated files | Certs (including `edge.crt`/`edge.key`), `encryption.key`, `encryption.env`, `webui.env`, bootstrap token, admin password, `firmware-provenance.json` | ✅ Yes |
| `/var/log/chv` | Service logs | ✅ Yes |
| `chv` user and group | System user | ✅ Yes |
| `chv-stord` user and group | Reserved system user | ✅ Yes |

### What is removed

Removing `chv-node` or `chv-controlplane` stops the four services, so any
running VMs are stopped with their CHV-owned cloud-hypervisor processes
terminated before the software goes away. That is a VMM-level `SIGTERM` (then `SIGKILL` after
10 s), not a guest-OS shutdown: if the guests must flush their own buffers,
stop them through the API first. Persistent CHV data is preserved and a
reinstall resumes from it.

| Path | Contents | Removed? |
|------|----------|----------|
| `/usr/bin/chv*` | Binaries | ✅ Yes |
| `/lib/systemd/system/chv-*.service` | Systemd units | ✅ Yes |
| `/usr/share/chv` | UI assets, operational migrations, monitoring migrations (ADR-027) | ✅ Yes |
| `/usr/lib/tmpfiles.d/chv-node.conf` | tmpfiles entry (`chv-node` package) | ✅ Yes |
| `/opt/chv`, `/usr/local/share/chv/migrations`, nginx site + websocket/console maps (`chv-console-backends.conf` holds operator mappings) | `scripts/install.sh` UI tree, migrations, and edge config (when present) | ✅ Only via `scripts/install.sh --wipe` or `scripts/quick-install.sh --uninstall`; package remove/purge and an `install.sh` re-run leave them |
| Host network state | Per-network bridges, namespaces, CHV tap slaves, and `inet chv-*` nftables tables (including the seeded default network, whose generated id yields `br-<id>`; plus the legacy baseline `chvbr0` bridge when one exists), the live and persisted CHV `MASQUERADE` rules, `99-chv-forward.conf`, and the networkd/ifupdown bridge config | ✅ Yes (remove/purge, not upgrade) |

### Package purge (Debian only)

`dpkg -P` removes the registered conffiles that `dpkg -r` keeps:

```bash
sudo dpkg -P chv-node chv-controlplane chvctl
```

The conffiles are `/etc/chv/controlplane.toml`, `agent.toml`, `stord.toml`,
`nwd.toml`, and `chv.yaml`. The postremove script deliberately does **not**
remove:

- `/var/lib/chv` (database, agent state, images, volumes);
- `/var/log/chv`;
- non-conffile generated files under `/etc/chv`, including `certs/`,
  `encryption.key`, `encryption.env`, `bootstrap.token`,
  `initial_admin_password`, and `firmware-provenance.json`.

So `dpkg -P` is not a full wipe: it removes the packaged configuration files
but leaves the state and secrets you must delete explicitly. RPM has no
`purge` operation; use `rpm -e` and then remove the preserved paths yourself.
The `chv` and `chv-stord` users are retained by both package managers.

## Verify removal

```bash
# Binaries should be gone
which chvctl          # should return nothing
which chv-agent       # should return nothing

# Data should still exist
ls -la /var/lib/chv   # should show contents
ls -la /etc/chv       # should show contents after dpkg -r

# After dpkg -P, /etc/chv may hold only generated files (certs,
# encryption.key, encryption.env, bootstrap.token, firmware-provenance.json)
# or be absent if none were created.

# User should still exist
getent passwd chv     # should show chv user
getent group chv      # should show chv group
```

## Reinstall after removal

Because data is preserved, you can reinstall CHV and resume operation:

```bash
# Debian/Ubuntu
sudo dpkg -i chv-controlplane_<version>_amd64.deb chv-node_<version>_amd64.deb chvctl_<version>_amd64.deb
sudo apt-get install -f -y

# RHEL/Rocky/Alma
sudo dnf install -y ./chv-controlplane-<version>-1.x86_64.rpm ./chv-node-<version>-1.x86_64.rpm ./chvctl-<version>-1.x86_64.rpm

# Start services
sudo systemctl daemon-reload
sudo systemctl enable --now chv-controlplane chv-agent chv-stord chv-nwd
```

Your previous database and caches will be intact. On Debian, conffiles were
kept by `dpkg -r`; on RPM, a modified conffile is named `<name>.rpmsave` and
must be restored or merged manually.

### Partial package removal

`preremove.sh` ships with both `chv-node` and `chv-controlplane`, and it
performs the full node teardown for either package's removal: it stops all
four services and the VMMs the agent owns, then deletes the CHV bridges,
namespaces, taps, nftables/iptables state, sysctl file, and the uplink
`12-*.network` (or ifupdown) drop-in that enslaved the uplink to `chvbr0`.
That drop-in also carried the uplink's own configuration; it is written by
`scripts/install.sh`, and reinstalling a package does not recreate it. If you
remove only one CHV package but intend to keep the rest running, the host
networking stays down until you re-run the installer's network setup or
restore the uplink configuration. For a supported removal, remove
`chv-node`, `chv-controlplane`, and `chvctl` together.

## Quick-install removal (`quick-install.sh`)

A host installed with `scripts/quick-install.sh` has its own removal path; do
not use `scripts/install.sh --wipe` on it.

```bash
sudo ./scripts/quick-install.sh --uninstall          # remove software, keep data
sudo ./scripts/quick-install.sh --uninstall --purge  # also remove data and config
```

`--uninstall` stops and disables the four services, terminates CHV-owned VMMs,
deletes `chv-nwd`'s bridges, taps, namespaces, and nftables state, removes the
packages/binaries/units, `/usr/share/chv`, `/opt/chv`,
`/usr/local/share/chv/migrations`, and the CHV nginx site plus
`chv-websocket-map.conf` / `chv-console-backends.conf` drop-ins (if an edge was
present; the console-backends drop-in may contain operator per-node mappings).
It preserves `/etc/chv` and `/var/lib/chv` (database, volumes, agent
state, and Core authority state). `--purge` also removes `/etc/chv`,
`/var/lib/chv`, `/var/log/chv`, and `/run/chv`, which removes the Core
authority state with the data root. The `chv` and `chv-stord` service users are
retained in both cases.

When curl-piping, append the flags after `--`, for example
`... | sudo bash -s -- --uninstall --purge`.

## Complete removal (destructive)

> **⚠️ WARNING:** This procedure permanently destroys all CHV data. Back up
> anything you need before proceeding.

### Using `scripts/install.sh --wipe`

`--wipe` is the installer's destructive reset, not a package operation. It
stops all four services, terminates surviving CHV VMMs, deletes their
agent-side runtime state (`agent/vms`, `agent/*.img`), host network state, and
the control-plane database, removes the CHV nginx site and drop-ins
(including `/etc/nginx/conf.d/chv-console-backends.conf` and any operator
per-node console mappings), removes `/etc/chv` (so the node identity
is regenerated), and — from rc.7 — removes the identity-bound Core authority
state (`core.db`, its WAL/SHM/journal, `.core.db.cellhv-runtime-authority.lease`,
`node-cache-v1.archive`, and its authority lock) after every Core writer is
stopped. That step is scoped to those files and never runs on a normal
stop/restart, but `--wipe` is a full destructive teardown: it also removes
`/etc/chv` (including its certificates) and the legacy agent certificate
copies, so back up any PKI/enrollment material you must keep. It then installs
fresh. Two consecutive `--wipe` installs must both reach `TenantReady`;
retaining the old Core store while regenerating `agent.toml` made the second
install crash-loop on `Identity(Conflict)` (rc.6 blocker B5).

This path is **destructive**: back up first if the deployment must be
recoverable. A plain re-run without `--wipe` still refuses to proceed when
persistent data is present.

`--wipe` is not a zero-residue host wipe. It deliberately preserves
`/var/lib/chv/images` (including imported images), `/var/lib/chv/hypervisor-fw`,
and `/var/lib/chv/backups` (pre-migration control-plane DB snapshots, last 10
kept); it also leaves the `chv` and `chv-stord` users, installed apt packages
and nginx, and the Cloud Hypervisor binaries in place. Remove those explicitly
if the host must return to a clean state.

The monitoring telemetry store (`/var/lib/chv/monitoring`) is removed, not
preserved: it is disposable telemetry keyed to the retired node identity, so it
goes with the rest of the wiped deployment state
([#797](https://github.com/o3kio/chv/issues/797)).

### 1. Stop services

```bash
sudo systemctl stop chv-controlplane chv-agent chv-stord chv-nwd
```

### 2. Remove packages

```bash
# Debian/Ubuntu
sudo dpkg -r chv-node chv-controlplane chvctl
sudo apt-get autoremove

# RHEL/Rocky/Alma
sudo rpm -e chv-node chv-controlplane chvctl
```

### 3. Delete persistent data

```bash
sudo rm -rf /var/lib/chv
sudo rm -rf /etc/chv
sudo rm -rf /var/log/chv
```

### 4. Remove users and groups

```bash
sudo userdel chv
sudo groupdel chv
sudo userdel chv-stord
sudo groupdel chv-stord
```

### 5. Clean up runtime directories

```bash
sudo rm -rf /run/chv
```

### 6. Remove systemd state (if any lingering units)

```bash
sudo systemctl daemon-reload
sudo systemctl reset-failed
```

### 7. Verify no host network state remains

Package removal tears down the bridges, namespaces, tap interfaces, and
`inet chv-*` nftables tables nwd created. Check that nothing CHV-owned is
left (other host bridges/namespaces are not CHV's):

```bash
sudo nft list tables | grep 'inet chv-' || echo "no CHV nftables tables"
sudo ip netns list | grep -E '^ns-([0-9a-f]+|default)( |$)' || echo "no CHV namespaces"
ip -o link show type bridge | grep -E 'chvbr0|br-[A-Za-z0-9_.-]+' || echo "no CHV bridges"
```

The default network created by `scripts/install.sh` has a generated id, so its
namespace is `ns-<id>`, its nftables table is `chv-<id>`, and its bridge is
`br-<id>` (a 15-character-hashed name past that length). A network row whose
id is literally `default` maps to `chvbr0`; `chvbr0` is also the legacy
baseline bridge created when the installer seeds no default network
(`INSTALL_CHV_NO_SEED=1`) or on an older deployment. Operator-created network
ids use the same `ns-<id>`/`chv-<id>`/`br-<id>` naming. Docker also creates
`br-<12 hex>` bridges, so a `br-` match alone is not proof of CHV ownership:
a CHV bridge carries `tap-[0-9a-f]{8}` slaves or is the CHV-owned `chvbr0`.
On a host upgraded from an
older release, an orphaned table/bridge from that older layout may still be
present. Remove it explicitly once: `nft delete table inet chv-<id>`,
`ip netns del ns-<id>`, `ip link del dev br-<id>` (and
`ip link del dev chvbr0`).

Removal also deletes any networkd `12-*.network` drop-in that enslaved the
uplink to a CHV bridge, because leaving it would recreate the bridge at the
next boot. That drop-in is also what configured the uplink. Before rebooting,
restore or verify the uplink's own network configuration (for example
`networkctl status <uplink>` plus a `10-<uplink>.network`/DHCP stanza) so the
host does not come back with an unconfigured NIC.

## What to back up before removal

If you plan to reinstall or migrate CHV, back up these paths before removal:

```bash
# Back up everything
sudo tar -czf chv-backup-$(date +%Y%m%d).tar.gz /var/lib/chv /etc/chv /var/log/chv
```

Critical files to back up:
- `/var/lib/chv/controlplane.db` — control plane database
- `/var/lib/chv/cache/agent-cache.json` — agent enrollment state
- `/var/lib/chv/storage/` — volume data and images
- `/etc/chv/certs/` — TLS CA/service certificates and the edge certificate/key (`edge.crt`/`edge.key`)
- `/etc/chv/webui.env` — optional systemd environment pinning `CHV_COOKIE_SECURE=1` under TLS
- `/etc/chv/encryption.key` — credential encryption key (required to decrypt stored S3/NetBox credentials; `/etc/chv/encryption.env` only points at it)
- `/etc/chv/bootstrap.token` — enrollment token (if still needed)

## Troubleshooting

### A VM reports `Running` but has no network / 0-byte console
This was rc.6 blocker B6: after a failed first boot, a retried `start_vm`
could report `Running` with an empty `config.net`, and stop/start did not heal
it. rc.7 fails such a start visibly and names the recovery. Delete the VM and
recreate it; do not reuse a volume whose guest never wrote successfully. Check
the agent log for `vm.boot failed` or `without all requested NICs`, and verify
the packaged unit allows `/dev/net/tun` (see
[DEPLOYMENT.md](../DEPLOYMENT.md#cloud-hypervisor-fails-to-open-devnettun)).

### `chv-agent` crash-loops on `Identity(Conflict)` after `--wipe`
This was rc.6 blocker B5: `--wipe` regenerated `agent.toml`'s node identity but
retained the old Core store. On rc.6, stop the services, remove
`/var/lib/chv/agent/core.db*`, `.core.db.cellhv-runtime-authority.lease`,
`node-cache-v1.archive`, and `.node-cache-v1.archive.cellhv-authority.lock`,
then re-run `install.sh --wipe` (the failed deployment's data has already been
discarded). A plain re-run refuses while persistent data exists. rc.7 removes
this state automatically after every Core writer is stopped, so a fresh
`--wipe` install does not need the manual step.

### `userdel: user chv is currently used by process ...`

If the `chv` user is still referenced by running processes:

```bash
# Find and stop any lingering processes
sudo ps aux | grep chv
sudo kill -9 <pid>

# Retry user deletion
sudo userdel chv
```

### Files remain after `rm -rf`

If files in `/var/lib/chv` are locked by a kernel module or container:

```bash
# Check for open file handles
sudo lsof +D /var/lib/chv

# Unmount any bind mounts
sudo umount /var/lib/chv/* 2>/dev/null || true
```

## See also

- [Debian / Ubuntu Install](debian-ubuntu.md)
- [RHEL / Rocky / AlmaLinux Install](rhel-rocky-alma.md)
- [Upgrade CHV](upgrade.md) — forward-only upgrades and backup advice
- [Install troubleshooting](troubleshooting.md) — failed install/bring-up
- [Release channels](channels.md) — stable, RC, nightly, and PR artifacts
- [Package Contract](../release/package-contract.md) — formal rules for package behavior
