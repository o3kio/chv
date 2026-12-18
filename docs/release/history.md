# CHV Release History

> **Historical record.** This page holds the per-release-candidate history and
> support-matrix record moved out of
> [`DEPLOYMENT-ARCHITECTURE.md`](../DEPLOYMENT-ARCHITECTURE.md) §7 and §9 so
> that the supported-envelope table stays short. It is not current capability
> or qualification truth. The machine-readable source is
> [`status.yaml`](status.yaml), rendered and checked into the status consumer
> docs; the current evidence narrative is
> [`current-status.md`](current-status.md). On a frozen `release/0.4` checkout,
> those files are intentionally tag-tree snapshots and are not retargeted after
> publication; use the
> [current status on `main`](https://github.com/o3kio/chv/blob/main/docs/release/current-status.md)
> for the current cross-RC publication and qualification state.

## Support-matrix record

- The current artifact-specific matrix is the
  [v0.4.0-rc.23 support matrix](v0.4.0-rc.23-support-matrix.md). It covers
  the tagged `v0.4.0-rc.23` artifact only and is **not a qualification**:
  publication and artifact verification succeeded, the exact-tag real-KVM
  6/6 (run 50303508733) and fresh-host 4/4 (run 50313279730) lanes passed, and
  a clean install on 2026-12-18 opened its Stage C window (day 1 recorded; the
  window is open, not complete).
- The [v0.4.0-rc.22 support matrix](v0.4.0-rc.22-support-matrix.md) is now a
  historical record for the non-qualifying rc.22 artifact. Its exact-tag
  real-KVM lane failed overall (3/6 scenarios passed), fresh-host was withheld,
  and no Stage C window opened.
- The [v0.4.0-rc.21 support matrix](v0.4.0-rc.21-support-matrix.md) is a
  historical record for the blocked rc.21 artifact.
- There is **no `v0.4.0-rc.19` or `v0.4.0-rc.20` support matrix**. `v0.4.0-rc.20`
  is published but blocked and unqualified: its Core-managed agent cannot
  start after per-node credential enrollment, so its tag cannot supply
  exact-tag evidence. `v0.4.0-rc.21` is a published successor, but its tag
  omits #1096/#1095 and retains the same blocker; exact-tag KVM failed 6/6.
  `v0.4.0-rc.22` carried those fixes and was artifact-verified, but its
  exact-tag real-KVM lane failed and the candidate is non-qualifying.
  `v0.4.0-rc.23` is the published successor carrying #1104 and the #1100
  qualification-harness corrections via #1105; its exact-tag lanes passed on
  its immutable tag, and its clean install opened the Stage C window on
  2026-12-18 (day 1 recorded; the window is open, not complete).
- The historical [v0.4.0-rc.8 support matrix](v0.4.0-rc.8-support-matrix.md)
  remains the record for the rc.8 artifact.
- Stable `v0.4.0` is not tagged, and no current candidate is qualified.

## Stage C window history

The full per-candidate Stage C record (moved out of the current-status
at-a-glance table so current state and history stay separate):

rc.12: opened 2026-12-03T12:16:44Z; **closed 2026-12-04 without qualification**. rc.13–rc.16: published 2026-12-05…12-07; **each superseded before any clean install or field day**. rc.17: opened 2026-12-08 with its clean install; **superseded 2026-12-12 without a completed window**. rc.18: opened 2026-12-12 with the clean install; **superseded 2026-12-14 before window completion**. rc.19: opened 2026-12-14T15:54:49Z; **invalidated 2026-12-14** by the first Phase 1 product merge (recorded 2026-12-15), before any completed window. rc.20: published 2026-12-17 but **blocked and unqualified** by the Core-managed agent startup defect after per-node credential enrollment; its tag is immutable and was never moved, and no Stage C window opened on it. rc.21: published 2026-12-17 as the successor but **blocked and unqualified** because its tag omits #1096/#1095 and retains the #1054 startup blocker; exact-tag real-KVM **failed 6/6**, fresh-host was **not run**, and **Stage C is not open**. No window may open on rc.21. rc.22: published `2026-12-17T16:57:58Z` as the corrected candidate carrying #1096/#1095 and the #1098 harness fix; artifact verification succeeded, but exact-tag real-KVM run 50099726769 **failed overall (3/6 passed)** with m4.5/m4.6/m4.7 failed, fresh-host was **withheld**, and **Stage C is not open**. No window may open on rc.22. rc.23: published `2026-12-18T00:12:11Z` carrying #1104 and the #1100 qualification-harness corrections via #1105; artifact verification succeeded, and exact-tag real-KVM 6/6 (run 50303508733) and fresh-host 4/4 (run 50313279730) both passed on the immutable tag. A clean install of the published rc.23 artifact on the nested-KVM test host `dev` began at `2026-12-18T15:00:19Z` (completion banner at `15:00:53Z`) and **opened the Stage C window**; day 1 is recorded ([day-1 record](../evidence/production-readiness/v0.4.0-rc23/clean-install-day1.md)). The 21–30 day window is open, not complete; rc.23 remains unqualified until it completes.

## Per-RC qualification history

The following is the historical qualification/lane narrative from the old §7
`Qualification status` row and pending paragraph.

The full real-KVM lane (m4.3–m4.8) is green on **run 41938443045** (`e82d49a1`) and on the `v0.4.0-rc.1` lineage (`c25360a8`) in **Stage A run 42055268623** for m4.3–m4.7. Stage A's m4.8 leg failed only the pre-#702 metric-cardinality baseline (the registry families materialize on first use); the harness verdict was corrected and the **rc.2 lane [42067288852](https://github.com/o3kio/chv/actions/runs/42067288852)** is green on the rc.2 product+harness tree (`c1effc71`; the tag adds docs only). rc.3, rc.4, and rc.5 change no runtime code, so that lane remains the runtime evidence for the pre-rc.6 runtime; the installer fixes (#722/#725/#727) are covered by the fresh-host lane instead. **rc.6 changes the agent runtime, the packaged agent unit, and the removal scripts (#732), so the rc.2 lane does not cover the rc.6 restart/drain or removal paths.** Those paths are covered by unit/runtime tests, packaging tests, and a pre-publication field-host drill; no rc.6 real-KVM lane has run. **rc.6 is disqualified by its own clean install** (B1–B5, B7 in the [blocker report](../evidence/production-readiness/v0.4.0/field-qualification/01-rc6-blockers.md)); **rc.7 changes the agent unit, the boot-verdict path, the nwd dnsmasq spawn paths, three installer paths, and local-mode version reporting**, so no existing lane covers rc.7 either. rc.7's deltas are covered by targeted Rust tests, packaging contract tests, and the rc.6 pre-window mechanism probes; no rc.7 real-KVM lane or post-publication lane has run at tag time. **rc.7 is disqualified by its own pre-window upgrade drill on `field-host-1`** (B8/B9 — see the [rc.8 release notes](v0.4.0-rc.8-release-notes.md)). **rc.8 changes the nwd sandbox capabilities, the durable nwd topology/policy/DHCP journals, the `--wipe` durable-state cleanup, and persistent DHCP reservations**, so the rc.2 lane and the rc.6/rc.7 mechanism probes do not cover the rc.8 runtime. rc.8's deltas are covered by targeted Rust tests, packaging contract tests (22/22), and the pre-window drill evidence that reproduced B8/B9; **no rc.8 real-KVM lane or post-publication lane has run**, and neither is claimed. `main` has since advanced past rc.8 with product changes (#706 outbox adoption, #776 fixes, the Tailwind 3→4 move and dependency majors), so **`v0.4.0-rc.9` was cut from `main` on 2026-11-30** as the stable base. Its post-publication fresh-host lane passed ([46391384862](https://github.com/o3kio/chv/actions/runs/46391384862)) and the real-KVM full lane passed on the byte-identical product tree ([46438537855](https://github.com/o3kio/chv/actions/runs/46438537855), final harness); `m4.4` also passes on the literal tag when run alone ([46432615523](https://github.com/o3kio/chv/actions/runs/46432615523)). A literal-tag *full* lane fails m4.4 because m4.3's durable nwd journal survives the tag harness's teardown and is replayed — rc.9 introduced those journals, so this is a harness ordering defect, not a product result. **The §6.4 pre-window drill disqualified rc.9:** its upgrade leg passed, but the clean-install leg exited 1 because the single-owner gateway gate ran before the installer's VM attach could materialize the seeded network. `v0.4.0-rc.10` fixes that ordering and the silent seeding skips; it was qualified as an artifact (its §6.4 pre-window drills passed on `field-host-1` on 2026-12-01, [field profile](../evidence/production-readiness/v0.4.0/field-qualification/00-profile-and-host.md#rc10-64-pre-window-drills-on-field-host-1-2026-12-01), its exact-tag real-KVM lane passed 6/6 on the literal tag ([run 46612877066](https://github.com/o3kio/chv/actions/runs/46612877066)), and its post-publication fresh-host lane passed 4/4 ([run 46622413438](https://github.com/o3kio/chv/actions/runs/46622413438), container tier)), but **its Stage C 21–30 day field window, opened 2026-12-01 with a clean rc.10 install and a day-1 baseline, was terminated on 2026-12-02** by a lifecycle state divergence that does not self-heal ([#798](https://github.com/o3kio/chv/issues/798)); see [01-deployment.md](../evidence/production-readiness/v0.4.0/field-qualification/01-deployment.md). rc.10 is not the stable base; `v0.4.0-rc.11` carried the fix and reopened the window on 2026-12-02, but its Stage C window was superseded before completion because `pin-project-lite 0.2.18` was yanked and `v0.4.0` cannot pass its release preflight on rc.11's lockfile ([#803](https://github.com/o3kio/chv/issues/803)). `v0.4.0-rc.12` carries the one-line lockfile fix (0.2.19), was published on 2026-12-03, passed its exact-tag real-KVM lane 6/6 on the literal tag ([run 47094630524](https://github.com/o3kio/chv/actions/runs/47094630524)) and its post-publication fresh-host lane 4/4 ([run 47094636952](https://github.com/o3kio/chv/actions/runs/47094636952), container tier), and opened its Stage C window with a clean install at 2026-12-03T12:16:44Z; day 1 completed, then the window closed on 2026-12-04 when #815/#816 landed on `main`. rc.12 is not qualified, a new `v0.4.0-rc.13` is required, and no completion result is claimed. #666's fresh-host demonstration passed on `v0.4.0-rc.1` in a clean container (run [42042149140](https://github.com/o3kio/chv/actions/runs/42042149140)), which is [CONTAINER-VERIFIED], not bare metal; #556's published quick installer passed in the same run. The rc.3 post-publication lane ([42139285660](https://github.com/o3kio/chv/actions/runs/42139285660)) is green on the tarball/package path, but its quick leg did not run the persistence gate and the rc.3 quick installer is defective. The rc.4 post-publication lane ([42148690329](https://github.com/o3kio/chv/actions/runs/42148690329)) passed tarball, packages, and upgrade, but its quick leg failed `node enrolled and visible`; the rc.4 quick installer is defective and fixed in rc.5 (#727). The rc.5 post-publication lane ([42159563210](https://github.com/o3kio/chv/actions/runs/42159563210)) passed all four legs, including the quick leg in candidate mode (an enrolled node and credential persistence across a control-plane restart); it is evidence for the #727 installer fixes only, and rc.5 was superseded by rc.6 for the restart defect. **rc.6 is disqualified by its clean-install blocker report and superseded by rc.7.** See the [rc.5 evidence report](../evidence/production-readiness/v0.4.0-rc5/fresh-host-qualification.md), [rc.6 blocker report](../evidence/production-readiness/v0.4.0/field-qualification/01-rc6-blockers.md), and [rc.7 release notes](v0.4.0-rc.7-release-notes.md).

**Primary sources:** [nightly note](../evidence/production-readiness/v0.3.0-rc1/04-real-host-qualification/nightly-kvm-2026-11-04.md) §4–§5; [fresh-host report](../evidence/production-readiness/v0.4.0-rc1/fresh-host-qualification.md); Stage A run 42055268623.

**rc.22 exact-tag outcome (2026-12-17):** run
[50099726769](https://github.com/o3kio/chv/actions/runs/50099726769) on the
immutable tag commit `a353b5ea` completed `failure`. m4.3 (492 s), m4.4
(493 s), and m4.8 (881 s) passed; m4.5 Leg G (1065 s), m4.6 N9 (283 s), and
m4.7 F2/F5 (913 s) failed. All six scenarios reached their `TenantReady`
gates, but those gates do not override scenario failures. The failures exposed
the create-time VMM/LV ordering hazard and superseded #1057 recovery
expectations in the qualification harness; F2 also requires explicit
`InspectRequired` resolution before a retry. The corrected harness belongs on
`main` and requires a successor RC; it cannot rewrite rc.22 history. See the
[exact-tag evidence](../evidence/production-readiness/v0.4.0-rc22/real-kvm-full-lane.md)
for failure details, warnings, and verified artifact digests.

**rc.23 exact-tag outcome (2026-12-18):** `v0.4.0-rc.23` was published on
2026-12-18 from tag commit `e057da25` with the #1104 startup orphan
reclamation race fix and the #1100 qualification-harness corrections via
#1105. Artifact identity and integrity verification passed. The exact-tag
real-KVM full lane passed 6/6 in run
[50303508733](https://github.com/o3kio/chv/actions/runs/50303508733)
(m4.3–m4.8 all `rc=0`, zero `FAIL`/`FORBIDDEN`; see the
[exact-tag evidence](../evidence/production-readiness/v0.4.0-rc23/real-kvm-full-lane.md))
and the exact-tag fresh-host lane passed 4/4 in run
[50313279730](https://github.com/o3kio/chv/actions/runs/50313279730)
(`LEG_FAILURES=0`, no `WARN` assertion lines; see the
[fresh-host evidence](../evidence/production-readiness/v0.4.0-rc23/fresh-host-qualification.md)).
Both are CI nested-KVM/container evidence. Separately, a clean install of the
published rc.23 artifact on the nested-KVM test host `dev` began at
`2026-12-18T15:00:19Z` (completion banner at `15:00:53Z`) and opened its
Stage C window; day 1 is the #857
create → start/stop/start → delete drill with guest-boot proof and disclosed
residuals ([day-1 record](../evidence/production-readiness/v0.4.0-rc23/clean-install-day1.md)).
The window is open, not complete; no qualification is claimed, and if a
subsequent window or promotion gate fails a successor RC is required without
moving the immutable rc.23 tag.

**Pending:** Prompt 06 (reference deployment / field qualification) will add the
first field-evidence tier and is not pre-claimed here. The artifact support
matrix is
[`v0.4.0-rc.23-support-matrix.md`](v0.4.0-rc.23-support-matrix.md);
it governs the rc.23 artifact only (there is no rc.19 or rc.20 matrix, and it
is not a qualification). The
[rc.22 matrix](v0.4.0-rc.22-support-matrix.md) is the historical record for
the non-qualifying rc.22 artifact, and the historical
[rc.8 matrix](v0.4.0-rc.8-support-matrix.md) remains the record for
the rc.8 artifact. `v0.4.0-rc.18` is a pre-release, not a stable support
announcement. **rc.8 is no longer the
stable base:** `main` received product changes that no rc lane had exercised,
so `v0.4.0-rc.9` was cut from `main` on 2026-11-30 to supersede it; rc.9 was
then disqualified by its own pre-window clean-install drill (the seeded default
network was never materialized because the single-owner gate ran before the VM
attach), so `v0.4.0-rc.10` superseded it as an artifact; rc.10's exact-tag
real-KVM lane (6/6), post-publication fresh-host lane (4/4) and §6.4
pre-window drills passed, but its Stage C field window was **terminated on
2026-12-02** by a lifecycle state divergence that does not self-heal
([#798](https://github.com/o3kio/chv/issues/798)). rc.10 is no longer the
stable-base candidate; `v0.4.0-rc.11` carried the fix and reopened the 21–30
day window on 2026-12-02, but its window was superseded before completion
because `pin-project-lite 0.2.18` was yanked and `v0.4.0` cannot pass its
release preflight on rc.11's lockfile
([#803](https://github.com/o3kio/chv/issues/803)). `v0.4.0-rc.12` carries the
one-line lockfile fix (0.2.19), was published on 2026-12-03, passed its
exact-tag real-KVM (6/6) and fresh-host (4/4) lanes, and opened its Stage C
window with a clean install at 2026-12-03T12:16:44Z; day 1 completed, then
the window **closed on 2026-12-04** when #815/#816 landed on `main`. rc.12 is
not qualified, no completion result is claimed, and a new `v0.4.0-rc.13` is
required (see the 2026-12-04 amendment in the
[field qualification plan](../plans/2026-11-05-v0.4.0-field-qualification.md#amendment-2026-12-04--rc12-window-closed-by-post-rc12-fixes-rc13-required)).
`v0.4.0-rc.2` is retained only
as a historical, disclosed-defective build; the rc.3 quick installer is
likewise disclosed as defective and superseded by rc.4, rc.4's quick installer
is disclosed as defective and superseded by rc.5, `v0.4.0-rc.5` is disclosed
as defective for agent restart with running VMs and superseded by rc.6,
`v0.4.0-rc.6` is disclosed as defective for the default clean-install and
superseded by rc.7, and `v0.4.0-rc.7` is disqualified by its own pre-window
drill (B8: dnsmasq could not bind UDP/67 without `CAP_NET_BIND_SERVICE`;
B9: an nwd restart lost the in-memory topology table, so the next policy
update failed `NOT_FOUND`/`DISPATCH_FAILED`) and superseded by rc.8.



## Installer, restart, and release lineage

**Installer and agent-restart defect lineage (#722/#725/#727/#732), rc.6
  clean-install blockers (B1–B5, B7), and rc.7 pre-window blockers (B8/B9) —
  fixed in rc.8; rc.9 was cut from `main` on 2026-11-30 but is disqualified by
  its own clean-install drill, rc.10's field window was terminated on
  2026-12-02 (#798), and rc.11's window was superseded before completion by
  the yanked `pin-project-lite 0.2.18` (#803). rc.12 was published on
  2026-12-03 and opened its window that day, but the window **closed on
  2026-12-04** when #815/#816 landed on `main`; rc.12 is not qualified. rc.13
  through rc.17 were superseded before completing their windows, and
  `v0.4.0-rc.18` was superseded as the stable base on 2026-12-14 after its
  window opened but before completion (not qualified). `v0.4.0-rc.19` was
  published on 2026-12-14 and opened its Stage C window that day, but its
  exact-tag real-KVM lane has not run and it is not qualified. The first Phase
  1 product merge then invalidated that window; rc.19 is superseded as the
  stable base.**
  `v0.3.0`, `v0.4.0-rc.1`, and `v0.4.0-rc.2` could lose API writes
  acknowledged during the install process lifetime (a direct `sqlite3` write
  unlinked the WAL the live control plane still held open); fixed in
  `scripts/install.sh` for rc.3 (#722) and in the quick installer for rc.4
  (#725). rc.4's quick installer then had two further blocker-class defects:
  a fresh install could complete with no enrolled node (the agent started
  before the offline admin writes), and a documented re-run destroyed the
  enrolled agent identity (deleted cache + consumed one-time token +
  `RuntimeDirectory=chv` wiping `/run/chv`). Both are fixed in rc.5 (#727).
  rc.5 itself then failed the §6.4 agent-restart drill blocker-class: the
  unit-level causes (`RuntimeDirectory=chv` deleting the stord/nwd sockets,
  `KillMode=mixed` killing the VMM cgroup, and the shutdown drain never
  unblocking the serial reader) are fixed in rc.6 (#732), together with every
  final removal path stopping surviving VMMs and deleting the host network
  state. rc.6's own clean install then reproduced six further defects: the
  packaged device cgroup denied `/dev/net/tun` (no VM could boot with a NIC),
  `start_vm` reported success on a failed `vm.boot`, the legacy `chvbr0` and
  nwd's bridge both owned the seeded default gateway, dnsmasq had no writable
  lease file, `--wipe` regenerated the node identity while retaining the old
  Core store (an `Identity(Conflict)` crash loop), and local release mode
  reported `0.3.0` while installing the rc artifact. rc.7 fixes B1–B5 and B7,
  adds the post-boot NIC assertion (B6), and makes `--wipe` remove the
  identity-bound authority state after every Core writer stops. rc.5's quick
  installer worked around the runtime-dir wipe by restarting stord/nwd after
  the agent stop. The rc.5 post-publication lane
  ([42159563210](https://github.com/o3kio/chv/actions/runs/42159563210))
  then passed all four legs, including the published quick installer in
  candidate mode (node enrolled, credential persistence across a restart, WAL
  retained); that evidence covers the #727 installer fixes, not the rc.6/rc.7
  runtime, network, or removal paths. Upgrading fixes the installers, the
  restart/drain path, the boot verdict, the DHCP lease file, and the running
  process's durability; a fresh install or `--wipe` rebuild creates a single
  gateway owner, while a package-only upgrade needs the documented one-time
  legacy-`chvbr0` removal. Upgrading cannot restore writes or VMs
  already lost, and a VM that lost its NIC under rc.6 must be deleted and
  recreated. The tarball/package path was unaffected by the rc.4
  quick-install defects and passed the rc.4 lane. The rc.7 pre-window upgrade
  drill on `field-host-1` then reproduced two further blocker-class defects:
  the non-root nwd unit lacked `CAP_NET_BIND_SERVICE`, so dnsmasq could not
  bind the DHCP server port (B8), and an nwd restart discarded the in-memory
  topology table, so the next policy update failed `not found: topology <id>`
  and the operation ended `DISPATCH_FAILED` (B9). rc.8 fixes both (capability
  grant plus a durable topology/policy/DHCP-reservation journal that replays
  on startup), adds persistent DHCP reservations, and makes `--wipe` remove
  identity-bound durable state. The rc.7 → rc.8 upgrade requires the
  documented nwd restart ordering so the journal replay seeds rc.8 nwd; a VM
  re-create or clean rc.8 install repopulates any pre-journal state.
