# #1396 conflict-probe fix live rerun — 2026-12-31 (`61704a86`)

**Date:** 2026-12-31
**Verdict:** **PARTIAL / END-TO-END FAILED / NOT QUALIFIED.** This live rerun
independently built and deployed merged `origin/main@61704a86be152937271ca905f595307d5c009243`
(`#1412`/`#1396` stale destination conflict-probe fix; prior campaign baseline
`6fc44948`) onto the existing nested-KVM lab nodes without relaunching them.
It verified that the previously observed destination conflict-probe failure did
**not** recur on the completed-source retry of VM
`9d10e1ba816071bea7aaf977378598a4` from node2 to node1: the retry was accepted,
reached `PreflightPassed`, and failed later on a **new genuine `chv-stord`
volume-open replay conflict** (`open_options` stored with `seed_from` versus
requested without it). The migration therefore did **not** complete. The
failure was preserved unmodified and not patched. Live malformed/mismatched/
self tombstone refusal and other forbidden-mutation negatives were **NOT
EXECUTED**. No issue closure, full W1.3 qualification, or `#1246`
qualification is claimed. Cloud Hypervisor remains pinned to v53.0
(`448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc`).

**Scope:** repository scope is docs/evidence only. No production code, config
default, capability token, proto, migration, seccomp/TLS setting, CH pin, lab
DB/runtime directory, node3 module/disk, release status, or issue state was
modified by this work. All failed/partial attempts and harness errors are
preserved unchanged. The raw evidence root was subsequently quarantined
(access permissions and additive scan/quarantine notes only); no original
capture or backup was edited.

**Raw evidence root (preserved, outside repository; secret-bearing/quarantined):**
`/tmp/opencode/qual-w13-1396-fixed-61704a86/` (155 files, ~68 MiB, including
`attempts/`, `scripts/`, `old-state/`, `artifacts/`, `host-guards/`, and
`archive/`; mode 700 with recursive group/other permission bits removed). It
contains three secret-bearing compressed `/etc/chv` backups under
`old-state/configs/` and must not be distributed; see §5 and `QUARANTINE.txt`.
Current raw archive manifest: `archive/SHA256SUMS` (153 entries, excluding
itself and `archive/SHA256SUMS.sha256`; manifest sha256
`472dfcd0ad749b07abbe904af062af4b4ebd141e9e5391a00fc0b7547c2f6548`),
recorded in `archive/SHA256SUMS.sha256`. The original manifest is preserved as
`archive/SHA256SUMS.pre-archive-scan` (sha256
`6c03fbdb5fe525d9be6130353ef06f1c5c4e99bcc37a8d9814b838765d6d3779`), with its
old checksum record at `archive/SHA256SUMS.sha256.pre-archive-scan`. Archive
README sha256 `f1fe432d88c577292b46dd892eca95f4154ac6f75865c1aaeb04a624f2bf7108`
is unchanged; `QUARANTINE.txt` sha256
`17c32ad01691e9d8a43041be855acdab14d8b482e440a3185e705e5e4e988fee`.

## 1. Non-negotiable truth and stop decision

- **Not qualified.** The requested completed-source migration retry did not
  succeed end to end. The old conflict-probe failure was not observed, but a
  new destination `chv-stord` replay identity conflict blocked migration
  before transfer. This is partial fix evidence, not issue closure.
- **New defect observed.** Destination node1 `chv-stord` refused replay open
  for volume `630c18b63fcdb8869b125e5f17566ed4` because the hydrated session
  row's `open_options` still contained
  `"seed_from":"/mnt/chv-shared/lab-guest.qcow2"` (from original volume
  creation), while the migration replay request omitted `seed_from`. The
  source node2 `stord` session row (from the prior successful node1->node2
  migration) already stored `open_options` without `seed_from`, so the retry
  back to node1 compared mismatched option sets and failed closed with
  `CONFLICT`. Product code was **not** patched.
