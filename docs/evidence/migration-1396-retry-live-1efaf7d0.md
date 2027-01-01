# #1396 destination retry verification — 2027-01-01 (`1efaf7d0`)

**Date:** 2027-01-01
**Verdict:** **PASS within `#1396` verification scope; NOT a W1.3/Q1 or `#1246`
qualification.** This campaign independently built and deployed merged
`origin/main@1efaf7d0af019b02097bb7281252e716d3b6f686` (`#1425`, tree
`0066d92e54b2f821db77d264b808b28d3544a7cb`; includes `#1404`, `#1412`,
`#1415`, `#1418`, `#1419`, `#1421`, `#1422`, `#1423`, `#1425`) onto the
existing nested-KVM lab and exercised a **fresh** VM through:

1. create on node2 + guest canary confirmation,
2. successful shared-storage migration node2 -> node3,
3. completed-source migration back node3 -> node2,
4. controlled pre-send destination failure with cleaned staging tombstone,
5. retry node2 -> node3 after the cleaned tombstone, completing end to end.

Live malformed/mismatched/self/non-staging tombstone refusal was **NOT
EXECUTED** because it would require fabricating or mutating production Core
DB/staging provenance; deterministic store/CP/runtime refusal tests were run
and recorded. No W1.3/Q1 full-stack qualification, `#1246` qualification,
capability enablement, pin move, advisory discharge, or release-status change
is claimed. Cloud Hypervisor remains pinned to v53.0
(`448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc`) with its
recorded advisory exposure.

**Scope:** repository changes are docs/evidence plus the closure-ledger row
removal/update only. The campaign made no production code, config default,
proto, migration, capability token, TLS/mTLS, seccomp, CH pin, or release
status change. No lab DB/config/runtime was patched to force a pass; old
poisoned VM/runtime/process and stord state remained untouched; every failed
attempt and prior qualification root remains preserved.

**Raw evidence root (preserved, outside repository; secret-bearing/quarantined):**
`/tmp/opencode/qual-w13-1396-1efaf7d0-20270101/` (135 manifest-covered files,
~172 MiB, including `attempts/`, `scripts/`, `old-state/`; root mode `700`
with recursive group/other permission bits removed). It contains three
secret-bearing compressed pre-deploy `/etc/chv` backups under
`old-state/configs/` and must not be distributed. Current manifest:
`SHA256SUMS` (135 entries, excluding itself and its `.sha256`; manifest sha256
`9797ec802b8cb5588265cd5539b87a6c6f1350d9944f16d64577ee4aef5cc5e1`,
recorded in `SHA256SUMS.sha256`); `sha256sum -c SHA256SUMS` passed.
`QUARANTINE.txt` sha256
`6b06d7f381c4be8e8f3de715204cc49e6f990c0f9d2fa2a2cbc66530e1474d42`.
Prior campaign roots remain untouched and are not merged into this root.

## 1. Truth, safety, and stop conditions

- **`#1396` retry paths passed end to end on `1efaf7d0`.** Both the
  completed-source return and the retry after a pre-send cleaned destination
  tombstone synchronously admitted and completed with guest continuity.
- **No boundary weakening:** locked release build; host/pinned CH v53.0 and
  candidate v54.2 unchanged; fresh VM CH processes ran production-default
  seccomp (`Seccomp: 2`, `Seccomp_filters: 1`); migration logs report
  `tls_enabled=true`; no plaintext fallback; no new node `:8444` listener or
  new port; default-off capability tokens stayed absent; no `jwt.secret` or
  private-key redistribution; no host-side workaround.
