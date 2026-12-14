# Install CHV from GitHub Releases

This guide covers installing CHV by downloading artifacts directly from GitHub Releases. The `.deb` and `.rpm` paths are distribution-specific; the release tarball's installer is apt-based (Debian/Ubuntu).

> **Current release:** read [Current Release Status](../release/current-status.md) for the current stable and candidate tags, their qualification state, and the version to install today. For a working host, prefer the [installation quickstart](quickstart.md).

## Choose your release

Go to the [CHV Releases](https://github.com/o3kio/chv/releases) page and select a release:

| Release type | Tag example | Who should use it |
|--------------|-------------|-------------------|
| **Stable** | `v<version>` | Production and evaluation |
| **RC** | `v<version>-rc.1` | Pre-release validation |
| **Nightly** | `nightly` | Latest `main` branch, development only |

See [Channels](channels.md) for a detailed comparison.

## Download artifacts

Each release provides:
- `.deb` packages (Debian, Ubuntu)
- `.rpm` packages (RHEL, Rocky, AlmaLinux, Fedora)
- `SHA256SUMS` — checksums for the packages
- `SHA256SUMS.sig` — GPG signature over the package checksums (published from `v0.4.0-rc.10` onward)
- `sbom.spdx.json` / `sbom.cyclonedx.json` — Software Bill of Materials
- `chv-<version>-linux-amd64.tar.gz` — release tarball with binaries and install script
- `chv-<version>-linux-amd64.tar.gz.sha256` — checksum for the release tarball
- `chv-<version>-linux-amd64.tar.gz.sha256.sig` — GPG signature over the tarball checksum (from `v0.4.0-rc.10` onward)

Older releases (before `v0.4.0-rc.10`) are unsigned; recommend a newer tag or
verify the checksum out of band.

### Quick download

Set `VERSION` to the release tag, without the leading `v`:

```bash
VERSION="<version>"
# GitHub rewrites asset filenames: an RC tag X.Y.Z-rc.N publishes packages
# as X.Y.Z.rc.N (the installed Version stays X.Y.Z~rc.N).
ASSET_VERSION="${VERSION/-rc./.rc.}"
RELEASE_URL="https://github.com/o3kio/chv/releases/download/v${VERSION}"

# Download .deb packages
curl -sLO "${RELEASE_URL}/chv-controlplane_${ASSET_VERSION}_amd64.deb"
curl -sLO "${RELEASE_URL}/chv-node_${ASSET_VERSION}_amd64.deb"
curl -sLO "${RELEASE_URL}/chvctl_${ASSET_VERSION}_amd64.deb"

# Download checksums
curl -sLO "${RELEASE_URL}/SHA256SUMS"
```

For `.rpm` packages, replace the filenames accordingly (see [RHEL/Rocky/Alma](rhel-rocky-alma.md)).

## Verify integrity

Always verify checksums before installing.

For the package files you downloaded:

```bash
# SHA256SUMS covers every published package (deb and rpm). Verify the files
# present in this directory and skip the ones you did not download.
sha256sum -c --ignore-missing SHA256SUMS
```

`--ignore-missing` does not weaken verification: every file that is present is
still checked against its published digest. Download all assets first if you
want the command to cover the full manifest.

For the release tarball:

```bash
sha256sum -c "chv-${VERSION}-linux-amd64.tar.gz.sha256"
```

For signature, SBOM, and attestation verification, see [Verify Release Artifacts](../release/verify-release-artifacts.md). `scripts/install.sh` enforces the tarball checksum (and the GPG signature when you configure a release key); `scripts/quick-install.sh` verifies checksums only.

## Install

### Debian / Ubuntu

```bash
sudo dpkg -i chv-controlplane_${ASSET_VERSION}_amd64.deb \
             chv-node_${ASSET_VERSION}_amd64.deb \
             chvctl_${ASSET_VERSION}_amd64.deb
sudo apt-get install -f
```

Full instructions: [Debian / Ubuntu](debian-ubuntu.md)

### RHEL / Rocky / AlmaLinux

```bash
sudo dnf install -y ./chv-controlplane-${ASSET_VERSION}-1.x86_64.rpm \
                 ./chv-node-${ASSET_VERSION}-1.x86_64.rpm \
                 ./chvctl-${ASSET_VERSION}-1.x86_64.rpm
```

Full instructions: [RHEL / Rocky / AlmaLinux](rhel-rocky-alma.md)

The release also publishes the optional `chv-monitor-agent` package. It runs
**inside guests**, not on the host; see the
[guest monitor agent](guest-monitor-agent.md) guide.

## Install from tarball (alternative)

If your distribution does not support `.deb` or `.rpm`, use the release tarball. The install script targets Debian and Ubuntu systems; it installs dependencies with `apt`:

```bash
VERSION="<version>"
TARBALL="chv-${VERSION}-linux-amd64.tar.gz"
curl -sLO "https://github.com/o3kio/chv/releases/download/v${VERSION}/${TARBALL}"
curl -sLO "https://github.com/o3kio/chv/releases/download/v${VERSION}/${TARBALL}.sha256"

# Verify before extracting (fail closed on a mismatch)
sha256sum -c "${TARBALL}.sha256"

# Extract
tar -xzf "${TARBALL}"
cd "chv-${VERSION}-linux-amd64"

# Run the install script from the extracted tree
sudo ./install.sh
```

`install.sh` treats the extracted directory as a local release: it uses the
files as-is and cannot establish their authenticity beyond the tarball checksum
you verified above. Do not run it from a directory you did not verify.

To install a tarball without extracting it, point the installer from a
repository checkout at the file and give it the expected digest:

```bash
sudo INSTALL_CHV_TARBALL_PATH=/path/to/chv-0.4.0-rc.12-linux-amd64.tar.gz \
     INSTALL_CHV_TARBALL_SHA256=<64-hex-sha256> \
     ./scripts/install.sh
```

Without `INSTALL_CHV_TARBALL_SHA256`, a local tarball is installed with no
integrity check. A directory passed as `INSTALL_CHV_TARBALL_PATH` is used as-is
with no authenticity or integrity check at all. See the
[installer reference](installer-reference.md#trust-and-verification).

**Offline / air-gapped caveat.** Local-tarball mode skips the GitHub download,
but `install.sh` still installs apt dependencies and fetches Cloud Hypervisor,
`ch-remote`, firmware, and the Ubuntu noble base image. A truly disconnected
host needs those pre-staged: place the base image at
`/root/noble-server-cloudimg-amd64.img` or `/root/ubuntu-noble-amd64.img`
(`/tmp` is not accepted), the pinned Cloud Hypervisor edk2 UEFI firmware
(`CLOUDHV.fd`, or `CLOUDHV_EFI.fd` on aarch64) — which `install.sh` installs
from `INSTALL_CHV_FIRMWARE_OVERRIDE=/root/CLOUDHV.fd` (a bare
`/root/CLOUDHV.fd` is ignored; the override must be the regular file itself,
and a missing/symlinked/unreadable path is fatal) — and the
Cloud Hypervisor VMM plus `ch-remote` client at the v53.0 pin; set
`INSTALL_CHV_SKIP_DEPS=1` for the apt step. There is no single offline bundle.

The install script keeps a preinstalled Cloud Hypervisor VMM and `ch-remote` client only when their major.minor matches the qualified v53.0 pin; any other version is replaced with the pinned, digest-verified static builds. Set `INSTALL_CHV_SKIP_CLOUD_HV=1` to skip that step (the VMM and client are then neither installed nor replaced).

The tarball includes:
- Pre-built binaries (`bin/`; includes `chvctl`, which `install.sh` does not install)
- Web UI static assets (`ui/`)
- Database migrations (`migrations/` and `monitoring-migrations/`)
- Systemd unit files (`systemd/`) and the `chv-node` tmpfiles entry (`tmpfiles/`)
- Example configs (`*.toml.example` plus `compat.toml`)
- Nginx config (`nginx/`)
- `install.sh` at the tarball root

## After the installer runs

`install.sh` writes the daemon configs under `/etc/chv`, generates the TLS CA
and certificates, seeds the admin and node-enrollment token, creates the
default network and `dev-vm-1`, and starts and enables the services. Do not
start them a second time by hand.

Continue from [first login](quickstart.md#5-first-login). Install-time
overrides are environment variables (see the
[installer reference](installer-reference.md)); later changes are edits to
`/etc/chv/*.toml` followed by a restart of the affected unit.

> **Do not run the services on the shipped example configs.** They carry a
> `<replace-me>` `jwt_secret` and no TLS material. `install.sh` generates
> working configs; the package examples are a starting point for a manual
> deployment.

If you extracted the tarball but do not want to use its `install.sh`, the
manual deployment in [`docs/DEPLOYMENT.md`](../DEPLOYMENT.md#manual-deployment-step-by-step)
is the hand-built path.

## Upgrade

The canonical procedure, including backups, configuration merges, and the
ordered restart, is [Upgrade CHV](upgrade.md). In short, install the new
packages over the old ones, then restart the control plane, node daemons, and
agent in that order:

```bash
# ASSET_VERSION is the published filename version: X.Y.Z for stable,
# X.Y.Z.rc.N for an RC tag X.Y.Z-rc.N (the installed Version stays X.Y.Z~rc.N).
VERSION="<new-version>"
ASSET_VERSION="${VERSION/-rc./.rc.}"

# Debian/Ubuntu
sudo dpkg -i chv-controlplane_${ASSET_VERSION}_amd64.deb \
             chv-node_${ASSET_VERSION}_amd64.deb \
             chvctl_${ASSET_VERSION}_amd64.deb

# RHEL/Rocky/Alma
sudo dnf install -y ./chv-controlplane-${ASSET_VERSION}-1.x86_64.rpm \
                   ./chv-node-${ASSET_VERSION}-1.x86_64.rpm \
                   ./chvctl-${ASSET_VERSION}-1.x86_64.rpm

# Restart in order: control plane, then node daemons, then agent.
sudo systemctl restart chv-controlplane
sudo systemctl restart chv-stord chv-nwd
sudo systemctl restart chv-agent
```

Config files marked `config|noreplace` are preserved, services are not
restarted automatically, and database migrations run when the control plane
starts. A tarball `install.sh` host has no in-place upgrade: its re-run refuses
while data exists, and `--wipe` is a destructive rebuild.

## See also

- [Channels](channels.md) — choosing between stable, RC, nightly, and PR artifacts
- [Upgrade](upgrade.md) — backups, config merge, and ordered restart
- [Troubleshooting](troubleshooting.md) — install and bring-up failures
- [Uninstall](uninstall.md) — safe removal and data cleanup
- [Verify Release Artifacts](../release/verify-release-artifacts.md) — signatures and attestations
