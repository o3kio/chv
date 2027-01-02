# Upgrade CHV

This page covers forward upgrades for package installs (`.deb` and `.rpm`) and
the all-in-one installers. Upgrade is **forward only**: downgrade and rollback
are not qualified. Read [current release status](../release/current-status.md)
before choosing a target version; this page does not repeat the rc-by-rc
history.

| You installed with… | Upgrade path | Tier |
|---|---|---|
| `.deb` or `.rpm` packages | Install the new packages over the old ones, then restart in order | `[CI-VERIFIED]` package mechanics; operator configuration is `[CODE-SUPPORTED, UNQUALIFIED]` |
| `scripts/install.sh` (all-in-one) | No in-place upgrade; a re-run refuses with persistent data, `--wipe` is a rebuild | `[QUALIFIED — KVM-VERIFIED]` for the install path, but there is no qualified upgrade operation |
| `scripts/quick-install.sh` | Re-run the same script; it upgrades a host it configured in place | `[CONTAINER-VERIFIED]` |

The `[QUALIFIED — KVM-VERIFIED]` label describes the `install.sh` **path**. It
does not mean the current candidate completed its field window; see
[current release status](../release/current-status.md).

## Before you start

### 1. Read the release status

Know whether the target is stable, a candidate, or unqualified:
[current release status](../release/current-status.md). A package asset name
may differ from the tag for RCs (`X.Y.Z-rc.N` → `X.Y.Z.rc.N`); the download
commands below handle that.

### 2. Back up `/var/lib/chv` and `/etc/chv`

