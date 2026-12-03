# 00 — Approved profile and field host record

**Campaign:** `v0.4.0` field qualification (Prompt 06)
**Host label:** `field-host-1` (internal hostname and management addresses withheld)
**Recorded:** 2026-11-06 (UTC)
**Updated:** 2026-12-03 (rc.12 published, clean-installed, and one day into
its Stage C window; the rc.11 window was superseded before completion by a
yanked dependency)
**Status:** **`v0.4.0-rc.12` is the stable-base candidate, published
2026-12-03T11:17:04Z, clean-installed on 2026-12-03, and one day into its
Stage C window.** The window opened 2026-12-03T12:16:44Z after `install_rc=0`;
the exact-tag real-KVM lane passed 6/6 and the fresh-host lane passed 4/4, and
day-1 verification (10/10 #798 stop→start races, all six §6.4 drills, the
agent-restart probes, and the bounded workload) completed with 0 failed
operations. rc.12 is **not yet qualified**: the 21–30 day window is
incomplete, no later day is claimed, and `v0.4.0` remains untagged pending the
window and the second-custodian key recovery. The rc.11
Stage C window opened 2026-12-02T17:32:33Z and was **superseded before
completion** because `pin-project-lite 0.2.18` was yanked from crates.io and
`v0.4.0` cannot pass its release preflight on rc.11's lockfile; rc.11 stays
published and is not rewritten, and its day-1 evidence plus one automated
day-2 health snapshot remain labelled rc.11 and are not transferred. The
rc.10 window was terminated on day 2 by a lifecycle state divergence that does
not self-heal (#798); its day-1 clean install and day-2 batch are evidence of
the disqualifying defect, not a completed window
([`01-deployment.md`](01-deployment.md),
[`02-operations-log.md`](02-operations-log.md)). rc.10 stays published and is
not rewritten, but it is not the stable base. The rc.11 fix (PR #800) was
verified live on the rc.11 clean install: 10/10 overtaken stops became
`Stale`/`SUPERSEDED`, the guest stayed Running, and all six §6.4 drills plus
the bounded workload completed. See the 2026-12-03 and 2026-12-02 (later)
addenda below.
`v0.4.0` remains untagged: it still requires a completed 21–30 day rc.12
window and the second-custodian key
recovery. The rc.10
exact-tag real-KVM lane passed 6/6
([run 46612877066](https://github.com/o3kio/chv/actions/runs/46612877066)), the
post-publication fresh-host lane passed 4/4
([run 46622413438](https://github.com/o3kio/chv/actions/runs/46622413438)), and
the rc.10 pre-window drills passed on
2026-12-01 from the published CHV artifacts only (clean install, documented
start, policy + nwd restart, two consecutive `--wipe` installs,
published-package upgrade survival; the digest-pinned locally staged base
image and the installer-supported firmware override are disclosed in §6.4);
see
["rc.10 §6.4 pre-window drills"](#rc10-64-pre-window-drills-on-field-host-1-2026-12-01)
below. The window opened later that day (see
[`01-deployment.md`](01-deployment.md)). A clean
`v0.4.0-rc.6` install reproduced blocker-class defects on 2026-11-06, and the
published `v0.4.0-rc.7` pre-window upgrade/restart drill then reproduced B8
(dnsmasq cannot bind UDP/67 without `CAP_NET_BIND_SERVICE`) and B9 (an nwd
restart loses the topology table, so the next policy update fails
`NOT_FOUND` / `DISPATCH_FAILED`). rc.6 and rc.7 are disqualified as the
field/stable base. `v0.4.0-rc.9` is the current candidate and stable base,
**published on 2026-11-30 and verified** (verified tag signature, tarball
sidecar, eight package digests, SLSA provenance; identity below); it supersedes
rc.8, which
is no longer the stable base (2026-11-29 amendment). See
[`01-rc6-blockers.md`](01-rc6-blockers.md). The field window
had not started at that rc.9 re-pin. This profile was re-pinned to rc.9; the
blocking conditions below were satisfied later and the rc.9 re-pin itself is
superseded by rc.10 (see the amendments). They were: the rc.9 upgrade/purge drill, the clean rc.9 install, the documented
start with a guest DHCP lease and `login:` console, a policy change plus nwd
restart with the reservation surviving, and two consecutive `--wipe` installs
pass. No field-window evidence is claimed before that point. **This rc.9
re-pin is superseded by the 2026-11-30 and 2026-12-01 addenda below; the
current target was rc.10 at that point, then rc.11, and is rc.12 since the
2026-12-03 addendum.** The 2026-12-01 static-IPAM amendment also redefines
the "guest DHCP lease" check as the guest's static IPAM address plus the
persisted `MAC,IP` reservation (an empty dnsmasq `.leases` file is expected).

> **Addendum 2026-11-29 — the target artifact moved to rc.9.** The stop-work
> record above is preserved as written on 2026-11-06. A later re-check found
> that `main` advanced past the rc.8 cut with product changes no rc lane
> exercised, so **rc.8 is no longer the stable base** and this profile is
> re-pinned to `v0.4.0-rc.9` (cut and published 2026-11-30; identity below).
> Keep the status blocked until the
> rc.9 upgrade/purge drill, the clean rc.9 install, the documented start with a
> guest DHCP lease and `login:` console, a policy change plus nwd restart with
> the reservation surviving, and two consecutive `--wipe` installs pass. See
> the 2026-11-29 amendment in the
> [field-qualification plan](../../../../plans/2026-11-05-v0.4.0-field-qualification.md#amendment-2026-11-29--rc8-is-no-longer-the-stable-base-cut-rc9-from-main).
> The rc.8 digests recorded below remain valid for the rc.8 artifact. The rest
> of this record below is preserved as written on 2026-11-06; its rc.8
> target/pre-flight rows (including "Target: rc.8") are superseded by this
> rc.9 re-pin.
>
> The 2026-12-01 static-IPAM amendment below supersedes the "guest DHCP
> lease" wording here: the normal path is a static IPAM address plus a
> persisted `MAC,IP` reservation, and an empty dnsmasq `.leases` file is
> expected.

> **Addendum 2026-11-30 — rc.9 disqualified by its own drill; re-pinned to
> rc.10.** The rc.9 pre-window drill on `field-host-1` passed its upgrade leg
> (published rc.1 → rc.9 package upgrade: `0.4.0~rc.9`/`3fc61d75`, unchanged
> cert/key hashes, unchanged node id, schema and VMM PID, console still
> growing, one gateway owner, `TenantReady`) and failed its clean-install leg:
> `install.sh --wipe` from the published tarball created the default network,
> then exited 1 after the single-owner gate found 0 owners because the gate ran
> before any VM attach could materialize the fleet-wide network. rc.9 stays
> published and is not rewritten; stable is not cut from it. The fix is
> [PR #790](https://github.com/o3kio/chv/pull/790), and the candidate and
> stable base is now `v0.4.0-rc.10` (superseded 2026-12-02 — see the status
> above). rc.10's exact-tag lanes and its own §6.4
> drills run after publication and are not claimed here. This record stays
> blocked until they pass; all three have since passed (real-KVM lane 6/6 and
> fresh-host lane 4/4 on their tag-ref runs
> [46612877066](https://github.com/o3kio/chv/actions/runs/46612877066) and
> [46622413438](https://github.com/o3kio/chv/actions/runs/46622413438),
> recorded in the lane section below; drills in §6.4 below). See the
> 2026-11-30 rc.10 amendment in the
> [field-qualification plan](../../../../plans/2026-11-05-v0.4.0-field-qualification.md#amendment-2026-11-30--rc9-disqualified-by-its-own-clean-install-drill-rc10-is-the-final-rc).

> **Addendum 2026-12-01 — rc.10 published and signed; D6 met.** The published
> `v0.4.0-rc.10` artifact is the candidate and stable base (identity below).
> (Superseded 2026-12-02 — see the status above; rc.10 is not the stable base.)
> It is the first signed CHV release: the `sign` job ran with
> `require_signing=1` and published `SHA256SUMS.sig` and the tarball sidecar
> signature, both verified against the new CHV release key
> (`0F0F 4FC4 30EE 3A2D 5D32 33A8 D5AE B88E 373E 9107`). That satisfies D6's
> requirement that the signing path be configured and proven; cosign and
> package-repository signing remain unconfigured. At this cut rc.10's
> exact-tag lanes (`nightly-kvm-qualification` run 46612877066 on ref
> `v0.4.0-rc.10`) and its §6.4 pre-window drills on `field-host-1` were still
> running — this record stays blocked until they pass. All three completed
> later that day and passed: the real-KVM lane 6/6 and the fresh-host lane
> 4/4 (see
> ["rc.10 exact-tag lanes"](#rc10-exact-tag-lanes-2026-12-01))
> and the drills (recorded in
> ["rc.10 §6.4 pre-window drills"](#rc10-64-pre-window-drills-on-field-host-1-2026-12-01)).
> The public key is
> [`docs/release/CHV-RELEASE-KEY.asc`](../../../../release/CHV-RELEASE-KEY.asc);
> custody is recorded in
> [`KEY_ROTATION.md`](../../../../governance/KEY_ROTATION.md). See the
> 2026-12-01 amendment in the
> [field-qualification plan](../../../../plans/2026-11-05-v0.4.0-field-qualification.md#amendment-2026-12-01--d6-signing-configured-and-proven-on-rc10).

> **Addendum 2026-12-02 (later) — rc.11 published; Stage C window restarted.**
> (Superseded 2026-12-03 — see the status above and the 2026-12-03 addendum
> below; the window was superseded, not completed.)
> `v0.4.0-rc.11` was cut from the #798 fix and published on
> 2026-12-02T16:45:59Z: tag object
> `2b2f8d976f2ec6cd63665223cc9e3dbf30e68834` → commit
> `60ec14b3cc07ed7f61832206bee669e42a3d430b` (PR #800), 15 assets, both
> release signatures verified (same key `0F0F4FC430EE3A2D5D3233A8D5AEB88E373E9107`).
> The exact-tag real-KVM lane passed 6/6
> ([run 46926725214](https://github.com/o3kio/chv/actions/runs/46926725214),
> including the LVM Leg G) and the fresh-host lane passed 4/4
> ([run 46930469872](https://github.com/o3kio/chv/actions/runs/46930469872)).
> The rc.11 clean install on `field-host-1` completed
> (`install_rc=0`; node `TenantReady`; schema 71; one gateway owner; 1 bridge /
> 1 tap / 1 netns / 9 nft tables; `dev-vm-1` Running on `10.200.0.17`;
> binaries `0.4.0 (commit 60ec14b3, build 2026-12-02)`), and the canonical
> window-open timestamp is 2026-12-02T17:32:33Z. The #798 fix was verified
> live (10/10 stop→start races: overtaken stop `Stale`/`SUPERSEDED`, newer
> start `Succeeded`, observed == desired == Running, guest survives), all six
> §6.4 drills completed, and the bounded workload passed create/start/stop/
> restart/policy/delete with 0 failed operations. The daily capture runs from
> durable systemd units under `/etc/systemd/system/`; the service executes an
> installed script whose sha256 matches the committed capture script, and the
> first scheduled rc.11 run is 2026-12-03T07:18:43Z. Artifact: rc.11; the `v0.4.0`
> stable tag was gated on completing the 21–30 day rc.11 window and the
> second-custodian key recovery, but that window was superseded before
> completion on 2026-12-03. See
> [`01-deployment.md`](01-deployment.md#rc11-clean-install-2026-12-02--superseded-window),
> [`02-operations-log.md`](02-operations-log.md#rc11-window--reopened-2026-12-02-day-1--superseded-before-completion-2026-12-03-803),
> and
> [`artifacts/10-rc11-window-open/`](artifacts/10-rc11-window-open/).

> **Addendum 2026-12-03 — rc.11 window superseded; rc.12 is the candidate.**
> On 2026-12-02, after rc.11's release preflight passed, `pin-project-lite
> 0.2.18` was yanked from crates.io; `0.2.19` (published 2026-12-02T16:29Z) is
> not yanked. `Cargo.lock` still pinned 0.2.18 and the stable release's
> `cargo deny` preflight checks the tagged tree, so `v0.4.0` cannot be released
> from rc.11 ([#803](https://github.com/o3kio/chv/issues/803)). This is a
> supply-chain/release-preflight failure, not a product defect. The rc.11
> Stage C window that opened 2026-12-02T17:32:33Z was **superseded before
> completion**; rc.11 stays published and is not rewritten. Its day-1 evidence
> (10/10 #798 stop→start races, six §6.4 drills, bounded workload) plus one
> automated day-2 health snapshot remain labelled rc.11; no day-2 drills ran,
> and the evidence is **not** transferred. `v0.4.0-rc.12` was cut on
> 2026-12-03 with only the `Cargo.lock` bump (0.2.19) and is the stable-base
> candidate; it was published later that day and its clean install opened the
> Stage C window at 2026-12-03T12:16:44Z (see the published addendum below).
> See the 2026-12-03 amendment in the
> [field-qualification plan](../../../../plans/2026-11-05-v0.4.0-field-qualification.md#amendment-2026-12-03--rc11-window-superseded-by-a-yanked-dependency-rc12-is-the-candidate).

> **Addendum 2026-12-03 (published) — rc.12 Stage C window opened; day 1
> complete.** `v0.4.0-rc.12` was published on 2026-12-03T11:17:04Z: tag object
> `91956df50a72ee4349a4aa418592986fb43b4cd2` → merge commit
> `c4e588e4c9021d179d628480f852855a1ad644a7` (PR #805), 15 assets, both release
> signatures verified (same key `0F0F4FC430EE3A2D5D3233A8D5AEB88E373E9107`).
> The tarball is `chv-0.4.0-rc.12-linux-amd64.tar.gz` sha256
> `b6cb3444ecb3a4289001aab65993933293871bc791e813618612dfaefcd1935d`; all
> 8/8 listed package assets verify against the signed `SHA256SUMS`
> (`fc99906d4ebc3b0bcf5e57ce1dfdb49f887796e93f5140be425310f3ae940ec9`), the
> installer is unchanged (`e96fe281…c422`), and the provenance attestation
> subject matches the tarball. The exact-tag real-KVM lane passed 6/6
> ([run 47094630524](https://github.com/o3kio/chv/actions/runs/47094630524),
> `m4.3`–`m4.8`) and the fresh-host lane passed 4/4
> ([run 47094636952](https://github.com/o3kio/chv/actions/runs/47094636952),
> including the `v0.3.0` → rc.12 upgrade and the published rc.12 quick
> installer). The rc.12 clean install on `field-host-1` completed
> (`install_rc=0`; node `TenantReady`; schema 71; one gateway owner; 1 bridge /
> 1 tap / 1 netns / 9 nft tables; `dev-vm-1` Running on `10.200.0.129`;
> binaries `0.4.0 (commit c4e588e4, build 2026-12-03)`), and the canonical
> window-open timestamp is 2026-12-03T12:16:44Z. Day 1 reproduced the #798 fix
> live (10/10 stop→start races: overtaken stop `Stale`/`SUPERSEDED`, newer
> start `Succeeded`, observed == desired == Running, guest survives), all six
> §6.4 drills completed, the quiescent and trigger agent-restart probes
> preserved the VMM, and the bounded workload passed create/start/stop/
> restart/policy/delete with 0 failed operations. The daily capture runs from
> durable systemd units under `/etc/systemd/system/`; the service executes an
> installed script whose sha256 matches the committed capture script, and the
> first scheduled rc.12 run is 2026-12-04T07:17:28Z. `v0.4.0` remains untagged
> pending completion of the 21–30 day rc.12 window and the second-custodian
> key recovery. See
> [`01-deployment.md`](01-deployment.md#rc12-clean-install-2026-12-03--live-window),
> [`02-operations-log.md`](02-operations-log.md#rc12-window--opened-2026-12-03-day-1),
> and
> [`artifacts/11-rc12-window-open/`](artifacts/11-rc12-window-open/).

## Approved profile

This run uses the narrow profile in
[`docs/plans/2026-11-05-v0.4.0-field-qualification.md`](../../../../plans/2026-11-05-v0.4.0-field-qualification.md)
§5 and [`docs/DEPLOYMENT-ARCHITECTURE.md`](../../../../DEPLOYMENT-ARCHITECTURE.md)
§5 UC-11:

| Dimension | Recorded value |
|---|---|
| Topology | one host running control plane, agent, stord, nwd, and nginx |
| Host | Ubuntu 24.04.5 LTS, amd64, **virtualized KVM guest** (QEMU/SeaBIOS). Not bare metal. |
| VMM | Cloud Hypervisor v53.0, installed and digest-verified by the published installer |
| Artifacts | **target:** published `v0.4.0-rc.8` `.deb` set and tarball; the clean install uses the published tarball's `install.sh` (release-directory mode). The pinned quick installer is a container-verified path and is not used for this window. Digests are recorded below |
| Storage | local directory + LVM on the dedicated blank `/dev/sdc` (100 GiB) |
| Network | default single-host bridge only; no VLAN, no fabric/VXLAN |
| Lifecycle | Core-managed authority; stop-first |
| Workload | 3–5 VMs; repeated create/delete; start/stop/reboot; console; one policy change; LVM attach/use |
| Upgrade | `v0.3.0` → `v0.4.0-rc.8` (or `v0.4.0-rc.7` → `v0.4.0-rc.8`) before the window, restarting `chv-nwd` before/with `chv-agent`; an rc.6/older source host needs the one-time legacy `chvbr0` removal documented in the rc.7 release notes §4; the window starts from a clean rc.8 install |
| Data | disposable qualification data only; no backup means no data-protection claim |
| Duration | 21 days minimum, 30 preferred |

The profile does **not** claim multi-host, HA, control-plane failover,
migration, backup/restore, scale/density/throughput, RPM, arm64, hardware
minimums, S3/object storage, or Volvisor.

### Disclosed residual: M2.5 delete retention

`vm delete` removes the authority-side state, but the BFF/CP rows (including a
`Deleted` tombstone row that `vms/get` still returns with HTTP 200), the VM
directory, the volume row, the backing file, and the network's `MAC,IP`
reservation in `dnsmasq-<net>.hosts` persist after the delete returns success.
The truthful delete signal is the task/operation result. This is reproduced
with evidence in drill 05 of the rc.10 §6.4 section below.
This is a **pre-existing disclosed residual**, not part of the rc.6/rc.7/rc.8
fixes, and it is acceptable for this campaign only because it is documented
with that workaround (field plan §6.9). It does not involve isolation, data
corruption, authority split, or recovery, so it is not blocker-class.

## Host record

| Item | Value |
|---|---|
| Virtualization | `systemd-detect-virt` = `kvm`; DMI `QEMU` / `Standard PC (i440FX + PIIX, 1996)` / SeaBIOS `rel-1.17.0-0-gb52ca86e094d-prebuilt.qemu.org` |
| CPU | AMD EPYC 9554P 64-Core Processor, 16 vCPU visible; `svm`, `aes`, `avx2`, `avx512f` |
| Nested virtualization | `kvm_amd.nested=1` |
| `/dev/kvm` | present (`crw-rw---- root:kvm 10,232`) |
| Memory | 31 GiB total, 0 B swap |
| Root disk | `/dev/sda1` ext4, 527.5 GiB, 158 GiB free at recording |
| Field LVM disk | `/dev/sdc`, 100 GiB, blank (no signatures, not mounted, no holders) |
| Other disk | `/dev/sdb` ext4 mounted at `/var/lib/libvirt/images` (not used by CHV) |
| Kernel | `6.8.0-142-generic` |
| OS image digest | **not available**: the host is a pre-installed cloud VM and no base-image artifact was supplied. This is recorded as a pre-flight limitation, not fabricated. |
| Network | one management interface (`eth0`, addresses withheld); default single-host CHV bridge; nginx edge |
| Existing CHV state | cleared before this run: no `chv-*` packages, no installed units, no `/opt/chv`, `/etc/chv`, `/var/lib/chv`, or `/run/chv`. The earlier legacy residue (`chv.yaml`, `jwt_secret`, `/var/lib/chv/qual`) was archived to `/root/chv-field/preserved/` and purged. |
| nftables baseline | The 2026-11-06 snapshot recorded 7 base-image `ip`/`ip6` nat/filter/mangle/raw tables. A pre-existing `inet chvtest` table that is not CHV-managed appeared on the host between that snapshot and the 2026-12-01 drills and was left untouched, so the drills start from 8 pre-existing tables and record 9 while the current `chv-<net>` table exists. |
| Co-resident non-CHV state | libvirt's `virbr*` bridges, its `netns-<uuid>` namespaces and its dnsmasq are present and are never touched or counted as CHV residue; CHV residue checks scope to `br-<12 hex>`, `tap-<8 hex>` and `ns-<32 hex>`. |

A machine-readable snapshot is in
[`artifacts/00-host-snapshot.txt`](artifacts/00-host-snapshot.txt); the
residue purge transcript is in
[`artifacts/01-legacy-residue-purge.txt`](artifacts/01-legacy-residue-purge.txt).

## Artifact identity

### Target: rc.10 (published 2026-12-01)

Published from the `Release` workflow run
[`46471262367`](https://github.com/o3kio/chv/actions/runs/46471262367) on tag
push, as a GitHub **pre-release** (`releases/latest` still resolves
`v0.3.0`). It is the first signed CHV release. The tarball and all eight
package digests were re-verified by downloading the release assets and running
`sha256sum -c`; `SHA256SUMS.sig` and the tarball sidecar signature verify
against the CHV release key; the tag object verifies locally and on GitHub.

| Artifact | Digest / identity |
|---|---|
| rc.10 tag | annotated tag object `72e528670bcd83ce3f17a2792529b549d5af248f`, commit `2ed17803b02125c2be94ba02d0e0c4c3de0f1b48`; tag signature verified |
| rc.10 tarball | `chv-0.4.0-rc.10-linux-amd64.tar.gz` = `6a3e7156d0e104f3444901abc978a773561d87a485a0f353448666d17fae81bf` |
| rc.10 tarball sidecar | `chv-0.4.0-rc.10-linux-amd64.tar.gz.sha256` file digest `8589ae65b35bc346cfa666fa22cb285e6352d1fec9c46acf5d21eb52e5159dad` (verifies the tarball) |
| rc.10 tarball sidecar signature | `.sha256.sig` = `e52523e1b59c014f200b7d1b26b4e150945e8d61e850c77722b8176ec3685ad7`; good signature |
| rc.10 `SHA256SUMS` | `ffb3e7774f52d6b5f025ef0e466d3ae4455fc49afc693a975994d93cabc648a1` (8 package lines) |
| rc.10 `SHA256SUMS.sig` | `c1815cdfa84560f3ea72a557e32d6b658dd21015d9599140156387325faefed5`; good signature |
| rc.10 control plane deb | `2c5d7b0f680231108b4873dc53aa3db2966b0f6b375fbc7202ebb50f4a4ab8bd` |
| rc.10 monitor-agent deb | `58a13671bead11affdf198d7f0c8209102f2262756fbc515d5fa14077f541a94` |
| rc.10 node deb | `5ef56ea9aefe66066bd54bdccef4e6b6b2a216e3f79e37a2f630be9c78cf9814` |
| rc.10 chvctl deb | `d3965f483b6fc719c4e3c6752d051cc93c55b669d0d71cd44e29afbee1a65c17` |
| rc.10 control plane rpm | `8fbcc37614f74553169c5ab697a2d9c9d2deef05802b1e541a5946874c848919` |
| rc.10 monitor-agent rpm | `2704664f8dfb8536131bfa8e84726013a0b45f48b0f0d5b4d315e710893a44a3` |
| rc.10 node rpm | `52f6df351633706d3dc57bf680f86eb10a5610553fe47de143b25a54a84a1f97` |
| rc.10 chvctl rpm | `34087f48c770ac0c068e55a1bd4cfaa19778bf066bc95c2f6233de61a4cb8b57` |
| v0.3.0 tarball (upgrade start) | `chv-0.3.0-linux-amd64.tar.gz` = `45990c38f9ba0a1ca573e0c7549479464ff6a0eb763da6ecec4bf1eb376eea0d` |

SLSA v1 build provenance is present for the tarball (GitHub attestations API):
subject digest `sha256:6a3e7156d0e104f3444901abc978a773561d87a485a0f353448666d17fae81bf`,
workflow `.github/workflows/release.yml @ refs/tags/v0.4.0-rc.10`, one sigstore
bundle with transparency-log entry `4199986082` and a certificate SAN for that
workflow ref. The same attestation mechanism covers the sidecar and packages;
`SHA256SUMS` is not an attestation subject by design.

**Signing at this cut.** `require_signing=1` applied to rc.10 (repository
variable) and the `sign` job signed in the protected `rc` environment. The key
is `CHV Release Signing (v0.4.0 release key) <chv-release@kubedo.com>`,
fingerprint `0F0F 4FC4 30EE 3A2D 5D32 33A8 D5AE B88E 373E 9107`; the public
key is [`../../../../release/CHV-RELEASE-KEY.asc`](../../../../release/CHV-RELEASE-KEY.asc)
(committed to `main` after the tag as a docs-only addition, so it is not in the
rc.10 tag tree). Cosign and package-repository metadata signing are not
configured.

**Known gaps at this cut, recorded rather than glossed:**

- at this cut rc.10's exact-tag lanes (`nightly-kvm-qualification` run
  46612877066) and its §6.4 pre-window drills were still running. All
  completed later that day and passed: the real-KVM lane 6/6, the
  post-publication fresh-host lane 4/4 (container tier), and the §6.4 drills
  on `field-host-1` (see the sections above and below).
- `publish-repo` still has no repository credentials, so rc.10 is available as
  GitHub release assets only.
- The offline release-key recovery material was generated on `field-host-1`;
  the second custodian does not yet have an independent copy (disclosed in
  [`KEY_ROTATION.md`](../../../../governance/KEY_ROTATION.md)).
- The rc.10 tarball ships `bin/chvctl`, but `install.sh` in release-directory
  mode installs only the four service binaries to `/usr/bin`; `chvctl` reaches
  `/usr/bin` only through the `.deb`/`.rpm`. On a tarball install, the CLI is
  the extracted `bin/chvctl` (verified: `chvctl 0.4.0`). This is a packaging
  limitation, not a data-plane defect.

### rc.10 §6.4 pre-window drills on `field-host-1` (2026-12-01)

Run from the published CHV artifacts only: the published tarball's
`install.sh` (tarball `6a3e7156…`) for the clean and `--wipe` installs, and
the published `.deb` set for the upgrade leg. No source build or local patch
was used. Drill 01 prints `installer_sha256=e96fe281…`, the published
installer digest, for the extracted release directory that drill 03 reuses;
the tarball digest (`6a3e7156…`) is the one verified in the artifact-identity
table above and in the release-verification record, not re-hashed by the drill
script. Drill 04
verifies the rc.1 tarball against its sidecar and the rc.10 `.deb` set against
the signed `SHA256SUMS`. Two locally staged inputs are used and disclosed:
the Ubuntu Noble base image `/root/ubuntu-noble-amd64.img`, passed to the
installer with its digest `3264d65d…` via `INSTALL_CHV_BASE_IMAGE_SHA256`,
and the installer-supported local firmware override `/root/CLOUDHV.fd`
(sha256 `50e2c9c5…fdb5`), which equals the release's pinned firmware digest.
The upgrade leg starts from the published `v0.4.0-rc.1` tarball
(`94747b92…`), whose sidecar was verified and whose extracted installer is
`881817d4…`, the same old-side start as the rc.9 drill. Guest addressing is
static IPAM on this path (plan amendment 2026-12-01), so an empty dnsmasq
`.leases` file is expected and is not a failed lease. The copied logs have
bootstrap-password lines, the management address, and the host-local account
name redacted (with its uid on the same line), terminal colour escapes
stripped, and the internal hostname
replaced with the `field-host-1` label on the journald lines of `01b`/`04c`;
nothing else is altered.

This section supersedes the "guest DHCP lease" pass criterion in the rc.9
re-pin block, the 2026-11-29 addendum, and the 2026-11-06 pre-flight decision
list above.

The drill scripts are transcripts for this host, not portable tests: they
assume no Docker (so the `br-<12 hex>`/`tap-<8 hex>` cleanup is safe), CHV's
`/usr/bin/cloud-hypervisor` as the only such process, and the locally staged
paths above. 02b also hardcodes the drill-02 task ids and reservation hash.

| Drill | Result | Evidence |
|---|---|---|
| 01 seeded clean install | pass | [`artifacts/06-rc10-prewindow-drills/01-rc10-clean-install.log`](artifacts/06-rc10-prewindow-drills/01-rc10-clean-install.log), [`01-clean-install-baseline.txt`](artifacts/06-rc10-prewindow-drills/01-clean-install-baseline.txt) |
| 01b earlier drill-2 create | recorded (retention) | [`01b-drill2-earlier-attempt.txt`](artifacts/06-rc10-prewindow-drills/01b-drill2-earlier-attempt.txt) |
| 02 policy + reservation + nwd restart | pass | [`02-rc10-policy-reservation.log`](artifacts/06-rc10-prewindow-drills/02-rc10-policy-reservation.log), [`02-policy-reservation-final.txt`](artifacts/06-rc10-prewindow-drills/02-policy-reservation-final.txt), [`02b-post-update-settle.log`](artifacts/06-rc10-prewindow-drills/02b-post-update-settle.log) |
| 03 two consecutive `--wipe` installs | pass | [`03-rc10-double-wipe.log`](artifacts/06-rc10-prewindow-drills/03-rc10-double-wipe.log), [`03-double-wipe-snapshots.txt`](artifacts/06-rc10-prewindow-drills/03-double-wipe-snapshots.txt) |
| 04 published-package upgrade (rc.1 → rc.10) | pass | [`04-rc10-upgrade-drill.log`](artifacts/06-rc10-prewindow-drills/04-rc10-upgrade-drill.log), [`04-before-upgrade-snapshot.txt`](artifacts/06-rc10-prewindow-drills/04-before-upgrade-snapshot.txt), [`04b-post-upgrade-datapath.log`](artifacts/06-rc10-prewindow-drills/04b-post-upgrade-datapath.log) |
| 04c drill-4 timeline reconciliation | reference | [`04c-timeline-reconciliation.txt`](artifacts/06-rc10-prewindow-drills/04c-timeline-reconciliation.txt) |
| 05 delete-retention appendix | recorded | [`05-rc10-delete-retention.log`](artifacts/06-rc10-prewindow-drills/05-rc10-delete-retention.log) |

**01 — seeded clean install.** `install.sh --wipe` exited 0; the installer's
post-attach single-owner gate passed (`Verified exactly one owner of the
default gateway 10.200.0.1 (br-842af0ce8c4e)`); the node reached
`TenantReady`; the bootstrap password was rotated and re-login succeeded; the
documented explicit `vms/mutate start` was accepted; the guest serial console
showed `login:` after 23 s at `10.200.0.9`; the seed `network-config` carries
`dhcp4: false` plus that static address; the matching `MAC,IP` reservation is
persisted under `/var/lib/chv/nwd/dhcp/`; schema version 71.

**02 — policy, reservation, restart.** A second VM was created and explicitly
started (`10.200.0.219`, console `login:` after 25 s). The hosts file then
carried three lines: VM1, VM2, and the reservation of an earlier
`field-rc10-vm2` create (`f8d4bcee…`, MAC `02:1a:0b:14:dc:40` =
`10.200.0.236`) that was deleted at 09:23:29Z, before the recorded run. That
earlier create is also the third VM row in drill 03's pre-run snapshot; it is
the same M2.5 retention (tombstone row plus reservation) seen again in drill
05, not a duplicate live VM. See
[`01b-drill2-earlier-attempt.txt`](artifacts/06-rc10-prewindow-drills/01b-drill2-earlier-attempt.txt).
Before the policy
change the host's ICMP to the guest was 0/3 and the `chv-<net>` table had no
ICMP accept rule; `POST /v1/networks/update` applied in 3 s and the same
check then passed 3/3. The guest→guest marker probe in VM2's console matched
after 8 s (`guest_marker_after=8s`). After an `nwd` restart: socket back in 2 s, gateway back in 1 s,
exactly one gateway owner, the reservation file byte-identical
(`9dc70db0…`), VMM PIDs unchanged, and the policy still in place. A
post-restart policy update was accepted and `Succeeded` (the B9 contract);
the follow-up 02b sample after it settled shows both update tasks
`Succeeded`, the ICMP accept rules present, 3/3 host→guest ICMP, and the same
reservation hash.

**03 — two consecutive `--wipe` installs.** Both runs exited 0 from the
published tarball; each created a fresh network id, VM, bridge, nft table,
netns and reservation, and reported exactly one gateway owner; the node
returned to `TenantReady`. After run 2, none of run 1's bridge, nft table,
netns, VM directory or VMM remained (`run1_*_left=0`), and the surviving
install had one owner. The seeded VM is defined without being booted, and its
static-IPAM seed plus reservation are recorded instead of a DHCP lease.

**04 — published-package upgrade survival.** The published rc.1 tarball was
digest-verified against the published sidecar and its extracted installer
against the tarball before touching the host, and the rc.10 `.deb` set against
the signed `SHA256SUMS`.
The required old-side order was followed: clean rc.1 install (`NO_SEED`,
`NO_BRIDGE`), **one control-plane restart before any identifiable write**
(`users=1 images=0 networks=0 vms=0` after it, the rc.1 WAL-unlink boundary),
then the disclosed `/dev/net/tun` unit allowance and a joint four-unit
restart. Writes: admin rotation, operator account, image, network, VM and the
documented explicit start (console `login:` after 19 s). `dpkg -i` of the
published rc.10 package set succeeded (`0.4.0~rc.10`, binaries commit
`2ed17803`), the rc.1 `/etc` unit shadows were reverted to `/usr/lib`, and
the packaged agent unit carries `DeviceAllow=/dev/net/tun rw` and
`/dev/kvm rw`. After the documented joint restart: `TenantReady` in 1 s, both
accounts log in, node id, schema (71) and VMM PID (`329925`) unchanged, the
serial console preserved (`72831` bytes immediately after the joint restart;
the log's `console_grew=yes` is the script's `-ge`/not-shrunk check) and at
`72913` bytes after the second restart, the standalone `br-` gateway with
exactly one owner, `/etc/chv` config and certificate hashes unchanged, the
dnsmasq lease file on the writable `/run/chv/nwd` path, the post-upgrade
policy applied in 3 s, and a second control-plane restart preserved schema,
rows, VMM PID and the console. 04b confirms 3/3 host→guest ICMP through the
upgraded policy, and that a VM created after the upgrade gets a `/var/lib`
reservation that survives an `nwd`-only restart byte-identically (one owner,
ping still OK, policy intact). `04c` places the run on the host clock: the
pre-upgrade snapshot was written at 09:31:10.38Z, the rc.10 packages installed
09:31:10–11Z, the joint restart ran 09:31:13–14Z, the policy applied at
09:31:16.37Z, the second control-plane restart started at 09:31:17.06Z, and
the log's last write was 09:31:18.09Z; no clock step is recorded. This makes
the log's 7.7 s post-snapshot window auditable rather than inferred.

**Disclosed upgrade gap (pre-existing, not rc.10).** The rc.1-era VM's
reservation was written by rc.1 under `/run/chv/nwd` and is not migrated into
rc.10's persistent `/var/lib/chv/nwd/dhcp`; the VM itself is unaffected
because its NIC has static IPAM data (`02:28:8e:76:03:e9` = `10.200.0.105`)
and it stays reachable after the upgrade and after the nwd restart. This is
the already-disclosed one-time `/run` reservation migration gap (rc.7-era
wording in [#738](https://github.com/o3kio/chv/issues/738)), restated for the
rc.1 → rc.10 path; no rc.10 regression is claimed or observed.

**05 — delete-retention appendix.** With the upgraded deployment live, a new
VM was created (reservation written in 7 s), then deleted through the
documented action. The delete task `DeleteVm-…` reached `Succeeded` in 3 s
and the VMM process was gone, but the observable state afterwards is the
disclosed M2.5 retention: `vms/get` returns HTTP 200 with power state
`Deleted`, the `vms` row remains with `desired_power_state=Deleted`, the
`volume_desired_state` row remains attached to the VM, the VM directory and
its 3.76 GB disk image remain, and the `MAC,IP` reservation stays in
`dnsmasq-<net>.hosts`. The task/operation result is the truthful delete
signal, as disclosed in §6.9. At that moment the `/var/lib` hosts file held
only the drill-05 probe's line: the retained rc.1 VM has no `/var/lib`
reservation (the migration gap above) and the post-upgrade VM did not exist
yet; after 04b, both the probe's and that VM's lines are present.

Drill 03's `--wipe` residue checks are the cleanup evidence: a `--wipe`
install removes the whole state directory. Drill 04's `rm -rf /var/lib/chv …`
is the drill's own manual reset before installing the old rc.1 tree, not a
documented product cleanup path, and is not cited as one. Network delete was
not exercised in this drill set; the transcript's closing `cleanup_note` line
states the script's expected cleanup path, and only the `--wipe` path is
evidenced here. This is not residue that survives documented cleanup; it is
the accepted retention itself, now captured with reproduction evidence.

### rc.10 exact-tag lanes (2026-12-01)

`nightly-kvm-qualification` run
[`46612877066`](https://github.com/o3kio/chv/actions/runs/46612877066) was
dispatched on ref `v0.4.0-rc.10` and ran on the literal tag commit
`2ed17803` from 09:04:29Z to 09:51:44Z on 2026-12-01. The preflight staged the
candidate binaries from `2ed17803` (pass), recorded the Cloud Hypervisor
digest, and passed the firmware and guest-image checks; the sequence then
passed all six scenarios:

| Scenario | Result | Duration (s) |
|---|---|---|
| m4.3 lifecycle | pass | 451 |
| m4.4 network | pass | 385 |
| m4.5 storage | pass | 617 |
| m4.6 migration | pass | 161 |
| m4.7 faults | pass | 367 |
| m4.8 perf/soak | pass | 777 |

The run's own `summary.md` and `results.tsv` are committed as
[`artifacts/07-rc10-tag-lane/summary.md`](artifacts/07-rc10-tag-lane/summary.md)
and
[`artifacts/07-rc10-tag-lane/results.tsv`](artifacts/07-rc10-tag-lane/results.tsv).
The job's qualification-artifact and required-results-marker uploads
succeeded.

This matters because rc.9's literal-tag full lane could not pass m4.4 when
m4.3 ran first: the durable nwd journal survived the tag harness's teardown
and was replayed. On rc.10 the same literal-tag ordering passed m4.3 → m4.4
in one run. The reason is in the tag's harness, not the product: rc.10's
`scripts/integration/qual/` removes the nwd journals each deployment created
at teardown and refuses to start a deployment over non-empty durable state,
and every scenario log in this run asserts
`teardown: no new nwd journal entries remain`. The lane checked out the tag
ref itself, so no separate harness branch or drift is involved.

This is the exact-tag real-KVM lane, not field-window evidence. The
post-publication `fresh-host-qualification` lane also ran on ref
`v0.4.0-rc.10` and passed all four legs on candidate `2ed17803` between
10:01:34Z and 10:10:40Z on 2026-12-01
([run 46622413438](https://github.com/o3kio/chv/actions/runs/46622413438)):
install-tarball in 70 s, install-packages in 12 s, upgrade from `v0.3.0` in
92 s, and the published quick installer in 33 s. The tarball, package and
upgrade legs build the candidate from the tag (`candidate-digests.txt` records
those lane-built digests, which differ from the published rc.10 asset
digests); the quick-install leg exercises the published release's installer
(`0.4.0-rc.10`). Its `summary.md`,
`results.tsv` and `candidate-digests.txt` are committed under
[`artifacts/08-rc10-fresh-host-lane/`](artifacts/08-rc10-fresh-host-lane/).
That lane is container-tier by design (debootstrap + systemd-nspawn, shared
host kernel and network namespace, no `/dev/kvm`) and executes no VMs; VM
execution is the real-KVM lane above. Neither lane is field-window evidence.

### Prior artifact: rc.9 (disqualified 2026-11-30; published, not rewritten)

The rc.9 artifact is disqualified as the stable base by its own clean-install
drill (see the 2026-11-30 addendum above). Its identity and the unsigned
status recorded below are historical and remain valid for rc.9.

Published from the `Release` workflow run
[`46386874385`](https://github.com/o3kio/chv/actions/runs/46386874385) on tag
push, as a GitHub **pre-release** (`releases/latest` still resolves
`v0.3.0`). The tarball sidecar and all eight package digests were
re-verified by downloading the release assets and running `sha256sum -c`;
the tag object verifies on GitHub.

| Artifact | Digest / identity |
|---|---|
| rc.9 tag | annotated tag object `edfb0f5bf67f323d257d70d930f5a5a8417376e0`, commit `3fc61d751b1ac8b283ad0a0727468b2bdd6ce59e`; tag signature verified |
| rc.9 tarball | `chv-0.4.0-rc.9-linux-amd64.tar.gz` = `4803e9811c5db2a5d6512cdf8553365e601cfcd4a09e6eeb77b6d5b5aeb8f829` |
| rc.9 tarball sidecar | `chv-0.4.0-rc.9-linux-amd64.tar.gz.sha256` = `c1fea926ecfd009f513fb5182788b2fa6742d5a2b44c25e423d6547c391ff2b6` (verifies the tarball) |
| rc.9 `SHA256SUMS` | `4b3d255daf059fd64b86080e7a5c77d14d0d20a87567d0ebf56ff309c2d30d69` (8 package lines) |
| rc.9 control plane deb | `3b35796a6da18f152f2a16f33eedfd614dcdb530fa845386e003f18349b5c883` |
| rc.9 monitor-agent deb | `9a02e7c6242595fb924eacbfda26c28f680ff8cf0373afc0fde9456ae4dcc2e4` |
| rc.9 node deb | `a81d51631c1cdac209a34f28f617de5e2359ca19f510a683eeca2b88eae95621` |
| rc.9 chvctl deb | `4e8651c091281f7655584edb56c249a126d1e03c8502f5a98e15a82da72284c2` |
| rc.9 control plane rpm | `a9e615c704c750004773cfc0f4d70065c7ddf978ab5913de48a31624d6498671` |
| rc.9 monitor-agent rpm | `90160692515b16e0d63bdd9fa037126c1a1b0233938995cfac5632753aa60530` |
| rc.9 node rpm | `840c8dd43c667d553f3b7bc4b302826fa04e645b08fa82800fd10c5d4c8a0ade` |
| rc.9 chvctl rpm | `122b7e8601a6ec7ccdcf60145db727a0f71c40fa91f91899d8013881b8136caf` |
| v0.3.0 tarball (upgrade start) | `chv-0.3.0-linux-amd64.tar.gz` = `45990c38f9ba0a1ca573e0c7549479464ff6a0eb763da6ecec4bf1eb376eea0d` |

SLSA build provenance is present for the tarball, its sidecar, and all eight
packages (`repos/o3kio/chv/attestations/sha256:<digest>` returns one sigstore
bundle per artifact; `SHA256SUMS` is not an attestation subject by design).

**Known gaps at this cut, recorded rather than glossed:**

- **The artifact is unsigned.** The `sign` job logged `SIGNING NOT CONFIGURED`
  because no `CHV_RELEASE_GPG_KEY` / `CHV_RELEASE_COSIGN_KEY` secret set is
  configured, so no `.sig` / `.cosign.sig` assets are published. Field-plan
  decision D6 is therefore still open: configure a signing key and confirm the
  `sign` job produces and publishes signatures **before** the stable tag. The
  release-engineering gate on `main` now computes `require_signing=1` for
  stable tags and independently verifies the signature assets before creating
  a Release; the `v0.4.0` tag descends from rc.9, so its tree keeps the rc.9
  `release.yml` and is held fail-closed by the repository variable
  `CHV_REQUIRE_SIGNING=1` (set 2026-11-30). An unsigned stable cannot publish
  silently; the remaining work is key provisioning and proof on a signed run
  ([#786](https://github.com/o3kio/chv/issues/786)). This was rc.9's state at
  its cut; D6 was met later by rc.10 (see the 2026-12-01 addendum above).
- **No package repository upload.** `publish-repo` ran in dry-run mode
  (no repository credentials), so rc.9 is available as GitHub release assets
  only.
- **Fresh-host and real-KVM lanes have run on this artifact; field drills
  have not.** [46391384862](https://github.com/o3kio/chv/actions/runs/46391384862)
  passed all four fresh-host legs (tarball install, package install, `v0.3.0`
  upgrade, published quick installer) in the container tier — see
  [`../../v0.4.0-rc9/fresh-host-qualification.md`](../../v0.4.0-rc9/fresh-host-qualification.md).
  The real-KVM full lane is **green on the rc.9 product tree**:
  [46438537855](https://github.com/o3kio/chv/actions/runs/46438537855) passed
  all six scenarios (including m4.4) on the final harness revision
  (byte-identical to the #788 merge) cut from the tag;
  [46403218536](https://github.com/o3kio/chv/actions/runs/46403218536) also
  passed 6/6 on the initial revision. The product tree is byte-identical to
  `v0.4.0-rc.9`. `m4.4` also passes on
  the **literal** tag when run without m4.3 before it:
  [46432615523](https://github.com/o3kio/chv/actions/runs/46432615523)
  (386 s, exactly one route, network delete cleaned host state). A literal-tag
  *full* lane cannot pass m4.4 because m4.3's own durable nwd journal survives
  the tag harness's teardown and m4.4 replays it
  ([46413253146](https://github.com/o3kio/chv/actions/runs/46413253146), 2
  routes); the earlier
  [46392935101](https://github.com/o3kio/chv/actions/runs/46392935101) failed
  the same way with 30 accumulated routes. Neither is a product regression;
  see [`../../v0.4.0-rc9/real-kvm-full-lane.md`](../../v0.4.0-rc9/real-kvm-full-lane.md).
  The §6.4 pre-window drills on `field-host-1` have not completed, so no field
  evidence is claimed (see
  [`../../../../plans/2026-11-05-v0.4.0-field-qualification.md`](../../../../plans/2026-11-05-v0.4.0-field-qualification.md)).

### Prior artifact: rc.8 (superseded 2026-11-30)

Published from the `Release` workflow run
[`42282459311`](https://github.com/o3kio/chv/actions/runs/42282459311) on tag
push. The tarball sidecar and all eight package digests were re-verified by
downloading the release assets and running `sha256sum -c`; the tag and merge
commit both verify on GitHub.

| Artifact | Digest / identity |
|---|---|
| rc.8 tag | annotated tag object `0a6639da5202ad73d0f68249a431d774c4b1b5a4`, commit `6cf634a7ba9fbcc0d70a4b9116c18482b0a25892`; tag signature verified |
| rc.8 tarball | `chv-0.4.0-rc.8-linux-amd64.tar.gz` = `c7d27f7ed9e41a8ce99d1bcbc4b8595b4dbce5d4af60a350f78d33e97b4d576f` |
| rc.8 tarball sidecar | `chv-0.4.0-rc.8-linux-amd64.tar.gz.sha256` = `cb0ee3d7fb3e6b47bf613bf4756df2accb36f2827237b18b24b5899bd56cc120` (verifies the tarball) |
| rc.8 `SHA256SUMS` | `01da7d03173dfccd6feb6b0b208c2188b21df609cc5f2eed20a62a11e07d6aa8` (8 package lines) |
| rc.8 control plane deb | `73afc3676979a63a9bb14782b2ec0478784e6b68f72e85845e2e40c51ed898e5` |
| rc.8 monitor-agent deb | `2ed2b201463bb4cd3f3e04a9132af2b2755fd8e06fefe46918f20140f2a96d6b` |
| rc.8 node deb | `77bf75b589d89cc056ed639e35babb9e7388558fe1530caf587c70120ba3fdc3` |
| rc.8 chvctl deb | `cab4de41b085af9e3b4f1dfbf444f0ca21b945bb360695e8001bdbf971ef96f4` |
| rc.8 control plane rpm | `b5602552836f79c6695168573b42823e88344cea65cee525ca2aaeb0aa0ebf90` |
| rc.8 monitor-agent rpm | `820f0f6ee563aab9e27146f38ee4157a338d1b47b19b43e0690301cd176b1fef` |
| rc.8 node rpm | `0df75bda17ad9cd0ff0bbc4964e00c7edc91638513c208865363506986b37378` |
| rc.8 chvctl rpm | `7532cc17537beb8994127ac3889e83f04eec3a79d3365f6d3a056a15a2938c59` |
| v0.3.0 tarball (upgrade start) | `chv-0.3.0-linux-amd64.tar.gz` = `45990c38f9ba0a1ca573e0c7549479464ff6a0eb763da6ecec4bf1eb376eea0d` |

SLSA build provenance: GitHub attestations are present for the tarball, its
sidecar, and all eight packages (`repos/o3kio/chv/attestations/sha256:<digest>`
returns one sigstore bundle per artifact). `scripts/install.sh`
`fallback_version` remains `0.3.0` through the RC window.

### Prior artifact: rc.7 (disqualified, historical)

> rc.7 was published on 2026-11-06 and verified, then disqualified by its own
> pre-window drill (B8/B9). Its tag and assets are not rewritten; the identity
> below is retained as history, not as the target.

| Artifact | Digest / identity |
|---|---|
| rc.7 tag | annotated tag object `e0da45d70e58f64f8d0e60b0ac76298974edffe8`, commit `1b8f68f17378d135cb0bbd72f46932e4e7240199` |
| rc.7 tarball | `chv-0.4.0-rc.7-linux-amd64.tar.gz` = `604e05396bbed7d76f79f360e00716b1781d3b22204db8fddc050a5556aef8be` |
| rc.7 tarball sidecar | `chv-0.4.0-rc.7-linux-amd64.tar.gz.sha256` = `a4068218ef282471c1ff72c779225e2dfbf1e7cbe64855beaa16dd45f75c258b` |
| rc.7 `SHA256SUMS` | `f376e8556128e5a565644f5416e1588cc676ec9f5e9e02a733ba8931fee78650` (8 package lines) |
| rc.7 control plane deb | `ef06066b75ed238e025111f4619556d170107e3a8aa409e785b7d7b097e4d76b` |
| rc.7 monitor-agent deb | `5cc4d3d1f09c3a36836c57364882f0ad8b4590564990b734a213a7293bf31fa4` |
| rc.7 node deb | `ae2b3ff8e4ea5fbafcb5738345d36c90e03d4cb799eea4e57a344bad149c5a01` |
| rc.7 chvctl deb | `b7eed655ede08f0d5de545ed1c99c28dd28996a3eb171b5ef0d97805318966c5` |
| rc.7 control plane rpm | `53ea487374dde4ffa166308a4acd44cdcff0ea138f731f4244d82166a30cc633` |
| rc.7 monitor-agent rpm | `558921c9d22ea4412c14466720318f4f261b8fcd0ab6e5cc87098b626b52facf` |
| rc.7 node rpm | `62a202d8f9f32a8ecb3a04788b9d5dbe9a311837ea8303f108256209321abd18` |
| rc.7 chvctl rpm | `0e3271f4324a6a63f2aeb02027c013ccf920b5e65d2258df04899528c35e0ab3` |
| v0.3.0 tarball (upgrade start) | `chv-0.3.0-linux-amd64.tar.gz` = `45990c38f9ba0a1ca573e0c7549479464ff6a0eb763da6ecec4bf1eb376eea0d` |

Published release: <https://github.com/o3kio/chv/releases/tag/v0.4.0-rc.7>.
The tarball was downloaded from the published release, its sidecar verified
(`sha256sum -c` OK), and the extracted binaries report
`0.4.0 (commit 1b8f68f, build 2026-11-06, channel stable)`. The package
version is `0.4.0~rc.7` and the published asset version is `0.4.0.rc.7`.
The node row reports the base `0.4.0`, so rc.7 is discriminated by the
package version and the commit banner, not by the node row.

### Build provenance (rc.7, historical)

The release workflow
([42253715143](https://github.com/o3kio/chv/actions/runs/42253715143))
generated a SLSA v1 build-provenance attestation with
`actions/attest-build-provenance`. It was verified through the GitHub
attestation REST API (the installed `gh` has no `attestation` subcommand):
one attestation covers all ten uploaded subjects, the DSSE statement names
`.github/workflows/release.yml @ refs/tags/v0.4.0-rc.7`, the resolved
dependency is commit `1b8f68f17378d135cb0bbd72f46932e4e7240199`, and every
local asset digest matches its attested subject digest. Raw verification is
recorded in
[`artifacts/04-rc7-provenance.txt`](artifacts/04-rc7-provenance.txt).

### Prior artifact: rc.6 (disqualified, historical)

| Artifact | Digest / identity |
|---|---|
| rc.6 tag | annotated tag object `70a362a33cab10ae331eb602d0d34e3cf5eaba41`, commit `df86e53935b8d2ccacc1908ffa5e4b9c472911b7` |
| rc.6 tarball | `chv-0.4.0-rc.6-linux-amd64.tar.gz` = `fa999d64d43e0cfb018b9c9b41edbf35888ce5181680584f201bb9fd403e4906` |
| rc.6 tarball sidecar | `chv-0.4.0-rc.6-linux-amd64.tar.gz.sha256` = `dd17c27ab2cac8f16296e4d4dfb9bb1191cf4b71a4d3cb3c41c19481b6572cfe` |
| rc.6 `SHA256SUMS` | `c5e74b201742bf5caa8d99e03a1307697b5cd1dea15c106210275094ea12985c` (8 package lines) |
| rc.6 control plane deb | `854caf395f1f405c288de5bdc40464da20d8d033ed68cf6aad5388131099db7f` |
| rc.6 monitor-agent deb | `bc3818b283dd94008a51130d2f9e45c8e42a884d362678d7ec1ea0cb69f8216b` |
| rc.6 node deb | `c676460080a51ffa3e46dbad3a8c47a306410e1ef08986a447df8d0aaf7e349a` |
| rc.6 chvctl deb | `0ff97a53fbcc01a81cd32640edc1cbcf5079faf6b02e636e6deaaa739f99435c` |
| rc.6 control plane rpm | `3e4379c15c9a0fbde48a6aa5c66fd85343f1c36e96d9b5b8d5e9ea3fbe91f65a` |
| rc.6 monitor-agent rpm | `3616b6931e741b9243f145b6b36a78f4bd5d0fe3b5a7e6bc0c3365db7e80c677` |
| rc.6 node rpm | `14ca55a4bcf5ac697f5ac608f7287a72f4048c2836dad0ffaa59f5450a69b425` |
| rc.6 chvctl rpm | `e25ffed37e04910c916e3ccead0ab9458ea0a542e61a87eff0495679dc93f3c0` |
| v0.3.0 tarball (upgrade start) | `chv-0.3.0-linux-amd64.tar.gz` = `45990c38f9ba0a1ca573e0c7549479464ff6a0eb763da6ecec4bf1eb376eea0d` |

The rc.6 tarball sidecar and all eight `.deb`/`.rpm` assets were verified
against the published `SHA256SUMS`. The extracted binaries report
`0.4.0 (commit df86e53, build 2026-11-06, channel stable)`; the package
version is `0.4.0~rc.6` and the published asset version is `0.4.0.rc.6`.
The node row reports the base `0.4.0`, so rc.6 is discriminated by the
package version and the commit banner, not by the node row.

### Build provenance (rc.6, historical)

The release workflow
([42228721214](https://github.com/o3kio/chv/actions/runs/42228721214))
generated a SLSA v1 build-provenance attestation with
`actions/attest-build-provenance`. It was verified through the GitHub
attestation REST API (the installed `gh` has no `attestation` subcommand):
one attestation covers all ten uploaded subjects, the DSSE statement names
`.github/workflows/release.yml @ refs/tags/v0.4.0-rc.6`, the resolved
dependency is commit `df86e53935b8d2ccacc1908ffa5e4b9c472911b7`, and every
local asset digest matches its attested subject digest. The transcript is in
[`artifacts/02-rc6-provenance.txt`](artifacts/02-rc6-provenance.txt).

## Pre-flight decisions

- The host is recorded as a virtualized KVM cloud VM, never as bare metal.
- The upgrade drill starts from the published `v0.3.0` tarball. The old
  installer carries the WAL-unlink defect, so the old control plane is
  restarted once **before** any identifiable-state writes.
- The **published rc.8** artifacts are the approved target for the clean
  install and the window. No source builds, local patches, or unreleased
  artifacts are used. The digests in the target table must be filled from the
  published release before the window.
- The field window starts only after publication, the `v0.3.0` → rc.8 (or
  `rc.7` → rc.8) drill restarting `chv-nwd` before/with `chv-agent`, the
  uninstall/purge drill, the clean rc.8 install, a documented start with a
  guest DHCP lease and `login:` console, a policy change plus nwd restart
  with the reservation surviving, and **two consecutive `--wipe` installs
  reaching `TenantReady`** succeed.
- The rc.6 clean install and the rc.7 pre-window upgrade/restart drill are
  historical pre-window evidence for the blocker investigations only. They
  cannot qualify rc.8.
- The M2.5 delete-retention residual is disclosed above and in field plan
  §4 and §6.9; it is not a blocker and not a new rc.6/rc.7/rc.8 finding.