- **Lab state disclosed, not normalized:** node1 was excluded from fresh
  source/destination use after `attempts/01a-node-exclusion-prestate/prestate.txt`
  (17:29:23Z) recorded its CP projection as `Unreachable`/`health=unreachable`/
  `schedulable=false` while its agent preserved old hung Cloud Hypervisor
  processes for old poisoned VMs. By the final capture at 17:42:28Z node1's
  CP capability/inventory projection had recovered to `TenantReady`/`Healthy`
  with capabilities refreshed at 17:36:29Z; the campaign had already selected
  node2/node3 and did not exercise node1, and makes no claim that node1's old
  hung processes or inventory were repaired. Node3 reported `Degraded` health
  and its root `/dev/vda1` was 93% used (832 MiB free at final capture). The
  campaign did not delete old volumes/poisoned VM state, expand disks, restart
  node1, or mutate DB/staging to force a health/placement state. Shared-storage
  migration to node3 proceeded because CP preflight requires fresh
  destination heartbeat/inventory; no claim is made that node3 was healthy.
- **Fresh workload only:** new VM
  `ae49073ebb23fc163301d184f7b0e957` (`qual-w13-attach1`, canary
  `QUAL_CANARY=W13_1396_ATTACH1_1EFAF7D0`) and new NFS volume
  `0f3033980a4a5e279edb65463e86db31` (lease id 13) were created on node2 at
  17:29:28Z. Pre-existing VMs, old poisoned runtime directories, old
  duplicate stord sessions for old volumes, and old qualification roots were
  preserved unchanged.

## 2. Environment, baseline, artifacts, and host guards

