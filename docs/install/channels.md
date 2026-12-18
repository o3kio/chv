# CHV Release Channels

CHV publishes builds through several channels. Choose the channel that matches
your risk tolerance and use case. The current stable tag, the current candidate,
and their qualification state live in
[Current Release Status](../release/current-status.md); this page does not
hardcode them.

## Channel comparison

| Channel | Stability | Use case | Source |
|---------|-----------|----------|--------|
| **Stable** | Stable (technical preview) | Long-term evaluation within the supported envelope | GitHub Release (tagged) |
| **RC** | Pre-release | Validation before stable, integration testing | GitHub Pre-release (tagged) |
| **Nightly** | Unstable | Development, feature preview, CI integration | GitHub Nightly pre-release |
| **PR** | Experimental | Testing specific changes before merge | GitHub Actions artifacts |

## Stable

Stable releases are tagged with SemVer versions (`vX.Y.Z`).

- **Quality:** Full CI pipeline passes, container smoke tests pass, lifecycle
  tests pass, changelog entry required.
- **Artifacts:** `.deb`, `.rpm`, tarball, checksums, SBOM, build provenance
  attestation.
- **Support:** Best-effort community support; no backport or support SLA is
  committed.
- **Upgrade path:** Forward upgrades are the only supported direction. Package
  upgrades preserve data and conffiles on package-installed hosts.
  `scripts/quick-install.sh` upgrades in place on a re-run. `scripts/install.sh`
  has no in-place upgrade: a re-run refuses while persistent data exists, and
  `--wipe` rebuilds. Rollback is not qualified. See
  [Upgrade CHV](upgrade.md).

### Install stable

Read [Current Release Status](../release/current-status.md) first. Use the
tag it lists as stable; do not assume the example below is still current.

```bash
VERSION="<version>"
# Stable asset names use the version verbatim; the substitution is a no-op.
ASSET_VERSION="${VERSION/-rc./.rc.}"
BASE_URL="https://github.com/o3kio/chv/releases/download/v${VERSION}"
curl -sLO "${BASE_URL}/chv-controlplane_${ASSET_VERSION}_amd64.deb"
curl -sLO "${BASE_URL}/chv-node_${ASSET_VERSION}_amd64.deb"
curl -sLO "${BASE_URL}/chvctl_${ASSET_VERSION}_amd64.deb"
```

Then install with your distribution's package manager and follow
[Debian / Ubuntu](debian-ubuntu.md) or
[RHEL / Rocky / AlmaLinux](rhel-rocky-alma.md) for prerequisites, verification,
and the full first-start sequence.

