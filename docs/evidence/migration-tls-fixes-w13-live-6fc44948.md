# Post-W1.3 migration fixes live verification — 2026-12-31 (`6fc44948`)

**Date:** 2026-12-31
**Verdict:** **FAILED / NOT QUALIFIED / PARTIAL FIX EVIDENCE.** The live
campaign independently built and exercised merged post-W1.3 fixes `#1395`,
`#1396`, `#1397`, and `#1398` from clean baseline
`origin/main@6fc44948e3cbb31765cb95f13d019ee163109e2f`. It verified the
`#1395` shared-storage witness promotion/source-hint retirement path, the
`#1397` pre-send cleanup/restart startup-integrity path, and the `#1398`
node3 VLAN capability withholding/synchronous refusal path. It did **not**
complete `#1396` end-to-end destination retry because a new destination
preflight defect was reproducibly observed, and several required live
negative/legacy checks were not executed without forbidden DB/runtime
patching. No full W1.3 or `#1246` qualification, approval, enablement, pin
move, issue closure, or release-status change is claimed. Cloud Hypervisor
remains pinned to v53.0
(`448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc`).

**Scope:** docs/evidence only. No production code, config default, capability
token, proto, migration, seccomp/TLS setting, CH pin, lab DB/runtime directory,
node3 module/disk, release status, or issue state was modified by this work.
All failed/partial attempts are preserved unchanged.

**Raw evidence root (preserved, outside repository; SECRET-BEARING):**
`/tmp/opencode/qual-w13-fixes-6fc44948/` (130 MiB, 197 manifest-covered files,
including `attempts/`, `scripts/`, `old-state/`, and `archive/`).
The root contains manifest-covered compressed pre-deploy `/etc/chv` backups
under `old-state/configs/` with real secret material (private keys, signing/JWT/
encryption secrets, bootstrap tokens, initial admin password, env files); it
**must not be distributed**. Original files and manifest-covered contents remain
unchanged. Post-erratum permissions are `700` on the root, `archive/`,
`old-state/configs/`, and additive `erratum/` directory, and `600` on the three
config archives and erratum files; additive erratum files live under `erratum/`
outside the original 197-entry manifest (see §3).
Raw archive manifest: `archive/SHA256SUMS` (197 entries; manifest sha256
`1d41536773a329009c0dd8c2f50fcc3f9b5f0ce8e2fa2dde850b37b72b7cf251`),
recorded in `archive/SHA256SUMS.sha256`;
archive README sha256
`ed531bb6645910965955080af259d1b9c4d723d69d3971b634a886ccc13d4b3e`.

## 1. Non-negotiable truth and stop decision

- **Not qualified.** The executed evidence is partial fix verification, not a
  W1.3 full-stack qualification or `#1246` qualification. The required
  `#1396` end-to-end retry did not succeed; full `local_precopy` `tcp:`/`unix:`
  and cleanup/orphan-sweep reaper convergence were not executed; several live
  negative/tamper and legacy non-VLAN checks could not be executed without
  forbidden DB mutation or new VM/volume creation.
- **New defect observed.** Destination Core migration preflight fails closed
  with a conflict-probe I/O error when a stale stopped local runtime directory
  exists without `vm.sock`:
  `destination conflict probe failed: io error on /var/lib/chv/agent/vms/<vm>/vm.sock: No such file or directory (os error 2)`.
  This was reproduced in attempts 20 (`db64...` to node1), 34 (`9d10...` to
  node1), and 36 (`9d10...` to node1 after prior cleaned staging). It is
  reported separately below and was **not** patched.
- **No boundary weakening:** locked release build; host/pinned CH v53.0
  unchanged; candidate v54.2 unchanged; fresh `#1395` source/destination CH
  processes used production-default seccomp (`Seccomp: 2`,
  `Seccomp_filters: 1`); no plaintext migration fallback; no new node `:8444`
  or new node port; no new `jwt.secret`/private-key deployment to lab nodes by
  the campaign (pre-existing node secret material was captured in the raw
  pre-deploy backups under `old-state/configs/`; see §3 erratum); no
  default-off gate enabled or advertised; no host-side qualification workaround.