| Item | Value |
|---|---|
| Host | `dev`, Ubuntu 24.04 x86_64, kernel `6.8.0-155-generic`, `/dev/kvm` present |
| Lab nodes | node1 `192.168.122.11`, node2 `192.168.122.12`, node3 `192.168.122.13`; all nested-KVM kernel `6.8.0-147-generic`; CP on node2 only |
| Candidate baseline commit / tree | `origin/main@1efaf7d0af019b02097bb7281252e716d3b6f686` / `0066d92e54b2f821db77d264b808b28d3544a7cb` |
| Evidence-branch base | `origin/main@5729d998` (`#1424` ledger/governance docs; includes `#1425` merge `1efaf7d0`) |
| Build | clean detached worktree `/tmp/opencode/chv-1efaf7d0-build` at `1efaf7d0`; `CARGO_TARGET_DIR=/tmp/opencode/w13-build-1efaf7d0/target cargo build --release --workspace --locked`; 2027-01-01T17:23:53Z..17:26:44Z; rc=0; 0 warnings/errors; rustc `1.98.1 (48a229cea 2026-09-01)`, cargo `1.98.1 (797e8a9bc 2026-08-05)` |
| Stack binaries (`0.4.0 (commit 1efaf7d0, build 2027-01-01, channel stable)`) | `chv-agent` `8808a942e66c73a2d0f9ff88becf9ecabea1bd68b62f2bb33953340f4c32d0dc`; `chv-stord` `bfcde4b07ab8c6990b21c9b07b06be19b18167a34cdeec3874a5e7ba29cfbf2a`; `chv-nwd` `5f9ad69db2bfa56905d1d26e808a22aa31215dae71a6ae4e167f48c5d3b977c9`; `chv-controlplane` `50289479f5202cd20d98fcf4fb2c81d712c0c5aa4b8049eabb4678265ce274be`; `chvctl` `e23c18d299421c13867bc780422becc3ad63fd540e04241ca3115e49a84a65cc`; `chv-monitor-agent` `2385766e0a21794b7d6c4c13d76f192e50d3fc744a2276375b1cb2a2eec141c5`; `chv-node-join` `e72592ffafe23d0913878665671ac237b2150f66074e0d1b9daac306b624ad9e`; installed `/usr/bin/chv-*` hashes matched stage on all nodes |
| Stage / metadata | `/tmp/opencode/lab/stage-1efaf7d0/bin/`; `METADATA.txt` sha256 `5ca2c017466b61e6f7a50bb497b5f99101d3ea7a8e4cd1319b70e6e83fec9714`, `SHA256SUMS` sha256 `e3095b1ce6cfcfd40119e1ffbf5428120397f37e1fb29263812391d626bd5853` |
| Host CH pin (unchanged) | `/usr/local/bin/cloud-hypervisor` v53.0 sha256 `448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc` |
| Candidate CH | patched v54.2 sha256 `987a2323621bdde5c13db1e53a5f69796d862eb0d44530713aca890e91af7f02` at `/opt/chv-qual/v54.2/cloud-hypervisor` on all nodes; not an upstream release artifact |
| Pre-deploy backups | `attempts/00-predeploy/backup-{configs,dbs}.rc` both `0`; SQLite Core/CP copies and `/etc/chv` tarballs under `old-state/`; `old-state/backups/SHA256SUMS` verified (7/7 `OK`); the three config tarballs are secret-bearing/quarantined; a failed mixed-stdout backup capture is preserved under `attempts/backup-00-mixed-stdout-bad/` |
| Deploy | `scripts/deploy-all-1efaf7d0.sh`; `attempts/deploy-00-all-1efaf7d0/deploy.txt` (sha256 `f4f1892f4c5a395abebcbeaf2ee1b23ac88ff8c4dfed6c56f859d6142d9f1c90`); 17:26:53Z..17:28:44Z; staged/installed hashes matched; old CH PIDs preserved (node1 `39093`/`133753`/`149091`, node2 `49996`/`193809`/`228707`/`245646`); node2 CP pid `253058` |
| Config hashes | pre-deploy archived vs final host-guard configs unchanged on all nodes (`attempts/06c-config-prepost-check/archived-config-hashes.txt`) |
| Host guard / final state | prestate `attempts/00-predeploy/prestate.txt` (17:25:08Z); node exclusion prestate `attempts/01a-node-exclusion-prestate/prestate.txt` (17:29:23Z, sha256 `347a69290ae6a4848a768f92518105ccb0294b07088b83c8e311d534b8cacae9`); final host guard `attempts/06-final-host-guard/host-guard.txt` (17:41:32Z, sha256 `a4978587247055cf39eff94aef10a441b4c2832ccad7f26c0e4dea34c1643ae3`); final VM state `attempts/06-final-host-guard/final-vm-state.txt` (sha256 `b0b0a649b772389342107d78f6b08445b0606578426917e56aa82b6b7e2c5212`); final security posture `attempts/06b-final-security-posture/capture.txt` (17:42:28Z, sha256 `ef7eeab723688604a2847bbb2942a42c7b00b058b4f21901a54d35bd0804165c`) |
| Node projection at exclusion / final capture | 17:29:23Z: node1 `Unreachable`/`health=unreachable`/`schedulable=false`; node2 `TenantReady`/`healthy`/`schedulable=true`; node3 `Degraded`/`derived_health=suspect`/`schedulable=false`. 17:42:28Z: node1 and node2 `TenantReady`/`Healthy`; node3 `Degraded`/`Degraded`; all three advertised the same four optional capability tokens (no default-off token). |
| Secret scans | raw-byte scan `attempts/07-secret-scan/secret-scan.txt` (141 files, 179,509,955 bytes; 0 exact hits, 0 PEM markers, 0 jwt_secret assignments); archive-aware scan `attempts/08-secret-scan-archives/secret-scan-archives.txt` (143 raw files / 179,510,365 bytes, plus 3 tar.gz archives / 105 regular members / 139,438 decompressed bytes: raw hits 0; 38 exact hits across all 3 archives, PEM markers in 3 archives (5/11/5 members), `jwt_secret` assignments in 3 archives (5/10/7 members), 31 secret-filename members, 3/3 archives secret-bearing). Values were never printed. |

## 3. `#1396` executed results

All migrations used
`/tmp/opencode/lab/stage-1efaf7d0/bin/chvctl migrate start
ae49073ebb23fc163301d184f7b0e957 <node> --mode shared_storage_memory
--output json` with admin auth supplied at runtime (credential file outside
the repo/evidence; token value never recorded).

