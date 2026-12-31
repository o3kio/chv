# W1.3 full-stack migration TLS qualification rerun — 2026-12-31 (`edd5bb6a`)

**Date:** 2026-12-31
**Verdict:** **FAILED / NOT QUALIFIED / D1 STOP.** The fresh converged-baseline
W1.3 rerun produced useful shared-storage and refusal/rotation evidence, but
the required pause-first `local_precopy` over `tcp:` with real `stord` disk
transfer and `unix:` unchanged proof could not be executed on the
Core-managed lab, new product/integrity defects were observed, and prior r4
archive residuals remain unclosed. No qualification, approval, enablement, pin
move, `#1262` adoption, issue closure, or release-status change is claimed.
Cloud Hypervisor remains pinned to v53.0
(`448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc`) and the
[`#1246` v53.0 advisory-discharge plan](../plans/2026-12-29-1246-v53-advisory-discharge-plan.md)
remains in force.
**Issue / claim:** `#1246` (Q1), `#1262`; W1.3 of the
[gap-closure plan](../plans/2026-12-30-gap-closure-and-implementation-progress-plan.md)
under the
[claim approval and qualification plan](../plans/2026-12-30-claim-approval-and-qualification-plan.md).
**Baseline:** `origin/main@edd5bb6a2625bbf4c865e667948ff07ca71f3742`
(tree `fed3021f247a1b39544b8cb85735c9d545113dce`).
**Raw evidence root (preserved, outside repo):**
`/tmp/opencode/qual-w13-rerun-20261231/` (2.4 GiB, 280+ numbered artifacts,
`old-state/`, and `archive/`). Archive manifest: `archive/SHA256SUMS`
(323 entries; manifest sha256
`44573216714662f13a4e94fe3c7212a8130cc338d3d1137564cf58cb239cbec9`, recorded
in `archive/SHA256SUMS.sha256`).

**Scope:** docs/evidence only. No production code, config default, capability
token, proto, migration, seccomp/TLS setting, CH pin, release status, issue
closure, or `#1262` row was changed. All failed/partial attempts are preserved
unchanged.

## 1. Non-negotiable truth and stop decision

- **W1.3 is not qualified.** The run did not complete the required acceptance
  matrix: pause-first `local_precopy` over `tcp:` with actual `stord` disk
  transfer is refused on Core-managed nodes and has no supported
  `receiver_url` carrier; `unix:` unchanged proof could not be executed
  end-to-end through the supported path; required cleanup/orphan-sweep and
  reaper retry/restart convergence proof was not executed/evidenced;
  destination retry/conflict, cleaned-staging startup integrity, witness
  steady-state, and node3 VLAN capability/preflight defects were observed.
- **D1 STOP.** Per the Q1 procedure and D1 rule, any failed gate stops the
  conditional pin move. No pin move, advisory closure, partial `#1262`
  adoption, or `#1246` closure occurred. v53.0 and the advisory-discharge plan
  stay in force.
- **All default-off gates stayed off/unadvertised:** `online-volume-resize`,
  `online-volume-attach`, `online-nic-attach`, `boot-order-ordering`,
  `iso-media-attach`, `cpu-allocation`, live-compute tokens/flags/UI/CLI,
  managed console/boot-log relay, and legacy direct console. No `:8444` or new
  node port was introduced. No `jwt.secret`/private key was distributed.
- **No boundary weakening:** standard locked release build, production-default
  seccomp on source and destination Cloud Hypervisor (`Seccomp: 2`,
  `Seccomp_filters: 1`), no plaintext migration fallback, no `--seccomp false`
 /`log`/`errno`, and no host-side qualification workaround.
- **Disclosed lab recovery only:** node3 Core DB attachment-row recovery
  (`64d`) was a lab recovery to unblock the lab node, not a production fix. It
  restored the pre-recovery backup and recreated two attachment index rows
  from preserved deleted VM `definition_json`; staging/migration provenance and
  the soft-deleted VM row were preserved. The incident and failed attempts
  remain recorded and are filed as defect `#1397`.

## 2. Environment, candidate, and artifacts