- **Lab preserved as-is:** existing nodes/VMs/state and node3 disk/export were
  not recreated, cleaned, or patched. Node2 and node3 were Degraded/
  schedulable=false during the run (node3 root free ~2.7 GiB); node1 was
  TenantReady/Healthy. This lab condition is recorded truthfully and limited
  which live legacy/placement checks were possible.

## 2. Environment, baseline, artifacts, and host guards

| Item | Value |
|---|---|
| Host | `dev`, Ubuntu 24.04 x86_64, kernel `6.8.0-155-generic`, `/dev/kvm` present |
| Lab nodes | node1 `192.168.122.11`, node2 `192.168.122.12`, node3 `192.168.122.13`; all nested-KVM kernel `6.8.0-147-generic`; CP on node2 only |
| Baseline commit / tree | `origin/main@6fc44948e3cbb31765cb95f13d019ee163109e2f` / `8c909682f3403da5f7043cadcfc790246e34db41` |
| Worktree / branch | `/tmp/opencode/w13-fixes-live`, branch `evidence/w13-fixes-live-6fc44948`, clean before evidence doc |
| Build | `CARGO_TARGET_DIR=/tmp/opencode/w13-build-6fc44948/target cargo build --release --workspace --locked`; 2026-12-31T16:10:07Z..16:13:00Z; rc=0; rustc `1.98.1 (48a229cea 2026-09-01)`, cargo `1.98.1 (797e8a9bc 2026-08-05)`; provenance `w13-build-6fc44948/00-build-metadata.txt` / `00-build-complete.txt` and `05-final-host-guard.txt` |
| Stack binaries (`0.4.0 (commit 6fc44948, build 2026-12-31, channel stable)`) | `chv-agent` `1a256ab938b6fdec82d7c350ca685f5bde043951d1dd62c27be84e331d9e2977`; `chv-controlplane` `17e8c0c3d0ed029d399c31f962380d89604259e9a9725c5e863f94b2ab7c405d`; `chv-stord` `5fe1d1cccf7b66905f767e7c9a2fd5ac54ca9521691afc3aa1eb5325fd73364c`; `chv-nwd` `bdac256b049eecbf06bfc007c00ab94d862adb4ebc2549d7efef12f67f536f69`; `chvctl` `d80d5209890806379872d835f8a585674cdd1bc06da7c26ade126ef8c67e5622`; `chv-monitor-agent` `abc7d314cc35c4096603e8f9ef8b55d9e0ae4c8c7545bfa0e00cf0129125123f`; `chv-node-join` `335ab625b048fed78c7ec4c20ea25fcbb62fab7c574aa47b4c58ba062f3daba8`; deployed `/usr/bin/chv-*` hashes matched stage on all nodes |
| Stage | `/tmp/opencode/lab/stage-6fc44948/bin/` plus `SHA256SUMS`/`METADATA.txt`; old `/tmp/opencode/lab/stage-edd5bb6a/` untouched |
| Host CH pin (unchanged) | `/usr/local/bin/cloud-hypervisor` v53.0 sha256 `448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc`; lab `/usr/bin/cloud-hypervisor` same hash |
| Candidate CH | patched v54.2 sha256 `987a2323621bdde5c13db1e53a5f69796d862eb0d44530713aca890e91af7f02` at `/opt/chv-qual/v54.2/cloud-hypervisor` on all nodes; selected by `chv_binary_path`; not an upstream release artifact |
| Pre-deploy state backup | SQLite Core/CP DB copies and **secret-bearing compressed `/etc/chv` backups** (`old-state/configs/node*-etc-chv.tar.gz`; PEM private keys, signing/JWT/encryption secret files, bootstrap tokens, initial admin password, env files) under `old-state/`, hashes in `old-state/backups/SHA256SUMS`; bad mixed-stdout backup preserved in `attempts/backup-00-mixed-stdout-bad/` |
| Host guards | `00-host-guard-predeploy-preserved-bad-candidate-path.txt` (failed candidate path, preserved); `00b-host-guard-predeploy-corrected.txt` (pre-deploy); `05-final-host-guard.txt` (16:35:49Z, sha256 `701e39f172000d041da37cc3f153e8f02a9cd307ba1a7f5fd2303e51d027937c`); copies in `archive/host-guards/` |
| Secret scan | Raw-byte-only scans: `06-secret-scan.txt` initial: 11 secret values checked, 162 files / 135,005,725 bytes, 0 exact hits, 0 private-key PEM markers, 0 JWT-secret assignment lines; `06-secret-scan-final.txt` (sha256 `b012a8311c17964e633886e9f7bc604003369cdef76f4d346dc207f7e0d737c9`): 197 files / 135,327,025 bytes, same raw-byte 0/0/0. These did **not** decompress gzip/tar archives. Additive archive-member scan (`erratum/archive-secret-scan.txt`, sha256 `289ed29eb226667d7c0cefef2ed217ce38c7949c6b29ed341deb9ee63558242c`): all 3 gzip/tar archives (105 regular members, 139,438 uncompressed bytes) contained **21 PEM private-key member files, 22 `.key` members, 8 named secret files, 2 env files, 22 `jwt_secret =` assignment config files; 53 member files matched ≥1 secret category**. Raw root is **secret-bearing** and must not be distributed; values never printed. |

