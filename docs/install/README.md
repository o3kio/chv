# Install CHV

CHV's supported deployment envelope is one host with four CHV systemd daemons
(control plane, agent, stord, nwd), Cloud Hypervisor virtual machines, and a
Web UI. Multi-host TCP transport is code-supported and lab-exercised, but it
is not qualified or supported. This directory covers every supported way to
install CHV or extend it into guests.

> **Start here:** just want a working host?
> **[Quickstart](quickstart.md)** takes a fresh Ubuntu 24.04 amd64 host to a
> logged-in Web UI, an enrolled node, a seeded default network, and a test VM
> in about 10–15 minutes with one command.

## Choose your path

| I want… | Use | Tier |
|---|---|---|
| One host, fastest working stack: HTTPS UI on `:443` behind nginx (`:80` redirects), seeded network and test VM | [Quickstart](quickstart.md) with `scripts/install.sh` | `[QUALIFIED — KVM-VERIFIED]` |
| One host with basic WebUI/API served by the control plane over HTTPS on `:443` (`[http_tls]`), no nginx; browser/`chvctl` serial console and boot-log require the installed proxy-only nginx TLS edge (#1345) | [Quickstart](quickstart.md) with `scripts/quick-install.sh` | `[CONTAINER-VERIFIED]` |
| A manual `.deb` install with my own TLS and edge proxy | [Debian / Ubuntu](debian-ubuntu.md) | `[CI-VERIFIED]` package mechanics; manual configuration unqualified |
| A manual `.rpm` install | [RHEL / Rocky / AlmaLinux](rhel-rocky-alma.md) | `[CI-VERIFIED]` package mechanics; manual configuration unqualified |
| An install from a local tarball, including offline/pre-staged artifacts | [From GitHub Releases](from-github-release.md), then [`INSTALL_CHV_TARBALL_PATH`](installer-reference.md#installsh-environment-variables) | `[CODE-SUPPORTED, UNQUALIFIED]` |
| Guest monitoring inside a VM | [Guest monitoring agent](guest-monitor-agent.md) | optional guest package |

Manual package installs ship the layout only: no TLS material (including the edge cert/key expected by the shipped TLS edge example), no admin user,
no bootstrap token, and `[webui] enabled = false`. Both formats' package
install/upgrade/remove mechanics are `[CI-VERIFIED]`; the TLS, auth, and edge
configuration the guides describe is `[CODE-SUPPORTED, UNQUALIFIED]` and has
not been end-to-end qualified on a real host. They are an advanced building
block, not a turnkey deployment.

The `[QUALIFIED — KVM-VERIFIED]` label describes the `install.sh` **path**; the
current candidate is not a qualified release until its Stage C window
completes. See [current release status](../release/current-status.md).

## Compatibility matrix

| Dimension | Supported |
|---|---|
| OS | Ubuntu 24.04 (noble) amd64 — qualified for `scripts/install.sh`. Ubuntu 22.04 amd64 — build-supported only. Debian 12 and RHEL 9-family — package build targets, not end-to-end qualified. |
| Architecture | `x86_64` / `amd64` only. Both installers fail closed on `aarch64` / `arm64` before installing anything. |
| KVM | Required. `/dev/kvm` must exist, and the `chv` service user must be able to use it. |
| VMM pin | Cloud Hypervisor **v53.0** and the matching `ch-remote` 53.0. Both installers keep a host binary at that major.minor and otherwise replace it with the pinned, digest-verified build. `INSTALL_CHV_ALLOW_VMM_MISMATCH=1` keeps a different host version and makes the install off-pin and unqualified. |
| Artifact format | `.deb` (`amd64`), `.rpm` (`x86_64`), `chv-<version>-linux-amd64.tar.gz` (plus its `.sha256` sidecar). |
| Qualification tier | `[QUALIFIED — KVM-VERIFIED]` for the `install.sh` path on Ubuntu 24.04 amd64. `[CONTAINER-VERIFIED]` for `quick-install.sh`. `[CI-VERIFIED]` for `.deb`/`.rpm` package lifecycle tests; their manual post-install configuration is `[CODE-SUPPORTED, UNQUALIFIED]`. |

The `.rpm` packages are built and lifecycle-tested in CI, but they have not
been exercised end-to-end on a real host. The canonical envelope is
[`docs/DEPLOYMENT-ARCHITECTURE.md` §7](../DEPLOYMENT-ARCHITECTURE.md#7-supported-envelope).

## What CHV does not do

- **No supported multi-host deployment or fabric.** The mTLS TCP transport is
  code-supported and lab-exercised on nested KVM, but multi-host operation is
  not qualified or supported. Stretched-L2 fabric behavior remains
  design-only.
- **No automatic HA, failover, or multi-control-plane clustering.** The
  supported profile remains one control plane and one node. Active-passive
  control-plane SQLite replication with manual fenced promotion is design-only
  ([ADR-051](../specs/adr/051-active-passive-control-plane-replication.md), E14).
- **No tenant backup/restore engine.** The tenant API returns `501
  NOT_IMPLEMENTED`; tenant data and current database backups are the
  operator's responsibility (verified periodic CP bundles are design-only,
  ADR-051/E14).
- **No live migration across hosts.** Pause-first migration on one host is the
  only operator-facing mode.
- **No arm64.** No arm64 artifact is published, and neither installer will
  proceed on an arm64 host.
- **No turnkey package-only stack.** A manual `.deb`/`.rpm` install ships the
  layout and requires you to provision TLS, auth, and an edge; use an installer
  for a working host.
- **No downgrade.** Upgrade is forward-only.

## Where to read next

- **Release state and what to install today:**
  [current release status](../release/current-status.md).
- **Every installer flag, environment variable, and trust decision:**
  [installer reference](installer-reference.md).
- **Upgrading a package install or an all-in-one host:** [upgrade](upgrade.md).
- **Diagnosing an install, first login, or networking failure:**
  [troubleshooting](troubleshooting.md).
- **Removing a deployment, including `--wipe`:** [uninstall](uninstall.md).
- **Stable, RC, nightly, and PR channels:** [channels](channels.md).
- **Full manual deployment and deep reference:**
  [`docs/DEPLOYMENT.md`](../DEPLOYMENT.md).
- **Release artifact verification (checksums, signatures, SBOM):**
  [verify release artifacts](../release/verify-release-artifacts.md).
