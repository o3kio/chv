# #1396 QFB clean-baseline verification — 2027-01-01 (`1efaf7d0` baseline, `391c7cfb` candidate)

**Date:** 2027-01-01
**Verdict:** **PASS within the clean-baseline `#1396` destination-retry scope and
the control-plane-only installer firmware fix; NOT a W1.3/Q1 or `#1246`
qualification.** This is a new consolidated Qualification Fix Batch (QFB)
evidence document. It does **not** overwrite or reuse
`docs/evidence/migration-1396-retry-live-1efaf7d0.md` or any prior
qualification evidence.

**Scope:** the batch branch
`fix/1396-qfb-clean-install-firmware` starts from campaign baseline
`1efaf7d0af019b02097bb7281252e716d3b6f686` (`#1425` merge, tree
`0066d92e54b2f821db77d264b808b28d3544a7cb`) and adds one product fix commit
`391c7cfb420812aa8de628cf23500b32a0862b76` (tree
`606275a3a0c619bb593cc9320e0b57ad5bab1811`). The code diff is limited to
`scripts/install.sh`, `tests/scripts/install-role-negative.sh`,
`docs/DEPLOYMENT.md`, and `docs/install/installer-reference.md`; this evidence
document is added by the same batch pull request. No production config default,
proto, migration, capability token, TLS/mTLS, seccomp, Cloud Hypervisor pin, or
release-status change is made. No lab/product DB, config, witness, lease, or
runtime was patched to force a pass; every failed attempt and prior root
remains preserved.

**Relationship to prior `#1396` evidence:** GitHub issue `#1396` was already
closed through merged PR `#1426`, whose separate evidence document
`docs/evidence/migration-1396-retry-live-1efaf7d0.md` describes the older
nested-KVM lab run. This QFB campaign is a fresh clean-baseline campaign: it
found a clean control-plane-only installer defect on `1efaf7d0`, fixed it on
the batch branch, reran the affected lane from fresh lab state, and records the
result here without modifying, overwriting, or transferring evidence from the
prior root. This follow-up PR references `#1396`; it does not reopen the issue,
change the closure ledger, or claim a new issue closure.

**Raw evidence root (preserved, outside repository; secret-bearing/quarantined):**
`/tmp/opencode/qual-clean-1396-20270101/` (root mode `700`). Clean lab root:
`/tmp/opencode/lab-qfb-fixed2-20270101/` (root mode `700`). Both roots contain
secret material and must not be distributed. This Markdown document contains no
secret values. Failed-attempt directories and prior lab roots are preserved;
this campaign did not edit their files, and evidence was never transferred
between roots.

## 1. Truth, safety, and stop conditions

- **The newly found clean-install defect was real and fixed in the batch.**
  A clean `--role=control-plane` install on baseline `1efaf7d0` did not
  provision the pinned firmware that `chv-controlplane` bootstraps for v1
  firmware boot admission. The first live create attempt failed closed with
  HTTP 422 `BOOT_ARTIFACT_UNAVAILABLE` before any VM row was created. The fix
  provisions the same pinned firmware (or explicit override) on the
  control-plane role before starting the control plane, adds a focused role-flow
  regression test, and documents the behavior.
- **`#1396` retry paths passed end to end on the fixed candidate `391c7cfb`**
  in a fresh clean lab: create on node1 with canary continuity, successful
  migration node1 -> node3, completed-source return node3 -> node1, controlled
  pre-send destination failure with cleaned destination tombstone, and retry
  node1 -> node3 after the cleaned tombstone.
- **No boundary weakening:** locked release build; host pinned CH v53.0 and
  candidate CH v54.2 unchanged; fresh VM CH process ran production-default
  seccomp (`Seccomp: 2`, `Seccomp_filters: 1`); stord migration mTLS and agent
  mutual TLS startup posture present; no plaintext fallback; no `:8444`
  listener on the attempt-03 nodes; default-off capability tokens stayed
  absent/unadvertised; no `jwt.secret` or private-key redistribution; config
  hashes unchanged from prestate to final capture; no host-side workaround.
- **Fresh clean lab for this attempt:** attempt 03 used fresh disks seeded from
  the base image, fresh seeds/network config, fresh MACs, fresh bridges/taps,
  fresh subnets, and a fresh CP database. Prestate recorded zero VMs,
  migrations, and volumes. The old failed fixed-candidate attempt-02 lab was
  stopped and its links removed before attempt 03 launched
  (`attempts/03-fixed-candidate-migration-ready/00-context/`), with its root
  preserved. An unrelated external `q1` lab on disjoint subnets/MACs was also
  present during the attempt-03 window. At 19:40:32Z, during attempt 03's live
  run (before the first migration completed at 19:40:49Z), this campaign's
  stop operation terminated the `q1` node processes/tunnel and deleted its
  bridges/taps, interrupting the concurrent external `q1` qualification
  session; per that session's preserved incident record, three nested `q1`
  qualification VMs did not survive and `q1` was externally recovered. This
  campaign did not modify `q1` files/DB/config/evidence root, but it did cause
  cross-lab runtime disruption; no `q1` isolation/unchanged/continuity claim
  is made. The stop record is preserved at `qfb/unused-q1-lab-stop.txt`.
  Attempt-03 QFB VMs/links were not targeted and the run continued to
  completion. Attempt 03 used only its own fresh root, role installs, DBs, and
  networks; no host-wide single-lab exclusivity claim is made.

## 2. Environment, baseline, artifacts, and host guards