Back up both trees. `/etc/chv/encryption.key` holds the credential-encryption
key: without it, stored S3/NetBox credentials are unreadable after a restore,
and there is no supported UI or API path to re-enter them. On a pre-#336 host
the key may still be inline as `CHV_ENCRYPTION_KEY=...` in
`/etc/chv/encryption.env`; the installer migrates it into the key file on
upgrade. See
[OPERATIONS § Backup and Restore](../OPERATIONS.md#backup-and-restore).

```bash
# Recommended: quiesce the stack first. The agent unit uses KillMode=process,
# so stopping it leaves existing VMMs running; stop VMs through the UI/API
# first if you need their disks to be consistent in the archive.
sudo systemctl stop chv-agent chv-stord chv-nwd chv-controlplane

sudo tar -czf "/root/chv-pre-upgrade-$(date +%F).tar.gz" /var/lib/chv /etc/chv
sudo chmod 600 /root/chv-pre-upgrade-*.tar.gz
```

CHV has no tenant-data backup engine; protecting guest disks and volumes is
the operator's responsibility
([OPERATIONS § Backup and Restore](../OPERATIONS.md#backup-and-restore)).
If the full archive is too large, at minimum back up
`/var/lib/chv/controlplane.db`, `/var/lib/chv/backups/`, and `/etc/chv`
(including `certs/` and `encryption.key`). The control plane also writes a
pre-migration database backup under `/var/lib/chv/backups/` and keeps the last
10. Those pre-migration copies are raw DB-only backups (best-effort WAL
checkpoint; no key, CA/CP certificates, or cluster identity), not ADR-051
verified bundles. Follow the [control-plane DR runbook](../runbooks/control-plane-dr.md)
for current manual fenced recovery; ADR-051/E14 active-passive replication is
design-only and not implemented.

### 3. Record the current versions

```bash
# Debian / Ubuntu
dpkg-query -W -f='${Package} ${Version}\n' chv-controlplane chv-node chvctl

# RHEL / Rocky / AlmaLinux
rpm -q chv-controlplane chv-node chvctl

# Binaries (present on both package and installer hosts)
chv-controlplane --version
chv-agent --version
chv-stord --version
chv-nwd --version
```

### 4. Verify KVM

```bash
ls -l /dev/kvm
test -r /dev/kvm && test -w /dev/kvm && echo "kvm ok"
```

### 5. Know the migration rule

The control plane runs SQLite migrations **forward only** on startup. There is
no automatic down-migration. A downgrade that restores older binaries without
restoring the matching pre-upgrade database can fail at startup; see
[Rollback](#rollback) and the
[package contract](../release/package-contract.md#rollback-and-downgrade).

### 6. Check for legacy authority mode

`authority_mode = "legacy"` is **deprecated and frozen** (#1050,
[ADR-050](../specs/adr/050-retire-legacy-authority.md)). It is a single-host
compatibility-only mode with the ADR-050 cluster-1.0 gates off, not a supported
target for new features or multi-host deployments. A legacy config with any
fenced gate enabled fails closed at startup.

Do not migrate a node by hand-editing `authority_mode`. The supported
transition is the checksum-bound NodeCache import/cutover through
`cellhv-nodecache-migration` / `StartupTransaction` (see the
[NodeCache migration contract](../specs/cellhv-nodecache-migration.md) and
[startup authority coordinator](../specs/cellhv-core-startup-authority.md)).
A raw config flip does not import legacy state: legacy-only VMs have no Core
journal entry and are left unmanaged/refused by Core (for example a delete is
refused as not found and eventually fails dispatch). Delete legacy-only VMs
while the node is still `legacy`, or complete the documented cutover first.
Keep `/var/lib/chv` and `/etc/chv` backups as described above.

No removal date is recorded: `#1050` remains **OPEN/NO-GO**, and the 2027-06-30
retirement target remains a gate that may slip only by an ADR-050 amendment.

## Package upgrade (`.deb` and `.rpm`)

Package upgrade scripts deliberately do **not** stop services during an
upgrade and do **not** restart them afterwards. If you do not stop the services
yourself, the package manager swaps the binaries on disk while the old
processes keep running; the host continues on the old binaries until you
restart. The procedure below stops them first so the whole stack rolls over
once.

### 1. Download and verify the new packages

Set `VERSION` to the release you want, without the leading `v`.

Debian / Ubuntu:

```bash
VERSION="0.4.0-rc.23"
# GitHub rewrites RC asset filenames: X.Y.Z-rc.N -> X.Y.Z.rc.N.
ASSET_VERSION="${VERSION/-rc./.rc.}"
BASE_URL="https://github.com/o3kio/chv/releases/download/v${VERSION}"

curl -fsSLO "${BASE_URL}/chv-controlplane_${ASSET_VERSION}_amd64.deb"
curl -fsSLO "${BASE_URL}/chv-node_${ASSET_VERSION}_amd64.deb"
curl -fsSLO "${BASE_URL}/chvctl_${ASSET_VERSION}_amd64.deb"
curl -fsSLO "${BASE_URL}/SHA256SUMS"
sha256sum -c --ignore-missing SHA256SUMS
```

RHEL / Rocky / AlmaLinux:

```bash
VERSION="0.4.0-rc.23"
ASSET_VERSION="${VERSION/-rc./.rc.}"
BASE_URL="https://github.com/o3kio/chv/releases/download/v${VERSION}"

curl -fsSLO "${BASE_URL}/chv-controlplane-${ASSET_VERSION}-1.x86_64.rpm"
curl -fsSLO "${BASE_URL}/chv-node-${ASSET_VERSION}-1.x86_64.rpm"
curl -fsSLO "${BASE_URL}/chvctl-${ASSET_VERSION}-1.x86_64.rpm"
curl -fsSLO "${BASE_URL}/SHA256SUMS"
sha256sum -c --ignore-missing SHA256SUMS
```

`--ignore-missing` checks the files you downloaded and skips the other
artifacts listed in `SHA256SUMS` (the release also carries a guest monitoring
agent package). Download `chv-controlplane` only for a host that runs the
control plane (control-plane + node or control-plane-only); agent-only hosts
need only `chv-node` and `chvctl` (step 3 lists the packages for each role). An
agent-only host installed with an earlier guide may still carry the control
plane: step 2 starts with a one-time cleanup. To verify signatures as well as
checksums, follow
[Verify Release Artifacts](../release/verify-release-artifacts.md).

### 2. Stop the services (required before replacing binaries)

Stopping is part of the same-build contract: the control plane and agent must
not run from different builds. If you already stopped them for the backup, skip
this. Stop in reverse dependency order, using the list for the host's role.

Control-plane + node host (including single-host):

```bash
sudo systemctl stop chv-agent chv-stord chv-nwd chv-controlplane
```

Control-plane-only host:

```bash
sudo systemctl stop chv-controlplane
```

Agent-only host (may still carry the control-plane package from an earlier
install):

```bash
# One-time cleanup: earlier guides installed chv-controlplane everywhere, so
# the package and /etc/chv/controlplane.toml may still be present and the
# conditioned unit is not inert. The presence guard keeps real stop/disable
# failures visible. No-op when absent.
sudo systemctl stop chv-agent chv-stord chv-nwd
if systemctl cat chv-controlplane.service >/dev/null 2>&1; then
  sudo systemctl disable --now chv-controlplane
fi
```

An agent-only host must not run `chv-controlplane`. Stopping and disabling it is
enough; remove the package permanently with
`sudo apt-get remove chv-controlplane` or
`sudo dnf remove chv-controlplane` if desired.

### 3. Install over the existing version

Control-plane + node host (including single-host), Debian / Ubuntu:

```bash
sudo dpkg -i "chv-controlplane_${ASSET_VERSION}_amd64.deb" \
             "chv-node_${ASSET_VERSION}_amd64.deb" \
             "chvctl_${ASSET_VERSION}_amd64.deb"

# Resolve any missing dependency
sudo apt-get install -f
```

Control-plane-only host, Debian / Ubuntu:

```bash
sudo dpkg -i "chv-controlplane_${ASSET_VERSION}_amd64.deb" \
             "chvctl_${ASSET_VERSION}_amd64.deb"

# Resolve any missing dependency
sudo apt-get install -f
```

Agent-only host, Debian / Ubuntu:

```bash
sudo dpkg -i "chv-node_${ASSET_VERSION}_amd64.deb" \
             "chvctl_${ASSET_VERSION}_amd64.deb"

# Resolve any missing dependency
sudo apt-get install -f
```

Control-plane + node host (including single-host), RPM:

```bash
# dnf resolves the node package's runtime dependencies (dnsmasq, qemu-img).
sudo dnf install -y "./chv-controlplane-${ASSET_VERSION}-1.x86_64.rpm" \
                   "./chv-node-${ASSET_VERSION}-1.x86_64.rpm" \
                   "./chvctl-${ASSET_VERSION}-1.x86_64.rpm"

# If dnf reports a missing dependency, install it and re-run the command:
# sudo dnf install -y <missing-package>
```

Control-plane-only host, RPM:

```bash
sudo dnf install -y "./chv-controlplane-${ASSET_VERSION}-1.x86_64.rpm" \
                   "./chvctl-${ASSET_VERSION}-1.x86_64.rpm"
```

Agent-only host, RPM:

```bash
# dnf resolves the node package's runtime dependencies (dnsmasq, qemu-img).
sudo dnf install -y "./chv-node-${ASSET_VERSION}-1.x86_64.rpm" \
                   "./chvctl-${ASSET_VERSION}-1.x86_64.rpm"

# If dnf reports a missing dependency, install it and re-run the command:
# sudo dnf install -y <missing-package>
```

`/etc/chv/controlplane.toml` ships with the `chv-controlplane` package as
`config|noreplace`; installing that package on a host you do not intend to be
the control plane creates the config the unit's condition keys on, so install it
only on a host that runs the control plane (control-plane + node or
control-plane-only).

`dpkg -i` installs the new package over the existing one; it does not enforce
an upgrade order, and a downgrade is allowed but unqualified. `dnf install
./…rpm` upgrades or installs a newer version (a downgrade needs `dnf
downgrade` or `rpm -U --oldpackage` and is also unqualified). Neither command seeds
certificates, an admin user, or a bootstrap token: package installs create none
of those, so on a package host they remain operator provisioning steps after
the upgrade as well.

### 4. Review preserved configuration

All `/etc/chv/*.toml` files and `/etc/chv/chv.yaml` are shipped as
`config|noreplace`. Existing files are not silently replaced with the packaged
examples. New keys and sections must be merged by hand; check the target
release's notes and the example configs it ships (the packages include a
reference `/etc/chv/chv.yaml`). `/etc/chv/controlplane.toml` is only used on the
control-plane host: it is absent on role-installed agent-only hosts, but may
still exist where the `chv-controlplane` package was installed earlier, so merge
its conffile only on a host that runs the control plane.

- **Debian/Ubuntu:** `dpkg` may prompt when a conffile you edited differs from
  the new packaged one. Keep your version and merge new keys manually. For a
  non-interactive run that always keeps the local file, use
  `sudo dpkg --force-confold -i …` with the same package list.
- **RPM:** check for `.rpmnew` (new packaged default; your file was kept) or
  `.rpmsave` (the previous file was saved), then merge deliberately:

  ```bash
  sudo find /etc/chv -maxdepth 2 \
    \( -name '*.rpmnew' -o -name '*.rpmsave' \) -print
  ```

### 5. Restart in order

The agent unit is ordered `After=chv-controlplane.service` but does not pull the
control plane in: its `Wants=` lists only `chv-stord.service` and
`chv-nwd.service`.

Control-plane + node host (including single-host): start the control plane first
so it can run migrations and serve the API, then the node daemons, then the
agent:

```bash
sudo systemctl restart chv-controlplane
curl --retry 30 --retry-delay 1 --retry-connrefused -fsS \
  http://127.0.0.1:8080/health
# If the preserved config has [http_tls] enabled (binary-served TLS default),
# check HTTPS with the CHV CA instead (never -k):
# curl --retry 30 --retry-delay 1 --retry-connrefused -fsS \
#   --cacert /etc/chv/certs/ca.crt https://127.0.0.1/health

sudo systemctl restart chv-stord chv-nwd
sudo systemctl restart chv-agent
```

A single-host install is unaffected by the missing pull-in: the installer
enables and starts `chv-controlplane` itself.

Control-plane-only host: restart only the control plane and run the same
`/health` check; the node services are not part of this role (their binaries
are not installed):

```bash
sudo systemctl restart chv-controlplane
curl --retry 30 --retry-delay 1 --retry-connrefused -fsS \
  http://127.0.0.1:8080/health
```

Agent-only host: the control plane must stay down; skip its restart and the
`/health` check, and restart only the node daemons and the agent:

```bash
sudo systemctl restart chv-stord chv-nwd
sudo systemctl restart chv-agent
```

Role-installed agent-only hosts may still ship the control-plane unit without
`/etc/chv/controlplane.toml`; its `ConditionPathExists=` makes it inert there, so
restarting it is a clean no-op (the unit is skipped, not failed, and
`Restart=on-failure` does not apply). That condition is defense in depth, not
the primary guard: the `chv-controlplane` package ships
`/etc/chv/controlplane.toml` as `config|noreplace`, so a host with every package
installed would satisfy it. Keeping the control plane out of the agent's
`Wants=` is what keeps it stopped on an agent-only host.

Do **not** start `chv-agent` before `chv-nwd` on a host that runs both. The
agent's startup replay must reach the new nwd; this is required for the
rc.7 → rc.8+ transition below and is the safe order for every later upgrade
too.

The control plane and agent must be the **same build**. The create-failure
contract added with #1036/#1042 relies on both sides understanding
`BOOT_DID_NOT_EXECUTE`: the agent retains the materialised VMM and its attached
storage, and the control plane must retain the boot volume instead of releasing
it as never materialised. An older control plane cannot honour that; it treats
the failure as generic and detaches the boot volume. Replacing binaries while
services are still running is therefore unsupported — stop the host's services
first (step 2), replace the packages, then restart in the order above. Do not
run a new agent against an old control plane. `scripts/quick-install.sh` stops
all four services on the upgrade path before installing the new packages, so a
documented re-run does not enter the mixed-build window.

On an `install.sh` host, nginx does not need a restart unless its own
configuration or edge certificate/key changed: it proxies to the control plane
on `127.0.0.1:8080` (the control plane stays plaintext loopback behind the TLS
edge; do not add `[http_tls]` there). On a `quick-install.sh` host there is no
nginx; the binary listener follows the preserved config's `[http_tls]` shape
(fresh installs default to HTTPS `:443`, while a pre-D7 plaintext config is
preserved as plaintext on upgrade until the operator adopts `[http_tls]`).
Direct binary `[http_tls]` supports basic WebUI/API only; browser and `chvctl`
serial console and boot-log access require the installed proxy-only nginx TLS
edge (#1345), and the edge alone does not enable or qualify the managed relay.
Existing `/etc/chv/webui.env` is updated to match the effective TLS mode.

## Historical transitions that still matter

These are one-time conditions for hosts that skipped releases, not routine
steps.

### rc.6 or earlier → current

An rc.6-or-earlier `install.sh` host can carry the legacy `chvbr0` bridge in
addition to the seeded network's `br-<id>`. Both can own `10.200.0.1/24`,
which makes the kernel route guest traffic to the dead bridge; the current
installer treats that as a hard failure (`Expected exactly one interface to own
the default gateway 10.200.0.1`).

First confirm there are actually two owners:

```bash
ip -o -4 addr show | grep '10.200.0.1/'
```

If and only if `chvbr0` **and** a `br-<id>` both appear, remove the legacy
bridge and the CHV-created files that would recreate it:

```bash
sudo ip link del dev chvbr0

sudo rm -f /etc/network/interfaces.d/chvbr0 \
           /etc/systemd/network/10-chvbr0.netdev \
           /etc/systemd/network/11-chvbr0.network

# Remove only CHV's uplink drop-in: the 12-*.network that enslaves the
# uplink to chvbr0. Do not delete unrelated /etc/systemd/network files.
for f in /etc/systemd/network/12-*.network; do
  [ -f "$f" ] || continue
  if grep -Fqx 'Bridge=chvbr0' "$f"; then
    sudo rm -f "$f"
  fi
done

# If networkd is active, reload it so the removed files are not reapplied.
sudo systemctl reload systemd-networkd 2>/dev/null || true
```

Do not run this when `chvbr0` is the **only** owner of `10.200.0.1`: a network
whose id is literally `default` maps to `chvbr0`, so it is then the live
seeded bridge, not legacy residue.

The current `install.sh` performs this cleanup itself on a fresh install or
`--wipe`, and it also removes CHV's persisted `MASQUERADE` rules. A package
upgrade does not run the installer; if a legacy `! -o chvbr0` NAT rule
survives, inspect it with
`iptables -t nat -S POSTROUTING | grep chvbr0` and do not delete rules you
cannot identify as CHV's. A stale legacy NAT rule does not own the gateway.

After removing the duplicate owner, restart nwd and the agent (the agent replay
is the rc.7 → rc.8+ contract):

```bash
sudo systemctl restart chv-nwd chv-agent
```

A plain `install.sh` re-run still refuses while persistent data exists. Use
`--wipe` only if the deployment is expendable; see
[Re-run, wipe, and the quick installer](#re-run-wipe-and-the-quick-installer).

### rc.7 → rc.8 or later

rc.7 kept its topology table only in memory and had no durable policy journal.
rc.8 added both. On the first upgrade from rc.7, the journal starts empty:
the rc.7 nft guard persists in the kernel, so running guests stay filtered,
but nwd has no journal entry to recover until the first attach-time policy
application or your first policy update seeds it. This is a one-time gap, not
a permanent behavior.

**Upgrade order is part of the contract.** Restart `chv-nwd` before or with
`chv-agent`, so the agent's startup replay reaches the new nwd and seeds the
journal:

```bash
sudo systemctl restart chv-nwd chv-agent
```

`chv-agent.service` already orders `After=chv-nwd.service`, so the combined
command is correct. Restarting only the agent first is not.

The same upgrade has a one-time DHCP reservation gap: reservations written by
rc.7 under `/run/chv/nwd` are not migrated. A DHCP guest keeps its current
lease until renewal; recreating the VM or a clean install repopulates the
persistent file. The rc.7 upgrade lane used static addressing for this reason.

## Re-run, wipe, and the quick installer

### `scripts/install.sh` (all-in-one)

There is no in-place upgrade. A plain re-run refuses when it finds persistent
data (VM runtime state, volumes, user images, or the control-plane database):

```text
Persistent CHV data exists (...) Refusing to overwrite it on a re-run.
```

`--wipe` is a destructive rebuild, not an upgrade. It destroys the
control-plane database, the monitoring telemetry store
(`/var/lib/chv/monitoring`), `/etc/chv` (including certificates, `webui.env`,
and node identity), the VMs, host network state, and Core authority state. A
fresh rebuild defaults to the D7 TLS edge (nginx `:443` + `:80` redirect,
CHV-CA-signed `edge.{crt,key}`, `CHV_COOKIE_SECURE=1` in `webui.env`);
plaintext requires the explicit `INSTALL_CHV_PLAINTEXT_HTTP=1` opt-out. It preserves
`/var/lib/chv/images`, `/var/lib/chv/hypervisor-fw`, and
`/var/lib/chv/backups`, plus the service users and installed packages. The full
table is in the
[installer reference § `install.sh` flags and `--wipe`](installer-reference.md#installsh-flags-and---wipe).

If the deployment must be recoverable, back up first and treat the rebuild as
a migration you own. A package install over an `install.sh` layout is not a
qualified upgrade path: `postinstall` syncs legacy migration files, but the
`/opt/chv` tree, nginx edge, and installer-written config are not converted.

### Firmware artifact on upgrade (#1002)

The supported firmware profile changed from rust-hypervisor-firmware 0.5.0
(134536 bytes, a BIOS-style boot path that could report `Running` without the
guest executing) to the Cloud Hypervisor edk2 UEFI build `ch-97eeb7b09`. The
installer is upgrade-safe: on every run it re-verifies
`/var/lib/chv/hypervisor-fw` against the pinned size and SHA-256, keeps a
matching file that already has `chv:chv` `0644` (a wrongly-owned/moded match is
reinstalled), and, when the file differs (including the legacy 0.5.0
artifact), replaces it with the verified pinned download. A replacement that
cannot be downloaded and verified aborts the install rather than leaving an
unknown firmware in place. `--wipe` preserves the firmware path, so the next
installer run performs that re-verification.

Package-only hosts are not touched by `install.sh`. Replace the file manually
from the [Cloud Hypervisor edk2 `ch-97eeb7b09` release](https://github.com/cloud-hypervisor/edk2/releases/tag/ch-97eeb7b09):

| Architecture | Asset | Size (bytes) | SHA-256 |
|---|---|---|---|
| x86_64 | `CLOUDHV.fd` | 4194304 | `dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624` |
| aarch64 | `CLOUDHV_EFI.fd` | 3145728 | `13cf4eddc44f3fac4e223b54bcf958de99539297fee8b61cca2605ab5b5009fb` |

Verify the size and digest, then install it as `/var/lib/chv/hypervisor-fw`
(mode `0644`, owner `chv:chv`) and restart `chv-agent` and `chv-stord` so
respawned VMMs pick it up. Running `install.sh` or `quick-install.sh` on the
host performs the same pinned download and size/digest check (quick install is
x86_64-only for this artifact and skips with a warning elsewhere). The
`postinstall` script only warns when the file is missing or is the small legacy
artifact; it never fails the package install.

Firmware-boot images must carry an EFI system partition and bootloader after
this change; images with only a BIOS boot partition need explicit direct-kernel
boot, and there is no silent fallback between the modes.

### `scripts/quick-install.sh`

Re-running the script on a host it configured upgrades in place: it preserves
the config, certificates, secrets, and data under `/var/lib/chv`. The effective
TLS/plaintext shape follows the preserved `[http_tls]` in
`controlplane.toml`, so a pre-D7 plaintext config remains plaintext on upgrade
(logged/disclosed); fresh installs default to binary-served HTTPS on `:443`
with a CHV-CA-signed edge cert, HSTS, and `CHV_COOKIE_SECURE=1` in
`/etc/chv/webui.env`. `/etc/chv/webui.env` is reconciled to the effective mode
each run. For a different layout it refuses unless `--force` is given:

- `--force` preserves an existing config and upgrades the software only when
  the config and database are foreign. If the config is missing but a database
  exists, it generates fresh config against that database, which mints a new
  `jwt_secret` and invalidates existing sessions and agent tokens.
- `--force` does **not** bypass the `0.4.0` version floor, the architecture
  check, or checksum verification.
- Taking over an `install.sh` host with `--force` leaves the old nginx edge and
  `/opt/chv` tree in place; the quick installer does not remove or manage them.
  If nginx is still enabled, it can still reach the new control plane on
  `127.0.0.1:8080`, so decide explicitly whether to keep that edge.

Use `--uninstall` to remove the software while preserving `/etc/chv` and
`/var/lib/chv`, or `--uninstall --purge` to also remove data and config:

```bash
sudo ./scripts/quick-install.sh --uninstall
sudo ./scripts/quick-install.sh --uninstall --purge
```

When curl-piping, pass flags after `--`:
`… | sudo bash -s -- --uninstall --purge`. The minimum version is `0.4.0`;
pin `--version 0.4.0-rc.23` until `0.4.0` is stable. Full flag semantics are in
the [installer reference](installer-reference.md#quick-installsh-flags) and
the removal paths in [uninstall](uninstall.md#quick-install-removal-quick-installsh).

## Post-upgrade verification

Run as root. If the seeded admin still has its bootstrap password, rotate it in
the UI before the authenticated API checks.

```bash
# 1. Versions: package version and binary version should agree.
dpkg-query -W -f='${Package} ${Version}\n' chv-controlplane chv-node chvctl \
  2>/dev/null || rpm -q chv-controlplane chv-node chvctl 2>/dev/null || true
chv-controlplane --version
chv-agent --version
chv-stord --version
chv-nwd --version

# 2. Four units active (add nginx only on an install.sh host).
systemctl is-active chv-controlplane chv-agent chv-stord chv-nwd

# 3. Control-plane health. Use loopback HTTP when [http_tls] is unset
# (install.sh / pre-D7 preserved config), or HTTPS with the CHV CA when it is
# configured (never -k):
curl -fsS http://127.0.0.1:8080/health
# curl -fsS --cacert /etc/chv/certs/ca.crt https://127.0.0.1/health

# 4. Node enrolled.
command -v jq >/dev/null || {
  command -v apt-get >/dev/null && sudo apt-get install -y jq \
    || sudo dnf install -y jq
}
read -rsp 'admin password: ' ADMIN_PW; echo
TOKEN=$(curl -fsS -X POST http://127.0.0.1:8080/api/v1/auth/login \
  -H 'Content-Type: application/json' \
  -d "$(jq -nc --arg u admin --arg p "$ADMIN_PW" '{username:$u,password:$p}')" \
  | jq -r .token)
curl -fsS -X POST http://127.0.0.1:8080/v1/nodes \
  -H "Authorization: Bearer ${TOKEN}" \
  -H 'Content-Type: application/json' -d '{}' | jq .

# 5. Seeded resources still present (install.sh hosts).
ls -1 /var/lib/chv/agent/vms 2>/dev/null || true

# 6. Gateway owner (seeded hosts: exactly one line).
ip -o -4 addr show | grep '10.200.0.1/' || true

# 7. UI shell. Check the effective listener; never bypass TLS with -k:
curl -sS -o /dev/null -w '%{http_code}\n' http://127.0.0.1:8080/
# curl -sS --cacert /etc/chv/certs/ca.crt -o /dev/null -w '%{http_code}\n' https://127.0.0.1/
# install.sh hosts: open https://<host>/ (nginx :443, :80 redirects);
# quick-install fresh hosts: https://<host>/ (binary [http_tls] :443);
# preserved pre-D7 quick-install configs remain on their configured listener.

# 8. Recent service logs.
journalctl -u 'chv-*' --since '15 min ago' --no-pager
```

- **Versions:** all four binaries should report the target version. A host that
  still reports the old version was not restarted.
- **Units:** each of the four units should print `active`. `chv-agent` exiting
  into a restart loop usually means a config, certificate, or bootstrap-token
  problem; see [troubleshooting](troubleshooting.md#agent-not-enrolled).
- **Health:** `/health` should return the healthy JSON body on loopback (or
  over HTTPS on `:443` with `--cacert /etc/chv/certs/ca.crt` when `[http_tls]`
  is configured).
- **Node:** the local node should be present and report a ready state. If the
  admin JWT predates the upgrade, log in again; a `403
  PASSWORD_CHANGE_REQUIRED` means the forced rotation is still pending.
- **Seeded state:** on an `install.sh` host, the seeded `default` network and
  `dev-vm-1` should still exist. Package-only and quick-install hosts seed
  neither, so an empty list and no `10.200.0.1` owner are expected.
- **UI:** open the UI and log in; `https://<host>/` (TLS default; use
  `--cacert /etc/chv/certs/ca.crt` or trust the CA) or the preserved plaintext
  listener should return the UI shell, not `404`. On a package host, the UI is
  opt-in; see
  [DEPLOYMENT § Serving the Web UI in package mode](../DEPLOYMENT.md#serving-the-web-ui-in-package-mode).
- **Gateway:** on a seeded host, exactly one interface owns `10.200.0.1/24`.
  Two owners mean legacy residue; zero means nwd did not materialize the
  network. Both are covered in
  [troubleshooting](troubleshooting.md#gateway-owner-conflict).
- **Logs:** look for a clean startup and no repeated `ERROR`/`panic` lines. A
  running old process paired with new on-disk binaries is the usual cause of a
  version mismatch in the logs.

## Rollback

Rollback is **not qualified**. Package managers may refuse a downgrade or
require force flags, configuration schemas may have changed, and the control
plane has no down-migration. Upgrade is forward only, and **`legacy` authority
is not a supported rollback target** for Core-managed nodes or features.
Changing `authority_mode` back to `legacy` does not revert Core authority,
journals, or schema state, and does not make Core-managed state or features
work on legacy again. Keep the pre-upgrade `/var/lib/chv` and `/etc/chv` data
and backups: pre-removal binaries cannot read newer schema state, so state
written by a newer schema is roll-forward-only. See the
[compatibility matrix](../specs/ops/compatibility-matrix.md#legacy-authority-mode-and-rollback-boundary)
and [ADR-050](../specs/adr/050-retire-legacy-authority.md#5-existing-legacy-nodes-and-rollback-boundary).

The only documented procedure is manual:

1. Stop all four services.
2. Back up the current `/var/lib/chv` and `/etc/chv`.
3. Remove the new packages.
4. Install the previous-version packages from the previous GitHub release.
5. Restore the pre-upgrade `/etc/chv` if needed.
6. Restore the pre-upgrade database if the new version migrated it. A binary
   downgrade alone does not undo a schema migration.
7. Start in the usual order: control plane, stord/nwd, agent.

The exact commands are in the
[package contract § Manual rollback procedure](../release/package-contract.md#manual-rollback-procedure).
Automated rollback support does not exist. This manual procedure is a
best-effort recovery path, not a qualified rollback target or a supported
downgrade to legacy authority.

## See also

- [Current release status](../release/current-status.md) — stable, candidate,
  and qualification state.
- [Installer reference](installer-reference.md) — flags, environment
  variables, trust checks, and the wipe table.
- [Troubleshooting](troubleshooting.md) — install, login, network, and service
  failures.
- [Uninstall](uninstall.md) — removal and `--wipe` paths.
- [OPERATIONS](../OPERATIONS.md) — database backup, credential key, and
  day-2 procedures.
- [Package contract](../release/package-contract.md) — package lifecycle,
  config treatment, and manual rollback.