| Item | Value |
|---|---|
| Host | `dev`, Ubuntu 24.04 x86_64, kernel `6.8.0-155-generic`, `/dev/kvm` present |
| Lab nodes | node1 `192.168.122.11`, node2 `192.168.122.12`, node3 `192.168.122.13`; all nested-KVM `/dev/kvm`; kernels `6.8.0-147-generic`; CP on node2 only |
| Baseline commit / tree | `edd5bb6a2625bbf4c865e667948ff07ca71f3742` / `fed3021f247a1b39544b8cb85735c9d545113dce` |
| Build | `CARGO_TARGET_DIR=/tmp/opencode/w13-build-rerun/target cargo build --release --workspace --locked`; clean detached worktree `/root/chv-w13-rerun-build`; 2026-12-31T08:59:23Z..09:03:37Z; rustc `1.98.1 (48a229cea 2026-09-01)`, cargo `1.98.1 (797e8a9bc 2026-08-05)`; rc=0 (`00-build-*`) |
| Stack binaries (`0.4.0 (commit edd5bb6a, build 2026-12-31, channel stable)`) | `chv-controlplane` `ba194f50857fc3f2beae2a84910ffe40926f60af2c77653cd353401d2b5aa5ca`; `chv-agent` `0f536dde18899c06a1f7adcc9f5033bfc554a58391477cd7067cb73ea7ea1e1a`; `chv-stord` `9447ad9846922951e1d80b68ab1ae466c5638b0206ba6b909e35f6e1f2fc6834`; `chv-nwd` `4b6a6add281d1a4ecc2ac098e55dd869a50cab5d750570ca80d6fed78d02f07a`; `chvctl` `71df245cefe3dc07fa0e589c00031ca699d92d94b81b4ee664103415e901d891`; `chv-node-join` `a504d496a27eebcbfa189f17a7bb3bed0b7db9f913843856a1b084562ff0d86a`; `chv-monitor-agent` `84a1386ef89a9a08c40d8341289c57201fc24c5e5c5a5ef159435239f7849184` |
| Host CH pin (unchanged) | `/usr/local/bin/cloud-hypervisor` (and `/usr/bin/cloud-hypervisor` symlink) v53.0, sha256 `448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc` |
| Candidate CH | custom patched v54.2 sha256 `987a2323621bdde5c13db1e53a5f69796d862eb0d44530713aca890e91af7f02`; `ch-remote` `474a08058bd1e2d41d5b15b6e96f4cda532c7dd0513e8246cb1a566007af8f64`; staged `/opt/chv-qual/v54.2/cloud-hypervisor` and selected by agent `chv_binary_path`; not an upstream release artifact |
| Firmware | `dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624` |
| VM2 workload | `qual-w13-rerun-shm2`, VM `db64dce0afd6b4464bdd03150d5b0b93`, NFS raw volume `58866a1d20796c07f29d88be69c88174`, MAC `02:a2:4f:5d:84:c6`, IP `10.90.120.125`, VLAN 120 on `bond0`; guest canary `QUAL_CANARY=W13_RERUN_20261231_SHM2`, heartbeat boot_id `1da055cd-27b3-4436-b685-61171a2f1cee` |
| Campaign scripts / archive | `archive/campaign-scripts/`, `archive/qual-script-overlays/README.md`, `archive/README.md`, `archive/host-guards/`, `archive/SHA256SUMS` |
| Host guards | `00-host-guard-predeploy.txt` (09:00:02Z), `16-host-guard-pre-shared.txt` (09:11:49Z), `71c-final-host-guard-corrected.txt` (09:57:04Z); archived copies `archive/00-campaign-host-before.txt`, `archive/final-host-guard.txt`, `archive/host-guards/` |
| Security regression workspace | `/tmp/opencode/w13-security-20261231/` (private mount/net/pid namespace; candidate executed by path; host pin read-only) |

Lab node service/static state at final capture (`71c`, 09:57:04Z): node1
agent/stord/nwd active (`MainPID` 102985/93874/93872), CP inactive; node2
agent/stord/nwd/CP active (`MainPID` 122948/119206/119202/130023); node3
agent/stord/nwd active (`MainPID` 76080/61704/61702), CP inactive; all node
Core DB `integrity_check ok`; smoke workloads preserved (node3 CH pid 34405,
node1 CH pid 39093, node2 CH pid 49996); VM2 Running on node2 with candidate CH
pid 124981 (`Seccomp: 2`, `Seccomp_filters: 1`). Final verified lab state
capture: `71b-final-lab-state-verified-corrected.txt` (09:55:37Z).

## 3. Execution results

### 3.1 Build/deploy and baseline shared-storage success (`node1 -> node2`)

- Standard locked release build/deploy succeeded; all nodes ran
  `0.4.0 (commit edd5bb6a)` and selected candidate v54.2; host pin remained
  v53.0. Provenance and pre-deploy host guards are in `00-*`–`16-*`.