Lab node service/static state at final capture (`40`, 16:35:19Z; `05` final host
guard 16:35:49Z): node1 agent/stord/nwd active (`MainPID` 116988/110949/110951;
agent restarted 16:27:16), CP inactive; node2 agent/stord/nwd/CP active
(`MainPID` 190456/190411/190413/190409); node3 agent/stord/nwd active
(`MainPID` 81944/81913/81915), CP inactive; all three Core DB
`integrity_check ok`; CP state `operations=45`, `migrations=8` (3 Completed,
4 Failed, 1 RolledBack), `volume_lease=4` (zero live prepared handoffs).

Key raw artifact hashes (full manifest in `archive/SHA256SUMS`):

- `attempts/11-vlan-node3-refusal/request.meta` `b52ff12d052335f56e91b25cad9dc8465b2d0ff48e698ec39dfc92e84b41e7b6`
- `attempts/33-migrate-node1-node2-shm-1395/20-poll.txt` `ab32cb48395ac90422905824d07821c7d8c79bfbbe31537c889a06162116960f`
- `attempts/34-retry-completed-source-node2-node1-1396/20-poll.txt` `e8288bc0345e09ca025b1863fb95a40fd905e5f836891fa9f1158793bae013a1`
- `attempts/35-node1-agent-restart-1397/restart.txt` `4c335b4be101380ae9ea4717a32c9a52ab9fe9391bafea5cbe658764fd3c1dac`
- `attempts/36-retry-cleaned-tombstone-node2-node1-1396/20-poll.txt` `fa07b108475c6a8ab428b89869c0f9077772e7f304101ba90630d71c2b55775c`
- `attempts/37-nonvlan-bridge-node3-1398/capture.txt` `3ac49b63a650aa0f3ca1a801d9bb11c5dde7cb9ba783e80ea8f403d0ce69e07d`
- `attempts/38-1395-authority-post-restart/capture.txt` `f56ef7e64246c695e2758fb1b55796fc412787d7c5be9e31b15f137619431cfa`
- `attempts/40-final-state-and-security/capture.txt` `251debef2978a2e794acda31a1a250aec4dec54c3bb54cf356554ccb70ce1bf5`

## 3. Security, seccomp, TLS, capability gates, and secret posture

- **Default-off gates stayed off/unadvertised.** CP
  `node_feature_capabilities` advertised only
  `["live-migration","live-migration.shared-storage","live-migration.memory-stream-tls","hugepage-accounting"]`
  on all three nodes. Config weak/default-off-gate scan returned
  `no_weak_or_default_off_gate_config_matches`; no online-resize/attach, NIC
  attach, boot-order, ISO attach, CPU allocation, live-compute, console/boot
  log relay, or legacy console gate was enabled.
- **No new port or 8444 listener on lab nodes.** All nodes returned
  `no_8444_listener`. The orchestration/build host has a pre-existing
  loopback `127.0.0.1:8444` `chv-agent` listener (pid 3567059) already recorded
  in `00b-host-guard-predeploy-corrected.txt` before deploy; lab node listeners
  remained the existing management/migration/metrics ports.
- **No plaintext fallback / TLS posture preserved.** Agent gRPC listener logs
  report `mTLS required; client certificate CN enforced` with
  `allowed_client_identity=chv-controlplane-client`; stord logs report
  `storage migration mTLS enabled` and receiver listening with `mTLS, client
  auth required` on `10.77.0.11/.12/.13:50052`; CP logs report
  `gRPC TLS configured successfully`; console/boot-log service reported
  unavailable with `legacy shared-secret fallback is refused` on every node.
  The `#1395` migration logs show both endpoints
  `tls_enabled=true` and `peer=tcp:10.77.0.12:49152`.
