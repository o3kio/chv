# CHV Release Status

> **Last updated:** 2026-12-06. This page is the single source of release
> truth. Update this page, not the quickstarts, when the candidate, evidence,
> or qualification window changes.

## At a glance

| Item | Current state |
|---|---|
| Current stable | **v0.3.0**, served by [`releases/latest`](https://github.com/o3kio/chv/releases/latest). |
| Latest published candidate | **v0.4.0-rc.14**, published 2026-12-06. It is the candidate to install today. |
| Candidate qualified? | **No.** rc.14's Stage C window has just opened; no field days, evidence lanes, or completion are claimed. |
| Stage C window | rc.12: opened 2026-12-03T12:16:44Z; **closed 2026-12-04 without qualification**. rc.13: opened 2026-12-05T23:57:27Z; **superseded 2026-12-06 before any field day**. rc.14: opened 2026-12-06T10:10:04Z. |
| Stable `v0.4.0` | **Not tagged.** It requires a completed rc.14 (or later) window and the stable promotion gate. |

rc.14 was cut from `2afdb289`, which includes the post-rc.12 and post-rc.13
product work:

- [#824](https://github.com/o3kio/chv/pull/824) / #792 — a succeeded delete
  removes the VM from operator surfaces, detaches and retains its volumes, and
  releases its DHCP reservation.
- [#822](https://github.com/o3kio/chv/pull/822) / #336 — credential encryption
  loads a dedicated key file and the `CHV_JWT_SECRET` fallback is removed.
- [#821](https://github.com/o3kio/chv/pull/821) / #665 — governance records
  state the real team and environment-reviewer status.
- [#823](https://github.com/o3kio/chv/pull/823) — the rc.13 release-status
  record.

rc.13 was published on 2026-12-05 but its Stage C window could not complete:
those product changes moved `main` past the rc.13 tree on 2026-12-06, before a
field day. rc.14 opens a fresh window at its publication time. rc.12 and rc.13
stay published and are not rewritten; evidence is never transferred between
candidates. See the
[field qualification plan](../plans/2026-11-05-v0.4.0-field-qualification.md).

## What should I install?

Pin `0.4.0-rc.14` explicitly. It is the latest published candidate, but it
does not qualify `v0.4.0`. The current stable `v0.3.0` predates the WebUI
serving shape the current installer writes, and the quick installer refuses
anything below `0.4.0`.

```bash
# Qualified installer path, pinned to the candidate.
curl -fsSL https://raw.githubusercontent.com/o3kio/chv/main/scripts/install.sh \
  | sudo INSTALL_CHV_VERSION=0.4.0-rc.14 bash -s
```

```bash
# Lab path ([CONTAINER-VERIFIED]), pinned to the candidate.
curl -fsSL https://raw.githubusercontent.com/o3kio/chv/main/scripts/quick-install.sh \
  | sudo bash -s -- --version 0.4.0-rc.14
```

Do **not** use an unpinned `install.sh`: it resolves `0.3.0`, which has no
current WebUI. Do **not** use an unpinned `quick-install.sh`: it resolves
`0.3.0` and fails its `0.4.0` floor. `install.sh` also has no `--help`; see the
[installer reference](../install/installer-reference.md) before changing its
environment variables.

## rc.14 artifacts

GitHub rewrites the RC filename version from `X.Y.Z-rc.N` to `X.Y.Z.rc.N`;
the internal package version remains `0.4.0~rc.14`.

| Artifact | Filename |
|---|---|
| Tarball | `chv-0.4.0-rc.14-linux-amd64.tar.gz` |
| Control-plane deb | `chv-controlplane_0.4.0.rc.14_amd64.deb` |
| Node deb | `chv-node_0.4.0.rc.14_amd64.deb` |
| Monitor-agent deb | `chv-monitor-agent_0.4.0.rc.14_amd64.deb` |
| CLI deb | `chvctl_0.4.0.rc.14_amd64.deb` |
| Control-plane rpm | `chv-controlplane-0.4.0.rc.14-1.x86_64.rpm` |
| Node rpm | `chv-node-0.4.0.rc.14-1.x86_64.rpm` |
| Monitor-agent rpm | `chv-monitor-agent-0.4.0.rc.14-1.x86_64.rpm` |
| CLI rpm | `chvctl-0.4.0.rc.14-1.x86_64.rpm` |
| Package checksums | `SHA256SUMS` and `SHA256SUMS.sig` |
| Tarball checksum | `chv-0.4.0-rc.14-linux-amd64.tar.gz.sha256` and `.sha256.sig` |
| SBOMs | `sbom.spdx.json` and `sbom.cyclonedx.json` |

The `.sig` assets are published from `v0.4.0-rc.10` onward. rc.14 is signed;
releases before `v0.4.0-rc.10` were unsigned. The published rc.14
`SHA256SUMS` signature verifies against
[`CHV-RELEASE-KEY.asc`](CHV-RELEASE-KEY.asc), and the packaged artifacts match
the published checksums. See
[Verify Release Artifacts](verify-release-artifacts.md).

## Evidence for rc.14

| Lane | Result | Environment |
|---|---|---|
| Exact-tag real-KVM lane | **Not run** | rc.14 has no exact-tag qualification evidence yet. |
| Post-publication fresh-host lane | **Not run** | rc.14 has no fresh-host lane yet. |

rc.14 was published on 2026-12-06 and its Stage C window has just opened. No
qualification evidence is claimed, transferred from rc.13 or rc.12, or implied
by the artifact checksum verification.

## What is missing

- **A completed Stage C window.** rc.14's window has no field days yet; no
  completed window or stable promotion is claimed.
- **rc.14 evidence lanes.** No exact-tag real-KVM lane and no post-publication
  fresh-host lane have run for rc.14.
- **A stable `v0.4.0` tag and the second-custodian key recovery.** Both remain
  release gates in the field plan.
- **rc.9–rc.14 release notes and support matrices.** The last published
  support matrix is [rc.8](v0.4.0-rc.8-support-matrix.md); it describes the
  rc.8 artifact only and does **not** cover rc.9 through rc.14.
- **Bare-metal evidence.** No rc.14 lane has run; earlier container lanes are
  not bare-metal claims.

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
| rc.13 | Published 2026-12-05; window opened at publication and was superseded 2026-12-06 by rc.14 when #792/#336 landed, before any field day; no qualification evidence claimed. |
| rc.14 | Published 2026-12-06; window opened at publication; no qualification evidence claimed. |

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