### 3.1 Fresh create and canary

- `attempts/01-create-vm-node2/`: VM creation accepted 2027-01-01T17:29:28Z;
  response HTTP 200, `task_id=2f5440a48f9c727c31b1bb07c3f3369a`,
  `vm_id=ae49073ebb23fc163301d184f7b0e957`; Core/CP state recorded volume
  `0f3033980a4a5e279edb65463e86db31` and lease id 13.
- `attempts/01c-canary-confirm/canary.txt` (17:31:38Z): guest boot id
  `cf748854-0648-4cb1-894e-e9c072b11c21`; repeated heartbeats with
  `QUAL_CANARY=W13_1396_ATTACH1_1EFAF7D0`; CH pid `253874`, candidate v54.2,
  `Seccomp: 2`, `Seccomp_filters: 1`.

### 3.2 Successful migration and completed-source return

- **node2 -> node3** (`attempts/02-migrate-node2-to-node3/`): task
  `MigrateVm-ac3ba341c9e596b0b1250bf735b26fea`; poll sequence
  `PreflightPassed` 17:31:46Z -> `Transferring` -> `Completed` 17:31:52Z;
  VM Running on node3; later 90-post records show destination staging
  `activated`, destination record `completed`, and node3 destination handoff
  epoch 2.
- **node3 -> node2 completed-source return**
  (`attempts/03-completed-source-return-node3-to-node2/`): task
  `MigrateVm-01516064480f085bd260dc2bad0414ae`; `PreflightPassed` 17:32:13Z
  -> `Transferring` -> `Completed` 17:32:18Z; VM Running on node2; records
  show destination completed at epoch 3 and prior source record superseded by
  destination activation.
- **Runtime proof after return**
  (`attempts/03a-post-return-runtime-proof/runtime-proof.txt`, 17:32:31Z):
  VM running on node2 with CH pid `257155`, candidate v54.2, `Seccomp: 2`,
  `Seccomp_filters: 1`; same guest boot id/canary heartbeat; vm-config had
  exact volume disk `0f3033980a4a5e279edb65463e86db31`
  (`/mnt/chv-shared/0f3033980a4a5e279edb65463e86db31.img`, raw, direct,
  serial `chvde9e1ae5285ca48c2`) and runtime seed ISO disk id `_disk0`
  (`seed.iso`, raw, readonly, non-direct, no serial/QoS); node2 stord session
  for the fresh volume was one explicit-handle attached row.

### 3.3 Controlled pre-send failure and cleaned tombstone

- `attempts/04-prefailure-node2-to-node3/`: node3 `chv-nwd` was stopped at
  17:32:48Z (`stop_rc=0`, active -> inactive; node3 agent remained active).
  Migration task `MigrateVm-97461b069612375275333f5aa3367e3e` was started
  17:32:49Z and progressed `PreflightPassed` -> `Prepared` -> `Failed` at
  17:32:52Z with:
  `MIGRATION_DEST_UNREACHABLE: destination Core migrate refused:
  RUNTIME_UNAVAILABLE destination migration
  mig-MigrateVm-97461b069612375275333f5aa3367e3e is Refused; refusing to
  advertise a receiver endpoint: network unavailable: nwd — transport error`.
- Node3 cleanup advanced destination migration
  `mig-MigrateVm-97461b069612375275333f5aa3367e3e` to staging state
  `cleaned` (staged 3 -> cleaned 4, `cleaned_at=2027-01-01T17:32:52.270Z`)
  with destination record `refused` at 17:32:52.273Z
  (`attempts/04-.../90-post.txt`). VM stayed Running on node2; node2 cache
  hint remained epoch 3 `handed_off=false` and node2 `source_reminders` stayed
  `null`, while node3 retained a stale `source_reminders` entry for the fresh
  volume (from the attempt-03 return); no authority moved to node3.