- **Conflict-probe behavior verified within executed scope.** Before deploy,
  node1 had the stale stopped runtime directory
  `/var/lib/chv/agent/vms/9d10e1ba816071bea7aaf977378598a4` with
  `vm-config.json`, no `vm.sock`, and dead `ch.pid=112907`; node1 had no CH
  process for that socket, and VM `9d10...` ran on node2 CH pid `193809`.
  After deploy, node1 agent adopted the stopped runtime dir. The retry reached
  `PreflightPassed` and failed at `stord open_volume`, **not** at
  `destination conflict probe failed: io error ... vm.sock ... No such file or
  directory` as in the prior `6fc44948` campaign. Node1 cleanup then advanced
  the destination staging/tombstone and removed the stale runtime dir.
- **No boundary weakening:** locked release build; host/pinned CH v53.0
  unchanged; candidate v54.2 unchanged; VM `9d10...` CH stayed on candidate
  v54.2 with production-default seccomp (`Seccomp: 2`,
  `Seccomp_filters: 1`); no plaintext migration fallback; no new node `:8444`
  listener or new node port; no `jwt.secret`/private-key redistribution across
  lab nodes (the quarantined raw evidence root does contain pre-deploy
  compressed secret-bearing backups; see §5); default-off gates were not
  present in inspected CP capability lists or node config scans; no host-side
  workaround.
- **Lab preserved as-is:** all nodes/services/VMs/state and node3 export/disk
  were preserved; no node relaunch, DB/runtime patching, or cleanup was
  performed to force a pass. Raw CP node projection observed
  `observed_state=Degraded`, `health_status=Degraded` with `scheduling_paused`
  blank/absent for node2 and node3; node1 observed `TenantReady`/`Healthy`
  with `scheduling_paused` blank/absent. No cause for the node2/node3
  `Degraded` state was inferred; node3 root filesystem `/dev/vda1` was 76%
  used (2.7 GiB free).

## 2. Environment, baseline, artifacts, and host guards