| Item | Value |
|---|---|
| Host | `dev`, Ubuntu 24.04 x86_64, kernel `6.8.0-155-generic`, `/dev/kvm` present |
| Clean lab nodes | node1 `192.168.127.11`/`192.168.128.11`/`10.79.0.11`; node2 CP `192.168.127.12`/`192.168.128.12`/`10.79.0.12`; node3 `192.168.127.13`/`192.168.128.13`/`10.79.0.13`; lab kernels `6.8.0-147-generic`; CP on node2 only; fresh `br-qfb-mgmt`/`br-qfb-stor`/`br-qfb-mig` and taps; fresh MAC prefix `52:54:00:41/42/43:00:01..03` |
| Fresh base assets | Base image sha256 `b1c9e511d5f0e68583f7ceffb9bceffe3544727be4ce390c255685cdda179ee9`; L3 guest template sha256 `6f9473acd33d98228d46c790240eac80d15b6a8664746961e56e6aa16fff4d54`; node qcow2 images all initially sha256 `f916b34e4258db12b911a92450529d02f6a7835c01759a18ad71cbda934418ac` |
| Campaign baseline | `origin/main@1efaf7d0af019b02097bb7281252e716d3b6f686` (tree `0066d92e54b2f821db77d264b808b28d3544a7cb`, subject `Merge pull request #1425 from o3kio/fix/1396-promote-explicit-attachment`); recorded in `qfb/baseline.txt` |
| Batch candidate | branch `fix/1396-qfb-clean-install-firmware`, commit `391c7cfb420812aa8de628cf23500b32a0862b76`, tree `606275a3a0c619bb593cc9320e0b57ad5bab1811`; fix parent `1efaf7d0`; fix message `fix(install): provision pinned firmware on control-plane role (#1396)`; final merge SHA is the merge commit of this evidence PR (not embeddable before merge) |
| Release build | Dirty-free worktree `/tmp/opencode/chv-qfb-1396-batch`; `cargo build --release --workspace --locked` 2027-01-01T18:42:11Z..18:45:17Z, exit `0`, 0 warnings/errors; rustc `1.98.1 (48a229cea 2026-09-01)`, cargo `1.98.1 (797e8a9bc 2026-08-05)`; metadata `qfb/00-build-metadata.txt` |
| Artifact | `chv-0.4.0-linux-amd64.tar.gz` sha256 `2ffa428bc025f27513003c35cb9be977a9edd90108882a129ec5f7a90541e24f`; tarball install script and batch `scripts/install.sh` sha256 `fc4aaa7bb61cad9ec61b406e68966d9193acfcbb39038f994a9c31c167869c7b` |
| Stack binaries (`0.4.0 (commit 391c7cfb, build 2027-01-01, channel stable)`) | `chv-agent` `5fdac404d954d3e8682d27cdd479ae1bb8564ac8bfa912839e4da29cf9e33ad0`; `chv-controlplane` `d45abb3e5a7c48f3682d11655d3c60cf238d8659fd3c5c70882f934080f464db`; `chv-stord` `7b7eb2a865dcd565d7d57eff2fefdb836c23d857c0f4513d5148359396c35674`; `chv-nwd` `8d23e6787c3503223e741a3dfd10b3462ccca790a47e33db9378b997007224d2`; `chvctl` `4f5378fad2da324078714e5983be51094bab3ba5d1df03e63c0553faa223ad0c`; `chv-monitor-agent` `440476af31d1b5113873e172e0c391e4193c0488a258ebaec5f90b769205cde9`; `chv-node-join` `fa4f9d2eb78c1533dd0896fdae8f9079415ccadeed6a5cc706fef749fd257b16`; installed `/usr/bin/chv-*` hashes matched stage on all role nodes |
| Host CH pin (unchanged) | `/usr/local/bin/cloud-hypervisor` v53.0 sha256 `448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc`; also present at `/usr/bin/cloud-hypervisor` on node1/node3 |
| Candidate CH | patched v54.2 sha256 `987a2323621bdde5c13db1e53a5f69796d862eb0d44530713aca890e91af7f02` at `/opt/chv-qual/v54.2/cloud-hypervisor`; `ch-remote` sha256 `474a08058bd1e2d41d5b15b6e96f4cda532c7dd0513e8246cb1a566007af8f64`; not an upstream release artifact |
| Firmware provisioning | CP-only install on node2 produced `pin_match: true` provenance and `/var/lib/chv/hypervisor-fw` 4,194,304 bytes sha256 `dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624`; node1/node3 role installs produced the same pinned firmware; CP startup logged registered firmware boot artifact and boot create used firmware mode |
| Migration TLS | Fresh migration PKI; CP and node1/node3 migration TLS state `READY`; CA fingerprint `18:83:5C:36:01:CC:FB:51:4E:C5:CB:52:CE:02:CB:B7:68:20:51:A7:8A:1F:A3:0B:7F:B4:16:2C:C7:0D:F9:9D`; dedicated migration signing secret loaded (`migration authorization minting enabled`); stord receiver mTLS required on `10.79.0.11:50052` and `10.79.0.13:50052` |
| Network / storage | Fresh network `aacf5fb46ac3f6811272476c37692905` (`qfb-mig-120`, VLAN 120, uplink `bond0`, CIDR `10.79.120.0/24`, bridge `br-aacf5fb4e4f0`); NFS export `192.168.128.13:/srv/chv-export` mounted on node1/node3 with `fsid=0000000000000000`, probe/freshness checks passed; VLAN teardown/readd checks passed during provisioning |
| Prestate / host guard | `live/01-prestate/prestate.txt` (19:36:25Z) and `live/01-prestate/host-guard-prestate.txt` (19:36:28Z) record verified worktree `391c7cfb`/tree `606275a3...`, CP empty VM/volume/migration state, node DBs empty/absent, no attempt-03 VM/staging/process state, and NFS/VLAN ready; host guard prestate records pre-existing legacy host services and separate `q1` lab processes; final guard records `q1` processes/links absent after this campaign's 19:40:32Z stop and legacy host services unchanged; prestate source hashes in section 8 |
| Final host guard / security capture | `live/10-host-guard-final/host-guard-final.txt` (19:42:47Z); `live/08-final-security-capture/capture.txt` (19:42:31Z); `live/07-post-stability/post-stability.txt` (19:42:24Z); config comparison `live/09-config-prepost-check/config-prepost-comparison.txt` (19:42:40Z, 7 config hashes checked, 0 mismatches, PASS) |
| Secret scans | Pre-live prescan PASS: 60 required sources loaded, 47 secret values checked, 362 files / 2,262,532 bytes, 0 hits. Final raw scan PASS: 60/60 sources loaded, 47 values checked, 533 files / 3,030,617 bytes, 0 exact hits, 0 PEM marker files, 0 `jwt_secret` assignment files. Archive-aware scan PASS: same raw counts, 0 archives inspected, 0 archive secret-bearing files (values/contents never printed). |