- Node3 `chv-nwd` was restarted before retry: active at 17:32:54Z pid
  `137869` (`attempts/04-.../30-node3-nwd-restart.txt`).

### 3.4 Retry after cleaned destination tombstone (PASS)

- `attempts/05-retry-after-prefailure-node2-to-node3/`: task
  `MigrateVm-7a2ac2b681b051018a25aaf90ac374dc`; accepted
  2027-01-01T17:33:13Z; poll sequence `PreflightPassed` -> `Transferring` ->
  `Activating` -> `Completed` at 2027-01-01T17:33:17Z, VM Running on node3;
  `error_message=null`, `completed_at=2027-01-01T17:33:17Z`.
- Node3 Core/CP state (`attempts/05-.../90-post.txt`): prior cleaned tombstone
  `mig-MigrateVm-97461...` remained `cleaned` (3/4) while the retry created
  staging `mig-MigrateVm-7a2ac2...` `activated` (5/6,
  `activated_at=2027-01-01T17:33:17.600Z`); destination record for the retry
  is `completed` with terminal/activation timestamp 17:33:17.600Z; source
  node2 record for the retry is `completed`; prior return source record is
  `superseded_by_destination_activation`. CP migration row:
  `core_handoff_epoch=5`, `core_cleanup_pending=0`,
  `destination_activation_observed_at=2027-01-01T17:33:17Z`.
- CP lease/authority: lease id 13 for `0f3033...` settled owner `node3`,
  epoch `5`, state `held`, purpose `write`; node3 cache hint epoch 5 owner
  node3 `handed_off=false` (renewed expiry `1798825321349`, 17:42:01Z);
  node2 cache hint epoch 3 owner node2 `handed_off=true`; node3 witness file
  records owner `node3`, epoch `5`, state `held`, matching operation/fsid;
  node2 source reminder still lists `0f3033...` as the retained stale-source
  start gate (expected).
  - Witness expiry observation: the witness file retains the grant-time
    `expires_unix_ms=1798824827556` (17:33:47.556Z), which is older than the
    17:41:37Z final capture. This is expected under the implemented D-CL1
    split: the CP `volume_lease` row is the arbiter and the 10 s renewal loop
    refreshes the CP row and agent cache hint (and logs
    `volume lease renewed ... holder=node3` through the capture), while
    `chv-stord` writes the export witness at open/promotion and does not
    rewrite it on CP renew. The witness stayed `held` at the same
    owner/epoch/operation/fsid; no authority transfer or expiry-based
    takeover occurred, and the record is forensic fencing rather than a
    lease TTL. This observation is recorded without modifying the witness.
- Runtime proof (`attempts/05a-retry-runtime-proof/runtime-proof.txt`,
  17:33:33Z) and post-stability capture
  (`attempts/05b-retry-post-stability/post-stability.txt`,
  `attempts/06b-final-security-posture/capture.txt`): VM running on node3 CH
  pid `138812`, candidate v54.2, `Seccomp: 2`, `Seccomp_filters: 1`; same
  guest boot id `cf748854-0648-4cb1-894e-e9c072b11c21` and heartbeat canary
  `QUAL_CANARY=W13_1396_ATTACH1_1EFAF7D0` (final uptime 744);
  vm-config had the exact volume disk plus runtime seed `_disk0` shape; node3
  **and** node2 stord each had exactly one attached session for the fresh
  volume with explicit attachment handle `0f3033...`; no second legacy
  duplicate session was created for the fresh volume. Old duplicate sessions
  for unrelated old volumes remained untouched.
- Final CP VM projection:
  `ae49073ebb23fc163301d184f7b0e957` (`qual-w13-attach1`) node `node3`,
  desired/observed/runtime Running.

### 3.5 Deterministic negative-refusal coverage