- VM2 was created on node1 with an NFS raw migratable volume and VLAN 120 NIC
  (`28-*`), booted with guest heartbeats (`29-*`), and migrated through
  `chvctl -> BFF -> CP -> agent -> stord/nwd` using
  `shared_storage_memory` (`MigrateVm-c7c1da76ef51d8e84ee3ad229243afde`,
  accepted 09:20:08Z, CP `Completed`/`completed_at=2026-12-31T09:20:13Z`,
  placement generation 2, CP `volume_lease` id 8 owner node2 epoch 2 held;
  `31-*`, `33-*`, `50b-*`, `71b-*`).
- Source node1 CH disappeared; destination node2 CH pid 124981 ran candidate
  `/opt/chv-qual/v54.2/cloud-hypervisor` with default seccomp (`Seccomp: 2`,
  `Seccomp_filters: 1`; `33-shared-success-dest-seccomp.txt`).
- Guest continuity: same guest `boot_id` and canary continued through
  `uptime=2198..2212` at 09:55Z (`71b-final-lab-state-verified-corrected.txt`);
  pre/post heartbeat evidence in `31-shared-pre-heartbeat.txt` and
  `33-shared-success-vm-get.json`.
- Packet capture proof (`32-shared-success-node1-migration0.pcap` and node2
  capture; `34-shared-success-summary.txt`; scripts
  `analyze_pcap_w13_rerun.py`, `scan_plaintext_w13_rerun.py`):
  - node1 migration0 capture 600,328,997 bytes, 413,352 packets, sha256
    `1fe88a218aa6e05367a19f9e1b6e30ad528a336a8bd7ba38b21746ef03d6db81`;
    payload 566,434,093 bytes; TLS 1.3 `0304`/`1302`, 35,164 a->b records with
    `gaps=0`, `invalid=None`, `unparsed_remaining_bytes=0`; b->a 18 records
    `gaps=0`; 0 non-IPv4; all plaintext scan hits 0 (canary/prefix/boot_id/
    hostname/heartbeat/guest script).
  - node2 migration0 capture 550,724,647 bytes, 69,239 packets, sha256
    `221ed5c320e65b1203727098d88be3d07b86582217457e3d3ff750147abf9615`;
    TLS 1.3 record parsing observed with analyzer reassembly gaps 176,470,271
    bytes / 3,714 unparsed a->b (known analyzer limitation preserved; not a
    qualification gap), all plaintext scan hits 0.
  - mgmt0/storage0 captures empty (`32-*` capture logs).
- **Finding `#1395` (witness divergence):** CP row and destination cache/hints
  were `node2 epoch 2 held`, but the NFS witness file remained `node1 epoch 1
  held` with no destination witness write during standby/promotion; node1
  logged `NFS_LEASE_STALE` and retained stale epoch-1 hints
  (`40-shared-success-witness-observation.txt`). This matches §5.6 items 2/3
  acceptance text/source behavior but violates the literal steady-state
  sentence in §5.6 item 6. Recorded as evidence finding, not patched.
- Earlier `27-*` delete of the first baseline VM (`a5b65e5bb...`) succeeded;
  its volume deletion was refused at API level and the old baseline image was
  archived before cleanup (`05-*`, `27-*`; preserved).

### 3.2 CP preflight, isolation, and mismatched-CA refusal

- **Isolation preflight:** with node1 agent migration advertise temporarily
  set to `10.99.0.1` (outside declared `10.77.0.0/24`), VM2 stayed `Running`
  and `chvctl migrate start ... node1` was refused synchronously HTTP 409
  `MIGRATION_NETWORK_UNISOLATED` before journaling; CP counts
  (`operations=36`, `migrations=2`, `volume_lease=2`) and VM state unchanged;
  advertise restored to `10.77.0.11` (`48-preflight-refusal-clean2-*`).
  Earlier failed config/harness attempts (`41a-*`, `42a-*`, `43-*`, `46-*`) and
  the disclosed CP-restart lease-self-pause incident (`44-*`, recovered via
  explicit BFF resume in `45-*`/`47-*`; first `47` used wrong endpoint and
  returned 404) are preserved unchanged.