## 3. Attempt history, new defect, and batch fix

### 3.1 Attempt 01 — baseline `1efaf7d0` clean CP-only install failure

- Fresh clean lab attempt 01 installed the control plane with
  `scripts/install.sh --role=control-plane` and workers with
  `--role=node`. The role installer provisioned `/var/lib/chv/hypervisor-fw`
  on node1 and node3 but not on node2.
- `chv-controlplane` startup logged that the configured firmware artifact was
  unavailable and v1 firmware boot dispatch would fail closed; the clean CP DB
  `boot_firmware_artifacts` table was empty.
- VM create on node1 failed closed before creating any VM row: HTTP status
  `422`, response code `BOOT_ARTIFACT_UNAVAILABLE`,
  `"firmware boot requires a registered firmware artifact identity for this
  architecture"`.
- Evidence preserved unmodified under `attempts/01-create-vm-node1/` and
  `attempts/01f-controlplane-firmware-defect/` (read-only diagnosis; no DB or
  product file patched). The failed attempt 01 lab was stopped and preserved
  (`qfb/attempt-01-lab-stop.txt`).

### 3.2 Batch fix `391c7cfb`

- Commit `391c7cfb` adds `copy_firmware` followed by `download_firmware` in
  `scripts/install.sh`'s `--role=control-plane` branch before
  `install_control_plane_role`. The explicit `INSTALL_CHV_FIRMWARE_OVERRIDE`
  path still wins through `copy_firmware`; otherwise the existing pinned
  download/provenance/fail-closed behavior is used. The node-only
  `install_cloud_hypervisor` flow is unchanged.
- `tests/scripts/install-role-negative.sh` gains a control-plane role-flow
  regression test that stubs network/service/destructive steps and asserts
  the exact invocation order `setup_user_and_dirs`, `copy_firmware`,
  `download_firmware`, `install_control_plane_role` (each once), and that
  `install_cloud_hypervisor` is not invoked.
- `docs/DEPLOYMENT.md` and `docs/install/installer-reference.md` document the
  control-plane firmware provisioning and fail-closed consequence.
- Targeted verification: `bash tests/scripts/install-role-negative.sh`
  exited `0` with `install role negative test passed.` The actual preserved
  run log (`qfb/post-review-verification/install-role-negative/`, captured
  20:28:47Z..20:28:49Z at evidence commit `5843b228`, code commit `391c7cfb`
  / tree `606275a3...`, clean worktree, `exit_code=0`) is recorded
  post-review after an earlier independent review noted that the pre-review
  targeted invocation had not been saved as a log.

### 3.3 Attempt 02 — fixed candidate, preserved provisioning/config failure

- Attempt 02 ran the same fixed candidate `391c7cfb` in clean lab
  `/tmp/opencode/lab-qfb-fixed-20270101`. The fixed CP-only install verified
  `/var/lib/chv/hypervisor-fw`, provenance `pin_match: true`, and one
  `boot_firmware_artifacts` row; worker role installs exited `0`.
- VM creation in attempt 02 succeeded first: HTTP `200`, VM
  `584f39b862753d424a145cecd36d44f9`, volume
  `03d3819852fa68ea04a7166e444865a1`, lease id `1`, Running on node1. Then
  migration start failed with HTTP 409 `MIGRATION_TLS_MATERIAL_MISSING`
  before any migration was created. Diagnosis was campaign
  provisioning/config ordering and incomplete migration material setup, not a
  product defect; no product code change was made between attempts 02 and 03.
  Evidence is preserved under `attempts/02-fixed-candidate/` (including
  `live/01a-create-vm-node1/` and
  `live/02-migrate-node1-to-node3/10-start.stderr`).