| Item | Value |
|---|---|
| Host | `dev`, Ubuntu 24.04 x86_64, kernel `6.8.0-155-generic`, `/dev/kvm` present |
| Lab nodes | node1 `192.168.122.11`, node2 `192.168.122.12`, node3 `192.168.122.13`; all nested-KVM kernel `6.8.0-147-generic`; CP on node2 only |
| Baseline commit / tree | `origin/main@61704a86be152937271ca905f595307d5c009243` / `c3d3dc5448b1a4128f850fdf7936b6f4e541901b` |
| Worktree / branch | `/tmp/opencode/w13-live-61704a86`, branch `evidence/w13-1396-rerun-61704a86`, clean before evidence doc |
| Build | `CARGO_TARGET_DIR=/tmp/opencode/w13-build-61704a86/target cargo build --release --workspace --locked`; 2026-12-31T17:39:36Z..17:46:11Z; rc=0; rustc `1.98.1 (48a229cea 2026-09-01)`, cargo `1.98.1 (797e8a9bc 2026-08-05)`; provenance `artifacts/00-build-metadata.txt`, `artifacts/00-build-complete.txt`, `artifacts/METADATA.txt` |
| Stack binaries (`0.4.0 (commit 61704a86, build 2026-12-31, channel stable)`) | `chv-agent` `33185b8a82b958c092fe1dafd16e1d4d17499f81e455f22dd0e51a9d55b905e8`; `chv-controlplane` `9eb0d41eb3a22b021c764d95b510aa09aa84252bb050770394e7c7e0aa52b557`; `chv-monitor-agent` `6d3fe21a9583e5b49e95366992f8a218ef93f75a1c6c1f33d5b3a0f224e8bb66`; `chv-node-join` `f1abcbd6286c5783517609ae40f74e0692929aff876352f6664c5c158e35ce66`; `chv-nwd` `735328d19c713ff6cfdb2a99ed8b4447690d734f4923e3ffa5b6638b32460a76`; `chv-stord` `07bdc0e83be7935db411e3aee7c6fd2aa546a8ca6445b8a3c84ae42c657ee169`; `chvctl` `ffd031047d37c92ba63a1c27e656070c8ad3ee43beac6413eb57088479b4cae8`; deployed `/usr/bin/chv-*` hashes matched stage on all nodes |
| Stage | `/tmp/opencode/lab/stage-61704a86/bin/` plus `SHA256SUMS`/`METADATA.txt`; copied to `artifacts/` |
| Host CH pin (unchanged) | `/usr/local/bin/cloud-hypervisor` v53.0 sha256 `448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc`; lab `/usr/bin/cloud-hypervisor` same hash |
| Candidate CH | patched v54.2 sha256 `987a2323621bdde5c13db1e53a5f69796d862eb0d44530713aca890e91af7f02` at `/opt/chv-qual/v54.2/cloud-hypervisor` on all nodes; selected by `chv_binary_path`; not an upstream release artifact |
| Pre-deploy state backup | SQLite Core/CP DB copies and `/etc/chv` tarballs under `old-state/`, hashes in `old-state/backups/SHA256SUMS`; the three `old-state/configs/*.tar.gz` tarballs contain real secret material and are secret-bearing/quarantined (§5); original backup capture in `attempts/00-predeploy-backup.*` |
| Deploy | `scripts/deploy-61704a86.sh`; `attempts/04-deploy-61704a86.*` and `attempts/deploy-00/deploy.txt`; 17:46:21Z..17:46:53Z, rc=0; all 7 binaries installed on all 3 nodes; CH PIDs preserved (node1 39093, node2 49996/124981/193809, node3 34405); node1/node2/node3 services active (`chv-controlplane` only active on node2) |
| Host guards | `host-guards/00-host-guard-predeploy-61704a86.txt` (17:40:02Z; sha256 `e9155e0a9eeb34fe1532b5ed69648a832cec06b2fbb42cee5b7d467b213575fa`); `host-guards/99-final-host-guard-61704a86.txt` (17:48:34Z; sha256 `4566afa98dc0b003a135d156a3d15410a4a60947be58e5442e8ef9db07163ed1`); copies in `archive/host-guards/` |
| Secret scans | `06-secret-scan-final.txt` (sha256 `fa03dd617c482f151e6fbca5af7e6d3538fb193b0fb67a82d8d5b4c883e48cb9`; raw-byte-only scan preserved unchanged, but incomplete because it does not inspect compressed archive members) and `07-secret-scan-final-with-archives.txt` (sha256 `131396c928c476747c180a6e03dd80e293d838ace2576ef563b897000e686df3`; archive-aware count-only scan): 11 live secret values checked (never printed); 152 raw files / 69,917,329 raw bytes scanned (including the three `.tar.gz` archive files; excluding its own output and the two derived manifest files), with archive contents additionally inspected as 3 tar.gz archives / 120 total tar entries (105 regular-file members) / 139,438 decompressed bytes; raw files: 0 exact hits, 0 PEM markers, 0 JWT-secret assignment lines; archive members: 38 exact hits across all 3 archives, PEM markers in 3 archives (5/11/5 members), 3 archives with JWT-secret assignment lines (5/10/7 members), 31 secret-filename members, 3/3 archives secret-bearing. Raw root quarantined (`QUARANTINE.txt` sha256 `17c32ad01691e9d8a43041be855acdab14d8b482e440a3185e705e5e4e988fee`; root mode 700, recursive group/other permission bits removed) |

Lab node service/static state at final capture (`attempts/12-final-state/capture.txt`,
17:48:25Z; final host guard 17:48:34Z): node1 agent/stord/nwd active
(`MainPID` 122384/122352/122354; started 17:46:45), CP inactive; node2
agent/stord/nwd/CP active (`MainPID` 203639/203593/203595/203591; started
17:46:50); node3 agent/stord/nwd active (`MainPID` 91251/91222/91224; started
17:46:47), CP inactive; all three Core DBs `integrity_check ok`; CP
`integrity_check ok` with `46 operations`, `9 migrations`, `4 volume_lease`.
Pre/post config hashes were unchanged: node1 agent/stord/nwd
`6bb68011...`/`130e8038...`/`7803e442...`; node2 agent/CP/stord/nwd
`3e980100...`/`1e539623...`/`03d8440f...`/`7803e442...`; node3 agent/stord/nwd
`5017bea8...`/`25b29b03...`/`7803e442...`. TLS/key hashes and secret presence
were unchanged; `/etc/chv/jwt.secret` and CP private keys existed only on
node2; migration signing secret present on all nodes with unchanged hash
`9e75756a87257f58273f1ddb8a9a0e64a294ed3d757e27c06fe477328272ba79`.