- **Seccomp / CH nuance recorded accurately.** Fresh `#1395` source CH
  (pid 112907 before migration) and fresh destination CH (pid 193809 after
  migration) both executed candidate v54.2 with `Seccomp: 2`,
  `Seccomp_filters: 1`; pre-existing v54.2 VM2 CH pid 124981 also had
  `Seccomp: 2`, `Seccomp_filters: 1`. The three pre-existing v53.0 smoke CH
  processes (node1 pid 39093, node2 pid 49996, node3 pid 34405, all started
  2026-12-29 before this work) remained with `Seccomp: 0`,
  `Seccomp_filters: 0` and were not restarted or changed; they were not
  launched by this campaign.
- **Lab-node secrets unchanged; no new lab distribution; raw backups are
  secret-bearing (erratum).** `/etc/chv/jwt.secret` existed only on node2
  (`sha256 787f905fbe13a8e7ba4d251bc9a106e0c27ba9a92898e694ac88bb147580a013`);
  `/etc/chv/encryption.key` only on node2; migration signing secret present on
  all nodes with unchanged hash `9e75756a87257f58273f1ddb8a9a0e64a294ed3d757e27c06fe477328272ba79`;
  CP private keys only on node2; node1/node3 lacked CP/JWT/encryption key
  files. Config hashes were unchanged pre/post deploy:
  node1 agent/stord/nwd `6bb68011...`/`130e8038...`/`7803e442...`;
  node2 agent/CP/stord/nwd `3e980100...`/`1e539623...`/`03d8440f...`/`7803e442...`;
  node3 agent/stord/nwd `5017bea8...`/`25b29b03...`/`7803e442...`.
  **Retracted false claim:** the earlier statement that no secret values are
  present in the raw captures was false. The raw evidence root **does** contain
  real secret material inside the three manifest-covered compressed pre-deploy
  `/etc/chv` backups (`old-state/configs/node1-etc-chv.tar.gz`,
  `node2-etc-chv.tar.gz`, `node3-etc-chv.tar.gz`): PEM private keys,
  `migration/signing-secret`, `jwt.secret`, `encryption.key`,
  `bootstrap.token`, `initial_admin_password`, and env files. The original
  `06-secret-scan.txt`/`06-secret-scan-final.txt` count-only scans walked raw
  file bytes only and **did not decompress** gzip/tar members, so their zero
  exact-hit/PEM-marker/JWT-assignment results apply only to raw bytes and do not
  show absence of secrets. This doc itself contains no secret values; hash
  strings cited are file SHA-256 digests, not secret values.
- **Additive archive-member erratum scan (count-only; no values printed).**
  `erratum/archive-secret-scan.py` (sha256
  `3beef6b16193fc82aeccb00405cdfd12b2b02a2b16d49750f1b3f09b2fe80cf3`) read
  member bytes in memory only (no extraction) across all 3 gzip/tar archives
  discovered under the root (the only compressed archives): 3 archives, 120
  members, 105 regular files, 139,438 uncompressed bytes. Output
  `erratum/archive-secret-scan.txt` (sha256
  `289ed29eb226667d7c0cefef2ed217ce38c7949c6b29ed341deb9ee63558242c`) found:
  21 member files with private-key PEM markers; 22 `.key` filename members
  (including non-PEM `encryption.key`); 8 named secret files (3
  `signing-secret`, 1 `jwt.secret`, 1 `encryption.key`, 2 `bootstrap.token`, 1
  `initial_admin_password`); 2 env files (`encryption.env`, `webui.env`); 22
  config-member files containing `jwt_secret =` assignment syntax; 53 member
  files matched at least one secret category. Original manifest-covered files
  were not modified: `archive/SHA256SUMS` (197 entries, sha256
  `1d41536773a329009c0dd8c2f50fcc3f9b5f0ce8e2fa2dde850b37b72b7cf251`),
  `archive/SHA256SUMS.sha256`, and `old-state/backups/SHA256SUMS` (7 entries)
  all verify with `sha256sum -c` (`erratum/manifest-verification.txt`, sha256
  `049502e0464bb3e008d14d8aa81f5088fbfcc3e9b48905397e94950bd1ae86ea`).
  New additive `erratum/` files are outside the original manifest:
  `README.md` sha256
  `647cb7a6d57b6da3f7e41c809f0e6362e694a80244f760cebfd0154f0e0cad7b`,
  `archive-secret-scan.py` as above, `archive-secret-scan.txt` as above, and
  `manifest-verification.txt` as above. Quarantine: do not distribute the root;
  permissions tightened to `700` on root/`archive/`/`old-state/configs/`/
  `erratum/` and `600` on the three config archives and erratum files; if
  sharing, use non-secret raw captures or a separate sanitized copy without
  overwriting this preserved root.