- The attempt 02 lab was stopped gracefully after evidence preservation and
  its root preserved; old `tap-qfb-*`/`br-qfb-*` links were removed
  (`attempts/03-fixed-candidate-migration-ready/00-context/`). `q1` lab
  links/VM/tunnel were left untouched by that attempt-02 cleanup. At
  19:40:32Z, during attempt 03's live window, this campaign's stop record at
  `qfb/unused-q1-lab-stop.txt` terminated the `q1` VMs/tunnel and deleted
  `q1` links, interrupting the concurrent external `q1` session; that session
  later externally recovered/restarted it (section 6).

### 3.4 Attempt 03 — fresh clean lab, corrected provisioning, passing live run

- Fresh attempt 03 lab launched 2027-01-01T19:13:51Z at
  `/tmp/opencode/lab-qfb-fixed2-20270101` on fresh disks/subnets/MACs/taps;
  all three hosts booted clean with no `/etc/chv`, no `/var/lib/chv`, and
  `/dev/kvm` present.
- Failure history during campaign provisioning was preserved without product
  changes: migration PKI r1 had wrong migration IPs
  (`02-provisioning/02-migration-pki-r1-failed-wrong-ip.txt`); node3 NFS
  package install hit unattended-upgrades dpkg lock retries r1/r2/r3
  (`02-provisioning/14-node3-nfs-apt-r*.txt`); migration identity verify r1
  treated the `current` symlink as a directory
  (`02-provisioning/23-node1-migration-identity-verify-r1-failed-current-is-file.txt`).
  Corrected provisioning then completed: CP-only install rc `0` with pinned
  firmware verified and boot artifact registered; node1/node3 role installs
  rc `0`; migration PKI/material installed; NFS/VLAN ready; CP migration
  signing secret/CIDR configured; workers enrolled and healthy; network
  `aacf5fb46ac3f6811272476c37692905` created; CP migration TLS `READY` for
  node1/node3.
- Clean prestate captured 19:36:25Z; then all live stages below passed.

## 4. `#1396` executed results (attempt 03, fresh clean lab)

All migrations used the fixed-candidate `chvctl migrate start` with
`--mode shared_storage_memory --output json` and runtime admin auth (token
value never recorded). Fresh VM name `qfb1396-fixed2-391c7cfb`, canary
`QUAL_CANARY=QFB_FIXED2_391C7CFB_20270101`.

### 4.1 Fresh create and canary

- `live/01a-create-vm-node1/`: create accepted 2027-01-01T19:36:39Z, HTTP
  `200`, `task_id=def6c7820e8bd05dc7d1e1a4525ebbd7`,
  `vm_id=9f09d50d64561e78ff4facc161cff6fc`, volume
  `384356ae2d8996d602a9f0492fac15a0`, lease id `1`; boot mode `firmware`.
- `live/01b-canary-confirm/canary-confirm.txt` (19:38:52Z..19:40:15Z):
  guest boot id `8e6a3cdd-fdf7-4aa8-a26d-eb674daaa4b0`; stable heartbeats
  with expected canary; CH pid `9664`, candidate v54.2, `Seccomp: 2`,
  `Seccomp_filters: 1`; CP placement node1; node1 Core/attachments present,
  peer not live; export node3; witness exact-volume owner node1 epoch 1 held.
  Result `PASS`.

### 4.2 Successful migration and completed-source return

- **node1 -> node3** (`live/02-migrate-node1-to-node3/`): task/migration
  `mig-MigrateVm-da8cc59cb049f0272f9051bc1825cc93`; start rc `0`; completed
  `2027-01-01T19:40:49Z`, error null; VM Running on node3; node3 staging
  `activated` (epoch 2), destination record `completed`; source node1 record
  `completed` then superseded on later return; CP migration `Completed`,
  handoff epoch 2, cleanup pending 0; all checks PASS.
- **node3 -> node1 completed-source return**
  (`live/03-return-node3-to-node1/`): task/migration
  `mig-MigrateVm-db7ae03b4644cacbc0a5d8044d9d88f5`; completed
  `2027-01-01T19:41:14Z`, error null; VM Running on node1; node1 staging
  `activated` (epoch 3), destination record `completed`; CP migration
  `Completed`, handoff epoch 3, cleanup pending 0; all checks PASS.

### 4.3 Controlled pre-send failure and cleaned destination tombstone

- `live/04-prefailure-node1-to-node3/`: node3 `chv-nwd` was stopped before
  migration start while node3 agent remained active. Migration
  `mig-MigrateVm-3302a6651fa2888a705c99631271863d` progressed
  `PreflightPassed` -> `Failed` at 19:41:33Z with
  `MIGRATION_DEST_UNREACHABLE: destination Core migrate refused:
  RUNTIME_UNAVAILABLE destination migration
  mig-MigrateVm-3302a6651fa2888a705c99631271863d is Refused; refusing to
  advertise a receiver endpoint: network unavailable: nwd — transport error`.
- Node3 destination cleanup advanced staging `staged 3 -> cleaned 4`
  (`cleaned_at=2027-01-01T19:41:33.917Z`); destination record became
  `refused` at `2027-01-01T19:41:33.920Z`. VM stayed Running on node1;
  CP lease id 1 stayed owner node1 epoch 3 `held`; the prepared handoff to
  node3 (handoff epoch 4) was released with reason `vm_delete`; witness
  remained owner node1 epoch 3 held; node3 `source_reminders` retained the
  stale-source reminder only. Node3 `chv-nwd` restarted successfully before
  retry (main pid `43053`). Result `PASS`.

### 4.4 Retry after cleaned destination tombstone (PASS)