- **Mismatched-CA refusal:** node1's migration CA was temporarily replaced
  with a wrong-CA fingerprint `866c8eb9...` (original CA `cf2ed237...`) while
  VM2 was Running on node2. A migration attempt was refused synchronously
  HTTP 409 `MIGRATION_TLS_TRUST_MISMATCH` with zero operation/migration/lease
  side effects, VM2 remained Running/resumable with heartbeat continuing;
  original TLS material restored (`55-*`–`58-*`; wrong CA material hash
  `d10319a9...`; public cert hashes in `57-*`). No private key material is
  copied into the repo.

### 3.3 Destination pre-send failure, cleanup, cancellation, and retry conflicts

- **Node3 pre-send refusal (`50-*`, `50b-*`, `50c-*`, `50d-*`, `#1398`):**
  attempting VM2 `node2 -> node3` shared migration
  (`MigrateVm-a9876c174f5c2edbc87ba5c597dbf4c6`) failed before send:
  `MIGRATION_DEST_UNREACHABLE` / `RUNTIME_UNAVAILABLE` — destination Core
  migrate refused because `nwd` topology setup failed:
  `ip link add link bond0 name bond0.120 type vlan id 120 failed: Error:
  Unknown device type.` Node3 kernel `6.8.0-147-generic` lacks the `8021q`
  module, yet node3 still advertised `vlan-access` and `vlan-uplink:bond0`
  capabilities and remained healthy/schedulable in CP inventory (`71b-*`,
  `71c-*`). CP migration row phase `Failed`, `send_invoked_at` NULL,
  `intent_recorded_at` NULL, `core_cancel_state=none`,
  `core_cleanup_pending=0`; lease id 8 remained node2 epoch 2 held, zero live
  prepared handoffs; node3 staging tombstone `cleaned` (`cleaned_at`
  2026-12-31T09:29:58.209Z, `vms` soft-deleted resource_version 2). The
  attempted cancellation watcher harness failed startup (JSON quoting bug,
  `50d`) and is preserved; the actual pre-send failure/cleanup was captured.
- **Destination retry conflicts (`51-*`, `51b-*`, `52-*`, `52b-*`, `#1396`):**
  - Retry VM2 to node1 refused synchronously HTTP 409
    `MIGRATION_DEST_CONFLICT` because node1 retained a Core `vms` authority row
    after its completed source-role migration (`requested=running`,
    `observed=stopped`, `resource_version=1`, `deleted_at` NULL; source
    migration record `completed`, `active=0`), with no new operation/migration
    row.
  - Retry VM2 to node3 refused synchronously HTTP 409
    `MIGRATION_DEST_CONFLICT` because node3's foreign cleaned staging
    tombstone from migration 50 was reported `Found` by
    `ObserveVmCoreState` scoped to the new migration
    (`crates/cellhv-core-store/src/lib.rs`
    `observe_vm_core_state_for_migration` /
    `staging_tombstone_is_exact_cleaned_row_for`).
  Both failed before journaling; no DB/evidence was patched.
- **Cancellation on fresh VM (`53-*`–`54b-*`):** fresh VM
  `13db7343ddf49ca08a23a886f2c83563` on node2 with NFS volume
  `ab5e2277b08215ddd9e07ac66da29398` was cancelled pre-send
  (`MigrateVm-a98f97d46e6191cd81184ff6bc743816`): cancel requested 09:39:06Z,
  CP phase `RolledBack` at 09:39:08Z, `core_cancel_state=confirmed`,
  `core_cleanup_pending=0`, `send_invoked_at`/`intent_recorded_at` NULL,
  `live_prepared_handoffs=0`; guest heartbeat continued with same boot_id
  `ac1f46d1-…`, canary `W13_CANCEL_20261231` (`54b` addendum).
- **Cleanup/delete (`59-*`–`61-*`):** fresh VM deleted via `chvctl vm delete`
  rc=0 (CP lease release_reason `vm_delete`); standalone `chvctl volume delete`
  refused HTTP 400 because `volume_kind` unset (`60-*`, observation);
  detached volume image archived to
  `old-state/ab5e2277b08215ddd9e07ac66da29398-volume.img.tar.gz` and removed
  from export (`61-*`). No broad cleanup was performed; existing smoke VMs
  preserved.
- **Cleanup/orphan sweep not evidenced:** the required cleanup/orphan-sweep
  and reaper retry/restart convergence proof was not executed. Pre-send
  destination staging cleanup, pre-send cancellation cleanup, and VM deletion
  were observed, but no live orphan-sweep/reaper retry/restart run or durable
  orphan-sweep result marker exists in the preserved evidence; this required
  acceptance item is explicitly NOT MET (and is blocked further by `#1396`
  destination retry conflicts and `#1397` cleaned-staging integrity crash
  loop).