Key raw artifact hashes (full manifest in `archive/SHA256SUMS`):

- `attempts/10-retry-completed-source-node2-node1-61704a86/20-poll.txt`
  `f886c3c47a2feeb9b79edd0792b8affff0a37c237f582f83f88bdf9de596cf1b`
- `attempts/11-post-failure-state.stdout`
  `6e1ccb286fc0eaf71e7c2221c87ef57256172d7846980c754add05a90c18b7b0`
- `attempts/12-final-state/capture.txt`
  `a100030a3829f7e1da16b07fac44a55fc3acf1efb1fc544ce3e59d6e9839bacd`
- `attempts/13-replay-conflict-characterization.stdout`
  `527c8e9a89b52c36752b14e1e308dfcb5eac12aef21bde65f2457701ab4486bf`
- `attempts/15-post-retry-hints-cache.stdout`
  `6b8f88926d492aa9db33629c01eaaac4cdfa4740366575b9ae2009f3391ceeec`
- `attempts/deploy-00/deploy.txt`
  `01f4f9bd5e5ba115884315a6f51b95c83d7e4491e59949e5d5e6d80bc3871dd2`
- `artifacts/METADATA.txt`
  `d1432da93d7a70d8b1234ef0cbcffab6bc82d7d6c29ea88571f60eec223d22f`
- `07-secret-scan-final-with-archives.txt`
  `131396c928c476747c180a6e03dd80e293d838ace2576ef563b897000e686df3`
- `QUARANTINE.txt`
  `17c32ad01691e9d8a43041be855acdab14d8b482e440a3185e705e5e4e988fee`
- `scripts/secret-scan-archives.py`
  `ad795390f594c59fed02a2fd4208cd6450d3857ed5aa40ccc91433684b1693ac`

## 3. Pre-state and post-deploy adoption verification

- Pre-deploy (17:40:02Z..17:46:20Z):
  `attempts/02-predeploy-vm-state.*`, `attempts/03-prestate-confirm.*`.
  VM `9d10...` (`qual-w13-fixes-shm`) was Running on node2 with CH pid
  `193809`; guest console showed boot_id
  `843f294b-56fa-4943-91db-a87a6f8cb5cd` and canary
  `QUAL_CANARY=W13_FIXES_SHNM_6FC44948`; node1 stale runtime dir existed with
  `ch.pid=112907` not alive, no `vm.sock`; no node1 CH owned the exact
  socket. CP lease id 10 for `630c...` was owner node2 epoch 2 held, with a
  previously released handoff to node1 epoch 4 (`core migration pre-send
  cleanup`); node1 staging had cleaned rows `mig-d65b...` (2/3) and
  `mig-a528...` (4/5), tombstone `resource_version=5`, destination records
  refused, source completed record; node1 cache hint `630c...` epoch 1
  `handed_off=true`; witness file on node3 showed node2 epoch 2 held; all
  CP/Core DBs `integrity_check ok`; CP counts `45 operations, 8 migrations,
  4 volume_lease`.
- Deploy adoption (17:46:53Z..17:46:57Z):
  `attempts/06-post-deploy-adoption.*`. Node1 agent pid `122384` logged
  `adopted stopped vm runtime dir after agent restart vm_id=9d10...`
  (also adopted stopped `db64...`/`a5b65...` and running smoke `b5b4...`
  pid 39093); node2 agent pid `203639` adopted running `9d10...`/193809,
  `db64...`/124981, `cd3552...`/49996 and restored NFS lease authority for
  both NFS volumes; node3 agent pid `91251` adopted running smoke
  `8d3e...`/34405. All existing CH PIDs survived deploy unchanged.