- `live/05-retry-after-prefailure-node1-to-node3/`: task/migration
  `mig-MigrateVm-6f264d6751331d23dabeeeb3ad276d86`; start rc `0`; poll
  sequence `PreflightPassed` -> `Prepared` -> `Transferring` -> `Completed`
  at 2027-01-01T19:42:01Z, error null; VM Running on node3. Retry staging
  `activated` (5 -> 6) at `19:42:01.755Z`; retry destination record
  `completed`; prior failed staging `mig-MigrateVm-3302a6...` remained
  `cleaned` (3/4) and record remained `refused`; source node1 retry record
  `completed`; CP migration `Completed`, handoff epoch 5, cleanup pending 0;
  lease id `1` owner node3 epoch 5 `held`; witness owner node3 epoch 5 held;
  all checks PASS.

### 4.5 Runtime proof, post-stability, and final state

- `live/06-runtime-proof/runtime-proof.txt` (19:42:17Z) and
  `live/07-post-stability/post-stability.txt` (19:42:24Z):
  VM `9f09d50d64561e78ff4facc161cff6fc` Running on node3; CH pid `44180`,
  candidate v54.2 sha256 `987a...`, `Seccomp: 2`, `Seccomp_filters: 1`;
  same guest boot id `8e6a3cdd-fdf7-4aa8-a26d-eb674daaa4b0` and canary
  continuity; node1 peer Core not live and no peer CH process; node3 vm-config
  had exact volume disk `384356ae...` (raw, direct, NFS) plus runtime seed ISO
  `_disk0` (read-only, non-direct, no serial/QoS); node1 and node3 each had
  exactly one attached stord session for the fresh volume; export node3
  witness owner node3 epoch 5 held; services active with 0 restarts; result
  `PASS`.
- `live/08-final-security-capture/capture.txt` (19:42:31Z) and
  `live/10-host-guard-final/host-guard-final.txt` (19:42:47Z):
  CP DB integrity ok: `1` VM (node3), `1` volume, `5` operations,
  `4` migrations (`3` Completed, `1` Failed), `1` volume lease held on node3
  epoch 5; node1/node3 Core DB integrity ok; node3 Core has `1` VM running
  plus retry/prior staging and records; node1 Core VM state stopped/otherwise
  not live; stord DB integrity ok with one fresh-volume session per worker;
  all pre/post config hashes unchanged.
- Final CP node feature capabilities on node1/node3 were only
  `["live-migration","live-migration.shared-storage","live-migration.memory-stream-tls","hugepage-accounting"]`
  (no default-off token advertised). Both workers projected `TenantReady` /
  `Healthy`.

### 4.6 Deterministic negative-refusal coverage and live limitation

- `attempts/14-negative-refusal-deterministic-tests-391c7cfb-r2/` ran
  against the clean batch worktree at commit `391c7cfb`, tree
  `606275a3...` (`00-context.txt`: commit/tree match, worktree clean):
  **34 targeted nextest invocations, 36 tests run, 36 passed, 0 failed, all
  34 invocation exits zero**. Result `PASS`.
- The first negative-test harness run
  (`attempts/14-negative-refusal-deterministic-tests-391c7cfb/`) is
  preserved unmodified; it rejected passing tests due to a harness/script
  exit/threshold bug, which was corrected in the rerun script under
  `scripts-attempt03-attempt14-rerun/attempt14-negative-tests.sh`.
- Coverage includes Core store refusal of unrelated/corrupt tombstones,
  exact-owned tombstone provenance, cleaned tombstone reopen with preserved
  provenance, cleanup tombstone exact revival, tampered/cleaned/non-staging/
  empty-attachment VM-row validation, CP reaper terminal cleanup/cancel/reap
  observation boundaries and fail-closed races, role-scoped marker
  classification, runtime source seed `_disk0` and completed-source
  owned-VMM/live-IO/dead-owner behavior, and `#1425` explicit attachment-id
  retention/propagation through stord standby/promote replay, API defaults,
  agent hints, renewal promotion, mismatch fail-closed, and destination
  standby/activation/forward-completion paths.
- **Live malformed/mismatched/self/non-staging tombstone refusal is
  NOT EXECUTED.** Producing those live refusal classes would require
  fabricating or mutating production Core DB rows/staging provenance or
  injecting a mismatched tombstone. Per campaign safety rules no host/lab/
  product DB/config/witness/lease/runtime/evidence patching is performed to
  force a qualification result. The deterministic tests cover the refusal and
  provenance-fencing paths; no live negative-refusal claim is made.

## 5. Gates and build verification

- Targeted test: `bash tests/scripts/install-role-negative.sh` exited `0`
  (`install role negative test passed.`); post-review preserved log at
  `qfb/post-review-verification/install-role-negative/output.log` and
  `meta.txt` (code commit `391c7cfb`, evidence commit `5843b228`, clean
  worktree, 20:28:47Z..20:28:49Z).
- Full repository gates on `391c7cfb` in
  `/tmp/opencode/qual-clean-1396-20270101/qfb/gates-391c7cfb/`:
  - `cargo fmt --all --check` exit `0` (19:51:32Z..19:51:40Z)
  - `cargo check --workspace --locked` exit `0` (19:51:40Z..19:52:51Z)
  - `cargo clippy --workspace --all-targets --locked -- -D warnings` exit `0`
    (19:52:51Z..19:54:47Z)
  - `cargo test --workspace --doc --locked` exit `0` (19:54:47Z..19:56:25Z)