- **Node3 startup integrity crash loop (`63-*`, `63b-*`, `64-*`, `64b-*`,
  `64c-*`, `64d-*`, `#1397`):** after the pre-send destination cleanup, a
  node3 agent restart crash-looped:
  `Error: Operations(Store(Integrity("VM db64... attachment rows disagree with
  definition_json")))` (restart counter 20-23 observed), because the cleaned
  staging tombstone soft-deleted the VM row while removing attachment index
  rows that startup `validate_vm_rows` requires for all VM rows. Smoke CH pid
  34405 remained running during agent restarts. A first recovery attempt
  deleting the VM row failed `foreign_key_check` (provenance rows reference
  `vms`), preserved in `64b`/`64c`. Disclosed lab recovery `64d` restored the
  pre-recovery DB backup (`old-state/node3-core-pre-recovery.db`, sha256
  `851bb8cbba4923891227cca1e174882001801055f92e64e4e33f8726308c9029`) and
  recreated the two attachment index rows from preserved deleted VM
  `definition_json`; `integrity_check ok`, staging tombstone/migration
  provenance preserved, agent active (`MainPID` 74169 then later 76080), smoke
  VM kept running. This is not a production fix.

### 3.4 CP-orchestrated rotation/CSR/advertise ordering (`65-*`, `66-*`)

- Both directions were exercised by restarting node3 agent with temporary
  advertise/config changes; CP audit rows retained failed and success outcomes.
  - Change to temporary alias/advertise `10.77.0.23`: agent first attempted
    `RotateNodeCertificate` and CP refused HTTP 400 (audit row
    `0da54b9371...`, message `migration_advertise_addr "10.77.0.23" ... does
    not match ... "10.77.0.13"`); after node inventory converged, rotation
    succeeded HTTP 200 (`a84fd3d7b4a6...`, generation
    `g1798710503451-edb6b6f73534`, client serial `461232eb`, server serial
    `981cc6f9`, server IP SAN `10.77.0.23`).
  - Restore to original `10.77.0.13`: mirrored first refusal HTTP 400 (audit
    row `3b77c2ace669...`) then success HTTP 200
    (`3c31d2c61cc9...`, generation `g1798710548982-2e99c6155cc1`, client
    serial `9f7985cd`, server serial `552fdf7c`, IP SAN `10.77.0.13`);
    listener reload/drain and old/new generation pruning observed; config
    restored to sha256 `5017bea8...`, `.23` alias removed, node3 identity
    current/previous generations preserved (`71b-*`). VM2 heartbeat and smoke
    VM CH pid 34405 continuity preserved; node3 agent `MainPID=76080`.
- This ordering evidence is partial: it proves CP/CSR/advertise ordering on
  node3 rotation, not a complete successful migration end-to-end with
  certificate rotation mid-transfer.

### 3.5 Blocked `local_precopy` `tcp:` / `unix:` gate (`67-*`, `67b-*`, `#1399`)

- `chvctl migrate start db64dce0afd6b4464bdd03150d5b0b93 node1 --mode
  local_precopy --pause-first` returned HTTP 409
  `MIGRATION_PRECONDITION_FAILED: core-managed nodes support shared-storage
  memory migration only; durable local_precopy/pause-first fallback is
  refused` (`67b-local-precopy-unix-refusal.txt`). All lab nodes report
  `authority_mode = "core-managed"` with `[migration.live] enabled = true`;
  CP counts (`operations=40`, `migrations=4`, `volume_lease=3`) and VM2
  Running/heartbeat unchanged.
- `--receiver-url` is not accepted by `chvctl migrate start` (`unexpected
  argument '--receiver-url'`) for `local_precopy` or `shared_storage_memory`;
  no BFF/API/CLI receiver-url carrier was found (`67b-*`). `unix:` receiver
  URLs require `local_precopy`.
- Legacy authority is fenced by `validate_authority_mode_features`
  (`crates/chv-config/src/lib.rs`): `authority_mode = "legacy"` refuses
  `cluster.enabled`, `migration.live.enabled`, `storage.nfs.enabled`,
  `network.vlan.enabled`, `ha.enabled`, `backup.enabled`, and multi-host
  topology. Switching the multi-node lab to legacy authority would disable the
  features under qualification and is not acceptable.