## 4. Issue-by-issue results

### 4.1 `#1395` — witness promotion, destination hint activation, source retirement

**Result: PASS within executed live scope; live source start/reboot/resume
refusal NOT EXECUTED.**

- Fresh VM `9d10e1ba816071bea7aaf977378598a4` (`qual-w13-fixes-shm`, network
  `924b...` VLAN120, NFS raw volume
  `630c18b63fcdb8869b125e5f17566ed4`) was created on node1
  (`attempts/32-create-vlan-vm/`) with guest canary
  `QUAL_CANARY=W13_FIXES_SHNM_6FC44948`.
- Migration command
  `/tmp/opencode/lab/stage-6fc44948/bin/chvctl migrate start 9d10e1ba816071bea7aaf977378598a4 node2 --mode shared_storage_memory --output json`
  was accepted as `MigrateVm-6ec8e1d3c591678ad89dc9cf538f2adc`; poll sequence:
  `PreflightPassed` 16:25:27Z -> `Transferring` 16:25:29Z -> `Completed`
  16:25:31Z (`attempts/33-migrate-node1-node2-shm-1395/20-poll.txt`).
- CP `volume_lease` id 10 for `630c...`: owner `node2`, epoch `2`, state
  `held`, purpose `write`; destination cache hint is node2 epoch 2
  `handed_off=false` and actively renewed; NFS witness file
  `/srv/chv-export/.chv/leases/630c...lease` on node3 shows owner `node2`,
  epoch `2`, state `held`, matching operation/fsid and stord logged
  `wrote nfs lease witness ... holder=node2 epoch=2`. Destination agent logged
  `prepared handoff ticket promoted to a write grant after activation ...
  epoch=2 node=node2`.
- Source node1 cache hint for `630c...` is epoch 1
  `handed_off=true`; source agent logged
  `marked attached volume lease hints as handed off after migration handoff
  ... volumes=1 attached=1` and `retired source volume lease hints after
  completed migration handoff ... marked=1`. Source `lease_fenced_vms` is
  empty; no writable stale `630c` hint remains and no stale `630c` enforcement
  or `NFS_LEASE_STALE` was emitted. Pre-existing unrelated stale hints for
  `58866...`/`4052...` remain from the prior lab state and produced startup
  warnings only for those volumes.
- Guest continuity preserved: same boot_id
  `843f294b-56fa-4943-91db-a87a6f8cb5cd` and canary continued after
  migration (final heartbeat uptime 684 in `40`). Destination CH pid 193809
  ran candidate v54.2 with default seccomp.
- **Witness expiry nuance (not a defect):** the witness file records
  `expires_unix_ms=1798734361419` from grant/write time and is not refreshed
  by CP lease renewal; it is a fence witness (owner/epoch/state/fsid), while CP
  `renewed_unix_ms`/`expires_unix_ms` and node2 destination cache hint are
  actively renewed. Current owner/epoch/state match.
- **Not executed:** live source `StartVm`/`RebootVm`/`ResumeVm` refusal on
  node1 after handoff. Normal CP API routes VM `9d10...` to node2, and directly
  targeting node1 or editing node DB/runtime/CP placement would require
  forbidden patching. Source inspection of
  `crates/chv-agent-core/src/volume_lease_client.rs` confirms
  `verify_start_authority` refuses `handed_off` and prepared hints before the
  CP fence short-circuit, and existing unit tests cover handed-off/prepared
  start refusal after projection forget; those unit tests were not re-run in
  this live campaign.

### 4.2 `#1396` — destination retry after completed source / prior cleaned tombstone