- Full `cargo nextest run --workspace --locked --no-fail-fast` from a short
  trusted worktree path `/root/git/q1396` at the same commit/tree: exit `0`,
  `8334` tests passed, `34` skipped, recorded 2027-01-01T20:08:47Z..20:14:09Z
  in `qfb/gates-391c7cfb-short-path/nextest-workspace.log` and `.meta`.
- Long-path `/tmp` worktree nextest attempt failed `15` of `8334` tests
  (`8319` passed, `34` skipped): `12` `UnsafePath` panics in
  `linux_observation::tests`, `1` assertion failure in
  `process::tests::adopted_vm_handle_revalidates_successfully`, and `2`
  `AF_UNIX` `SUN_LEN` failures (`"path must be shorter than SUN_LEN"`). The
  13 path-trust failures come from tests creating `TempDir` under the worktree
  `/tmp/opencode/chv-qfb-1396-batch` (an ancestor under mode `1777` `/tmp`
  rejected by `require_trusted_directory`), not product regressions. A longer
  trusted-path worktree `/root/git/chv-qfb-gates-391c7cfb` still failed the
  same `2` `SUN_LEN` tests (`8332` passed, `2` failed, `34` skipped); the
  shortest worktree `/root/git/q1396` (path length `15`) passed all `8334`
  tests. Logs are preserved under `qfb/gates-391c7cfb/`,
  `qfb/gates-391c7cfb-trusted-path/`, and
  `qfb/gates-391c7cfb-short-path/`; all runs used the identical
  commit/tree and workspace lockfile.
- UI build: Node `v22.17.0` / npm `10.9.2` build passed exit `0`
  (`qfb/gates-391c7cfb-short-path/ui-build.log`, `ui-build.meta`, and
  `ui-build.context.txt`, 20:14:13Z..20:14:28Z); host default Node `v18.19.1`
  attempt failed (`ui_exit=1`) and is preserved under
  `qfb/build-attempt1-node18/` and recorded in `qfb/00-build-metadata.txt`.
- Documentation checks on the finished batch head: post-review `make docs-check`
  and staged `git diff --cached --check` exited `0` after correcting this
  evidence document (`qfb/post-review-verification/docs-check/check-final.log`).

## 6. Security, seccomp, TLS, host guard, and secret posture

- **Seccomp preserved:** the fresh VM CH process on node3 (and initial node1
  process) ran candidate v54.2 with `Seccomp: 2`, `Seccomp_filters: 1`; no
  seccomp weakening or process restart workaround.
- **TLS/mTLS preserved:** stord reports `storage migration mTLS enabled`,
  receiver listening with `mTLS, client auth required` on
  `10.79.0.11:50052` and `10.79.0.13:50052`; agents report agent gRPC TCP
  listener `mTLS required; client certificate CN enforced` with
  `allowed_client_identity=chv-controlplane-client`; CP reports `gRPC TLS
  configured successfully`, migration authorization minting enabled with
  dedicated signing secret, and CP migration TLS material `READY`; agents
  report console/boot-log service unavailable/refused with legacy
  shared-secret fallback refused.
- **Default-off gates stayed off/unadvertised; no new port:** CP
  `node_feature_capabilities` advertised only the four existing tokens on
  node1/node3; weak/default-off-gate config scan returned
  `no_weak_or_default_off_gate_config_matches` on all nodes; every node
  returned `no_8444_listener`. Listeners remained management/migration/
  metrics services only (node2 CP `:8443`, `:8080`, `:9103`, `:443`, `:80`;
  workers `:9443`, `:9101`, `:9102`, `:9901`, migration `:50052`, NFS/SSH).
- **Configs/secrets unchanged and roles scoped:** prestate vs final config
  hash check passed `7` hashes / `0` mismatches; `/etc/chv/jwt.secret`,
  encryption key/env, initial admin password, and CP private keys existed
  only on node2; node1/node3 lacked CP/JWT/encryption keys and had their
  worker keys/configs; migration signing secret present unchanged on all
  nodes (values never printed). CP only ran on node2 and workers only ran
  worker services.
- **DB/runtime preservation:** CP, node1 Core, node3 Core, and stord DBs all
  reported `integrity_check ok` at final capture; no old lab state was carried
  into the fresh lab. Final fresh-volume export listing contained only the
  fresh VM volume plus the guest template; witness and lease stayed exact
  volume owner node3 epoch 5 held; no witness/DB/config patching.
- **Secret scans and quarantine:** pre-live prescan, final raw scan, and
  archive-aware scan all passed with 60 required secret sources loaded, 47
  secret values checked (values never printed), 0 secret hits, and 0
  archive warnings/flags. The current evidence root
  `/tmp/opencode/qual-clean-1396-20270101`, attempt-03 lab root
  `/tmp/opencode/lab-qfb-fixed2-20270101`, and `/tmp/opencode/lab-q1-20270101`
  are mode `700`; preserved earlier lab roots
  `/tmp/opencode/lab-qfb-fixed-20270101` (attempt 02) and
  `/tmp/opencode/lab-clean-1396-20270101` (attempt 01) are mode `755` with
  `secrets/` subdirectories mode `700`. Secret-bearing material is kept in
  restricted `secrets/` paths and never distributed; this Markdown contains
  no secret values.
