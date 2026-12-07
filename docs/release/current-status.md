# CHV Release Status

> **Last updated:** 2026-12-07. This page is the single source of release
> truth. Update this page, not the quickstarts, when the candidate, evidence,
> or qualification window changes.

## At a glance

| Item | Current state |
|---|---|
| Current stable | **v0.3.0**, served by [`releases/latest`](https://github.com/o3kio/chv/releases/latest). |
| Latest published candidate | **v0.4.0-rc.16**, published 2026-12-07. It is the candidate to install today. |
| Candidate qualified? | **No.** rc.16's Stage C field window has not started; the 21–30 day clock begins after a clean install of the published candidate. No Stage C field days or exact-tag qualification are claimed. |
| Stage C window | rc.12: opened 2026-12-03T12:16:44Z; **closed 2026-12-04 without qualification**. rc.13: published 2026-12-05T23:57:27Z; **superseded 2026-12-06 before any clean install or field day**. rc.14: published 2026-12-06T10:10:04Z; **superseded 2026-12-06 before any clean install or field day**. rc.15: published 2026-12-06T17:14:12Z; **superseded 2026-12-07 before any clean install or field day**. rc.16: published 2026-12-07T12:47:33Z; **no field window yet**. |
| Stable `v0.4.0` | **Not tagged.** It requires a completed rc.16 (or later) window and the stable promotion gate. |

rc.16 was cut from `628e412b`, which includes the rc.15 product work
(#833's typed generation-fence refusal and #834's VM-power audit coupling)
plus the post-rc.15 work:

- [#846](https://github.com/o3kio/chv/pull/846) — `serde_json` 1.0.157 fixes
  RUSTSEC-2026-0649 and RUSTSEC-2026-0650 in the shipped lockfile. The second
  advisory is reachable from the BFF's untrusted JSON request bodies.
- [#841](https://github.com/o3kio/chv/pull/841) — `rustls` 0.23.48 carries the
  TLS 1.3 early-data fix for GHSA-2mjx-qc3c-rqvc; `http` and `sysinfo` also
  move.
- [#847](https://github.com/o3kio/chv/pull/847) — the `metrics` crates move as
  one family; [#839](https://github.com/o3kio/chv/pull/839) refreshes the
  WebUI toolchain.
- [#845](https://github.com/o3kio/chv/pull/845) and
  [#850](https://github.com/o3kio/chv/pull/850) — test-only: the recurring
  `chv-monitoring-store` write-contention gate parks late writers on the lock
  instead of returning `SQLITE_BUSY`, and counts in-use connections rather
  than requiring an idle connection. Production timeouts are unchanged.
- [#848](https://github.com/o3kio/chv/pull/848) and
  [#840](https://github.com/o3kio/chv/pull/840) — internal dependency pins.

rc.15 was published on 2026-12-06 at 17:14:12Z but was superseded the next
day before any clean install or field day: the security dependency changes
above merged before a field day, so `main` was no longer the rc.15 tree. rc.16
becomes the stable-base
candidate; its Stage C clock starts at the first clean install of the published
candidate. rc.12 through rc.15 stay published and are not rewritten;
evidence is never transferred between candidates. See the
[field qualification plan](../plans/2026-11-05-v0.4.0-field-qualification.md).

The rc.16 tag was first created on `b8f6b860`. Its release run failed on the
monitoring test before any artifact was published, so the tag was re-cut to
`628e412b` (the same tree plus the test-only #850 fix) and the release was
published once from that commit. No rc.16 artifacts exist for `b8f6b860`.

## What should I install?

Pin `0.4.0-rc.16` explicitly. It is the latest published candidate, but it
does not qualify `v0.4.0`. The current stable `v0.3.0` predates the WebUI
serving shape the current installer writes, and the quick installer refuses
anything below `0.4.0`.

```bash
# Qualified installer path, pinned to the candidate.
curl -fsSL https://raw.githubusercontent.com/o3kio/chv/main/scripts/install.sh \
  | sudo INSTALL_CHV_VERSION=0.4.0-rc.16 bash -s
```

```bash
# Lab path ([CONTAINER-VERIFIED]), pinned to the candidate.
curl -fsSL https://raw.githubusercontent.com/o3kio/chv/main/scripts/quick-install.sh \
  | sudo bash -s -- --version 0.4.0-rc.16
```

Do **not** use an unpinned `install.sh`: it resolves `0.3.0`, which has no
current WebUI. Do **not** use an unpinned `quick-install.sh`: it resolves
`0.3.0` and fails its `0.4.0` floor. `install.sh` also has no `--help`; see the
[installer reference](../install/installer-reference.md) before changing its
environment variables.

## rc.16 artifacts

GitHub rewrites the RC filename version from `X.Y.Z-rc.N` to `X.Y.Z.rc.N`;
the internal package version remains `0.4.0~rc.16`.

| Artifact | Filename |
|---|---|
| Tarball | `chv-0.4.0-rc.16-linux-amd64.tar.gz` |
| Control-plane deb | `chv-controlplane_0.4.0.rc.16_amd64.deb` |
| Node deb | `chv-node_0.4.0.rc.16_amd64.deb` |
| Monitor-agent deb | `chv-monitor-agent_0.4.0.rc.16_amd64.deb` |
| CLI deb | `chvctl_0.4.0.rc.16_amd64.deb` |
| Control-plane rpm | `chv-controlplane-0.4.0.rc.16-1.x86_64.rpm` |
| Node rpm | `chv-node-0.4.0.rc.16-1.x86_64.rpm` |
| Monitor-agent rpm | `chv-monitor-agent-0.4.0.rc.16-1.x86_64.rpm` |
| CLI rpm | `chvctl-0.4.0.rc.16-1.x86_64.rpm` |
| Package checksums | `SHA256SUMS` and `SHA256SUMS.sig` |
| Tarball checksum | `chv-0.4.0-rc.16-linux-amd64.tar.gz.sha256` and `.sha256.sig` |
| SBOMs | `sbom.spdx.json` and `sbom.cyclonedx.json` |

The `.sig` assets are published from `v0.4.0-rc.10` onward. rc.16 is signed;
releases before `v0.4.0-rc.10` were unsigned. The published rc.16
`SHA256SUMS` signature verifies against
[`CHV-RELEASE-KEY.asc`](CHV-RELEASE-KEY.asc) (fingerprint
`0F0F 4FC4 30EE 3A2D 5D32 33A8 D5AE B88E 373E 9107`), and all eight packaged
artifacts match the published checksums. See
[Verify Release Artifacts](verify-release-artifacts.md).

rc.15 was initially published without the GitHub prerelease flag, which made
`releases/latest` resolve to it. That flag was corrected on 2026-12-07; the
published rc.15 artifacts are unchanged, and `releases/latest` again resolves
to the stable `v0.3.0`.

## Evidence for rc.16

| Lane | Result | Environment |
|---|---|---|
| Exact-tag real-KVM lane | **Not run** | rc.16 has no exact-tag qualification evidence yet. |
| Post-publication fresh-host lane | **Not run** | rc.16 has no fresh-host lane yet. |
| Nightly KVM qualification (scheduled `main`, non-exact-tag) | **Passed (weekly full m4.3–m4.8)** | Run [47819272262](https://github.com/o3kio/chv/actions/runs/47819272262) on `628e412b`; it was a scheduled `main` run, not a dispatch on the rc.16 tag, so it is not exact-tag qualification evidence. The nightly chaos job was skipped. |

rc.16 was published on 2026-12-07; no clean install of the published candidate
has been recorded, so its Stage C field window has not started. No exact-tag or
Stage C field-window qualification evidence is claimed, transferred from rc.15,
rc.14, rc.13, or rc.12, or implied by the artifact checksum verification.

## What is missing

- **A completed Stage C window.** rc.16 has no field window yet; no completed
  window or stable promotion is claimed.
- **rc.16 evidence lanes.** No exact-tag real-KVM lane and no post-publication
  fresh-host lane have run for rc.16.
- **A stable `v0.4.0` tag and the second-custodian key recovery.** Both remain
  release gates in the field plan.
- **rc.9–rc.16 release notes and support matrices.** The last published
  support matrix is [rc.8](v0.4.0-rc.8-support-matrix.md); it describes the
  rc.8 artifact only and does **not** cover rc.9 through rc.16.
- **Bare-metal evidence.** No rc.16 lane has run; earlier container lanes are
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
| rc.13 | Published 2026-12-05; superseded 2026-12-06 by rc.14 when #792/#336 landed, before any clean install or field day; no Stage C field-window or exact-tag qualification evidence claimed. |
| rc.14 | Published 2026-12-06; superseded the same day by rc.15 when #833/#834 landed, before any clean install or field day; no Stage C field-window or exact-tag qualification evidence claimed. |
| rc.15 | Published 2026-12-06; superseded 2026-12-07 by rc.16 when the security fixes (#846/#841) landed, before any clean install or field day; no Stage C field-window or exact-tag qualification evidence claimed. |
| rc.16 | Published 2026-12-07; no Stage C field window yet (the clock starts after a clean install of the published candidate); no Stage C field-window or exact-tag qualification evidence claimed. |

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
