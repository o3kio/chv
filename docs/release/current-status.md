# CHV Release Status

> **Last updated:** 2026-12-18. The machine-readable source for current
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
| Latest published candidate | **v0.4.0-rc.23**, published 2026-12-18T00:12:11Z at tag commit `e057da25953f80c39783d9d1cd93594e56cc7300` ([release](https://github.com/o3kio/chv/releases/tag/v0.4.0-rc.23)). It is a GitHub pre-release; `releases/latest` still resolves to `v0.3.0`. `v0.4.0-rc.24` is not cut yet. |
| Candidate qualified? | **No.** v0.4.0-rc.23 is cut and published, but the exact-tag real-KVM 6/6 lane passed and the fresh-host 4/4 lane passed in GitHub Actions. The v0.4.0-rc.23 Stage C window is open. No qualification is claimed. |
| Frozen release branch | **Cut.** Policy (#1046) adopted: `release/0.4` was cut from the prepared `v0.4.0-rc.20` candidate commit `6ed50f1b`; rc.21 tag commit `6e65a14b` adds only #1098 and release documentation, and rc.22 tag commit `a353b5ea` adds the #1096/#1095 corrective backports and corrected changelog, while rc.23 tag commit `e057da25` adds #1104 and the #1100 qualification-harness corrections via #1105 plus the corrected changelog. RC/stable tags, `check-rc-drift`, exact-tag lanes, and support matrix target `release/0.4`; cluster-1.0 / E-epic work continues on `main` without invalidating the Stage C window. Only classified blocker/docs changes are backported with a window-restart decision. rc.20/rc.21 are blocked; rc.22 failed exact-tag real-KVM. rc.23's lanes passed and its clean install opened Stage C on 2026-12-18; the window is open and rc.23 remains unqualified until it completes. |
| Current support matrix | **[v0.4.0-rc.23](v0.4.0-rc.23-support-matrix.md)** (2026-12-18). It describes the rc.23 artifact only: the published successor carrying #1104 and the #1100 qualification-harness corrections via #1105. Its exact-tag real-KVM 6/6 and fresh-host 4/4 lanes passed on the immutable tag, and a clean install opened its Stage C window on 2026-12-18 (day 1 recorded), but the window is not complete, so rc.23 cannot supply qualification yet. rc.22 remains non-qualifying; rc.20 and rc.21 are blocked. No evidence transfers between candidates. The [v0.4.0-rc.22 matrix](v0.4.0-rc.22-support-matrix.md) remains the historical record for v0.4.0-rc.22. The [v0.4.0-rc.21 matrix](v0.4.0-rc.21-support-matrix.md) remains the historical record for v0.4.0-rc.21. The [v0.4.0-rc.18 matrix](v0.4.0-rc.18-support-matrix.md) remains the historical record for v0.4.0-rc.18. The [v0.4.0-rc.8 matrix](v0.4.0-rc.8-support-matrix.md) remains the historical record for v0.4.0-rc.8. None is a qualification. |
| Stage C window | v0.4.0-rc.23: opened 2026-12-18T15:00:19Z; **open**. A clean install of the published rc.23 tarball on the nested-KVM test host `dev` began at 2026-12-18T15:00:19Z and reached its completion banner at 15:00:53Z after both exact-tag lanes passed, opening the 21–30 day Stage C window. Day 1's #857 create → start/stop/start → delete drill passed with guest-boot proof and disclosed residuals; the window is not complete and rc.23 remains unqualified. Operate the window for at least 21 days (30 preferred) and record day-2+ evidence; earliest possible close is 2027-01-08. Do not tag stable `v0.4.0` or set `qualified: true` until the window completes with zero blocker-class defects and all stable promotion gates, including second-custodian key recovery, pass. |
| Stable `v0.4.0` | **Not tagged.** It requires passing exact-tag real-KVM 6/6 and fresh-host 4/4 on the published rc.23 tag (both passed; or a successor RC if rc.23 fails), its support matrix, a completed 21–30 day Stage C window opened by a clean install of that artifact (opened 2026-12-18; open, not complete), and the stable promotion gate (including the second-custodian key recovery). |
<!-- END GENERATED: current-status-at-a-glance -->

## Phase 1 status (2026-12-15)

Phase 1 Stage 1.1/1.2 closed the actionable defects on `main`:

- #1033 root-run qualification trust boundary, #1035 enrollment retry,
  #1036 boot-on-create, #1037/#1038 `chvctl` refresh and fresh-host evidence
  read, plus the #1045 stop-before-upgrade follow-up.
- #1032 in three slices: #1060 firmware image-shape preflight, #1061 explicit
  firmware override/provenance, #1062 boot-liveness gate.

Those are product merges, so **rc.19 is superseded as the stable base and its
Stage C window is invalidated**. At that point stable `v0.4.0` moved to the
rc.20 line. rc.20 was subsequently cut and published, but is **blocked and
unqualified** by the Core-managed agent startup defect after per-node
credential enrollment. `v0.4.0-rc.21` is its published successor, but its tag
omits #1096/#1095 and retains the same #1054 blocker; it is also **blocked and
unqualified** and is not the stable base. `v0.4.0-rc.22` was the corrected
published candidate: its tag carries #1096/#1095 and the #1098 m4.3 VMM-wait
harness fix. Its exact-tag real-KVM lane nevertheless failed (3/6 scenarios
passed), so rc.22 is **non-qualifying**. `v0.4.0-rc.23` is the published
successor carrying the #1104 agent-startup orphan reclamation race fix and the
#1100 qualification-harness corrections via #1105; its exact-tag real-KVM 6/6
(run 50303508733) and fresh-host 4/4 (run 50313279730) lanes passed on the
immutable tag, and a clean install of the published artifact on the nested-KVM
test host `dev` began at `2026-12-18T15:00:19Z` (completion banner at
`15:00:53Z`), opening its Stage C window (day 1 recorded; open, not complete). rc.23 remains unqualified and
Stage C is open, not completed. #974 (remaining reclamation) and #1024
(`serde-saphyr` 3.x) remain deferred post-stable.

Stage 1.3 is partially exercised: the E01 package-installed three-node
nested-KVM lane ran at `e3302e15` (a descendant of Phase 1 closure `91db2531`;
evidence merged at `159d91d9`). The remaining Stage 1.3 lanes (E07, E04, E03,
E08/#893, E09) have not run. A **partial** #480 entry smoke lane ran later on
the Phase 2 tree; it does not complete those five lanes or close the full #480
matrix and is recorded below. These records are lab evidence only and are
never qualification claims.

## Phase 2 and Dec 16-18 product merges (2026-12-18)

The Phase 2 issue batch and the Dec 16-18 product merges are on `main`. They
extend the rc.19 supersession. `release/0.4` was subsequently cut at the rc.20
prep commit; rc.20 and rc.21 were published and then blocked. rc.21 contains
only #1098 plus release documentation relative to rc.20, omits the
#1096/#1095 fixes, and failed exact-tag KVM 6/6. rc.22 carried #1096/#1095 and
the corrected changelog, but its exact-tag real-KVM run failed overall (3/6
scenarios passed) and fresh-host was withheld, so rc.22 is non-qualifying.
`v0.4.0-rc.23` is the published successor carrying #1104 and the #1100
qualification-harness corrections via #1105; its exact-tag real-KVM 6/6 and
fresh-host 4/4 lanes passed on the immutable tag, and a clean install of the
published artifact on the nested-KVM test host `dev` began at
`2026-12-18T15:00:19Z` (completion banner at `15:00:53Z`), opening its Stage C
window (day 1 recorded; open, not complete). No qualification is claimed for rc.20, rc.21, rc.22, or rc.23; a
candidate must complete its own Stage C window opened by a clean install of
its published artifact.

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

## Post-cut main work (not in v0.4.0-rc.23)

- **E07 portable NFS export registry/resolver (#1099).** Merged to `main` as
  `cd35d3bb904cf84a338ff82e1bdc32971455dbe5` after the rc.22 tag commit
  `a353b5ea`; it is **not part of the rc.22 or rc.23 artifacts**. The slice
  adds the admin-owned `exports` registry and nullable `volumes.export_ref`
  linkage (migration `0101`), canonical `(server, export_path)`
  placement/cleanup resolution, and audit-coupled registry mutations.
  `export_ref` proves canonical identity linkage only, not dataset/fsid
  lineage. Unit, integration, and hermetic tests passed; the
  cross-host/different-mount-path runtime lane remains unrun. E08
  locator/copy/commit remains unimplemented, and Core-managed
  `migrate_vm`/`cancel_migration` remain `UNIMPLEMENTED`.
- **Core-managed UpdateVm (#1106, row 7).** Merged to `main` after the rc.23
  cut; it is **not part of rc.23**. It qualifies stopped/non-running next-boot
  compute updates only and refuses running live compute changes as typed
  `Unsupported`; live CPU/memory resize capability flags remain false.
- **Core-managed DeleteVolumeSnapshot (#1103).** Merged to `main` after the
  rc.23 cut; it is **not part of rc.23**. It retires the Core-managed
  delete-snapshot parity gap through a journaled operation while keeping the
  legacy/restore boundaries documented.
- **Core-managed standalone volume create (row 1, local-only, #1107).**
  Merged to `main` as `e21b4322a49ed80c6c830abc6026e3fd3ad8988c` after the rc.23
  cut; it is **not part of rc.23**.
  Core-managed nodes accept standalone create for backend class `local` raw
  `data` volumes with no NFS export linkage through a Core-journaled
  `CreateVolume` operation (provision-only stord path with operation-scoped
  claims). Non-local classes (`lvm`, `ceph`, `iscsi`, `nfs`) remain refused on
  core-managed nodes and legacy-only; this is not all-class retirement and has
  no KVM qualification.
- **Core-managed standalone volume resize (row 16, local raw detached and
  offline-attached growth-only, #1108 + B3 step 1 #1203).** Merged to `main`
  as `12fb7a66c4482ae40f1875472949b8d4a70c7940` after the rc.23 cut (detached
  local raw slice); it is **not part of rc.23**. B3 step 1 (2026-12-23, #1203)
  additionally qualifies a local raw `data` volume attached to a VM proven
  `Stopped` in durable desired and observed state with explicit matching
  `attached_vm_id`, growth-only, with a Core VM-subject race lock, distinct
  resize oracle (delete/snapshot `any_attachment` unchanged), no hot-plug or
  `vm.resize-disk`, and operation-scoped stord path with no session/lease.
  Both slices require a positive matching `expected_generation` and no export
  linkage; non-local classes, qcow2/unknown images, online/running/paused/
  unobserved attached volumes, and shrink/equal-size requests remain refused
  on core-managed nodes and legacy-only. `chvctl vm disk resize` remains
  deferred to C1b. This has no KVM qualification.
- **Core-managed standalone volume restore (row 3, local detached raw
  qualification).** Implemented on `main` after the rc.23 cut; it is **not in
  `v0.4.0-rc.22` or `v0.4.0-rc.23`**. Detached local raw standalone `data`
  volumes with no NFS/export linkage, safe volume/owner IDs, a canonical safe
  snapshot name (≤255 bytes), and a positive matching `expected_generation`
  can restore through a Core-journaled `RestoreVolume` operation backed by
  durable identity-bound stord claims. Non-local classes, qcow2/unknown
  images, and attached/export-linked volumes remain refused on core-managed
  nodes and legacy-only; malformed/unsafe requests are rejected at the
  boundaries. This has no KVM or release qualification; row 3 remains
  **Open — local detached raw qualification**.
- **Core-managed VM snapshot restore (row 4, narrow stopped-VM artifact
  qualification).** Implemented on `main` after the rc.23 cut; it is **not in
  `v0.4.0-rc.22` or `v0.4.0-rc.23`**. A stopped VM (desired power
  `Stopped`/`Created`, observed runtime absent/`Stopped`/`Created`/`Shutdown`)
  with a positive `expected_generation` matching its current desired generation
  can restore through a Core-journaled VM-subject `RestoreSnapshot` operation
  (additive migration `0013_restore_snapshot_operation.sql`, journal-only with
  no desired-state/generation bump). Exact `legacy` authorizes via durable VM
  authority, preserves historical request-node acceptance, and dispatches to
  the effective VM placement node (`dispatch_node_id` NULL falls back to
  `vm_desired_state.target_node_id`, then `live_vms.node_id`) on the unchanged
  direct-CH path while
  journaling `expected_generation = NULL`; missing/NULL/`core-native`/unknown
  authority fails closed. The runtime
  validates snapshot artifacts structurally under the confined VM snapshot root
  and cross-checks them against the persisted config before writing a durable
  `restore_intent`/`restored_paused`/`resuming` marker; it stages a private
  copy, uses a fresh VMM restore with `resume: false`, no `/vm.create`, and
  exact `Paused`, and a controlled resume, with start recovery revalidating
  marker snapshot path/config and refusing dead `resuming` without
  cold-booting. This is
  structural/config validation only — no snapshot-integrity, memory, device,
  or firmware compatibility claim and no KVM/lab/release qualification is
  made. The BFF route reads `snapshot_id` and optional `expected_generation`
  (not `vm_id`); the Web UI sends no `expected_generation`, so Core-managed UI
  restore fails closed, and no supported BFF/CLI read endpoint currently
  exposes VM `desired_generation`, so only an API caller with an independently
  authoritative value can use the Core-managed path in this slice. Row 4
  remains
  **Open — narrow stopped-VM artifact qualification**.
- **Core-managed VM pause/resume (row 9 slice, #1115).** Merged to `main` as
  `91af5b9b` after the rc.23 cut; it is **not part of rc.22 or rc.23**. Exact
  `core-managed` `pause_vm`/`resume_vm` submit Core-journaled
  `PauseVm`/`ResumeVm` operations through additive migration
  `0014_pause_resume_operations.sql`, project desired `Paused`/`Running`,
  accept desired `Paused` on legacy-cache import, and treat paused VMs as live
  for the live-disk volume snapshot/clone copy gate. `resume_vm` persists a
  non-clearing operation-scoped fence authorization under the derived Core
  operation id and the executor admits only the matching authorization while
  retaining the fence; CP handles both as execution-acked operations with
  terminal outcome replay and bounded dispatch-error retry. No
  `CoreOperationKind`/`GetOperationStatus` mapping is added, no KVM/lab/release
  qualification is claimed, the legacy implementations remain, and the other
  Row 9 effectors still fail closed as `unimplemented`.
- **Row 8/9 legacy-authority disposition audit.** Post-cut, behavior-neutral
  test/documentation audit on `main` (not part of rc.22 or rc.23): the
  executable disposition matrix and tests pin the 16 fail-closed legacy-only
  RPCs, 20 Core-routed compatibility RPCs, `AttachNetwork`/`DetachNetwork`
  executor `Unsupported`, the `apply_network_policy` carve-out, and the
  observation/control-plane-only gates, while recording remaining caller/
  admission disposition gaps. Rows 8 and 9 remain **Open**; #1050 stays
  **NO-GO**; no qualification or legacy-removal claim is made.
- **Release boundary.** This post-cut work does not change the rc.22 or rc.23
  tags, their tag-tree results, or rc.23's open Stage C window; the window has
  only its day-1 record. It must not
  be inferred from an rc.22 or rc.23 install and does not promote the NFS,
  migration, multi-host, update, or storage tiers. `release/0.4` remains
  frozen; only classified release blocker/lane/docs changes are backported.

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

rc.23 was published once from `e057da25`. The exact-tag real-KVM 6/6 and
fresh-host 4/4 lanes passed on the immutable tag. A clean install of the
published tarball on the nested-KVM test host `dev` began at
`2026-12-18T15:00:19Z` (completion banner at `15:00:53Z`) and opened its Stage
C window. Day 1 is the #857
create → start/stop/start → delete drill with create-path and explicit-start
guest-boot proof and disclosed residuals
([record](../evidence/production-readiness/v0.4.0-rc23/clean-install-day1.md)).
No window completion or qualification is claimed.

## What should I install?

`0.4.0-rc.23` is the latest **published** corrective candidate, but it is
**not qualified**. It carries the #1104 agent-startup orphan reclamation race
fix and the #1100 qualification-harness corrections via #1105, on top of
rc.22's #1096 (Core nodecache acceptance of `node_credential_path`), #1095
(qualification credential-encryption-key provisioning), and #1098 m4.3
VMM-wait harness fix. Exact-tag real-KVM 6/6 (run 50303508733) and fresh-host
4/4 (run 50313279730) passed on rc.23, and a clean install of the published
tarball on the nested-KVM test host `dev` began at `2026-12-18T15:00:19Z`
(completion banner at `15:00:53Z`), opening its Stage C window (day 1
recorded; open, not complete). rc.23 cannot
be promoted until that 21–30 day window completes and the stable promotion
gates pass. The pinned rc.23 commands below are reproducibility references for
the published artifact, not a production-readiness claim or qualification
evidence.

`v0.4.0-rc.22` is also published but **non-qualifying**: exact-tag run
50099726769 reached enrollment and `TenantReady` in every scenario, but m4.5,
m4.6, and m4.7 failed, so the overall lane failed (3/6) and fresh-host was
withheld. `v0.4.0-rc.20` and `v0.4.0-rc.21` are published but **blocked and
unqualified**: after per-node credential enrollment their Core-managed agent
rejects the node-local `node_credential_path` and exits before reporting
observed state. Do not use rc.20, rc.21, or rc.22 for new work or
qualification. rc.19 and earlier are superseded and must not be used. The
current stable `v0.3.0` predates the WebUI serving shape the current installer
writes, and the quick installer refuses anything below `0.4.0`.

<!-- BEGIN GENERATED: current-status-install -->
```bash
# Installer path, pinned to the candidate.
curl -fsSL https://raw.githubusercontent.com/o3kio/chv/main/scripts/install.sh \
  | sudo INSTALL_CHV_VERSION=0.4.0-rc.23 bash -s
```

```bash
# Lab path ([CONTAINER-VERIFIED]), pinned to the candidate.
curl -fsSL https://raw.githubusercontent.com/o3kio/chv/main/scripts/quick-install.sh \
  | sudo bash -s -- --version 0.4.0-rc.23
```
<!-- END GENERATED: current-status-install -->

**rc.19 has a known create-path defect (#1036):** a create lands with
`desired_power_state = Running` and the API reports `Running`, but the guest is
not booted until an explicit `chvctl vm start` (Cloud Hypervisor stays in
`Created`). The rc.20–rc.23 line includes the #1036 fix and the #1032
boot-liveness policy through #1060/#1061/#1062; rc.22 carries the #1096/#1095
fixes for the separate #1054 startup blocker retained by rc.20 and rc.21, and
rc.23 adds #1104 and the #1100 harness corrections. rc.19 does not include
those fixes; do not use it for new work.

Do **not** use an unpinned `install.sh`: it resolves `0.3.0`, which has no
current WebUI. Do **not** use an unpinned `quick-install.sh`: it resolves
`0.3.0` and fails its `0.4.0` floor. `install.sh` also has no `--help`; see the
[installer reference](../install/installer-reference.md) before changing its
environment variables.

## rc.23 artifacts

Published `2026-12-18T00:12:11Z` as a GitHub pre-release from signed annotated
tag object `b53cf04bbd8827653c128b4f9ded24a4dd4ca71b`, tag commit
`e057da25953f80c39783d9d1cd93594e56cc7300`. Release workflow
[50184436905](https://github.com/o3kio/chv/actions/runs/50184436905) completed
successfully. `releases/latest` remains `v0.3.0`. The asset shape is (GitHub
rewrites the RC filename version from `X.Y.Z-rc.N` to `X.Y.Z.rc.N`; the
internal package version remains `0.4.0~rc.23`):

| Artifact | Filename |
|---|---|
| Tarball | `chv-0.4.0-rc.23-linux-amd64.tar.gz` |
| Control-plane deb | `chv-controlplane_0.4.0.rc.23_amd64.deb` |
| Node deb | `chv-node_0.4.0.rc.23_amd64.deb` |
| Monitor-agent deb | `chv-monitor-agent_0.4.0.rc.23_amd64.deb` |
| CLI deb | `chvctl_0.4.0.rc.23_amd64.deb` |
| Control-plane rpm | `chv-controlplane-0.4.0.rc.23-1.x86_64.rpm` |
| Node rpm | `chv-node-0.4.0.rc.23-1.x86_64.rpm` |
| Monitor-agent rpm | `chv-monitor-agent-0.4.0.rc.23-1.x86_64.rpm` |
| CLI rpm | `chvctl-0.4.0.rc.23-1.x86_64.rpm` |
| Package checksums | `SHA256SUMS` and `SHA256SUMS.sig` |
| Tarball checksum | `chv-0.4.0-rc.23-linux-amd64.tar.gz.sha256` and `.sha256.sig` |
| SBOMs | `sbom.spdx.json` and `sbom.cyclonedx.json` |

Publication and artifact verification are complete. The `SHA256SUMS` set,
both GPG signatures, and GitHub attestations for the tarball, checksum
sidecar, DEBs, and RPMs verified against signing key
`0F0F 4FC4 30EE 3A2D 5D32 33A8 D5AE B88E 373E 9107`, and the extracted
`chv-controlplane`/`chv-agent`/`chv-nwd`/`chv-stord`/`chvctl` binaries report
commit `e057da25`. The published tarball SHA-256 is
`6ded8fc5adc69e2bea36edc8775102f7749f1262e34cd468988a90fe311a6266`.
Full digests and the evidence boundary are recorded in
[published release verification](../evidence/production-readiness/v0.4.0-rc23/release-verification.md).
Artifact verification does not qualify the candidate. The exact-tag real-KVM
6/6 (run 50303508733) and fresh-host 4/4 (run 50313279730) lanes passed on
rc.23, and a clean install of the published tarball opened its Stage C window
at `2026-12-18T15:00:19Z` with day 1 recorded
([record](../evidence/production-readiness/v0.4.0-rc23/clean-install-day1.md)).
The window is open, not complete; stable promotion requires its completion and
the remaining promotion gates.

## rc.22 artifacts (historical, non-qualifying)

Published `2026-12-17T16:57:58Z` as a GitHub pre-release from signed annotated
tag object `97410911c7e303333a77c962cc67983ab4903435`, tag commit
`a353b5ea3bc88770bbd4108715fda1decf7b60b7`. Release workflow
[50098931888](https://github.com/o3kio/chv/actions/runs/50098931888) completed
successfully, including package-repository publication. `releases/latest`
remains `v0.3.0`. The asset shape is (GitHub rewrites the RC filename version from
`X.Y.Z-rc.N` to `X.Y.Z.rc.N`; the internal package version remains
`0.4.0~rc.22`):

| Artifact | Filename |
|---|---|
| Tarball | `chv-0.4.0-rc.22-linux-amd64.tar.gz` |
| Control-plane deb | `chv-controlplane_0.4.0.rc.22_amd64.deb` |
| Node deb | `chv-node_0.4.0.rc.22_amd64.deb` |
| Monitor-agent deb | `chv-monitor-agent_0.4.0.rc.22_amd64.deb` |
| CLI deb | `chvctl_0.4.0.rc.22_amd64.deb` |
| Control-plane rpm | `chv-controlplane-0.4.0.rc.22-1.x86_64.rpm` |
| Node rpm | `chv-node-0.4.0.rc.22-1.x86_64.rpm` |
| Monitor-agent rpm | `chv-monitor-agent-0.4.0.rc.22-1.x86_64.rpm` |
| CLI rpm | `chvctl-0.4.0.rc.22-1.x86_64.rpm` |
| Package checksums | `SHA256SUMS` and `SHA256SUMS.sig` |
| Tarball checksum | `chv-0.4.0-rc.22-linux-amd64.tar.gz.sha256` and `.sha256.sig` |
| SBOMs | `sbom.spdx.json` and `sbom.cyclonedx.json` |

Publication and artifact verification are complete. The `SHA256SUMS` set,
both GPG signatures, and GitHub attestations for the tarball, checksum
sidecar, DEBs, and RPMs verified against signing key
`0F0F 4FC4 30EE 3A2D 5D32 33A8 D5AE B88E 373E 9107`, and the extracted
`chv-controlplane`/`chv-agent`/`chvctl` binaries report commit `a353b5ea`.
The published tarball SHA-256 is
`b3a8d68a5ecdfee11a227f5362c0b4021f89d4a4723f93f371c2bf4451ea1434`.
Full digests and the evidence boundary are recorded in
[published release verification](../evidence/production-readiness/v0.4.0-rc22/release-verification.md).
Artifact verification does not qualify the candidate. The exact-tag real-KVM
lane failed and fresh-host was withheld; a successor must pass both lanes and
complete a Stage C window before stable promotion.

## rc.21 artifacts (historical, blocked)

Published `2026-12-17T15:31:45Z` as a GitHub pre-release from signed annotated
tag object `719f716d0445d0232f61bca3b190f3bbe6c85662`, tag commit
`6e65a14b5a0b7dc133c93496ee2e665b346a4cd0`. `releases/latest` remains
`v0.3.0`. The asset shape is (GitHub rewrites the RC filename version from
`X.Y.Z-rc.N` to `X.Y.Z.rc.N`; the internal package version remains
`0.4.0~rc.21`):

| Artifact | Filename |
|---|---|
| Tarball | `chv-0.4.0-rc.21-linux-amd64.tar.gz` |
| Control-plane deb | `chv-controlplane_0.4.0.rc.21_amd64.deb` |
| Node deb | `chv-node_0.4.0.rc.21_amd64.deb` |
| Monitor-agent deb | `chv-monitor-agent_0.4.0.rc.21_amd64.deb` |
| CLI deb | `chvctl_0.4.0.rc.21_amd64.deb` |
| Control-plane rpm | `chv-controlplane-0.4.0.rc.21-1.x86_64.rpm` |
| Node rpm | `chv-node-0.4.0.rc.21-1.x86_64.rpm` |
| Monitor-agent rpm | `chv-monitor-agent-0.4.0.rc.21-1.x86_64.rpm` |
| CLI rpm | `chvctl-0.4.0.rc.21-1.x86_64.rpm` |
| Package checksums | `SHA256SUMS` and `SHA256SUMS.sig` |
| Tarball checksum | `chv-0.4.0-rc.21-linux-amd64.tar.gz.sha256` and `.sha256.sig` |
| SBOMs | `sbom.spdx.json` and `sbom.cyclonedx.json` |

The published tarball SHA-256 is
`612b88ee63e36bff0577cb54d974531005f8f385e9690acb034d61b0e986513e`.
The `SHA256SUMS` set, both GPG signatures, and GitHub attestations for the
tarball, checksum sidecar, DEBs, and RPMs verified successfully against
signing key `0F0F 4FC4 30EE 3A2D 5D32 33A8 D5AE B88E 373E 9107`; the extracted
binaries report commit `6e65a14b`. Full digests and the evidence boundary are
in [published release verification](../evidence/production-readiness/v0.4.0-rc21/release-verification.md).
Artifact verification does not qualify the candidate or make it viable:
rc.21 lacks #1096/#1095, retains the #1054 startup blocker, and is **blocked
and unqualified**.

## rc.19 artifacts (historical)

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

## Evidence for rc.23

| Lane | Result | Evidence |
|---|---|---|
| Exact-tag real-KVM (m4.3–m4.8) | **Passed 6/6** | Run [50303508733](https://github.com/o3kio/chv/actions/runs/50303508733) on ref `v0.4.0-rc.23`, candidate commit `e057da25`, on the isolated ephemeral runner `chv-kvm-qual-vm-20261218T131823Z`, completed `success`. m4.3 (470 s), m4.4 (419 s), m4.5 (926 s), m4.6 (165 s), m4.7 (439 s), and m4.8 (797 s) all passed with `rc=0`; zero `FAIL`/`FORBIDDEN`. Both uploaded artifacts and their digests were verified ([record](../evidence/production-readiness/v0.4.0-rc23/real-kvm-full-lane.md)). |
| Exact-tag fresh-host (4/4) | **Passed 4/4** | Run [50313279730](https://github.com/o3kio/chv/actions/runs/50313279730) on ref `v0.4.0-rc.23`, candidate commit `e057da25`, on the isolated ephemeral runner `chv-kvm-qual-vm-20261218T141521Z`, completed `success`. `install-tarball` (74 s), `install-packages` (24 s), `upgrade` from v0.3.0 (78 s), and `quick-install` (35 s) all passed with `LEG_FAILURES=0` and no `WARN` assertion lines; both uploaded artifacts and their digests were verified ([record](../evidence/production-readiness/v0.4.0-rc23/fresh-host-qualification.md)). |
| Stage C | **Open; day 1 recorded** | A clean install of the published rc.23 tarball on the nested-KVM test host `dev` began at `2026-12-18T15:00:19Z` (completion banner at `15:00:53Z`) and opened the 21–30 day window. Day 1's #857 create → start/stop/start → delete drill passed with create-path and explicit-start guest-boot proof and disclosed residuals ([record](../evidence/production-readiness/v0.4.0-rc23/clean-install-day1.md)). The window is not complete; earliest possible close is 2027-01-08. If a later gate fails, a successor RC is required without moving the rc.23 tag. |

The exact-tag lane runs in the dedicated isolated KVM guest using nested
virtualization; the fresh-host lane uses a debootstrap + `systemd-nspawn`
container on that guest. Neither is bare-metal or field evidence. The clean
install ran on the nested-KVM test host `dev`, not bare metal; unrelated
lab/runner VMs share its kernel.

## Evidence for rc.22

| Lane | Result | Evidence |
|---|---|---|
| Exact-tag real-KVM (m4.3–m4.8) | **Failed overall (3/6 passed)** | Run [50099726769](https://github.com/o3kio/chv/actions/runs/50099726769) on ref `v0.4.0-rc.22`, candidate commit `a353b5ea`, on the isolated ephemeral runner `chv-kvm-qual-vm-20261217T162009Z`, completed `failure`. m4.3 (492 s), m4.4 (493 s), and m4.8 (881 s) passed; m4.5 (1065 s), m4.6 (283 s), and m4.7 (913 s) failed. All scenarios reached the `TenantReady` gates; both uploaded artifacts and their digests were verified ([record](../evidence/production-readiness/v0.4.0-rc22/real-kvm-full-lane.md)). |
| Exact-tag fresh-host (4/4) | **Not run — withheld** | Withheld because the exact-tag KVM lane failed. A successor must pass KVM first; only then may this lane run serially on the same isolated runner VM with `previous_release=v0.3.0` and the successor quick-install version ([record](../evidence/production-readiness/v0.4.0-rc22/fresh-host-qualification.md)). |
| Pre-tag m4.3 smoke (not exact-tag) | **Passed** | Run [50096134056](https://github.com/o3kio/chv/actions/runs/50096134056) on `release/0.4` at commit `a353b5ea`, commit-equivalent to the tag but not exact-tag or full-lane evidence. `m4.3-lifecycle` passed `rc=0` in 503 s with zero errors. |
| Stage C | **Not open** | No rc.22 window has opened, and none may open on this failed artifact. A clean install of a published successor is required after both successor exact-tag lanes pass. |

The exact-tag lane runs in the dedicated isolated KVM guest using nested
virtualization; the fresh-host lane uses a debootstrap + `systemd-nspawn`
container on that guest. Neither is bare-metal or field evidence.

## Evidence for rc.21

| Lane | Result | Evidence |
|---|---|---|
| Exact-tag real-KVM (m4.3–m4.8) | **Failed 6/6** | Run [50093303894](https://github.com/o3kio/chv/actions/runs/50093303894) on ref `v0.4.0-rc.21`, commit `6e65a14b`, 2026-12-17T15:49:39Z–16:01:23Z. All six scenarios failed at agent enrollment because the qualification control plane lacked the credential-encryption key (#1095 absent); zero `TenantReady` gates were reached ([record](../evidence/production-readiness/v0.4.0-rc21/real-kvm-full-lane.md)). |
| Exact-tag fresh-host (4/4) | **Not run** | Withheld because the exact-tag KVM lane failed and rc.21 is blocked. No fresh-host result or artifact is claimed ([record](../evidence/production-readiness/v0.4.0-rc21/fresh-host-qualification.md)). |
| Pre-tag m4.3 smoke (not exact-tag) | **Passed on a main tree** | Run [50078694554](https://github.com/o3kio/chv/actions/runs/50078694554) on `6040973a`, a **main** tree containing #1094/#1095/#1096/#1098, not the rc.21 tag tree. `m4.3-lifecycle` passed in 439 s. It is authorisation smoke evidence only and does not make rc.21 viable. |
| Stage C | **Not open** | No rc.21 window opened. A corrected published artifact is required. |

The exact-tag lane ran in the dedicated isolated KVM guest using nested
virtualization; the fresh-host lane would use a debootstrap + `systemd-nspawn`
container on that guest. Neither is bare-metal or field evidence.

## Evidence for rc.19 (historical)

| Lane | Result | Environment |
|---|---|---|
| Exact-tag real-KVM lane (m4.3–m4.8, 6/6) | **Not run** | No self-hosted runner is registered (`actions/runners` total `0`). The local attempt on the shared test host was **abandoned as non-evidence**: the lane's host-wide "one `cloud-hypervisor` process" assertion counts the three lab nodes, an unrelated `mcc-ci` VM, and qual VMs on the same kernel, and a control-plane restart raced the agent's one-shot enrollment (#1035). Attempt logs are preserved; they are not qualification evidence ([record](../evidence/production-readiness/v0.4.0-rc19/real-kvm-full-lane.md)). |
| Fresh-host lane (4/4) | **Passed locally at the tag** | The workflow's driver (`scripts/integration/qual/fresh-host.sh`) was run directly on the test host with the tag's arguments; tarball install, deb install, upgrade from `v0.3.0`, and the published quick installer all pass with `LEG_FAILURES=0` and `errors=0 warnings=0`. It is a debootstrap + systemd-nspawn lane without `/dev/kvm`, **not** a GitHub Actions run and not bare-metal evidence ([record](../evidence/production-readiness/v0.4.0-rc19/fresh-host-qualification.md)). A repeat run after the clean install passed 4/4 again. |
| Stage C day 1 | **Passed with a disclosed create-path defect** | Clean rc.19 install on 2026-12-14T15:54:49Z; node `TenantReady`/`healthy`; the [#857 create → start → delete drill](../evidence/production-readiness/v0.4.0-rc19/clean-install-day1.md) reached `DeleteVm` `Succeeded`, removed the VMM/tap/`live_vms` row, detached the volume at a fresh generation, and left VM drift `0`. The guest was proven to execute (`Linux 6.8.0`, Ubuntu 24.04.5, cloud-init finished) only after an **explicit start**: create with `desired_power_state = Running` does not boot (#1036). |
| Installer `chvctl` | **Gap disclosed** | The all-in-one tarball path does not install or refresh `chvctl`, so the clean install kept the previous commit's binary until it was replaced manually (#1037). The four daemons under test were the tag's. |

No rc.19 support matrix exists, the rc.19 exact-tag KVM lane was not run, and
the rc.19 Stage C window had only its day-1 record when it was invalidated.
None of the above is a qualification.

## Evidence for rc.18 (historical)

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

- **A qualified candidate and a completed Stage C window.** `release/0.4` is
  cut and `v0.4.0-rc.23` is published with the corrective content; its
  exact-tag real-KVM 6/6 and fresh-host 4/4 lanes passed on the immutable tag.
  rc.22 failed exact-tag real-KVM and is non-qualifying; rc.20 and rc.21 are
  blocked and unqualified. The rc.23 Stage C window is open from its clean
  install of the published artifact (2026-12-18T15:00:19Z), with only day 1
  recorded. A candidate must complete a new 21–30 day window opened from its
  clean published install; no stable promotion is claimed.
- **Completion of the rc.23 Stage C window (days 2+).** The clean install and
  day-1 drill are recorded ([day-1 record](../evidence/production-readiness/v0.4.0-rc23/clean-install-day1.md)),
  but the window is not complete and no qualification is claimed. The earliest
  possible close is 2027-01-08 (21 days); the stable promotion gate also needs
  zero blocker-class defects and the second-custodian key recovery. If a later
  gate fails, a successor RC is required and the immutable rc.23 tag is never
  moved.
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
- **rc.9–rc.18 dedicated release notes.** The rc.23 [support
  matrix](v0.4.0-rc.23-support-matrix.md) is the current matrix; it covers the
  rc.23 artifact only. rc.19–rc.23 notes are in
  [`CHANGELOG.md`](../../CHANGELOG.md) and their GitHub release bodies. The
  remaining documentation gap is that rc.9 through rc.18 have no dedicated
  release notes, and the [rc.8
  matrix](v0.4.0-rc.8-support-matrix.md) remains the historical matrix for
  rc.8.
- **Bare-metal evidence.** No rc.23 lane runs on bare metal. The exact-tag
  real-KVM lane runs in a dedicated isolated KVM guest using nested
  virtualization; the fresh-host lane runs in debootstrap + `systemd-nspawn`
  on that guest, sharing its kernel/network and **without** `/dev/kvm`. Neither
  is bare-metal or field evidence, and no such claim is made.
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
| rc.8 | Fixed B8/B9; historical support matrix for the rc.8 artifact; superseded as the stable base when `main` advanced. Current matrix: [rc.23](v0.4.0-rc.23-support-matrix.md). |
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
| rc.20 | Published 2026-12-17 from `6ed50f1b`; **blocked and unqualified**. After per-node credential enrollment, the Core-managed agent rejects the node-local `node_credential_path` while importing `cache.json` and exits before reporting observed state, so the tag cannot supply exact-tag evidence. The tag is immutable and was not moved. No Stage C window opened; later published successors carry the corrective fixes. |
| rc.21 | Published 2026-12-17 from `6e65a14b`; **blocked and unqualified**. Its tag contains only `CHANGELOG.md` and #1098, omits #1096/#1095, and retains the #1054 startup blocker. Exact-tag real-KVM **failed 6/6** at enrollment (run 50093303894) with zero `TenantReady` gates; fresh-host was **not run**; Stage C is **not open**. The tag is immutable and was not moved. |
| rc.22 | Published `2026-12-17T16:57:58Z` from `a353b5ea`; artifact identity and integrity verified. Exact-tag real-KVM **failed overall (3/6 passed)** in run 50099726769: m4.3/m4.4/m4.8 passed and m4.5/m4.6/m4.7 failed. Fresh-host was **withheld**; Stage C is **not open** and no window may open on this artifact. rc.22 is **non-qualifying** ([evidence](#evidence-for-rc22)). |
| rc.23 | Published `2026-12-18T00:12:11Z` from `e057da25`; artifact identity and integrity verified. It carries #1104 and the #1100 qualification-harness corrections via #1105 on top of rc.22's fixes. Exact-tag real-KVM **passed 6/6** (run 50303508733) and fresh-host **passed 4/4** (run 50313279730). A clean install of the published tarball on the nested-KVM test host `dev` began at `2026-12-18T15:00:19Z` (completion banner at `15:00:53Z`) and **opened the Stage C window**; day 1's #857 drill passed with guest-boot proof and disclosed residuals ([record](../evidence/production-readiness/v0.4.0-rc23/clean-install-day1.md)). The window is open, not complete; rc.23 is unqualified ([evidence](#evidence-for-rc23)), and a successor RC is required without moving the tag if a subsequent gate fails. |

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
- [rc.23 support matrix](v0.4.0-rc.23-support-matrix.md) — current artifact-specific matrix; exact-tag lanes passed, Stage C open (day 1 recorded, not complete), no qualification claimed
- [rc.23 release verification](../evidence/production-readiness/v0.4.0-rc23/release-verification.md) — published artifact identity and integrity
- [rc.23 real-KVM lane record](../evidence/production-readiness/v0.4.0-rc23/real-kvm-full-lane.md) — exact-tag lane passed 6/6
- [rc.23 fresh-host lane record](../evidence/production-readiness/v0.4.0-rc23/fresh-host-qualification.md) — exact-tag lane passed 4/4
- [rc.23 clean install and day-1 drill](../evidence/production-readiness/v0.4.0-rc23/clean-install-day1.md) — opened Stage C at 2026-12-18T15:00:19Z; day 1 recorded, window open not complete
- [rc.22 support matrix](v0.4.0-rc.22-support-matrix.md) — historical, non-qualifying
- [rc.22 release verification](../evidence/production-readiness/v0.4.0-rc22/release-verification.md) — published artifact identity and integrity
- [rc.22 real-KVM lane evidence](../evidence/production-readiness/v0.4.0-rc22/real-kvm-full-lane.md) — exact-tag lane failed (3/6)
- [rc.22 fresh-host lane evidence](../evidence/production-readiness/v0.4.0-rc22/fresh-host-qualification.md) — withheld after KVM failure
- [rc.21 support matrix](v0.4.0-rc.21-support-matrix.md) — historical, blocked and unqualified
- [rc.21 real-KVM lane evidence](../evidence/production-readiness/v0.4.0-rc21/real-kvm-full-lane.md) — exact-tag **failed 6/6**
- [rc.21 fresh-host lane evidence](../evidence/production-readiness/v0.4.0-rc21/fresh-host-qualification.md) — **not run** because rc.21 is blocked
- [rc.18 support matrix](v0.4.0-rc.18-support-matrix.md) — historical
- [rc.8 support matrix](v0.4.0-rc.8-support-matrix.md) — historical
- [v0.4.0 field qualification plan](../plans/2026-11-05-v0.4.0-field-qualification.md)
- [CHANGELOG](../../CHANGELOG.md)
- [Versioning policy](versioning-policy.md)