- **Prior/parallel lab handling and stop:** the old failed fixed-candidate
  attempt-02 lab was stopped at 19:12:55Z..19:13:28Z before attempt 03 and its
  links removed; its root is preserved untouched
  (`attempts/03-fixed-candidate-migration-ready/00-context/`). An unrelated
  concurrent external `q1` lab on disjoint subnets/MACs was live during the
  attempt-03 window. At 19:40:32Z this campaign's stop operation at
  `qfb/unused-q1-lab-stop.txt` terminated all three `q1` node processes
  (`3013025`, `3013028`, `3013033`) and tunnel (`3052002`), deleted all three
  `br-q1-*` bridges and nine `tap-q1-*` links, and recorded
  `remaining_q1_links=0` while preserving all `12` `qfb` links. The record's
  `unused`/`idle` label was inaccurate: it interrupted an active external
  `q1` qualification session. That session's preserved incident
  record (`/tmp/opencode/qual-w13-q1-1efaf7d0-20270101/attempts/07-live-q1-matrix/incident-20270101T1940Z-external-lab-stop/README.md`)
  states that three nested `q1` qualification VMs did not survive the stop,
  `q1` qcow2 files passed `qemu-img check`, and the external owner recovered
  the lab. This campaign did not edit `q1` files/DB/config/evidence root and
  no evidence was transferred, but the cross-lab runtime disruption is
  explicitly disclosed; no host-wide single-lab exclusivity or `q1`
  continuity/unchanged claim is made. After all attempt-03 live evidence,
  deterministic tests, and gates were captured, the attempt-03 lab VMs and
  tunnel were stopped at 20:20:13Z..20:20:38Z and only `qfb` links were removed,
  leaving externally recreated `q1` links (`12`) intact; its root is preserved
  (`qfb/attempt-03-lab-stop.txt`, a non-secret operational record added after
  the 19:43Z scans). Host legacy services remained unchanged.

## 7. Preserved history, residuals, and explicit non-claims

- **Preserved failed/partial history (no evidence transfer):**
  - `attempts/01-create-vm-node1/` and
    `attempts/01f-controlplane-firmware-defect/`: baseline clean-install
    firmware failure diagnosis.
  - `attempts/02-fixed-candidate/`: fixed-candidate attempt 02 preserved
    provisioning/config migration TLS failure; old fixed lab root preserved.
  - `attempts/03-fixed-candidate-migration-ready/02-provisioning/`: preserved
    PKI/IP, node3 apt dpkg-lock, and identity-verify retry evidence.
  - `attempts/14-negative-refusal-deterministic-tests-391c7cfb/`: preserved
    failed r1 harness run; sibling `...-r2/` is the passing run.
  - `qfb/gates-391c7cfb/`, `qfb/gates-391c7cfb-trusted-path/`: preserved
    long-path `/tmp` nextest environment/path failures (`13` path-trust plus
    `2` SUN_LEN) and trusted-path SUN_LEN failures; shortest-path run passed
    all `8334` tests.
  - `qfb/build-attempt1-node18/` and Node22 build logs: preserved UI build
    environment failure and passing run.
  - Script/config snapshots and diffs under
    `attempts/03-fixed-candidate-migration-ready/04-script-adaptation/`
    (immutable adapted scripts under `scripts-attempt03-20270101/`, original
    scripts untouched; prescan PASS 60 sources / 47 values / 362 files /
    2,262,532 bytes / 0 hits).
- **Residual items:**
  - Live malformed/mismatched/self/non-staging tombstone refusal remains
    **NOT EXECUTED** as described above; only deterministic refusal coverage
    is claimed.
  - The clean control-plane host has only the control-plane role packages
    (no worker binaries/DBs by design); no all-in-one role claim is made.
  - Provisioning encountered transient node3 unattended-upgrades dpkg lock
    contention and required retries; preserved without product changes, no
    product stability claim beyond the recorded clean attempt.
  - Attempt 03 lab was fresh and healthy; no old-lab poisoned state repair or
    node exclusion claim is made for this root.
  - This campaign's `q1` stop at 19:40:32Z interrupted an unrelated concurrent
    external `q1` qualification session on disjoint subnets/MACs; the `q1`
    session's preserved incident record states its three nested qualification
    VMs did not survive and `q1` was externally recovered. This campaign did
    not edit `q1` files/DB/config/evidence root and no evidence was transferred
    between roots, but no host-wide single-lab exclusivity, `q1` isolation, or
    `q1` continuity claim is made. Attempt-03 QFB VMs/links/evidence were not
    targeted and the run continued to completion.
- **Explicit non-claims:** this evidence does not qualify W1.3/Q1, `#1246`,
  E07/E08/E09, or any capability; it makes no pin move/advisory closure, no
  `#1262` row adoption, no enablement or release-status change, and no claim
  that `local_precopy` `tcp:`/`unix:`, unexecuted live negative-refusal
  cases, all-in-one role, or full pin/security approval passed. Cloud
  Hypervisor remains pinned to v53.0 with its recorded advisory exposure.
  This document is a clean-baseline QFB record for the firmware installer fix
  and `#1396` retry paths; it does not modify the already-merged prior
  evidence document, closure ledger, or issue closure decision from `#1426`.

## 8. Key raw artifact hashes

Key files under `/tmp/opencode/qual-clean-1396-20270101/` (per-directory
`SHA256SUMS` also exist for 13 of the 14 attempt 03 live stages; all except
`07-post-stability`):