## 4. Completed-source retry result (`#1396`)

**Result: PARTIAL — destination conflict probe no longer failed; migration
FAILED end-to-end on new `stord` replay-volume options conflict. Live
malformed/mismatched/self tombstone refusal NOT EXECUTED.**

- Command (17:47:11Z):
  `CHVCTL_SERVER=http://127.0.0.1:18080` and admin token file
  `/tmp/opencode/lab/admin-token-6fc44948` (value never recorded),
  `/tmp/opencode/lab/stage-61704a86/bin/chvctl migrate start
  9d10e1ba816071bea7aaf977378598a4 node1 --mode shared_storage_memory --output
  json`.
  Accepted: `task_id=MigrateVm-09160b1a2f00bf3e527040f027f6c823`
  (`attempts/10-retry-completed-source-node2-node1-61704a86/10-start.*`).
- Poll sequence (`attempts/10-.../20-poll.txt`):
  poll 1 17:47:11Z `phase=PreflightPassed` (VM Running on node2);
  poll 2 17:47:13Z `phase=Failed`, `completed_at=2026-12-31T17:47:13Z`,
  error:
  `MIGRATION_DEST_UNREACHABLE: destination Core migrate refused:
  RUNTIME_UNAVAILABLE destination migration
  mig-MigrateVm-09160b1a2f00bf3e527040f027f6c823 is Refused; refusing to
  advertise a receiver endpoint: backend unavailable: stord — stord
  open_volume failed (code CONFLICT): conflict: volume open replay volume
  630c18b63fcdb8869b125e5f17566ed4: session open options '{"image_type":"raw","migratable":"true","nfs_fsid":"0000000000000000","nfs_mount_path":"/mnt/chv-shared","seed_from":"/mnt/chv-shared/lab-guest.qcow2","size_bytes":"6442450944","volume_id":"630c18b63fcdb8869b125e5f17566ed4"}'
  do not match requested '{"image_type":"raw","migratable":"true","nfs_fsid":"0000000000000000","nfs_mount_path":"/mnt/chv-shared","size_bytes":"6442450944","volume_id":"630c18b63fcdb8869b125e5f17566ed4"}'`.
- **Conflict-probe comparison:** the error string does **not** contain the old
  `destination conflict probe failed: io error on .../vm.sock: No such file or
  directory (os error 2)`. Node1 was able to admit the destination migration
  and advance to the storage open/receiver-endpoint stage; both prior cleaned
  staging rows remained, and a new cleaned staging row
  `mig-MigrateVm-09160b1a2f00bf3e527040f027f6c823` was recorded (staged 6 /
  cleaned 7) with destination record `refused` (`RUNTIME_UNAVAILABLE`,
  terminal 17:47:12.885Z), VM tombstone `resource_version=7`,
  `deleted_at=2026-12-31T17:47:12.883Z`, and the stale node1 runtime dir was
  removed (`attempts/12-final-state/capture.txt`; `attempts/13-...`).
- **Replay-options conflict characterization**
  (`attempts/13-replay-conflict-characterization.*`): node1 `stord` hydrated
  5 sessions from SQLite; its `630c...` session row has
  `open_options={...,"seed_from":"/mnt/chv-shared/lab-guest.qcow2",...}` and
  `attachment_handle=630c...` from original node1 creation. Node2 source
  `stord` session row for the same volume has `open_options` without
  `seed_from` (migrated/replayed state) and `attachment_handle=
  local-630c...-/mnt/chv-shared/630c...img`. Node1 agent logged the stord
  `CONFLICT` warning and mapped it to `BackendUnavailable`. Source inspection
  at `61704a86` shows `validate_open_replay_identity` in
  `crates/chv-stord-core/src/handlers.rs` comparing stored
  `session.open_options` to requested `open_options` and returning
  `CONFLICT` on mismatch; this is the observed failure point.