- Therefore the required pause-first `local_precopy` over `tcp:` with actual
  `stord` disk transfer and `unix:` unchanged proof remain **not executed /
  blocked**. No default or authority fence was weakened. Fix/decision tracked
  in `#1399`; the preserved wrong-table `67-*` attempt is unchanged.

### 3.6 Security/advisory gate (`68-*`, `69-*`)

- Fresh advisory snapshot `68-advisories-20261231.json` (5 advisories):
  - `GHSA-v7p5-939x-236r` / `CVE-2026-149223` high, vulnerable `<= v54.1`,
    patched `v55.0, v54.2`, published 2026-12-15, QCOW2 backing-file host file
    exfiltration.
  - `GHSA-3r3x-6hgg-2m38` high, vulnerable `<= v54.0`, patched `v53.1, v54.1`,
    published 2026-11-11, virtio-pmem UAF on shutdown.
  - `GHSA-f47p-p25q-83rh` / `CVE-2026-45782` high; `GHSA-jmr4-g2hv-mjj6` /
    `CVE-2026-27211` high; `GHSA-g6mw-f26h-4jgp` / `CVE-2023-30612` medium.
  - No advisory closure is claimed; v53.0 remains exposed to the two
    high-severity advisories affecting it.
- Exact-candidate runtime security regression `69-security-results.json`
  (2026-12-31T09:50:50Z..09:51:09Z, rc=0) in private mount/net/pid namespace
  against candidate v54.2 sha256 `987a2323...` with host pin read-only:
  - `cve_2026_149223_crafted_header_mapping_ab`: candidate and host pin A/B
    runs rc=0; candidate image mutated (`88c47434...` -> `887b4493...`) vs host
    pin unchanged (`88c47434...`); candidate `Seccomp: 2`/`Seccomp_filters: 1`;
    no TCP listeners for candidate PID; stop marker seen.
  - `cve_2026_27211_backing_default_off`: `api_ok=False`, early exit rc=1,
    canary unchanged (`93f58785...`), canary not in fds; default-off backing
    refusal posture preserved.
  - `disk_locking_live`: lock held while running (`errno 11`), acquired after
    exit, rc=0.
  - `raw_ch_posture`: rc=0, default seccomp, disk lock release observed.
  - Host guard before/after normalized diff zero (`69-security-host-before.txt`
    == `69-security-host-after.txt` after `captured_utc` normalization);
    metadata records host pin sha256 unchanged before/after; candidate
    processes remaining 0.
- The custom v54.2 candidate is not an upstream release artifact; no claim of
  upstream qualification or advisory closure is made.

## 4. Preserved failures and residuals

Every failed/partial attempt is preserved unchanged; corrected addenda use new
filenames. Key preserved failures: wrong preflight config harnesses
(`41a`/`42a`/`43`/`46`), CP-restart lease-self-pause incident (`44`) and
recovery (`45`/`47` including wrong-endpoint 404), cancellation watcher bug
(`50`/`50d`), destination conflicts (`51`/`52`), node3 crash-loop/recovery
attempts (`63`/`64`/`64b`/`64c`/`64d`), wrong CP table name (`67`), initial
final-state/host-guard script errors (`70`, `71`, `71b`, `71b` host guard) with
corrected `70b`/`71b lab-state`/`71c` captures. Earlier fixed-run `53b1fa23`
evidence and old lab attempts remain observed data-plane evidence only, not
qualification.

Prior r4 archive residuals remain **not closed** and no approver disposition
was obtained:
top-level r4 `archive/SHA256SUMS`, `campaign-scripts/`,
`qual-script-overlays/`, `final-host-guard.txt`, `00-campaign-host-before.txt`;
root `tls-local` host-guard pair; separate non-root marker files; full root
TLS marker sets; serial `results.json` and per-arm E1–E6 captures. Known
residuals remain preserved: serial E3 socket-late, M4.5 harness race,
analyzer reassembly-gap limitation. This W1.3 archive records this run's own
artifacts and does not retroactively create r4 artifacts. The r4 README's
disclosures remain in force.

## 5. High-risk disclosure and rollback

- **Risk surface exercised:** live migration mTLS/identity rotation,
  single-writer NFS leases/witness, Core migration staging/tombstones and DB
  integrity, lifecycle/cancellation authority, host/lab nested-KVM,
  packet-capture/no-plaintext checks, cleanup/orphan-sweep/reaper convergence
  (not evidenced), and advisory/security regression on the
  exact candidate. These are data-loss/authority/transport high-risk paths.