- `attempts/14-negative-refusal-deterministic-tests-1efaf7d0/` ran against
  clean worktree `/tmp/opencode/chv-1efaf7d0-build` at commit `1efaf7d0`
  (tree `0066d92e...`, `git status --porcelain` empty in
  `00-context.txt`): **34 targeted nextest invocations, 36 tests passed, 0
  failed, all invocation exits 0**.
- Coverage includes Core store refusal of unrelated/corrupt tombstones,
  exact-owned provenance, cleaned tombstone reopen with preserved provenance,
  cleanup tombstone exact revival, tampered/non-staging/empty-attachment
  validation, CP reaper post-boundary observation/parking/fail-closed
  races/role-scoped markers, runtime completed-source runtime-entry
  behavior, source seed `_disk0` validation, and `#1425` explicit attachment
  id retention/propagation through stord lease promotion replay,
  activation/forward-completion, prepared hints, renewal promotion,
  mismatch fail-closed, and stord session reuse.
- `attempts/14-negative-refusal-deterministic-tests-1efaf7d0/20-live-negative-disposition.txt`
  records: **live malformed/mismatched/self/non-staging tombstone refusal is
  NOT EXECUTED** because it requires fabricating or mutating production Core
  DB/staging provenance or injecting a mismatched tombstone. No live
  negative-refusal claim is made; deterministic coverage is recorded as
  automated coverage only.

## 4. Security, seccomp, TLS, gates, and secret posture

- **Default-off gates stayed off/unadvertised.** CP
  `node_feature_capabilities` advertised only
  `["live-migration","live-migration.shared-storage","live-migration.memory-stream-tls","hugepage-accounting"]`
  on all three nodes. Node config weak/default-off-gate scan returned
  `no_weak_or_default_off_gate_config_matches` on all nodes.
- **No new port / 8444 listener on lab nodes.** All nodes returned
  `no_8444_listener`; listeners remained the existing management/migration/
  metrics services.
- **TLS/mTLS preserved.** Agent gRPC startup logs report mTLS required with
  client certificate CN enforcement (`allowed_client_identity=chv-controlplane-client`);
  stord reports `storage migration mTLS enabled` and receiver listening with
  `mTLS, client auth required` on `10.77.0.11/.12/.13:50052`; CP reports
  `gRPC TLS configured successfully`; console/boot-log service reports
  `legacy shared-secret fallback is refused` on every node. Retry agent logs
  show `tls_enabled=true` and receiver URL `tcp://10.77.0.13:49152`.
- **Seccomp preserved.** Fresh create/return/destination CH processes ran
  candidate v54.2 with `Seccomp: 2`, `Seccomp_filters: 1`; pre-existing smoke
  CH processes on node1/node2/node3 were not restarted or changed.
- **Node3 module/disk posture recorded.** All three nodes had `8021q` loaded
  and module directory present at final host guard. Node3 CP projection was
  `Degraded`/`Degraded` (node list `schedulable=false` earlier in prestate),
  root `/dev/vda1` 93% used with 832 MiB free at final capture; its
  `/srv/chv-export` still contained the four 6.0G sparse images
  (`0f3033...` fresh plus preserved `630c...`, `76d78...`, `de0cf8...`) and
  `lab-guest.qcow2`. No old export files or leases were removed.
- **Configs/secrets unchanged on lab nodes; raw root quarantined.** Config
  hashes matched pre-deploy archives to final host guard. `/etc/chv/jwt.secret`
  and CP private keys existed only on node2; migration signing secret hash
  `9e75756a87257f58273f1ddb8a9a0e64a294ed3d757e27c06fe477328272ba79`
  unchanged on all nodes; node1/node3 lacked CP/JWT/encryption keys. The raw
  evidence root is nevertheless **secret-bearing** because its pre-deploy
  `old-state/configs/node{1,2,3}-etc-chv.tar.gz` backups contain real secret
  material; archive-aware count-only scan confirmed 3/3 archives
  secret-bearing (38 member exact hits; PEM markers in 5/11/5 members;
  `jwt_secret` assignments in 5/10/7 members; 31 secret-filename members).
  This Markdown document contains no secret values; raw root mode is `700`,
  recursive group/other permissions removed, config archives mode `600`, and
  `QUARANTINE.txt` records the status.