**Result: PARTIAL / END-TO-END FAILED due new defect; malformed/mismatched
tombstone live refusal NOT EXECUTED.**

- **Completed-source retry (attempt 34):**
  `chvctl migrate start 9d10... node1 --mode shared_storage_memory --output
  json` accepted as `MigrateVm-d65b0d3bc7763672d3274c31e453a316`; poll 1
  `PreflightPassed` 16:25:58Z, poll 2 `Failed` 16:26:00Z with
  `MIGRATION_PRECONDITION_FAILED ... destination conflict probe failed: io
  error on /var/lib/chv/agent/vms/9d10.../vm.sock: No such file or directory
  (os error 2)`. Node1 got a cleaned staging tombstone (`mig-d65b...`,
  staged 2 / cleaned 3) and refused destination record; VM stayed Running on
  node2.
- **Prior cleaned-tombstone retry (attempt 36):** after node1 held prior
  cleaned staging tombstone, retry accepted synchronously as
  `MigrateVm-a528bd131e3ced18266a427bff141f1d` (poll 1 `PreflightPassed`
  16:27:31Z), proving synchronous CP admission + exact
  provenance/version fencing accepted the prior foreign cleaned staging
  provenance. Poll 2 `Failed` 16:27:32Z with the **same new conflict-probe
  defect**:
  `MIGRATION_PRECONDITION_FAILED: destination Core migrate refused: ... destination conflict probe failed: io error on /var/lib/chv/agent/vms/9d10.../vm.sock: No such file or directory (os error 2)`.
  Node1 then had cleaned staging rows `mig-d65b...` (staged 2 / cleaned 3) and
  `mig-a528...` (staged 4 / cleaned 5), VM `9d10...` tombstone
  `resource_version=5` `deleted_at=2026-12-31T16:27:32.004Z`, empty
  attachments, destination record `refused`; CP created operation/migration
  rows as expected for the accepted attempt. VM stayed Running on node2 and its
  console/heartbeat continued. The failed CP attempt left lease id 10
  owner node2 epoch 2 held with a released handoff to node1 (epoch 4, reason
  `core migration pre-send cleanup`), i.e. no authority moved to node1.
- Source inspection (`crates/chv-controlplane-service/src/migration_core.rs`)
  confirms `validate_destination_core_observation` accepts only Absent, exact
  current CleanStagingTombstone, ReclaimableCleanStagingTombstone with
  canonical foreign destination provenance, or live exact completed-source
  proof; malformed, mismatched, self, or non-canonical provenance is refused.
  Server-side observation exposes missing/mismatched provenance as ordinary
  Found so callers fail closed. Live malformed/mismatched/self tombstone
  cases were **NOT EXECUTED** because they would require editing node1 Core
  DB/staging provenance, which was forbidden.

### 4.3 New genuine defect — destination conflict probe fails on stale stopped runtime dir

**Status: observed, reproduced 3/3, not patched, product code unchanged.**

- Attempt 20 (`db64...` node2 -> node1) failed with
  `destination conflict probe failed: io error on
  /var/lib/chv/agent/vms/db64.../vm.sock: No such file or directory (os error 2)`.
- Attempts 34 and 36 (`9d10...` node2 -> node1) failed with the same error for
  `9d10.../vm.sock`. Node1 runtime directories for those stopped/tombstoned VMs
  exist but contain no `vm.sock`; node1 has no CH process for `db64`/`9d10`.
  The agent restart in `#1397` adopted these stopped runtime directories
  successfully while leaving runtime records unset, but a subsequent
  destination migration preflight still treats the missing socket I/O error as
  `MIGRATION_PRECONDITION_FAILED` instead of absent/stopped.
- Relevant path: the fresh local destination-conflict check in
  `crates/chv-agent-runtime-ch/src/core_runtime.rs` maps any `vm_info` error
  other than `NotFound` to `destination conflict probe failed`, then
  `MIGRATION_PRECONDITION_FAILED`. This blocks the `#1396` end-to-end retry
  after the cleaned-tombstone admission path succeeds. No runtime directory,
  DB row, or socket was patched/removed to force a pass.

### 4.4 `#1397` — pre-send cleanup staging tombstone and agent restart integrity

**Result: PASS within executed live scope; tampered/non-staging tombstone
refusal NOT EXECUTED.**

