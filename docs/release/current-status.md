# CHV Release Status

> **Last updated:** 2026-12-04. This page is the single source of release
> truth. Update this page, not the quickstarts, when the candidate, evidence,
> or qualification window changes.

## At a glance

| Item | Current state |
|---|---|
| Current stable | **v0.3.0**, served by [`releases/latest`](https://github.com/o3kio/chv/releases/latest). |
| Latest published candidate | **v0.4.0-rc.12**, published 2026-12-03; **superseded as the stable base on 2026-12-04**. |
| Candidate qualified? | **No.** rc.12's Stage C window was terminated on day 1 when post-rc.12 fixes landed on `main`. |
| Stage C window | rc.12: opened 2026-12-03T12:16:44Z; **closed 2026-12-04 without qualification**. rc.13: **not open**. |
| Stable `v0.4.0` | **Not tagged.** It requires a completed rc.13 window and the stable promotion gate. |

On 2026-12-04, two product fixes landed on `main` after rc.12:
[#815](https://github.com/o3kio/chv/pull/815) (#797, `install.sh --wipe` removes
the monitoring telemetry store) and
[#816](https://github.com/o3kio/chv/pull/816) (#796, monitoring ingest and
maintenance serialize on the SQLite write lock). `main` is therefore no longer
the rc.12 tree plus documentation, and rc.12's Stage C window closed on day 1
without a qualification claim. A new `v0.4.0-rc.13` must be cut from `main`
and qualified over a fresh 21–30 day window; its arithmetic bounds start when
that window opens. rc.12 stays published and is not rewritten, and its day-1
evidence is not transferred. See the
[field qualification plan](../plans/2026-11-05-v0.4.0-field-qualification.md).

## What should I install?

Until `0.4.0-rc.13` is published, pin `0.4.0-rc.12` explicitly. It is the
latest published candidate, but it no longer qualifies `v0.4.0`. Move the pin
to `0.4.0-rc.13` as soon as that candidate is published. The current stable
`v0.3.0` predates the WebUI serving shape the current installer writes, and the
quick installer refuses anything below `0.4.0`.

```bash
# Qualified installer path, pinned to the candidate.
curl -fsSL https://raw.githubusercontent.com/o3kio/chv/main/scripts/install.sh \
  | sudo INSTALL_CHV_VERSION=0.4.0-rc.12 bash -s
```

```bash
# Lab path ([CONTAINER-VERIFIED]), pinned to the candidate.
curl -fsSL https://raw.githubusercontent.com/o3kio/chv/main/scripts/quick-install.sh \
  | sudo bash -s -- --version 0.4.0-rc.12
```

Do **not** use an unpinned `install.sh`: it resolves `0.3.0`, which has no
current WebUI. Do **not** use an unpinned `quick-install.sh`: it resolves
`0.3.0` and fails its `0.4.0` floor. `install.sh` also has no `--help`; see the
[installer reference](../install/installer-reference.md) before changing its
environment variables.

## rc.12 artifacts

GitHub rewrites the RC filename version from `X.Y.Z-rc.N` to `X.Y.Z.rc.N`;
the internal package version remains `0.4.0~rc.12`.

| Artifact | Filename |
|---|---|
| Tarball | `chv-0.4.0-rc.12-linux-amd64.tar.gz` |
| Control-plane deb | `chv-controlplane_0.4.0.rc.12_amd64.deb` |
| Node deb | `chv-node_0.4.0.rc.12_amd64.deb` |
| Monitor-agent deb | `chv-monitor-agent_0.4.0.rc.12_amd64.deb` |
| CLI deb | `chvctl_0.4.0.rc.12_amd64.deb` |
| Control-plane rpm | `chv-controlplane-0.4.0.rc.12-1.x86_64.rpm` |
| Node rpm | `chv-node-0.4.0.rc.12-1.x86_64.rpm` |
| Monitor-agent rpm | `chv-monitor-agent-0.4.0.rc.12-1.x86_64.rpm` |
| CLI rpm | `chvctl-0.4.0.rc.12-1.x86_64.rpm` |
| Package checksums | `SHA256SUMS` and `SHA256SUMS.sig` |
| Tarball checksum | `chv-0.4.0-rc.12-linux-amd64.tar.gz.sha256` and `.sha256.sig` |
| SBOMs | `sbom.spdx.json` and `sbom.cyclonedx.json` |

The `.sig` assets are published from `v0.4.0-rc.10` onward. rc.12 is signed;
releases before `v0.4.0-rc.10` were unsigned. See
[Verify Release Artifacts](verify-release-artifacts.md).

## Evidence for rc.12

| Lane | Result | Environment |
|---|---|---|
| Exact-tag real-KVM lane | **6/6** (`m4.3`–`m4.8`, run 47094630524) | Real-KVM qualification lane. |
| Post-publication fresh-host lane | **4/4** (run 47094636952), including the `v0.3.0` → candidate upgrade (a `0.4.0`-versioned build of the rc.12 commit) and the published rc.12 quick installer | Clean Ubuntu noble amd64 root filesystem in a **debootstrap + systemd-nspawn container**: shares the host kernel and network namespace, has **no `/dev/kvm`**, and is **not bare metal or a cloud VM**. |

The fresh-host lane's quick-install leg passed in that clean Ubuntu noble
container. The lane is evidence at the container tier, not bare-metal proof.
See the
[fresh-host summary](../evidence/production-readiness/v0.4.0/field-qualification/artifacts/13-rc12-fresh-host-lane/summary.md).

## What is missing

- **A completed Stage C window.** Day 1 is complete; no later field day,
  completed window, or stable promotion is claimed.
- **A stable `v0.4.0` tag and the second-custodian key recovery.** Both remain
  release gates in the field plan.
- **rc.9–rc.12 release notes and support matrices.** The last published
  support matrix is [rc.8](v0.4.0-rc.8-support-matrix.md); it describes the
  rc.8 artifact only and does **not** cover rc.9, rc.10, rc.11, or rc.12.
- **Bare-metal evidence.** The rc.12 fresh-host lane ran in a container; the
  real-KVM lane is not a bare-metal claim.

## Qualification history

| Candidate | Status |
|---|---|
| rc.1 | Initial RC; container install/upgrade/uninstall lane passed; later disclosed clean-install data-loss defect. |
| rc.2 | Clean-install data-loss defect; not usable for new installs. |
| rc.3 | Fixed `install.sh`; quick installer still defective. |
| rc.4 | Tarball/package lane passed; quick installer defective. |
| rc.5 | Container lane passed; failed the §6.4 agent-restart drill; superseded. |
| rc.6 | **Disqualified** by its clean install (B1–B5, B7). |
| rc.7 | **Disqualified** by B8/B9 (dnsmasq UDP/67 bind; nwd topology loss). |
| rc.8 | Fixed B8/B9; last published support matrix; superseded as the stable base when `main` advanced. |
| rc.9 | **Disqualified** by its own clean-install drill. |
| rc.10 | Superseded; Stage C window terminated on day 2 by [#798](https://github.com/o3kio/chv/issues/798). |
| rc.11 | Superseded before window completion by the yanked `pin-project-lite 0.2.18` ([#803](https://github.com/o3kio/chv/issues/803)). |
| rc.12 | Superseded 2026-12-04; exact-tag real-KVM 6/6 and fresh-host 4/4; Stage C window closed on day 1 without qualification (post-rc.12 fixes #815/#816). |

See the [CHANGELOG](../../CHANGELOG.md) for the rc-by-rc record and the
[field plan](../plans/2026-11-05-v0.4.0-field-qualification.md) for the
qualification rules.

## How to read status words

| Term | Meaning |
|---|---|
| **Published** | The artifact exists on a GitHub release and can be downloaded. This is not a quality or support claim. |
| **[CI-VERIFIED]** | Repository CI proves the contract at non-privileged tiers (package build, smoke, and lifecycle tests). |
| **[CONTAINER-VERIFIED]** | The path was exercised in a container/nspawn lane. This is not KVM or bare-metal evidence. |
| **[QUALIFIED — KVM-VERIFIED]** | The named scope passed KVM-backed qualification evidence. It does not by itself mean the release completed field qualification. |
| **[CODE-SUPPORTED, UNQUALIFIED]** | Code exists and is wired, but no qualified path exercises it. |
| **Qualified release** | The candidate completed its Stage C window and the stable promotion gate. Only then is it the stable release. |
| **Stable** | The release served by `releases/latest`. Today that is `v0.3.0`. |

`install.sh` is the qualified installer **path**; that label is not a claim
that the current candidate has completed qualification.

## Links

- [Installation quickstart](../install/quickstart.md)
- [Install path router](../install/README.md)
- [Installer reference](../install/installer-reference.md)
- [Release process](release-process.md)
- [Verify release artifacts](verify-release-artifacts.md)
- [rc.8 support matrix](v0.4.0-rc.8-support-matrix.md)
- [v0.4.0 field qualification plan](../plans/2026-11-05-v0.4.0-field-qualification.md)
- [CHANGELOG](../../CHANGELOG.md)
- [Versioning policy](versioning-policy.md)