> **The current stable may predate `0.4.0`.** `v0.3.0`, for example, has no
> control-plane-served Web UI and no control-plane `:9103` metrics listener.
> Its packages are also layout-only: no TLS material, admin, or bootstrap
> token (the shipped TLS edge example is not enabled). If you
> need the current binary-served UI, use an installer pinned to a `0.4.0` RC
> (see [RC](#rc-release-candidate)) rather than a `0.3.0` package install.

## RC (Release Candidate)

RC releases are tagged as `v<version>-rc.1`, `v<version>-rc.2`, and so on.

- **Quality:** Same CI pipeline as stable, but may contain unfinished edge
  cases.
- **Artifacts:** Same as stable.
- **Support:** Community support. RCs are intended for validation, not
  production.
- **Upgrade path:** An RC can upgrade to the final stable release with the same
  minor version. Upgrade is forward-only; downgrade is unsupported.

### When to use RC

- You need a specific fix or feature that is not yet in stable.
- You are validating CHV in a staging environment before a stable release.
- You are a contributor testing the release pipeline.

### Install RC

Read [Current Release Status](../release/current-status.md) for the current
candidate. This example pins `0.4.0-rc.23`; replace it with the candidate the
status page names.

```bash
# All-in-one installer path.
curl -fsSL https://raw.githubusercontent.com/o3kio/chv/main/scripts/install.sh \
  | sudo INSTALL_CHV_VERSION=0.4.0-rc.23 bash -s

# Lab path (binary-served [http_tls] on :443; no nginx edge).
curl -fsSL https://raw.githubusercontent.com/o3kio/chv/main/scripts/quick-install.sh \
  | sudo bash -s -- --version 0.4.0-rc.23
```

For a manual package install, use the same `VERSION`/`ASSET_VERSION` download
pattern as stable and then follow the distro guide:

```bash
VERSION="0.4.0-rc.23"
ASSET_VERSION="${VERSION/-rc./.rc.}"   # 0.4.0.rc.23
BASE_URL="https://github.com/o3kio/chv/releases/download/v${VERSION}"
```

GitHub rewrites release-asset filenames: characters outside
`[A-Za-z0-9._-]` become `.`. An RC whose internal package version is
`0.4.0~rc.23` therefore uses the release-asset filename
`chv-controlplane_0.4.0.rc.23_amd64.deb`. The installed package's `Version`
still reads `0.4.0~rc.23`, so dpkg/rpm ordering (`~rc.N` sorts below the stable
release) is unchanged; only the filename on the release page differs.

## Nightly

Nightly packages are built automatically from every merge to `main`.

- **Quality:** Automated tests pass, but the code may contain regressions,
  breaking changes, or incomplete features.
- **Artifacts:** `.deb`, `.rpm`, checksums.
- **Support:** No support guarantee. File issues against the specific commit if
  you find bugs.
- **Upgrade path:** Nightly and RC versions carry a `~` pre-release suffix on
  both `.deb` and `.rpm` (the CI derives one version string and stamps it on
  both formats). For the same base version, `~` sorts before the stable release
  in Debian and RPM ordering alike, so nightly → RC → stable is a forward
  upgrade on both formats.

### Version format

```text
<version>~nightly.20260510.g0872c4a7   (package metadata, both formats)
```

Release-asset filenames replace `~` with `.`
(`chv-controlplane_<version>.nightly.20260510.g0872c4a7_amd64.deb`); the
installed package `Version` keeps `~`. The version includes the date and git
short SHA, making every nightly build uniquely identifiable.

### When to use nightly

- You want to test the latest changes.
- You are developing integrations against CHV and need bleeding-edge APIs.
- You are a contributor validating a fix on real hardware.

### Install nightly

Download from the rolling
[CHV Nightly](https://github.com/o3kio/chv/releases/tag/nightly) GitHub
pre-release. See [Nightly Packages](../release/nightly-packages.md) for asset
naming, the `~` precedence rule, and workflow details.

> **Warning:** Do not use nightly packages in production. Use them only on
> disposable test hosts or VMs.

## PR artifacts

Every pull request to `main` triggers a package build. The packages are
uploaded as GitHub Actions artifacts with 7-day retention.

- **Quality:** The PR's CI passes, but the code is unmerged and may be rejected
  or revised.
- **Artifacts:** `.deb`, `.rpm`, checksums.
- **Support:** No support. These artifacts are for manual testing by reviewers
  and contributors.
- **Retention:** 7 days.

### When to use PR artifacts

- You are reviewing a PR and want to test the changes on real hardware.
- You are a contributor sharing a build with a reviewer.

### Install PR artifacts

1. Go to the PR's GitHub Actions page.
2. Find the "PR Packages" workflow run.
3. Download the artifact (`chv-packages-pr-N`).
4. Install the `.deb` or `.rpm` files manually.

## Version precedence

Package managers order versions from oldest to newest — the same order on both
formats as shipped (the CI stamps the Debian-derived `~` string on the `.rpm`
too):

```text
nightly < RC < stable
```

Examples:
- `<version>~nightly.20260510.g0872c4a7` < `<version>~rc.1` < `<version>`
  (both formats, as shipped)

`~` is the pre-release operator in both Debian and RPM version comparison, so
for the same base version nightly → RC → stable is always a forward upgrade.
`scripts/version.sh`'s per-format RPM path emits the same `~` suffix as the
Debian path; see [versioning policy](../release/versioning-policy.md) §3.1.

## Switching channels

### Nightly → Stable

When the stable release has the same base version as the nightly, installing
stable over it is a forward upgrade on both formats. If the nightly is from a
newer minor than the stable tag, moving to stable is a downgrade: it is
unsupported and not qualified. Download the stable packages and follow the
distro guide only when the version direction is forward.

### RC → Stable

An RC can move to the final stable of the same minor version as a forward
upgrade. Follow [Upgrade CHV](upgrade.md) and verify the deployed version after
the restart.

### Stable → Nightly (not recommended)

This is not a supported upgrade path. For the same base version, a nightly
sorts **below** the stable release, so installing it is a downgrade. A nightly
from a newer minor is still an unqualified pre-release change. Downgrade is
unsupported and not qualified; a package manager may require
`--force-downgrade` (dpkg) or `--oldpackage` (rpm), and database migrations may
already have moved forward. Do not use nightly on a host you cannot rebuild.

## Repository publishing (future)

There is **no CHV apt or dnf repository today**. Packages are manual downloads
from the GitHub release page; there is no repository URL, metadata, or
`apt install`/`dnf install` path.

[Nightly Packages](../release/nightly-packages.md) describes the future
repository publishing workflow and its required secrets. Those steps are not
live, so treat every package install as a manual download.

## See also

- [Current Release Status](../release/current-status.md) — what is stable,
  candidate, and qualified today.
- [Verify Release Artifacts](../release/verify-release-artifacts.md) — checksum,
  signature, SBOM, and attestation verification.
- [Upgrade CHV](upgrade.md) — forward-only upgrades and rollback limits.
- [Install troubleshooting](troubleshooting.md) — failed installs and bring-up.
- [Nightly Packages](../release/nightly-packages.md) — nightly build internals.
- [Release Process](../release/release-process.md) — how releases are built and
  published.
- [Debian / Ubuntu](debian-ubuntu.md) and
  [RHEL / Rocky / AlmaLinux](rhel-rocky-alma.md) — full package install steps.