- Normal pre-send destination failures were induced through the supported CP
  migration API (attempts 20/34/36). Node1 cleaned staging tombstones were
  created by the normal failure/cleanup path (e.g. attempt 34 created
  `mig-d65b...` staged 2 / cleaned 3; attempt 36 later created `mig-a528...`
  staged 4 / cleaned 5), with refusal records and preserved VM tombstones.
- On node1, `chv-agent` was stopped normally (stop rc=0, inactive) and started
  again (start rc=0, active; `MainPID` 110982 -> 116988; start timestamp
  16:27:16Z; `NRestarts=0`). Startup succeeded; existing smoke CH pid 39093
  survived stop/start and was adopted with recovered Running runtime record;
  stopped runtime dirs for `9d10`/`db64`/`a5b65` were adopted without failing
  startup; startup log reported `chv-agent starting (version 0.4.0, commit
  6fc44948)`.
- Before/after Core DB `pragma integrity_check`: `ok`; staging rows, migration
  records, VM tombstones/attachments were preserved unchanged; node1 cache
  hint `630c...` remained epoch 1 `handed_off=true`; `source_reminders` was
  null after restart; smoke `b5b4...` console and `a5b65...` heartbeat were
  unaffected. After attempt 36 (post-restart) node1 remained intact with all
  three cleaned staging rows and `integrity_check ok`.
- **Not executed:** tampered or non-staging tombstone refusal on restart. That
  requires editing node1 Core DB/staging/VM provenance or fabricating a
  non-staging tombstone, which was forbidden. Source/test inspection covers
  fail-closed staging/provenance handling, but no live tamper was injected.

### 4.5 `#1398` — node3 VLAN capability withholding and synchronous refusal

**Result: PASS within executed live scope; live legacy/non-VLAN acceptance and
full `local_precopy` NOT EXECUTED.**

- Node3 host posture: `no_8021q_loaded`, `moddir_absent`, `modinfo: ERROR:
  Module 8021q not found.` Node3 CP inventory advertised
  `network_capabilities=["bridge"]` only, with no `vlan-access` or
  `vlan-uplink:*`; node1/node2 retained `["bridge","vlan-access",
  "vlan-uplink:bond0","vlan-uplink:bond0:mtu=1500"]`. This is the corrected
  capability probe behavior (node3 remained Degraded/schedulable=false, but
  capability withholding itself is proven).
- Command:
  `/tmp/opencode/lab/stage-6fc44948/bin/chvctl migrate start db64dce0afd6b4464bdd03150d5b0b93 node3 --mode shared_storage_memory --output json`
  exited 1, HTTP 409, stderr:
  `Error: API error (HTTP 409): destination node node3 does not advertise vlan-access; its host cannot realize the access-mode VLAN/uplinked networks required by vm db64... (code: MIGRATION_UNSUPPORTED_NETWORK)`.
- Side-effect check before/after (`attempts/11-vlan-node3-refusal/`): CP
  `operations=40`, `migrations=4`, `volume_lease=3`, `staging_ops=6`;
  node2 Core vms=4/attachments=8/staging=2/records=2/ops=11; node3 Core
  vms=2/attachments=4/staging=1/records=1/ops=4 — all identical. Links/addresses
  and processes unchanged (apart from the transient capture command itself);
  node3 agent/nwd journals showed no migration/network mutation; no staging
  tombstone, send marker, journaled operation, or lease handoff was created.
- **Not executed:** live legacy/non-VLAN migration acceptance and a native
  non-VLAN refusal alongside node3. All lab nodes are Core-managed and the CP
  Core lane synchronously refuses non-shared `local_precopy` before
  `preflight_local_precopy_request` with `MIGRATION_PRECONDITION_FAILED:
  core-managed nodes support shared-storage memory migration only; durable
  local_precopy/pause-first fallback is refused`. Node3 is also
  unschedulable, and placement checks `node_is_schedulable` before network
  class, so a placement refusal would be `NODE_NOT_SCHEDULABLE` rather than
  the `#1398` network-class check. No suitable running non-VLAN NFS-migratable
  VM existed without creating new VM/volume: default bridge is not migratable
  (`migratable=0`), `cd3552...` has a legacy non-NFS volume, `db64...` uses
  VLAN120; node3 disk was ~76% full (~2.7 GiB free) and was not modified.
  Source partition is covered by existing unit tests (not freshly executed
  here): legacy bridge/NAT/overlay pause-first admission remains, and
  `local_precopy`/shared preflight refuses missing `vlan-access` and uplink
  MTU mismatches.

