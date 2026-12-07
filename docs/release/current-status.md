# CHV Release Status

> **Last updated:** 2026-12-06. This page is the single source of release
> truth. Update this page, not the quickstarts, when the candidate, evidence,
> or qualification window changes.

## At a glance

| Item | Current state |
|---|---|
| Current stable | **v0.3.0**, served by [`releases/latest`](https://github.com/o3kio/chv/releases/latest). |
| Latest published candidate | **v0.4.0-rc.15**, published 2026-12-06. It is the candidate to install today. |
| Candidate qualified? | **No.** rc.15's Stage C window has just opened; no field days, evidence lanes, or completion are claimed. |
| Stage C window | rc.12: opened 2026-12-03T12:16:44Z; **closed 2026-12-04 without qualification**. rc.13: opened 2026-12-05T23:57:27Z; **superseded 2026-12-06 before any field day**. rc.14: opened 2026-12-06T10:10:04Z; **superseded 2026-12-06 before any field day**. rc.15: opened 2026-12-06T17:14:12Z. |
| Stable `v0.4.0` | **Not tagged.** It requires a completed rc.15 (or later) window and the stable promotion gate. |

rc.15 was cut from `ed53d1e6`, which includes the post-rc.14 product work:

- [#833](https://github.com/o3kio/chv/pull/833) / #801 follow-up — a
  journaled-generation refusal from the agent is tagged with
  `chv-refusal-reason: stale-generation` and mapped to a typed
  `ChvError::StaleGenerationRefused`; the orchestrator terminalises the
  operation `Stale`/`STALE_GENERATION` when no newer intent is on record,
  instead of retrying a deterministic refusal.
- [#834](https://github.com/o3kio/chv/pull/834) / #706 stage 6 — VM power
  mutations commit their audit evidence with the state change:
  `StartVm`/`StopVm`/`RebootVm` and the `start`/`stop`/`poweroff`/`restart`
  actions of `POST /v1/vms/mutate` enqueue the request's outbox row inside the
  `vm_desired_state` intent transaction; an enqueue failure rolls the intent
  back. That brought outbox-backed coverage to 15 BFF routes and 19 gRPC
  RPCs.
- [#835](https://github.com/o3kio/chv/pull/835) and
  [#836](https://github.com/o3kio/chv/pull/836) — test-only: a CI-safe
  busy-contention gate and reaped agent test daemons. No product behaviour
  change.

rc.14 was published on 2026-12-06 at 10:10:04Z but its Stage C window could not
complete: those product changes moved `main` past the rc.14 tree the same day,
before a field day. rc.15 opens a fresh window at its publication time. rc.12,
rc.13, and rc.14 stay published and are not rewritten; evidence is never
transferred between candidates. See the
[field qualification plan](../plans/2026-11-05-v0.4.0-field-qualification.md).

## What should I install?

Pin `0.4.0-rc.15` explicitly. It is the latest published candidate, but it
does not qualify `v0.4.0`. The current stable `v0.3.0` predates the WebUI
serving shape the current installer writes, and the quick installer refuses
anything below `0.4.0`.

```bash
# Qualified installer path, pinned to the candidate.
curl -fsSL https://raw.githubusercontent.com/o3kio/chv/main/scripts/install.sh \
  | sudo INSTALL_CHV_VERSION=0.4.0-rc.15 bash -s
```

```bash
# Lab path ([CONTAINER-VERIFIED]), pinned to the candidate.
curl -fsSL https://raw.githubusercontent.com/o3kio/chv/main/scripts/quick-install.sh \
  | sudo bash -s -- --version 0.4.0-rc.15
```

Do **not** use an unpinned `install.sh`: it resolves `0.3.0`, which has no
current WebUI. Do **not** use an unpinned `quick-install.sh`: it resolves
`0.3.0` and fails its `0.4.0` floor. `install.sh` also has no `--help`; see the
[installer reference](../install/installer-reference.md) before changing its
environment variables.

## rc.15 artifacts

GitHub rewrites the RC filename version from `X.Y.Z-rc.N` to `X.Y.Z.rc.N`;
the internal package version remains `0.4.0~rc.15`.

| Artifact | Filename |
|---|---|
| Tarball | `chv-0.4.0-rc.15-linux-amd64.tar.gz` |
| Control-plane deb | `chv-controlplane_0.4.0.rc.15_amd64.deb` |
| Node deb | `chv-node_0.4.0.rc.15_amd64.deb` |
| Monitor-agent deb | `chv-monitor-agent_0.4.0.rc.15_amd64.deb` |
| CLI deb | `chvctl_0.4.0.rc.15_amd64.deb` |
| Control-plane rpm | `chv-controlplane-0.4.0.rc.15-1.x86_64.rpm` |
| Node rpm | `chv-node-0.4.0.rc.15-1.x86_64.rpm` |
| Monitor-agent rpm | `chv-monitor-agent-0.4.0.rc.15-1.x86_64.rpm` |
| CLI rpm | `chvctl-0.4.0.rc.15-1.x86_64.rpm` |
| Package checksums | `SHA256SUMS` and `SHA256SUMS.sig` |
| Tarball checksum | `chv-0.4.0-rc.15-linux-amd64.tar.gz.sha256` and `.sha256.sig` |
| SBOMs | `sbom.spdx.json` and `sbom.cyclonedx.json` |

The `.sig` assets are published from `v0.4.0-rc.10` onward. rc.15 is signed;
releases before `v0.4.0-rc.10` were unsigned. The published rc.15
`SHA256SUMS` signature verifies against
[`CHV-RELEASE-KEY.asc`](CHV-RELEASE-KEY.asc), and all eight packaged artifacts
match the published checksums. See
[Verify Release Artifacts](verify-release-artifacts.md).

## Evidence for rc.15

| Lane | Result | Environment |
|---|---|---|
| Exact-tag real-KVM lane | **Not run** | rc.15 has no exact-tag qualification evidence yet. |
| Post-publication fresh-host lane | **Not run** | rc.15 has no fresh-host lane yet. |
| Nightly KVM chaos (non-exact-tag) | **Passed** | Ran on `73de02ac`, which has the same product code as rc.15; it is not exact-tag qualification evidence. |

rc.15 was published on 2026-12-06 and its Stage C window has just opened. No
qualification evidence is claimed, transferred from rc.14, rc.13, or rc.12, or
implied by the artifact checksum verification.

## What is missing

- **A completed Stage C window.** rc.15's window has no field days yet; no
  completed window or stable promotion is claimed.
- **rc.15 evidence lanes.** No exact-tag real-KVM lane and no post-publication
  fresh-host lane have run for rc.15.
- **A stable `v0.4.0` tag and the second-custodian key recovery.** Both remain
  release gates in the field plan.
- **rc.9–rc.15 release notes and support matrices.** The last published
  support matrix is [rc.8](v0.4.0-rc.8-support-matrix.md); it describes the
  rc.8 artifact only and does **not** cover rc.9 through rc.15.
- **Bare-metal evidence.** No rc.15 lane has run; earlier container lanes are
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
| rc.14 | Published 2026-12-06; window opened at publication and was superseded the same day by rc.15 when #833/#834 landed, before any field day; no qualification evidence claimed. |
| rc.15 | Published 2026-12-06; window opened at publication; no qualification evidence claimed. |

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