- `qfb/baseline.txt` `254a097db64c26c38bea413e17469d1215024b09e82b139b64d81b3a7801c689`
- `qfb/00-build-metadata.txt` `c44443879a117f2a904de3223e149b38f97f00506898f4357839220297dfa890`
- `attempts/01f-controlplane-firmware-defect/README.txt` `dc032b6e7e56ee83e3560ac58adbee2a616bc23eca475036f3b6af254d639a15`
- `attempts/01f-controlplane-firmware-defect/failure-response.json` `6945c32eafec34bc1cbf1c64ff4a284c57c5e0a93f54375f4062783fa1e30efa`
- `attempts/02-fixed-candidate/live/02-migrate-node1-to-node3/10-start.stderr` `b33e58b4c31aad93ebfb34e229e11663090773bddd2005729d67353b1e722004`
- `attempts/03-fixed-candidate-migration-ready/live/01-prestate/prestate.txt` `e6af3c924721dd14c5ea8a68a35bf10aa0fc9dd3fa2ff5d0dbb07d8a25f76cd2`
- `attempts/03-fixed-candidate-migration-ready/live/01-prestate/host-guard-prestate.txt` `34dd307e1e1353cf58c70fd4670e642a1d3ef9aba70d2a92fc00e27ad12739e3`
- `attempts/03-fixed-candidate-migration-ready/live/01a-create-vm-node1/request.json` `c6b4ceb5f1f863d39c605802515a347b31c1a75fde7490ef11a3d53c0cd74338`
- `attempts/03-fixed-candidate-migration-ready/live/01a-create-vm-node1/response.json` `266f8eee9c52cb6e7e5f85713fe55a38deef8ede3c1efab519c69fbf3ca665b5`
- `attempts/03-fixed-candidate-migration-ready/live/01b-canary-confirm/canary-confirm.txt` `3bd84c5373a63d927249232d5c5a8d7ad81fc9c449683d00024124f4eeffd369`
- `attempts/03-fixed-candidate-migration-ready/live/02-migrate-node1-to-node3/40-result.txt` `60a28d9926feeb2b940cf16e8693ad3ae8602d00cb7c74e1cabb9e0dd799a7bf`
- `attempts/03-fixed-candidate-migration-ready/live/03-return-node3-to-node1/40-result.txt` `67a715264e11c8c479f42d5fcd56858a44dd07a9a108c56dc804b51840841356`
- `attempts/03-fixed-candidate-migration-ready/live/04-prefailure-node1-to-node3/50-result.txt` `c848cd38e1a22cd329a57283a7b6261ee47b8dc9b139ee58b14167e289e55930`
- `attempts/03-fixed-candidate-migration-ready/live/05-retry-after-prefailure-node1-to-node3/50-result.txt` `d731b8257e17891cab920958936ebf6fd7a534c56235634557efda526bd63382`
- `attempts/03-fixed-candidate-migration-ready/live/06-runtime-proof/runtime-proof.txt` `6b01477caef9e5f94e6ce4b72f5a50f2a59e7643c15136b5bf604737f88c8602`
- `attempts/03-fixed-candidate-migration-ready/live/07-post-stability/post-stability.txt` `6fc85d0b34224158e310a5988ed2421fc83be2510af0753a6f8240b47f5740f7`
- `attempts/03-fixed-candidate-migration-ready/live/08-final-security-capture/capture.txt` `e273f12018346b6170aa71caaf643b3cf3d8e621e30fe9d61f2c0fd755b78918`
- `attempts/03-fixed-candidate-migration-ready/live/09-config-prepost-check/config-prepost-comparison.txt` `307fb477b96cb5c32142be080618e42ed705319a4689c90007a5dabc4d12b4f7`
- `attempts/03-fixed-candidate-migration-ready/live/10-host-guard-final/host-guard-final.txt` `3f0a859d65fdc90091913f2047cfd545bc7fa8cd3e4de7fc455bb3256e323951`
- `attempts/03-fixed-candidate-migration-ready/live/13-secret-scan/scan.txt` `1e989418991056444d7078d739a47e12446b5ac97d8a22a43b2268501e71cc03`
- `attempts/03-fixed-candidate-migration-ready/live/14-secret-scan-archives/scan.txt` `5f937f879fcda874e2da3caea99f2a3f8f7ec7020ce40a7a55fb2420b052297a`
- `attempts/14-negative-refusal-deterministic-tests-391c7cfb-r2/30-result.txt` `f237bed326e75a3f1a2342a31379d419e6dd57f2d2e26e8305c7da703726ebd3`
- `qfb/gates-391c7cfb/summary.txt` `ae6942f5f01a3fc0b6c65c257461aed4298729f7fabbf610f79053fc4cf84aed`
- `qfb/gates-391c7cfb-short-path/nextest-workspace.meta` `c6db76bfd04f5ceae14fcb64e9f466ab0b5468c4232cffb26c1b5e67b01e0d2e`
- `qfb/gates-391c7cfb-short-path/ui-build.meta` `50969d5b7388b94e3403bfd8896d1f8b141cd169f9c041a8350ba72dcb104826`
- `qfb/unused-q1-lab-stop.txt` `5c84aec54182ee73103c43d5866229d1c04da7aeafb51547d2627700e777f2d6`
- `qfb/attempt-03-lab-stop.txt` `93381ba80922ad8fd6df1cd0d30793f7b3d6e84cfac4f1ae3de8fce9e4ff55e1`
- `qfb/post-review-verification/install-role-negative/output.log` `3f2260963aa424148d705be11d4e8c79a88de0107b5797fc426114896e227405`
- `qfb/post-review-verification/install-role-negative/meta.txt` `793f8cfc3120a33660fd0c25ccd38eff145d7e5da0eef1078af02953f1e47c2a`