## 5. Preserved failures, partial captures, and harness notes

All original manifest-covered files/attempts remain unchanged under the raw
root; `archive/` contains copies only. Additive erratum/quarantine files live
under `erratum/` outside the original manifest (see §3), and the root is
**secret-bearing** and must not be distributed. Notable preserved items:

- `attempts/backup-00-mixed-stdout-bad/`: mixed-stdout backup failure;
  corrected DB backups under `old-state/backups/`.
- `attempts/capture-corrected-failed-zsh-split/`, top-level
  `00-predeploy-*` partial captures: preserved; `00b`/`00c` corrected captures.
- `attempts/deploy-00/` and `attempts/deploy-01-node2-fixed/`: first deploy
  capture plus corrected node2 deploy (node2 `/tmp` not writable by lab
  user); deployed hashes verified in `02-post-deploy-verification.txt` and
  final captures.
- `attempts/10-vlan-node3-refusal-failed-zsh-split/`: failed harness capture;
  `attempts/11-vlan-node3-refusal/` corrected.
- `attempts/20-migrate-back-node2-node1/`, `attempts/31-create-vlan-vm-failed-wrong-endpoint/`,
  `attempts/39-security-negative/capture.txt`: preserved failures/partials.
  Attempt 39's seccomp section missed CH because Linux `comm` is truncated to
  `cloud-hyperviso` (`pgrep -x cloud-hypervisor` matched nothing), and its CP
  node query used nonexistent columns; `40` and `05` are the additive corrected
  captures. No attempt was overwritten or deleted.
- `attempts/30-lab-guest-restore/` restored the shared export seed image
  outside the repo to support VM creation; export/disk state preserved as-is
  thereafter.

## 6. Residual, separately gated, and not-executed work

- **`#1396` end-to-end destination retry**: blocked by the new conflict-probe
  defect above; no DB/runtime/host patch was applied. Malformed/mismatched
  tombstone live refusal not executed (forbidden DB mutation).
- **Full `local_precopy` `tcp:` and `unix:` paths**: NOT EXECUTED / separately
  gated; Core-managed nodes refuse `local_precopy` before preflight in this
  lab, and no supported qualification path was forced.
- **Cleanup/orphan-sweep reaper convergence**: NOT EXECUTED; cannot be claimed
  from the single pre-send cleanup/restart observations.
- **`#1395` live source StartVm/RebootVm/ResumeVm refusal**: NOT EXECUTED;
  normal CP routing targets node2, and direct node1 targeting/DB patching was
  forbidden. Source/unit-level fail-closed path inspected.
- **`#1397` tampered/non-staging tombstone refusal**: NOT EXECUTED (forbidden
  DB/tombstone mutation).
- **`#1398` live legacy/non-VLAN acceptance/refusal**: NOT EXECUTED because no
  suitable running non-VLAN NFS-migratable VM/network exists without creating a
  new VM/volume, node3 was unschedulable, and Core lane refuses non-shared
  `local_precopy` synchronously. Source/unit coverage inspected only.
- **Lab condition**: node2/node3 remained Degraded/schedulable=false; node3
  root/export ~76% used (~2.7 GiB free). No cleanup, module installation, DB
  repair, or new workload was attempted to force pass states.

## 7. Explicit non-claims

- No W1.3 full-stack qualification, `#1246` qualification, Q1 closure, pin
  move, advisory discharge, release enablement, or issue closure is claimed.
- No claim that `#1396` end-to-end retry passed, that malformed/tampered
  tombstone cases were live-tested, that source start/reboot/resume refusal was
  live-tested, or that legacy non-VLAN/`local_precopy` paths were live-tested.
- No product code, config, secret, TLS/authority, seccomp, or lab DB/runtime
  repair was made on lab nodes; no failure was hidden or overwritten. Raw
  pre-deploy backups captured existing secret material; this erratum discloses
  and quarantines that evidence without changing original hashes (see §3).
  Evidence-doc commits are additive and use `Refs` only, not `Fixes`/`Closes`.