- **Authority/lease/witness/hints/cleanup remained with node2**
  (`attempts/11-post-failure-state.*`,
  `attempts/15-post-retry-hints-cache.*`):
  - CP lease id 10 for `630c...` remained owner `node2`, epoch `2`, state
    `held`, purpose `write`; handoff fields advanced to destination `node1`,
    epoch `5`, prepared `1798739232369`, released `1798739232811`, reason
    `vm_delete`, operation
    `migration:mig-MigrateVm-09160b1a2f00bf3e527040f027f6c823:destination`.
  - Node1 agent logged `prepared handoff ticket acquired (no write authority)`
    then `prepared handoff ticket released (ticket only; source row and
    witness untouched)`; node1 has no `630c...` cache hint after the retry
    (its `volume_leases` keys are only the pre-existing unrelated
    `4052601...`/`58866...`), `source_migration_volume_reminders=null`,
    `lease_fenced_vms={}`.
  - Node2 cache hint for `630c...` is epoch `2`, `handed_off=false`, actively
    renewed; node2 log `restored class nfs volume lease open authority after
    restart ... epoch=2 attached_vms=1 node=node2`.
  - Node3 witness file `/srv/chv-export/.chv/leases/630c...lease` still
    records owner `node2`, epoch `2`, state `held`, matching operation/fsid.
    No authority moved to node1.
- **Guest and unrelated-VM continuity**
  (`attempts/11-post-failure-state.*`, `attempts/12-final-state/capture.txt`):
  - VM `9d10...` remained Running on node2 with CH pid `193809` (same start
    time 16:25:28Z), candidate v54.2, `Seccomp: 2`, `Seccomp_filters: 1`;
    console heartbeats continued with same boot_id
    `843f294b-56fa-4943-91db-a87a6f8cb5cd` and canary
    `QUAL_CANARY=W13_FIXES_SHNM_6FC44948` (final uptime 5073).
  - Unrelated CH processes preserved: node1 smoke `b5b4...` pid 39093;
    node2 `cd3552...` pid 49996 and `db64...` pid 124981 (with `db64` console
    heartbeat continuing); node3 smoke `8d3e...` pid 34405.
  - All three Core DBs and node1 `stord` DB returned `integrity_check ok`;
    CP returned `integrity_check ok`; node3 root filesystem `/dev/vda1`
    remained 76% used (2.7 GiB free) and its `/srv/chv-export` listing was
    unchanged.

## 5. Security, seccomp, TLS, capability gates, and secret posture

- **Observed default-off gate posture unchanged.** CP
  `node_feature_capabilities` advertised only
  `["live-migration","live-migration.shared-storage","live-migration.memory-stream-tls","hugepage-accounting"]`
  on all three nodes. Weak/default-off-gate config scan returned
  `no_weak_or_default_off_gate_config_matches` on every node. Node capabilities
  projected `network_capabilities` unchanged (node3 only `["bridge"]`, node1/
  node2 `["bridge","vlan-access","vlan-uplink:bond0","vlan-uplink:bond0:mtu=1500"]`);
  raw CP node projection observed `scheduling_paused` blank/absent and
  `observed_state`/`health_status` of `TenantReady`/`Healthy` for node1 and
  `Degraded`/`Degraded` for node2/node3.
- **No new port or 8444 listener on lab nodes.** All nodes returned
  `no_8444_listener`. The orchestration host has the pre-existing loopback
  `127.0.0.1:8444` `chv-agent` listener (pid 3567059) recorded before deploy;
  lab node listeners remained the existing management/migration/metrics ports.
- **No plaintext fallback / TLS posture preserved.** Startup/current-boot logs
  report agent gRPC `mTLS required; client certificate CN enforced` with
  `allowed_client_identity=chv-controlplane-client`; stord
  `storage migration mTLS enabled` and receiver listening with
  `mTLS, client auth required` on `10.77.0.11/.12/.13:50052`; CP logs
  `gRPC TLS configured successfully`; console/boot-log service reported
  unavailable with `legacy shared-secret fallback is refused` on every node.
