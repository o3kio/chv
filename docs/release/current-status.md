# CHV Release Status

> **Last updated:** 2026-12-14. This page is the single source of release
> truth. Update this page, not the quickstarts, when the candidate, evidence,
> or qualification window changes.

## At a glance

| Item | Current state |
|---|---|
| Current stable | **v0.3.0**, served by [`releases/latest`](https://github.com/o3kio/chv/releases/latest). |
| Latest published candidate | **v0.4.0-rc.18**, published 2026-12-12. It is the latest downloadable candidate, but it is **superseded as the stable base** (2026-12-14) by post-rc.18 product work. |
| Candidate qualified? | **No.** rc.18 never completed its Stage C window and is superseded. `v0.4.0-rc.19` is the next stable-base candidate and has **not been cut**; no rc.19 lane has run and no qualification is claimed. |
| Current support matrix | **[v0.4.0-rc.18](v0.4.0-rc.18-support-matrix.md)** (2026-12-12). It describes the rc.18 artifact only; there is no rc.19 matrix until the rc.19 artifact exists. The [rc.8 matrix](v0.4.0-rc.8-support-matrix.md) remains the historical record for rc.8. None is a qualification. |
| Stage C window | rc.12: opened 2026-12-03T12:16:44Z; **closed 2026-12-04 without qualification**. rc.13: published 2026-12-05T23:57:27Z; **superseded 2026-12-06 before any clean install or field day**. rc.14: published 2026-12-06T10:10:04Z; **superseded 2026-12-06 before any clean install or field day**. rc.15: published 2026-12-06T17:14:12Z; **superseded 2026-12-07 before any clean install or field day**. rc.16: published 2026-12-07T12:47:33Z; **superseded 2026-12-08 before any clean install or field day**. rc.17: opened 2026-12-08 with its clean install; **superseded 2026-12-12 without a completed window**. rc.18: opened 2026-12-12 with the clean install; **superseded 2026-12-14 before window completion**. The next window **must restart with a clean rc.19 install**. |
| Stable `v0.4.0` | **Not tagged.** It requires rc.19 to be cut from the frozen tree, exact-tag lanes on rc.19, a completed fresh 21–30 day window opened by a clean rc.19 install, and the stable promotion gate. |

rc.18 was cut from `77017121`, the docs-only release-prep merge on `931b82db`.
Its product tree is the `931b82db` tree and includes:

- The Dec 9–12 cluster-1.0 wave: cluster scaffolding, mTLS transport/identity
  and enrollment, node lifecycle and inventory placement, access-mode VLAN
  networks, observability, the interim `nfs` class, the live-migration lab
  lane, the nested-virtualization lab, core-managed subject-aware journaling,
  and the access-mode network UI.
- Correctness fixes since rc.17: `chvctl` SIGPIPE (#910), first-tick
  inventory after agent restart, proto build-script rerun directives,
  `chv-node` package dependencies, pending-queue poison handling, and the
  enrollment identity/error-code work (#895).
- Qualification-harness fixes: post-restart `TenantReady` gates in m4.4,
  m4.5 and m4.7 (#919, #921).

**rc.18 is superseded as the stable base (2026-12-14).** The commit count is a
dated snapshot: `git rev-list --count 77017121..origin/main` was **188** at
`c996d9af` on 2026-12-14, and **190** at `3ab3ff4e` after #1027 merged. The
delta is not docs-only: it carries the #1001–#1017 correctness wave (including
#1005, #1014, #1015/#1017), the E04–E07 product work (detached snapshot
restore/delete, partial resize, declared `image_type`, NFS capacity health,
copy dispatch), volume reclaim/audit (#990), installer hardening (#932), the
E04/E07 dispatch, O_DIRECT, snapshot-attribution and copy-time ENOSPC fixes
(#935–#939), and dependency/CI updates (#1018, #1019, #1025, #1026). The
in-flight Phase 0
fixes #1002 (UEFI firmware boot) and #974 (boot-volume row reclaim) were not
merged at this update; rc.19 must be cut after they land or explicitly freeze
without them. Because the stable gate allows the stable-prep commit to differ
from the final RC only in `docs/` + `CHANGELOG.md`, `check-rc-drift` fails from
rc.18 and rc.18 cannot be promoted.

`v0.4.0-rc.19` is the next stable-base candidate. It has **not been cut**, no
rc.19 lane has run, and no rc.19 support matrix exists. The plan is: freeze the
product, cut rc.19 from the frozen tree, run exact-tag real-KVM (6/6) and
fresh-host (4/4) lanes on the rc.19 ref, open a **fresh** 21–30 day Stage C
window with a clean rc.19 install (the 2027-01-02 earliest-close date from
rc.18 no longer applies), then promote only with zero blocker defects, an
approved field report and support decision, a docs-only stable-prep delta, and
a signed tag. See the [2026-12-14 amendment](../plans/2026-11-05-v0.4.0-field-qualification.md#amendment-2026-12-14-rc18--rc19--rc18-superseded-by-phase-0-product-fixes-rc19-is-the-stable-base-candidate).

rc.17 was published on 2026-12-08 from `f0a505bd`, which includes #855
(succeeded-delete `vm_observed_state` convergence and VM-drift tombstone
exclusion), #856 (`chvctl` control-plane build handshake), #706
(pause/resume/delete audit-outbox adoption), and the rc.16 governance/docs
work. rc.17's Stage C window did not complete: `main` moved past it with the
cluster-1.0 wave, so rc.17 was superseded on 2026-12-12. Its day-1 evidence
stays labelled to rc.17 and is not transferred.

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
was then superseded on 2026-12-08 before a field day when #855/#856 merged.
rc.12 through rc.17 stay published and are not rewritten; evidence is never
transferred between candidates. See the
[field qualification plan](../plans/2026-11-05-v0.4.0-field-qualification.md).

The rc.16 tag was first created on `b8f6b860`. Its release run failed on the
monitoring test before any artifact was published, so the tag was re-cut to
`628e412b` (the same tree plus the test-only #850 fix) and the release was
published once from that commit. No rc.16 artifacts exist for `b8f6b860`.

rc.17 was published once from `f0a505bd`; its first clean install on
2026-12-08 opened its Stage C window, and the same-day #857 drill is day-1
evidence ([record](../evidence/production-readiness/v0.4.0-rc17/delete-drift-reverification.md)).
That window was not completed.

rc.18 was published once from `77017121`. The exact-tag real-KVM full lane
passed on the tag, and the first clean install on 2026-12-12 opened its Stage C
window; day 1 is the #857 delete/drift re-verification
([record](../evidence/production-readiness/v0.4.0-rc18/delete-drift-reverification.md)).
No window completion is claimed.

## What should I install?

Pin `0.4.0-rc.18` explicitly. It is the latest **published** candidate, but it
is superseded as the stable base and does not qualify `v0.4.0`. There is no
published rc.19 artifact yet; do not install or cite an rc.19 build that has
not been released. The current stable `v0.3.0` predates the WebUI serving shape
the current installer writes, and the quick installer refuses anything below
`0.4.0`.

```bash
# Qualified installer path, pinned to the candidate.
curl -fsSL https://raw.githubusercontent.com/o3kio/chv/main/scripts/install.sh \
  | sudo INSTALL_CHV_VERSION=0.4.0-rc.18 bash -s
```

```bash
# Lab path ([CONTAINER-VERIFIED]), pinned to the candidate.
curl -fsSL https://raw.githubusercontent.com/o3kio/chv/main/scripts/quick-install.sh \
  | sudo bash -s -- --version 0.4.0-rc.18
```

Do **not** use an unpinned `install.sh`: it resolves `0.3.0`, which has no
current WebUI. Do **not** use an unpinned `quick-install.sh`: it resolves
`0.3.0` and fails its `0.4.0` floor. `install.sh` also has no `--help`; see the
[installer reference](../install/installer-reference.md) before changing its
environment variables.

## rc.18 artifacts

GitHub rewrites the RC filename version from `X.Y.Z-rc.N` to `X.Y.Z.rc.N`;
the internal package version remains `0.4.0~rc.18`.

| Artifact | Filename |
|---|---|
| Tarball | `chv-0.4.0-rc.18-linux-amd64.tar.gz` |
| Control-plane deb | `chv-controlplane_0.4.0.rc.18_amd64.deb` |
| Node deb | `chv-node_0.4.0.rc.18_amd64.deb` |
| Monitor-agent deb | `chv-monitor-agent_0.4.0.rc.18_amd64.deb` |
| CLI deb | `chvctl_0.4.0.rc.18_amd64.deb` |
| Control-plane rpm | `chv-controlplane-0.4.0.rc.18-1.x86_64.rpm` |
| Node rpm | `chv-node-0.4.0.rc.18-1.x86_64.rpm` |
| Monitor-agent rpm | `chv-monitor-agent-0.4.0.rc.18-1.x86_64.rpm` |
| CLI rpm | `chvctl-0.4.0.rc.18-1.x86_64.rpm` |
| Package checksums | `SHA256SUMS` and `SHA256SUMS.sig` |
| Tarball checksum | `chv-0.4.0-rc.18-linux-amd64.tar.gz.sha256` and `.sha256.sig` |
| SBOMs | `sbom.spdx.json` and `sbom.cyclonedx.json` |

The `.sig` assets are published from `v0.4.0-rc.10` onward. rc.18 is signed;
releases before `v0.4.0-rc.10` were unsigned. The published rc.18
`SHA256SUMS` and tarball-checksum signatures verify against
[`CHV-RELEASE-KEY.asc`](CHV-RELEASE-KEY.asc) (fingerprint
`0F0F 4FC4 30EE 3A2D 5D32 33A8 D5AE B88E 373E 9107`), and the tarball
checksum matches. See
[Verify Release Artifacts](verify-release-artifacts.md).

rc.15 was initially published without the GitHub prerelease flag, which made
`releases/latest` resolve to it. That flag was corrected on 2026-12-07; the
published rc.15 artifacts are unchanged, and `releases/latest` again resolves
to the stable `v0.3.0`.

rc.16 repeated the metadata failure: it was published with
`prerelease=false` and became `releases/latest`. On 2026-12-11 the prerelease
flag was corrected and `v0.3.0` was explicitly restored as latest
(`gh release edit v0.3.0 --latest`); the rc.16 artifacts were not rewritten.
The release workflow now sets `make_latest` explicitly per channel and,
after publication, verifies the release's `prerelease` flag and that
`releases/latest` does not serve the RC across a settle window, so a wrong
latest channel fails the release instead of passing silently. rc.18 published
with `prerelease=true`, and `releases/latest` still resolves to `v0.3.0`.

## Evidence for rc.18

| Lane | Result | Environment |
|---|---|---|
| Exact-tag real-KVM lane | **Passed (6/6)** | Run [48926688102](https://github.com/o3kio/chv/actions/runs/48926688102) dispatched on ref `v0.4.0-rc.18`; the harness recorded candidate SHA `77017121` (the tag commit). m4.3–m4.8 pass with rc `0`, zero `FAIL`/`FORBIDDEN` ([record](../evidence/production-readiness/v0.4.0-rc18/real-kvm-full-lane.md)). |
| Post-publication fresh-host lane | **Passed (4/4)** | Run [48933597163](https://github.com/o3kio/chv/actions/runs/48933597163) on the tag: tarball install, deb package install, upgrade from `v0.3.0`, and the candidate quick installer all pass with `LEG_FAILURES=0` ([record](../evidence/production-readiness/v0.4.0-rc18/fresh-host-qualification.md)). It is a debootstrap + systemd-nspawn lane without `/dev/kvm`, not bare-metal evidence. |
| Pre-tag head full lane | **Passed (6/6)** | Run [48920153109](https://github.com/o3kio/chv/actions/runs/48920153109) on `931b82db`; it authorised the cut but is not exact-tag evidence. |
| Stage C day-1 delete/drift | **Passed** | Clean rc.18 install on 2026-12-12 (which opened the Stage C window); the [#857 create → delete drill](../evidence/production-readiness/v0.4.0-rc18/delete-drift-reverification.md) passed all six criteria, including VM drift `0` and a converged `Deleted` tombstone. This is day-1 Stage C evidence, not a completed window. |
| Nightly KVM qualification (scheduled `main`, non-exact-tag) | **Scheduled chaos failed, then passed** | The scheduled chaos run [48837334808](https://github.com/o3kio/chv/actions/runs/48837334808) on `60b4f899` (2026-12-11) failed on the pre-#895 enrollment identity (`peer node_id qual-enroll does not match request node_id qual-node-1`). The chaos lane then passed on `1c277eb8` ([48899481317](https://github.com/o3kio/chv/actions/runs/48899481317)), and the full lane passed on `931b82db` ([48920153109](https://github.com/o3kio/chv/actions/runs/48920153109)). None of these is exact-tag evidence. |

rc.18 was published on 2026-12-12 and clean-installed the same day, which
opened its Stage C window. The exact-tag KVM lane and the 4/4 fresh-host lane
pass on the tag; the #857 re-verification is day-1 evidence. The window did
not complete: rc.18 was superseded as the stable base on 2026-12-14 by the
post-rc.18 product work above. Its evidence remains valid **for the rc.18
artifact** and is not transferred to rc.19. No Stage C field-window
qualification evidence is claimed, transferred from rc.17, rc.16, rc.15,
rc.14, rc.13, or rc.12, or implied by the artifact checksum verification. The
exact-tag KVM lane, the fresh-host lane, and the day-1 drill are single-host
evidence; they do not qualify multi-host operation or any cluster-1.0
capability.

## What is missing

- **A completed Stage C window.** rc.18's window was superseded on 2026-12-14
  before completion. The next window must restart with a clean rc.19 install
  and run 21–30 days; no stable promotion is claimed.
- **An rc.19 candidate and its evidence.** rc.19 has not been cut. It needs a
  frozen tree, exact-tag real-KVM 6/6 and fresh-host 4/4 on the rc.19 ref, and
  a new support matrix produced from the tagged artifact.
- **A stable `v0.4.0` tag and the second-custodian key recovery.** Both remain
  release gates in the field plan.
- **rc.9–rc.18 release notes.** The rc.18 [support
  matrix](v0.4.0-rc.18-support-matrix.md) is published and is the current
  matrix; it covers the rc.18 artifact only. The remaining documentation gap is
  that rc.9 through rc.18 have no dedicated release notes, and the [rc.8
  matrix](v0.4.0-rc.8-support-matrix.md) remains the historical matrix for
  rc.8.
- **Bare-metal evidence.** No rc.18 lane ran on bare metal; the exact-tag lane
  is the CI `chv-kvm` runner and the clean install is a KVM virtual machine.
  Neither is a bare-metal claim. No rc.19 lane has run at all.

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
| rc.8 | Fixed B8/B9; historical support matrix for the rc.8 artifact; superseded as the stable base when `main` advanced. Current matrix: [rc.18](v0.4.0-rc.18-support-matrix.md). |
| rc.9 | **Disqualified** by its own clean-install drill. |
| rc.10 | Superseded; Stage C window terminated on day 2 by [#798](https://github.com/o3kio/chv/issues/798). |
| rc.11 | Superseded before window completion by the yanked `pin-project-lite 0.2.18` ([#803](https://github.com/o3kio/chv/issues/803)). |
| rc.12 | Superseded 2026-12-04; exact-tag real-KVM 6/6 and fresh-host 4/4; Stage C window closed on day 1 without qualification (post-rc.12 fixes #815/#816). |
| rc.13 | Published 2026-12-05; superseded 2026-12-06 by rc.14 when #792/#336 landed, before any clean install or field day; no Stage C field-window or exact-tag qualification evidence claimed. |
| rc.14 | Published 2026-12-06; superseded the same day by rc.15 when #833/#834 landed, before any clean install or field day; no Stage C field-window or exact-tag qualification evidence claimed. |
| rc.15 | Published 2026-12-06; superseded 2026-12-07 by rc.16 when the security fixes (#846/#841) landed, before any clean install or field day; no Stage C field-window or exact-tag qualification evidence claimed. |
| rc.16 | Published 2026-12-07; superseded 2026-12-08 by rc.17 when #855/#856 landed, before any clean install or field day; no Stage C field-window or exact-tag qualification evidence claimed. |
| rc.17 | Published 2026-12-08; its Stage C window opened with the clean install the same day. Day 1 is the [#857 delete/drift re-verification](../evidence/production-readiness/v0.4.0-rc17/delete-drift-reverification.md); superseded 2026-12-12 by rc.18 when the cluster-1.0 wave landed. No window completion or exact-tag qualification is claimed. |
| rc.18 | Published 2026-12-12; exact-tag real-KVM full lane passed (run 48926688102), and the clean install opened its Stage C window. Day 1 is the [#857 delete/drift re-verification](../evidence/production-readiness/v0.4.0-rc18/delete-drift-reverification.md); **superseded 2026-12-14** by the post-rc.18 Phase 0 product work before the window completed. No qualification is claimed. |
| rc.19 | **Not cut.** Next stable-base candidate; requires a frozen tree, exact-tag lanes, and a fresh Stage C window opened by a clean rc.19 install. No artifact, evidence, or qualification exists yet. |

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
- [rc.18 support matrix](v0.4.0-rc.18-support-matrix.md) — published matrix for the rc.18 artifact only; no rc.19 matrix yet
- [rc.8 support matrix](v0.4.0-rc.8-support-matrix.md) — historical
- [v0.4.0 field qualification plan](../plans/2026-11-05-v0.4.0-field-qualification.md)
- [CHANGELOG](../../CHANGELOG.md)
- [Versioning policy](versioning-policy.md)