- **No production change:** this record is docs/evidence only; no merge to
  production code/config/pin/status. No security boundary, seccomp filter,
  mTLS trust, network isolation, default-off token, or authority fence was
  weakened.
- **Lab state:** existing smoke workloads preserved; VM2 remains Running on
  node2; fresh cancel VM/volume deleted/archived; node3 lab DB recovery
  disclosed and backup preserved; no broad cleanup. Host pin unchanged.
- **Rollback:** revert the docs-only evidence branch/PR; no migration/schema/
  config/rollback step is introduced by this document. Follow-up defects
  require separately reviewed fix PRs and fresh qualification; none is
  authorized by this record.
- **Independent review:** recorded in §7 (read-only review of this evidence
  package and code-path findings).

## 6. Approval gates (G0–G4)

This is not an approval record. Gate outcomes under the plan §2:

| Gate | Owner | Outcome |
|---|---|---|
| **G0 — Claim request** | Claim owner | Recorded under Q1 `#1246`/`#1262` plan scope: W1.3 full-stack production-default TLS rerun on `edd5bb6a`. No new claim tier requested. |
| **G1 — Evidence qualification** | Qualification operator + independent verifier | **FAIL.** Shared-storage success/refusals/rotation/security captured, but required `local_precopy` `tcp:` actual-stord-transfer and `unix:` unchanged leg blocked/refused; required cleanup/orphan-sweep/reaper convergence proof not evidenced; open defects `#1395`–`#1399`; r4 residuals unclosed without approver disposition. |
| **G2 — Technical / security review** | Independent reviewer + security/data-protection approver | Independent read-only high-risk review completed with all findings dispositioned and re-review `NO FINDINGS` (§7); no qualification approval. Security/data-protection approver decision not requested/not obtained. |
| **G3 — Maintainer approval** | Named maintainer approver(s) | **Not approved / not requested; D1 STOP.** |
| **G4 — Enablement / release** | Claim owner + release manager | Not requested; no capability/token/advertisement/release/status change; default-off gates unchanged. |

### §2 template (not approved — for traceability)

```text
Claim / issue: #1246 / #1262, W1.3 full-stack migration TLS qualification rerun
Requested tier and scope: production-default full-stack TLS migration qualification (Q1/W1.3) — FAILED/blocked
Exclusions / accepted limitations: none accepted; w1.3 local_precopy tcp/unix blocked; cleanup/orphan sweep not evidenced; r4 residuals unclosed
Candidate baseline / commit / tree: edd5bb6a2625bbf4c865e667948ff07ca71f3742 / fed3021f247a1b39544b8cb85735c9d545113dce
Implementation PR(s): none (docs/evidence-only branch)
Evidence doc(s) and archive hashes: docs/evidence/migration-tls-fullstack-w13-qualification-20261231.md; archive/SHA256SUMS (hash in archive/SHA256SUMS.sha256)
Host/kernel, artifact hashes, commands, pass/fail totals: host dev 6.8.0-155-generic; nodes 6.8.0-147-generic; candidate v54.2 987a2323...; host pin v53.0 448af3d4...; build/run outcomes §3; G1 FAIL
High-risk disclosure and independent review: §5 and §7; no production changes; findings #1395-#1399
Migration/schema/rollback/upgrade notes: none; docs-only rollback
Capability token / advertisement decision (if any): none; all default-off gates unchanged
Maintainer approver(s) and date: none; D1 STOP
Security/data-protection approver (if required): not obtained
Release/status changes required: none; stable v0.3.0 / candidate v0.4.0-rc.23 qualified false unchanged
Issue closure decision and follow-up issues: no closure; follow-ups #1395, #1396, #1397, #1398, #1399
```

## 7. Independent review

Independent read-only high-risk review of this evidence document, code-path
findings, preserved evidence package, and archive was performed on
2026-12-31 against `edd5bb6a2625bbf4c865e667948ff07ca71f3742` (reviewer did not
modify files, DBs, lab state, or git state). It is an independent technical
review record, not a substitute for maintainer or security/data-protection
approval.

Initial review findings and dispositions:

1. **Major — required `cleanup/orphan sweep` acceptance item omitted.**
   Disposition: evidence doc §1, §3.3, G1, §2 template exclusions, and §5 now
   explicitly record that the required cleanup/orphan-sweep and reaper
   retry/restart convergence proof was not executed/not evidenced, with the
   observed pre-send cleanup evidence distinguished from that missing item.
