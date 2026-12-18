# CHV Release Status

> **Last updated:** 2026-12-17. The machine-readable source for current
> release and capability status is [`status.yaml`](status.yaml); generated
> blocks on this page (At a glance and install pins) and in the README and
> deployment architecture are checked against it by
> `scripts/check-release-status.py`. This page carries the human evidence
> narrative. Update `status.yaml` (then run the checker with `--write`) when the
> candidate, evidence, or qualification window changes.

## At a glance

<!-- BEGIN GENERATED: current-status-at-a-glance -->
| Item | Current state |
|---|---|
| Current stable | **v0.3.0**, served by [`releases/latest`](https://github.com/o3kio/chv/releases/latest). |
| Latest published candidate | **v0.4.0-rc.19**, published 2026-12-14T15:39:30Z at tag commit `8d7b3a94f4790c0a48318d865cd76097b45871ca` ([release](https://github.com/o3kio/chv/releases/tag/v0.4.0-rc.19)). It is a GitHub pre-release; `releases/latest` still resolves to `v0.3.0`. **v0.4.0-rc.19 is superseded as the stable base** by the Phase 1 and Phase 2 product merges below; `v0.4.0-rc.20` is not cut yet. |
| Candidate qualified? | **No.** v0.4.0-rc.19 is cut and published, but the exact-tag real-KVM 6/6 lane has **not run** and the fresh-host 4/4 lane passed **locally at the tag**, not in GitHub Actions. The v0.4.0-rc.19 Stage C window is invalidated. No qualification is claimed. |
| Frozen release branch | **Not cut yet.** Policy (#1046) adopted: `release/0.4` will be cut from the prepared `v0.4.0-rc.20` candidate commit. RC/stable tags, `check-rc-drift`, the exact-tag lanes, and the support matrix target `release/0.4`; cluster-1.0 / E-epic work continues on `main` without invalidating the Stage C window. Only blocker-class fixes and explicitly classified lane-only cosmetic/docs changes are backported with an explicit window-restart decision. |
| Current support matrix | **[v0.4.0-rc.18](v0.4.0-rc.18-support-matrix.md)** (2026-12-12). It describes the rc.18 artifact only; there is **no rc.19 or rc.20 support matrix yet**. The [v0.4.0-rc.8 matrix](v0.4.0-rc.8-support-matrix.md) remains the historical record for v0.4.0-rc.8. None is a qualification. |
| Stage C window | v0.4.0-rc.19: opened 2026-12-14T15:54:49Z; **invalidated on 2026-12-14**. The first Phase 1 product merge invalidated the window before completion (recorded 2026-12-15). A new 21–30 day window must open on the rc.20 line with a clean install of that artifact. |
| Stable `v0.4.0` | **Not tagged.** It requires a cut stable-base candidate line, exact-tag real-KVM 6/6 and fresh-host 4/4 on that tag, its support matrix, a completed 21–30 day Stage C window opened by a clean install of that artifact, and the stable promotion gate (including the second-custodian key recovery). |
<!-- END GENERATED: current-status-at-a-glance -->

## Phase 1 status (2026-12-15)

Phase 1 Stage 1.1/1.2 closed the actionable defects on `main`:

- #1033 root-run qualification trust boundary, #1035 enrollment retry,
  #1036 boot-on-create, #1037/#1038 `chvctl` refresh and fresh-host evidence
  read, plus the #1045 stop-before-upgrade follow-up.
- #1032 in three slices: #1060 firmware image-shape preflight, #1061 explicit
  firmware override/provenance, #1062 boot-liveness gate.

Those are product merges, so **rc.19 is superseded as the stable base and its
Stage C window is invalidated**. Stable `v0.4.0` moves to the rc.20 line; no
rc.20 is cut and no qualification is claimed for it. #974 (remaining
reclamation) and #1024 (`serde-saphyr` 3.x) remain deferred post-stable.

Stage 1.3 is partially exercised: the E01 package-installed three-node
nested-KVM lane ran at `e3302e15` (a descendant of Phase 1 closure `91db2531`;
evidence merged at `159d91d9`). The remaining Stage 1.3 lanes (E07, E04, E03,
E08/#893, E09) have not run. A **partial** #480 entry smoke lane ran later on
the Phase 2 tree; it does not complete those five lanes or close the full #480
matrix and is recorded below. These records are lab evidence only and are
never qualification claims.

## Phase 2 and Dec 16-17 product merges (2026-12-17)

The Phase 2 issue batch and the Dec 16-17 product merges are on `main`. They
extend the rc.19 supersession: `v0.4.0-rc.20` remains the stable-base target,
is not cut, and has no qualification. `release/0.4` is not cut.

- **Phase 2 pre-lane fixes (#1066, #1070, #1071).** On agent-only nodes,
  `chv-agent` no longer `Wants=` the control plane, and the control-plane unit
  is conditioned on `/etc/chv/controlplane.toml`, so an explicit start is
  inert without its config; single-host installs still start the control plane
  explicitly (#1066). Authority-unknown agent VM fragments are retired into a
  bounded retained map and their runtime directories are renamed under
  `orphaned-vms/` only after fail-closed authority, in-flight-operation, and
  VMM guards (#1070). The default NoCloud seed omits the schema-invalid
  `ssh_authorized_keys: []`; caller-supplied user-data remains byte-identical
  (#1071). The lab evidence has different shapes: at `6f7c0d36`
  (snapshot.11 packages), #1066 was verified on the installed units in all
  three role shapes after the disclosed removal of shadowing `/etc` copies,
  and #1071 on a normal-path guest that reached cloud-init completion and a
  login prompt with no `schema.py`, schema-validation, or
  `ssh_authorized_keys` console output. #1070 was exercised with a deliberately
  created stale projection backed by a soft-deleted Core tombstone: one
  fragment retired and one runtime directory was quarantined. The plan's
  existing `2f44be0b…` orphan leg was **not demonstrated**: that id had no
  cache projection, was not quarantined by the fragment-retirement path, and
  remained until the row-12 cleanup. These are lab observations only, not
  qualification.
- **Lane-driven fixes in the `ff0739f7` integration merge (#1078, #1079,
  #1081).** Tarball and quick installs now place systemd units in the vendor
  directory and remove only byte-identical legacy `/etc/systemd/system`
  copies, so package upgrades are no longer shadowed (#1078). Explicit VM stop
  now terminates and reaps the VMM, including an adopted `--no-shutdown`
  process, instead of reporting `Stopped` over a live process (#1079). A
  node-local volume offered to a VM on another node is refused synchronously
  with `VOLUME_NODE_MISMATCH` instead of being accepted and failing at
  dispatch, while shareable (NFS) cross-node attach/detach dispatches to the
  VM's node (#1081). The lane recorded these defects; the fixes landed after
  it and have not had a full #480 re-run.
- **Phase 2 batch membership and root-doc correction (#1047).** The
  `ff0739f7` title lists #1078, #1070, #1081, #1079, #1047, #1049, #1052,
  #1053 and #1058; its new lane-driven runtime fixes are #1078, #1079 and
  #1081. #1066 and #1071 are Phase 2 work but are not in that integration's
  delta: they landed separately and earlier at `3956a8e1` and `21c813bf`.
  #1070's primary authority-unknown fragment-retirement fix also landed
  earlier, at `6f7c0d36`; `ff0739f7` additionally carried the `#1070 residual`
  follow-up that reconciles projection-less runtime directories under
  fail-closed protection guards, with tests. That integration follow-up is
  code/test evidence, not a re-run of the undemonstrated existing-orphan lab
  leg. #1049, #1052, #1053 and #1058 are ADR/lint/UI-size/docs maintenance,
  not runtime fixes. #1047 corrected the root `README.md` and the
  then-current `PHASED_IMPLEMENTATION_PLAN.md` status to rc.19. #1048 later
  archived that plan: it now explicitly disclaims current release status and
  must not be updated as a release-status source. The `README.md` rc.19
  correction remains; the archived plan is not a current rc.19 claim.
- **Per-node agent credentials (#1054).** Enrollment and rotation mint a
  node-bound credential; dispatch and pooled-channel reuse resolve it, and
  multi-host no longer sends the legacy shared agent token. Multi-host remains
  `[CODE-SUPPORTED, UNQUALIFIED]`.
- **Default TLS edge (#1055).** Fresh installs serve the Web UI/API/login and
  console over TLS (nginx `:443` with a `:80` redirect, or `[http_tls]` for the
  binary-served path); plaintext requires the explicit
  `INSTALL_CHV_PLAINTEXT_HTTP=1` opt-out. rc.19 does not include this default.
- **Transactional audit outbox (#1056).** Every audited mutating BFF/operator
  route, control-plane mutation route, and 43 gRPC RPCs now enqueue their
  evidence in the mutation's transaction.
- **Legacy authority fence (#1050).** `authority_mode = "legacy"` is deprecated
  and frozen for single-host compatibility; cluster-1.0 gates and multi-host
  topology fail closed, with retirement targeted at the existing 2027-06-30
  maintainer gate. No removal is claimed.
- **Stord migration persistence (#1057).** Source/destination migration state
  is journaled across stord restarts; an interrupted migration fails fast and
  cleans up provably owned partial destination volumes. This is not stream or
  bitmap resumption.
- **Core-managed volume delete (#1080).** Detached, leased-clean standalone
  `data` volumes can be reclaimed through a Core-journaled `DeleteVolume`;
  VM-delete still retains disks by default. The backing file/LV is
  irreversibly reclaimed.
- **Core-managed standalone volume create (row 1, local-only).** Core-managed
  nodes now accept standalone create for backend class `local` raw `data`
  volumes with no NFS export linkage through a Core-journaled `CreateVolume`
  operation (provision-only stord path with operation-scoped claims). Non-local
  classes (`lvm`, `ceph`, `iscsi`, `nfs`) remain refused on core-managed nodes
  and legacy-only; this is not all-class retirement.

The **partial #480 entry smoke lane** ran on 2026-12-15 on the three-node
nested-KVM lab at `6f7c0d36` (snapshot.11 packages): rows 1, 2, 4, 6, 7, 8 and
9 passed, row 3 was partial (#1079), row 5 was partial (#1080/#1081), row 10
was refusal-only, row 11 was a fabric gap, and row 12 passed after a disclosed
cleanup intervention. It is lab evidence only; the full #480 matrix remains
open. See
[the lane record](../evidence/cluster-1.0/2026-12-15-480-partial-smoke.md).

## Candidate history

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
(#935–#939), and dependency/CI updates (#1018, #1019, #1025, #1026).
Post-rc.18 Phase 0 work:
#1002 (UEFI firmware boot) merged via
[#1030](https://github.com/o3kio/chv/pull/1030) and is in rc.19; #974 (safe
boot-volume row reclaim) is **deferred past rc.19**, which keeps the #1015
detach-at-fresh-generation fix and discloses the retained row. Because the
stable gate allows the stable-prep commit to differ from the final RC only in
`docs/` + `CHANGELOG.md`, `check-rc-drift` fails from rc.18 and rc.18 cannot be
promoted.

`v0.4.0-rc.19` was cut from the frozen tree at
`8d7b3a94f4790c0a48318d865cd76097b45871ca` (207 commits after rc.18; first
parent `8e5efaef`) and published as a pre-release on 2026-12-14T15:39:30Z. The
signed tag, tarball checksum, tarball-checksum signature, `SHA256SUMS`
signature, and every `.deb`/`.rpm` digest verify. The clean install on the test
host completed at 2026-12-14T15:54:49Z and opened the **fresh rc.19 Stage C
window**. The day-1 record is the [#857 create → start → delete drill](../evidence/production-readiness/v0.4.0-rc19/clean-install-day1.md).
The exact-tag real-KVM 6/6 lane has **not run**: no self-hosted runner is
registered, and the local attempt on the shared test host was abandoned as
non-evidence (the lane's host-wide "one `cloud-hypervisor` process" assertion
counts unrelated lab/CI VMs, and a control-plane restart raced the agent's
one-shot enrollment, #1035). The fresh-host 4/4 lane passed locally at the tag
with the workflow's own driver ([record](../evidence/production-readiness/v0.4.0-rc19/fresh-host-qualification.md));
it is not a GitHub Actions run. A support matrix, the exact-tag KVM lane, and a
GitHub Actions fresh-host run on the exact tag are still missing before
promotion, unless the gate is explicitly amended. See the [2026-12-14 amendment](../plans/2026-11-05-v0.4.0-field-qualification.md#amendment-2026-12-14-rc18--rc19--rc18-superseded-by-phase-0-product-fixes-rc19-is-the-stable-base-candidate).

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

Pin `0.4.0-rc.19` explicitly only if you need the latest **published**
artifact. It is no longer the stable-base candidate: Phase 1 and later product
merges on `main` superseded it and invalidated its Stage C window, so it lacks
the boot-on-create, boot-liveness, firmware-preflight, and `chvctl` refresh
fixes, the Phase 2 agent-only-unit, NoCloud-seed, unit-layout, explicit-stop,
and cross-node-placement fixes, and the Dec 16-17 per-node credential,
default-TLS, audit-outbox, legacy-fence, stord-migration-persistence, and
volume-delete changes. No rc.20 is published yet; the stable base moves to the
rc.20 line.
rc.18 is superseded and should not be used for new work. The current stable
`v0.3.0` predates the WebUI serving shape the current installer writes, and
the quick installer refuses anything below `0.4.0`.

<!-- BEGIN GENERATED: current-status-install -->
```bash
# Installer path, pinned to the candidate.
curl -fsSL https://raw.githubusercontent.com/o3kio/chv/main/scripts/install.sh \
  | sudo INSTALL_CHV_VERSION=0.4.0-rc.19 bash -s
```

```bash
# Lab path ([CONTAINER-VERIFIED]), pinned to the candidate.
curl -fsSL https://raw.githubusercontent.com/o3kio/chv/main/scripts/quick-install.sh \
  | sudo bash -s -- --version 0.4.0-rc.19
```
<!-- END GENERATED: current-status-install -->

**rc.19 has a known create-path defect (#1036):** a create lands with
`desired_power_state = Running` and the API reports `Running`, but the guest is
not booted until an explicit `chvctl vm start` (Cloud Hypervisor stays in
`Created`). Verify an rc.19 VM by starting it and checking `console.log`, not
by the `Running` label alone. On `main`, #1036 is fixed and #1032 (the broader
"do not report Running when the guest never executes" policy) is fixed through
#1060/#1061/#1062; rc.19 does not include those fixes.

Do **not** use an unpinned `install.sh`: it resolves `0.3.0`, which has no
current WebUI. Do **not** use an unpinned `quick-install.sh`: it resolves
`0.3.0` and fails its `0.4.0` floor. `install.sh` also has no `--help`; see the
[installer reference](../install/installer-reference.md) before changing its
environment variables.

## rc.19 artifacts

GitHub rewrites the RC filename version from `X.Y.Z-rc.N` to `X.Y.Z.rc.N`;
the internal package version remains `0.4.0~rc.19`.

| Artifact | Filename |
|---|---|
| Tarball | `chv-0.4.0-rc.19-linux-amd64.tar.gz` |
| Control-plane deb | `chv-controlplane_0.4.0.rc.19_amd64.deb` |
| Node deb | `chv-node_0.4.0.rc.19_amd64.deb` |
| Monitor-agent deb | `chv-monitor-agent_0.4.0.rc.19_amd64.deb` |
| CLI deb | `chvctl_0.4.0.rc.19_amd64.deb` |
| Control-plane rpm | `chv-controlplane-0.4.0.rc.19-1.x86_64.rpm` |
| Node rpm | `chv-node-0.4.0.rc.19-1.x86_64.rpm` |
| Monitor-agent rpm | `chv-monitor-agent-0.4.0.rc.19-1.x86_64.rpm` |
| CLI rpm | `chvctl-0.4.0.rc.19-1.x86_64.rpm` |
| Package checksums | `SHA256SUMS` and `SHA256SUMS.sig` |
| Tarball checksum | `chv-0.4.0-rc.19-linux-amd64.tar.gz.sha256` and `.sha256.sig` |
| SBOMs | `sbom.spdx.json` and `sbom.cyclonedx.json` |

The tarball SHA-256 is
`91bcf5f0506db0a55ebca7714ba0205381176866464fe44fe014c12239c3b20c`. Both
`.sig` assets verify against
[`CHV-RELEASE-KEY.asc`](CHV-RELEASE-KEY.asc) (fingerprint
`0F0F 4FC4 30EE 3A2D 5D32 33A8 D5AE B88E 373E 9107`), and every `.deb`/`.rpm`
digest in `SHA256SUMS` matches. Release run
[49317234150](https://github.com/o3kio/chv/actions/runs/49317234150) concluded
`success`; rc.19 published with `prerelease=true` and `releases/latest` still
resolves to `v0.3.0`.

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

## Evidence for rc.19

| Lane | Result | Environment |
|---|---|---|
| Exact-tag real-KVM lane (m4.3–m4.8, 6/6) | **Not run** | No self-hosted runner is registered (`actions/runners` total `0`). The local attempt on the shared test host was **abandoned as non-evidence**: the lane's host-wide "one `cloud-hypervisor` process" assertion counts the three lab nodes, an unrelated `mcc-ci` VM, and qual VMs on the same kernel, and a control-plane restart raced the agent's one-shot enrollment (#1035). Attempt logs are preserved; they are not qualification evidence ([record](../evidence/production-readiness/v0.4.0-rc19/real-kvm-full-lane.md)). |
| Fresh-host lane (4/4) | **Passed locally at the tag** | The workflow's driver (`scripts/integration/qual/fresh-host.sh`) was run directly on the test host with the tag's arguments; tarball install, deb install, upgrade from `v0.3.0`, and the published quick installer all pass with `LEG_FAILURES=0` and `errors=0 warnings=0`. It is a debootstrap + systemd-nspawn lane without `/dev/kvm`, **not** a GitHub Actions run and not bare-metal evidence ([record](../evidence/production-readiness/v0.4.0-rc19/fresh-host-qualification.md)). A repeat run after the clean install passed 4/4 again. |
| Stage C day 1 | **Passed with a disclosed create-path defect** | Clean rc.19 install on 2026-12-14T15:54:49Z; node `TenantReady`/`healthy`; the [#857 create → start → delete drill](../evidence/production-readiness/v0.4.0-rc19/clean-install-day1.md) reached `DeleteVm` `Succeeded`, removed the VMM/tap/`live_vms` row, detached the volume at a fresh generation, and left VM drift `0`. The guest was proven to execute (`Linux 6.8.0`, Ubuntu 24.04.5, cloud-init finished) only after an **explicit start**: create with `desired_power_state = Running` does not boot (#1036). |
| Installer `chvctl` | **Gap disclosed** | The all-in-one tarball path does not install or refresh `chvctl`, so the clean install kept the previous commit's binary until it was replaced manually (#1037). The four daemons under test were the tag's. |

No rc.19 support matrix exists, the rc.19 exact-tag KVM lane was not run, and
the rc.19 Stage C window had only its day-1 record when it was invalidated.
None of the above is a qualification.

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

- **A cut `release/0.4` branch, the rc.20 line, and a completed Stage C
  window on it.** rc.19 is superseded as the stable base; the rc.19 window is
  invalidated. Cut `release/0.4` from the prepared rc.20 candidate commit,
  cut rc.20 from that branch, and open a new 21–30 day window with a clean
  install of the rc.20 artifact; no stable promotion is claimed.
- **The exact-tag real-KVM lane and an rc.20 support matrix.** The exact-tag
  real-KVM 6/6 lane has not run (no registered runner; the local attempt was
  non-evidence), and no support matrix has been produced from the rc.20
  artifact.
- **A GitHub Actions fresh-host run on the exact rc.20 tag.** The promotion
  gate requires the final RC's required CI to be green on the exact product
  commit. A local driver run is honest container-tier evidence but is **not**
  that run. No decision has been recorded accepting a local run in place of
  CI; until it is, a self-hosted-runner run remains part of the gate.
- **Stage 1.3 lab lanes.** E01's package-installed three-node nested-KVM lane
  ran at `e3302e15` and is recorded in
  [its evidence](../evidence/cluster-1.0/2026-12-15-e01-three-node-transport.md).
  The partial #480 entry smoke lane ran on 2026-12-15 at `6f7c0d36`
  ([record](../evidence/cluster-1.0/2026-12-15-480-partial-smoke.md)); the
  full #480 matrix remains open. E07, E04, E03, E08/#893 and E09 have not run;
  no Phase 2 coverage is claimed for those lanes. These records are lab
  evidence only, not qualification.
- **A stable `v0.4.0` tag and the second-custodian key recovery.** Both remain
  release gates in the field plan.
- **rc.9–rc.18 dedicated release notes.** The rc.18 [support
  matrix](v0.4.0-rc.18-support-matrix.md) is published and is the current
  matrix; it covers the rc.18 artifact only. rc.19's notes are in
  [`CHANGELOG.md`](../../CHANGELOG.md) and its GitHub release body. The
  remaining documentation gap is that rc.9 through rc.18 have no dedicated
  release notes, and the [rc.8
  matrix](v0.4.0-rc.8-support-matrix.md) remains the historical matrix for
  rc.8.
- **Bare-metal evidence.** No rc.19 lane ran on bare metal. The clean install
  and day-1 drill ran on the nested-KVM test host (itself a KVM guest); the
  fresh-host lane ran locally in a debootstrap + `systemd-nspawn` container
  **without** `/dev/kvm`; the exact-tag real-KVM lane has not run; the
  abandoned local attempt is not evidence. None of these is a bare-metal
  claim.
- **Root documentation rc.18 drift (historical; corrected on `main`
  2026-12-15).** At the rc.19 cut, `README.md` and
  `PHASED_IMPLEMENTATION_PLAN.md` still named rc.18. They were not updated in
  the rc.19 release-prep change because the post-RC drift gate allows only
  `docs/**` and `CHANGELOG.md`; editing either in a stable-prep commit would
  make the candidate non-promotable. The same allowlist governs the rc.20
  stable-prep delta. **Correction ([#1047](https://github.com/o3kio/chv/issues/1047),
  2026-12-15):** both root documents then named rc.19 and pointed to the
  current release status. This docs-only correction did not change the rc.19
  tag or artifacts, cut rc.20, or alter any release/qualification status.
  **Later archival ([#1048](https://github.com/o3kio/chv/issues/1048)):** the
  `PHASED_IMPLEMENTATION_PLAN.md` status section was replaced by an archived
  historical-roadmap notice, so that file no longer makes any current rc.19
  claim; `README.md` retains the rc.19 correction. **The machine-readable
  source is [`status.yaml`](status.yaml); this page carries the evidence
  narrative.**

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
| rc.19 | Published 2026-12-14 from `8d7b3a94`; the clean install opened its Stage C window and day 1 is the [#857 create → start → delete drill](../evidence/production-readiness/v0.4.0-rc19/clean-install-day1.md). Fresh-host 4/4 passed **locally** at the tag; the exact-tag real-KVM lane has **not run**. The defects it disclosed (#1036 create boot, #1032 liveness, #1037 `chvctl`, #1033, #1035) are fixed on `main`; #974 remains deferred. **Superseded 2026-12-14** by the first Phase 1 product merge, before window completion; the rc.19 window is invalidated. No support matrix and no qualification claimed. |

See the [CHANGELOG](../../CHANGELOG.md) for the rc-by-rc record and the
[field plan](../plans/2026-11-05-v0.4.0-field-qualification.md) for the
qualification rules.

## How to read status words

Tier labels and definitions are maintained in
[`status.yaml`](status.yaml).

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

- [Machine-readable status source](status.yaml)
- [Per-RC release history](history.md)
- [Installation quickstart](../install/quickstart.md)
- [Install path router](../install/README.md)
- [Installer reference](../install/installer-reference.md)
- [Release process](release-process.md)
- [Release pipeline reference](PIPELINE.md#frozen-release-branches)
- [Verify release artifacts](verify-release-artifacts.md)
- [rc.18 support matrix](v0.4.0-rc.18-support-matrix.md) — published matrix for the rc.18 artifact only; no rc.19 or rc.20 matrix yet
- [rc.8 support matrix](v0.4.0-rc.8-support-matrix.md) — historical
- [v0.4.0 field qualification plan](../plans/2026-11-05-v0.4.0-field-qualification.md)
- [CHANGELOG](../../CHANGELOG.md)
- [Versioning policy](versioning-policy.md)