- **Seccomp / CH nuance recorded accurately.** VM `9d10...` source/destination
  CH pid 193809 executed candidate v54.2 with `Seccomp: 2`,
  `Seccomp_filters: 1`; pre-existing v54.2 VM2 CH pid 124981 also had
  `Seccomp: 2`, `Seccomp_filters: 1`. The three pre-existing v53.0 smoke CH
  processes (node1 pid 39093, node2 pid 49996, node3 pid 34405, started
  2026-12-29 before this work) remained with `Seccomp: 0`,
  `Seccomp_filters: 0` and were not restarted or changed.
- **Node3 module/disk unchanged.** Node3 returned `no_8021q_loaded`,
  `moddir_absent`, `modinfo: ERROR: Module 8021q not found.`; node1/node2
  retained `8021q` loaded. Node3 root filesystem `/dev/vda1` was 76% used
  (2.7 GiB free); its `/srv/chv-export` listing was unchanged.
- **Lab-node secrets unchanged / not redistributed; raw evidence root is
  secret-bearing and quarantined.** Lab-node posture from host guards was
  unchanged: `/etc/chv/jwt.secret` existed only on node2
  (`sha256 787f905...`); `/etc/chv/encryption.key` only on node2; migration
  signing secret present on all nodes with unchanged hash `9e75756a...`; CP
  private keys only on node2; node1/node3 lacked CP/JWT/encryption key files.
  However, the raw evidence root itself is **secret-bearing/quarantined**: the
  three pre-deploy compressed backups
  `old-state/configs/node{1,2,3}-etc-chv.tar.gz` contain real secret material,
  including PEM private keys, migration signing-secret value, encryption-key
  value, `jwt.secret` and embedded JWT-secret values in
  `agent.toml`/`controlplane.toml` copies, `bootstrap.token`,
  `initial_admin_password`, `webui.env`/`encryption.env`, and PKI key files.
  The archive-aware count-only scan found 3/3 archives secret-bearing, 38
  exact matches against the 11 checked live secret values (all 3 archives),
  private-key PEM markers in 3 archives (5/11/5 members), JWT-secret
  assignment lines in 3 archives (5/10/7 members), and 31 secret-filename
  member paths; archive hashes (`c2cda049...`, `c01a702b...`,
  `3718a405...`) match the preserved backup records. The earlier
  `06-secret-scan-final.txt` scanned raw file bytes only and did not inspect
  gzip/tar members; it is preserved unchanged as historical output and
  superseded by `07-secret-scan-final-with-archives.txt`, which inspects raw
  files plus tar.gz/tar/gz members without printing values or contents. This
  Markdown document records only hashes, counts, and member categories and
  contains no secret values, but the raw evidence root (including its
  manifest-covered backups) must not be distributed. `QUARANTINE.txt` records
  this status; the raw root is mode 700 and group/other permission bits were
  removed recursively (`chmod -R go-rwx`).

## 6. Preserved failures, partial captures, and harness notes

All original files/attempts/backups remain unchanged under the raw root;
`archive/` contains copies and additive manifest history. After review,
`scripts/secret-scan-archives.py` and `QUARANTINE.txt` were added (with
copies at `archive/campaign-scripts/secret-scan-archives.py` and
`archive/QUARANTINE.txt`); `07-secret-scan-final-with-archives.txt` was added
at the evidence root only; the original manifest was preserved as
`archive/SHA256SUMS.pre-archive-scan` plus its old checksum record, and
`archive/SHA256SUMS` was regenerated for 153 entries. No original
raw capture or backup was overwritten or deleted. Notable preserved items:

- `attempts/05-post-deploy-capture-failed-harness/`: first post-deploy capture
  harness invocation failed; preserved. `attempts/05b-post-deploy-capture/` is
  the additive corrected capture (its CP node query used nonexistent
  `nodes.health_status`/`nodes.schedulable` columns, and its CH scan matched
  `bash -c` command lines). Both are superseded additively by
  `attempts/12-final-state/capture.txt`, which joins
  `node_observed_state`/`node_desired_state`/`node_inventory` and filters CH
  process paths. No earlier file was overwritten or deleted.