2. **Minor — archive README misstated lab-node kernels.** Disposition:
   `archive/README.md` corrected to state host `6.8.0-155-generic` and all
   three lab nodes `6.8.0-147-generic` (node3 lacks `8021q`).
3. **Minor — pending-manifest language contradicted absent manifest.**
   Disposition: `archive/SHA256SUMS` (323 entries) and
   `archive/SHA256SUMS.sha256` generated and verified (`sha256sum -c` rc=0);
   evidence doc header and §9 now record the actual manifest hash
   `44573216714662f13a4e94fe3c7212a8130cc338d3d1137564cf58cb239cbec9`, with
   no pending-manifest language remaining.

Re-verification review result: prior findings closed, no new contradictions
found. **VERDICT: NO FINDINGS.** The review also checked for key material or
`jwt.secret` leakage, default-off gate/security-boundary weakening, host-side
workarounds, archive copy integrity, link resolution, and doc-only scope; none
were found. No qualification, approval, enablement, pin move, issue closure,
or release-status change follows from this review.

## 8. Closure checklist (§5.3)

- [ ] Acceptance criteria met or explicit maintainer limitation disposition
      recorded; all follow-up items have issues. Follow-ups `#1395`–`#1399`
      exist, but acceptance/limitations are not met.
- [ ] Evidence document merged under `docs/evidence/` with exact baseline,
      host/kernel/artifacts/hashes/commands/results and preserved failures.
      (This PR proposes the document; merge pending review.)
- [ ] High-risk disclosure, independent review, migration immutability/pinning,
      and security/data-protection review complete. (High-risk disclosure in
      §5; independent review in §7 returned `NO FINDINGS` after disposition;
      migration/pin unchanged; security/data-protection approval not obtained.)
- [ ] If enabling: capability-specific token/advertisement/UI/CLI decision
      recorded; defaults/compatibility verified; no automatic enablement
      bundled. (Not enabling; all gates remain off.)
- [ ] If claiming a tier/release: release/status/support docs checked with
      `python3 -B scripts/check-release-status.py --check` and `make docs-check`;
      candidate/tag immutability and release gates satisfied. (No claim/tier
      change; validation commands in §9.)
- [ ] Issue status/closure wording truthful (`Refs`/`Part of` unless closure
      explicitly accepted); no partial/overbroad claim left in docs. (No issue
      closure; D1 STOP.)

## 9. Archive, host-guard provenance, and validation

- Raw evidence root `/tmp/opencode/qual-w13-rerun-20261231/` is preserved
  unchanged except for the additive `archive/` directory and corrected new
  artifact filenames (`71b-final-lab-state-verified-corrected.txt`,
  `71c-final-host-guard-corrected.txt`). `archive/README.md` records the layout,
  preserved failures, host guards, scripts, and residual gaps.
- `archive/SHA256SUMS` covers every file under the evidence root (including
  `old-state/` and `archive/`) except the manifest and its checksum file;
  `archive/SHA256SUMS.sha256` records the manifest hash.
- Host guards: before (`archive/00-campaign-host-before.txt` =
  `00-host-guard-predeploy.txt`, 09:00:02Z; plus
  `archive/host-guards/16-host-guard-pre-shared.txt`, 09:11:49Z) and final
  (`archive/final-host-guard.txt` = `71c-final-host-guard-corrected.txt`,
  09:57:04Z; plus `71b-final-lab-state-verified-corrected.txt`). Security
  before/after pair archived under `archive/host-guards/`.
- Commands/scripts used for analysis and security regression are archived
  under `archive/campaign-scripts/`; no source/script overlays were used
  (`archive/qual-script-overlays/README.md`). Corrected final host guard script
  `archive/campaign-scripts/w13-final-host-guard.sh`.
- Manifest/checksum value: `archive/SHA256SUMS` sha256
  `44573216714662f13a4e94fe3c7212a8130cc338d3d1137564cf58cb239cbec9`
  (323 entries; `sha256sum -c archive/SHA256SUMS --quiet` verified rc=0).
- Validation commands for this docs-only PR:
  `make docs-check`, `python3 -B scripts/check-release-status.py --check`,
  `git diff --check`, and `git status --porcelain` (results recorded on PR).
- **No release/status change:** stable `v0.3.0`, candidate `v0.4.0-rc.23`
  (`qualified: false`), Stage C open 2026-12-18 earliest close 2027-01-08,
  multi-host `[CODE-SUPPORTED, UNQUALIFIED]`, `#1050` OPEN/NO-GO, `#1262` no
  adoption.