- **Core/CP integrity and preservation.** Final host guard and security
  capture show all three Core DBs `integrity_check ok`; CP
  `integrity_check ok` with `64 operations`, `22 migrations`, `7 volume_lease`;
  old poisoned VMs (`9d10...`, `34fbe...`, `02bd...`) and old hung processes
  (`node1 133753/149091`, `node2 193809/228707/245646`) remained untouched;
  old VM `02bd...` canary `QUAL_CANARY=W13_1396_SEEDFIX2_2E593C41`/boot id
  `39296781-cecb-4e19-838c-ca1b62102f43` still continuous. Old duplicate
  stord sessions for old volumes remain preserved; no DB/runtime/session
  patching was performed.

## 5. Preserved history, residual items, and explicit non-claims

- **Preserved failed/partial history (unchanged, no evidence transfer):**
  `/tmp/opencode/qual-w13-1396-bfaa0f4f-20270101/` (attempt-10 convergence
  PASS preserved), `/tmp/opencode/qual-w13-1396-05fd7d60-20270101/`
  (attempt-06 seed `_disk0` failure preserved), and
  `/tmp/opencode/qual-w13-1396-2e593c41-20270101/` (attempt-04 pre-send
  failure/cleaned tombstone, attempt-05 failed retry proving the `#1425`
  duplicate explicit/legacy stord-session defect, and 20-test deterministic
  evidence preserved). `#1425` product fix is merged as `1efaf7d0`; its
  fix/evidence PR preserved those failures and made no qualification claim.
- **Harness/process notes preserved:** the initial mixed-stdout backup
  capture failed and is preserved under `attempts/backup-00-mixed-stdout-bad/`;
  pre-deploy `/etc/chv` tarballs are secret-bearing and quarantined; admin
  login/token value was never recorded in evidence (token file outside repo).
- **Not executed / outside this scope:** live malformed/mismatched/self/
  non-staging tombstone refusal (NOT EXECUTED as above); full W1.3/Q1
  matrix rows including cancel/rollback/orphan-sweep convergence,
  `local_precopy` `tcp:`/`unix:` (separately unqualified/blocked per `#1399`
  and `#1416`), live source Start/Reboot/Resume refusal, legacy non-VLAN
  migration acceptance, D-CL7 TLS packet/plaintext scan, advisory/CVE
  snapshot refresh, and fresh full pin/security approval.
- **Environment residuals:** node1 excluded (old hung CH processes preserved);
  node3 Degraded with low disk free as disclosed above. These were not
  repaired or hidden to force a result.
- **Explicit non-claims:** this evidence closes only `#1396`'s destination
  retry/completed-source verification condition (with deterministic negative
  coverage and explicit NOT EXECUTED live-negative disposition). It does
  **not** qualify W1.3/Q1, `#1246`, E07/E08/E09, or any capability; it makes
  no pin move/advisory closure, no `#1262` row adoption, no enablement or
  release-status change, and no claim that `local_precopy`/unexecuted
  negative/lab-repair paths passed. Pin remains Cloud Hypervisor v53.0 with
  advisory exposure; Stage C earliest close remains 2027-01-08.

## 6. Key raw artifact hashes

Full manifest in `/tmp/opencode/qual-w13-1396-1efaf7d0-20270101/SHA256SUMS`
(manifest sha256
`9797ec802b8cb5588265cd5539b87a6c6f1350d9944f16d64577ee4aef5cc5e1`).

- `attempts/01-create-vm-node2/request.json`
  `4d74ccb31a260115c22f33bc3d97694c23fa67e920a94554dd75bb579b1d3470`