- `attempts/13-replay-conflict-characterization/`: read-only characterization
  script exited 2 solely because its final `ls` confirmed the node1 stale
  runtime dir was already absent; all characterization sections completed and
  the exit is preserved.
- `attempts/10-retry-completed-source-node2-node1-61704a86/`: accepted retry
  with exact `PreflightPassed` then `Failed` poll output and new stord replay
  conflict preserved.
- `attempts/11-post-failure-state/`, `12-final-state/`,
  `13-replay-conflict-characterization/`, `14-final-host-guard/`, and
  `15-post-retry-hints-cache/` preserve all post-failure/final captures.
- `attempts/deploy-00/deploy.txt`: initial node2 CP stop returned `failed`
  (unit already transitioning/inactive) but subsequent install/start verified
  active hashes/services and preserved CH PIDs; recorded unchanged.

## 7. Residual, separately gated, and not-executed work

- **#1396 end-to-end retry**: blocked by the new `chv-stord` replay
  `open_options` (`seed_from`) conflict on destination node1; no DB/runtime/
  session/host patch was applied. Whether the fix passes end-to-end remains
  unproven.
- **Live malformed/mismatched/self tombstone refusal** and **tampered/
  non-staging tombstone refusal**: **NOT EXECUTED** because they require
  editing node1 Core DB/staging provenance or fabricating a non-staging
  tombstone, which was forbidden. Source/test inspection covers fail-closed
  validation, but no live tamper was injected.
- **Full `local_precopy` `tcp:`/`unix:` paths** and **cleanup/orphan-sweep
  reaper convergence**: **NOT EXECUTED** / separately gated; not claimed from
  this rerun.
- **Live source StartVm/RebootVm/ResumeVm refusal** and **legacy non-VLAN
  migration acceptance**: **NOT EXECUTED**; normal CP routing targets node2,
  direct node1 targeting/DB patching was forbidden, and no suitable non-VLAN
  NFS-migratable VM existed without creating workloads.
- **Lab condition**: raw CP node projection observed `observed_state=Degraded`,
  `health_status=Degraded`, and `scheduling_paused` blank/absent for
  node2/node3; node1 observed `TenantReady`/`Healthy` with `scheduling_paused`
  blank/absent. Node3 root filesystem `/dev/vda1` was 76% used (2.7 GiB free),
  and its `/srv/chv-export` listing was unchanged. No disk-pressure
  attribution for the node2/node3 `Degraded` state is asserted. No cleanup,
  module installation, DB repair, or new workload was attempted to force pass
  states.

## 8. Explicit non-claims and follow-up

- No W1.3 full-stack qualification, `#1246` qualification, Q1 closure, pin
  move, advisory discharge, release enablement, or issue closure is claimed.
- No claim that `#1396` end-to-end retry passed, that the new stord replay
  conflict was fixed, that malformed/tampered tombstone cases were live-tested,
  that source start/reboot/resume refusal was live-tested, or that legacy
  non-VLAN/`local_precopy` paths were live-tested.
- No product code, lab-node config, secret rotation/redistribution,
  TLS/authority, seccomp, or lab DB/runtime repair was made; no failure was
  hidden or overwritten. Original raw captures and backups were not edited;
  the evidence root received only additive scan/quarantine files, manifest
  preservation/update, and access restrictions. The single evidence doc commit
  is additive and uses `Refs` only, not `Fixes`/`Closes`.
- Follow-up PR warranted for the new destination replay-open defect: a volume
  originally created with `seed_from` on node1 cannot be migrated back to
  node1 after node2's replayed session stored options without `seed_from`,
  because `validate_open_replay_identity` rejects the option mismatch even
  though the underlying volume identity/locator/device policy/export kind
  match. The raw failure and both session rows are preserved for reproduction.