- `attempts/01-create-vm-node2/response.json`
  `f8238d58e8325ccf1beeb1a542bc665e4a28849f120240660facf383c9a3d812`
- `attempts/01a-node-exclusion-prestate/prestate.txt`
  `347a69290ae6a4848a768f92518105ccb0294b07088b83c8e311d534b8cacae9`
- `attempts/01c-canary-confirm/canary.txt`
  `cffdf22ce6972e5f1f8e6051abd89dcd1b307e58e3f92a51d7940534a8cbe2ca`
- `attempts/02-migrate-node2-to-node3/20-poll.txt`
  `24b84092d83f0a362373c1ff37fb669ee9787e775b7bc3d1891afa5f515eee47`
- `attempts/03-completed-source-return-node3-to-node2/20-poll.txt`
  `d773eb65626c4af6f3d2fee3ca17864e8267411b1f2574fdb437f3e07ffcecef`
- `attempts/03a-post-return-runtime-proof/runtime-proof.txt`
  `921d5a8c3f1a7485dcb53f5e4dbb709aa89f43b46bb4ce460a0e3f72663e4412`
- `attempts/04-prefailure-node2-to-node3/20-poll.txt`
  `8cbe33bb40b114a9f4938ca3277435917e15c69a24b849fc6fdd2a73c0557da8`
- `attempts/04-prefailure-node2-to-node3/90-post.txt`
  `b13067032b182e6aa1e589642096ba7f2c75caf624f3eda11dfd4fa6e1199b84`
- `attempts/05-retry-after-prefailure-node2-to-node3/20-poll.txt`
  `b2c1e792b4c0e3b448b572878139be91f8681f2ee98ed5476acaf24dd6792991`
- `attempts/05-retry-after-prefailure-node2-to-node3/90-post.txt`
  `d3b41b5ee7ec45fe4d3c67d13b691eacbccb1e810c3f65b8214f279928038017`
- `attempts/05a-retry-runtime-proof/runtime-proof.txt`
  `d1213af5ed58d52a87d0b7d4465dbb4d0d66f0da78dc1d93a6789b6a654b4394`
- `attempts/05b-retry-post-stability/post-stability.txt`
  `60e8e2f95b20cb19ce18803163b9826475c5f7f42e1456786189ac85b4aac820`
- `attempts/06-final-host-guard/host-guard.txt`
  `a4978587247055cf39eff94aef10a441b4c2832ccad7f26c0e4dea34c1643ae3`
- `attempts/06-final-host-guard/final-vm-state.txt`
  `b0b0a649b772389342107d78f6b08445b0606578426917e56aa82b6b7e2c5212`
- `attempts/06b-final-security-posture/capture.txt`
  `ef7eeab723688604a2847bbb2942a42c7b00b058b4f21901a54d35bd0804165c`
- `attempts/06c-config-prepost-check/archived-config-hashes.txt`
  `ff03f39738dc1168d9aa348ea1424bafc94526825e3b2fd2252cee8ae3ef1588`
- `attempts/07-secret-scan/secret-scan.txt`
  `0e11b6fe9146c454b2c3db2992fd49a1fe4f0766ef7913e594d32ede76dfe212`
- `attempts/08-secret-scan-archives/secret-scan-archives.txt`
  `4f6a3a57e8ea40338e1505b13eadb128f791c0b93e24856e36f7f1bdab8abc47`
- `attempts/14-negative-refusal-deterministic-tests-1efaf7d0/10-targeted-tests.txt`
  `6f465b307db5a99f2c4d6de4b6aaaf960f1f2165f5e93a9fd0d4310709ab7343`
- `attempts/deploy-00-all-1efaf7d0/deploy.txt`
  `f4f1892f4c5a395abebcbeaf2ee1b23ac88ff8c4dfed6c56f859d6142d9f1c90`
- `QUARANTINE.txt`
  `6b06d7f381c4be8e8f3de715204cc49e6f990c0f9d2fa2a2cbc66530e1474d42`
