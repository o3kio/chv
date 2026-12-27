# Issue #1254: virtio-balloon reclaim, inflate/deflate, snapshot/restore, and unix migration live qualification

**Date:** 2026-12-27
**Verdict:** Qualification passed for the scoped live scenarios below on pinned
Cloud Hypervisor v53.0 with real KVM. The live runs uncovered and the branch
fixes two snapshot/migration config-shape defects:

1. Cloud Hypervisor v53 snapshot configs emit `balloon.pci_segment: 0`; the
   restore-marker balloon normalizer rejected it with
   `BOOT_SNAPSHOT_MISMATCH` before the fix.
2. After migration, `adopt_received_vm` persists Cloud Hypervisor v53's
   `vm.info` config (with `balloon.pci_segment: 0`); the persisted balloon
   parser rejected it on post-migration balloon target updates before the fix.

**Scope disclosure (non-claim):** Both scenarios used the production
`ProcessCloudHypervisorAdapter` directly against real Cloud Hypervisor v53.0 and
`/dev/kvm`; no `chvctl -> BFF -> CP -> agent -> nwd` stack, frontend, CLI,
network/`tcp:`, cross-host, shared-storage/disk migration, packet capture, or
hugepage-backed workload was exercised. The test binary was an unoptimized debug
test build; timings below are descriptive single-run observations, not
performance claims. The temporary ignored integration test was removed before
commit and archived outside the repository. The ADR-054 shared-memory
interaction caveat remains open: Scenario B only shows that the balloon config
and live target survive a `memory.shared=true` unix migration; it does not
qualify reclaim/free-page reporting behavior on shared or hugepage-backed
memory. No automatic overcommit, host accounting, or overcommit-controller
behavior is claimed. No guest RSS or metrics-tab claim beyond the direct host
`/proc/<pid>/status` observations below is made.

## Environment and artifacts

| Item | Value |
|------|-------|
| Host | Ubuntu 24.04.5 LTS, 32 CPUs, `/dev/kvm` present |
| Host kernel | `6.8.0-155-generic` |
| Hypervisor binary | `/usr/local/bin/cloud-hypervisor`, `cloud-hypervisor v53.0` (`Migration Protocol Versions: 0`), sha256 `448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc` |
| Firmware | `/var/lib/chv/hypervisor-fw`, sha256 `dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624` |
| Guest base image | `/tmp/opencode/qual-1258/root-fio-base.qcow2`, sha256 `b1ef56fea6f5f7278acc128581cb9c6800aedd208742e3adb6ad110ce6255a84`; converted to fresh raw root before each scenario |
| Worktree / base | `/tmp/opencode/chv-1254-qual` on `evidence/1254-balloon-live`, base `cb9db716` plus the two config-shape fixes and this evidence |
| Build / target | `CARGO_TARGET_DIR=/tmp/opencode/chv-1258/target cargo test -p chv-agent-runtime-ch --test qual_live_1254_tmp --no-run`; test binary `/tmp/opencode/chv-1258/target/debug/deps/qual_live_1254_tmp-3fcd942c77da124a`, sha256 `84a237148964289bebb24d32f0410cf54c6deec1de647c1c99ab358d4a574393` |
| Temporary harness | `crates/chv-agent-runtime-ch/tests/qual_live_1254_tmp.rs`; archived at `/tmp/opencode/qual-1254/qual_live_1254_tmp.rs`, sha256 `ae6c4f89b34c41acefb36d9b923becd679ff134b66325a2840c52df7574a0b63` |
| Lab workdir | `/tmp/opencode/qual-1254` (preserved logs/artifacts; no committed dependency) |

## Scenario A — reclaim, inflate/deflate, snapshot/restore

**Config:** `qual-1254a3`, 2 vCPUs, 1024 MiB RAM, firmware boot, no NIC,
serial `Socket`, cloud-init user-data starting a guest Python workload. Balloon
created with defaults (`size=0`, `deflate_on_oom=true`,
`free_page_reporting=true`). A second 16 MiB raw result disk returned guest
progress markers to the host because serial-console output from the Python
workload was unreliable. Persisted create payload:
`{"deflate_on_oom":true,"free_page_reporting":true,"size":0}`.

**Guest workload:** allocate and touch 384 MiB, hold it 25 s, then `del`/`gc`
and remain idle. Host `VmRSS`/`RssAnon` were read from `/proc/<ch-pid>/status`.

**Run command:**
```bash
cd /tmp/opencode/chv-1254-qual
timeout -k 5 360 /tmp/opencode/chv-1258/target/debug/deps/qual_live_1254_tmp-3fcd942c77da124a \
  qual_live_1254_balloon_reclaim_inflate_snapshot --ignored --nocapture
```

Run log `/tmp/opencode/qual-1254/run-a3.log`, sha256
`40ca3067e9682ff30f1f9dc9a49c036a73bccaa83d3f240b0bf1b180dc6cb587`;
ended `test qual_live_1254_balloon_reclaim_inflate_snapshot ... ok` in 117.06 s.

### Observed results

- **Free-page reclaim:** host `VmRSS` was `455.94 MiB` before allocation,
  `817.94 MiB` after the 384 MiB guest allocation (`+362.00 MiB`), and dropped
  to a minimum `479.94 MiB` after the guest freed the allocation (`-338.00 MiB`
  from allocated). The drop was observed within 3 s of the guest `FREED` marker.
- **Inflate:** target `512 MiB` converged persisted config to
  `{"deflate_on_oom":true,"free_page_reporting":true,"size":536870912}` and
  `memory_actual_size` stepped `1024 -> 947 -> 861 -> 773 -> 725 -> 672 -> 581 MiB`
  while state stayed `Running`. The harness stopped polling once actual was
  `<= 600 MiB`, so convergence to the exact 512 MiB actual target was not
  observed in this run.
- **Deflate:** target `0` converged persisted config to size `0` and
  `memory_actual_size` returned from `581 -> 1024 MiB`.
- **Snapshot:** with balloon target `256 MiB` and live actual `781 MiB`,
  `snapshot_vm_lifecycle` succeeded in `772 ms` (descriptive only). Snapshot
  `config.json` carried
  `{"deflate_on_oom":true,"free_page_reporting":true,"pci_segment":0,"size":268435456}`.
  Artifact sizes: `config.json` 1,728 B, `state.json` 80,658 B, `memory-ranges`
  1,073,741,824 B.
- **Restore/resume:** source stopped; `restore_snapshot_fresh` reached `Paused`
  with `memory_actual_size=781 MiB` and target `256 MiB`; `resume_vm` reached
  `Running` with actual `768 MiB` and target `256 MiB`, and the persisted balloon
  target matched `256 MiB` (`deflate_on_oom=true`, `free_page_reporting=true`).
- **Post-restore deflate:** target `0` converged `memory_actual_size` back to
  `1024 MiB` in `Running` state, and the final persisted balloon was
  `{"deflate_on_oom":true,"free_page_reporting":true,"size":0}`.

Key run-log excerpt:

```text
QUAL1254A_RSS_PRE_ALLOC pid=2542209 rss=455.94MiB anon=451.16MiB file=4.79MiB shmem=0.00MiB
QUAL1254A_RSS_ALLOCATED pid=2542209 rss=817.94MiB anon=813.16MiB file=4.79MiB shmem=0.00MiB delta_vs_pre=362.00MiB
QUAL1254A_RSS_DROP_MIN rss_min=479.94MiB drop_vs_alloc=338.00MiB
QUAL1254A_INFLATE_INFO state=Running actual=1024.00MiB target=512.00MiB
QUAL1254A_INFLATE_INFO state=Running actual=581.00MiB target=512.00MiB
QUAL1254A_DEFLATE_INFO state=Running actual=1024.00MiB target=0.00MiB
QUAL1254A_SNAPSHOT_MS=772
QUAL1254A_SNAPSHOT_BALLOON={"deflate_on_oom":true,"free_page_reporting":true,"pci_segment":0,"size":268435456}
QUAL1254A_SOURCE_STOPPED
QUAL1254A_RESTORED_PAUSED state=Paused actual=781.00MiB target=256.00MiB
QUAL1254A_RESTORED_RUNNING state=Running actual=768.00MiB target=256.00MiB
QUAL1254A_POST_RESTORE_DEFLATE_INFO state=Running actual=1024.00MiB target=0.00MiB
QUAL1254A_DONE
```

## Scenario B — same-host unix migration

**Config:** `qual-1254b`, 2 vCPUs, 512 MiB RAM, firmware boot, no NIC, one raw
root disk, `memory_shared=true`, balloon target `128 MiB`
(`deflate_on_oom=true`, `free_page_reporting=true`). Source and destination used
the production adapter with distinct local runtime roots and a `unix:` migration
socket. Both source and destination were configured with serial `Off` for this
same-host run. Cloud Hypervisor v53 source shows that the migration receive
step builds console devices from the incoming config
(`vmm/src/lib.rs:1190-1195`, `pre_create_console_devices`), and serial `Socket`
mode calls `UnixListener::bind` on the carried socket path
(`vmm/src/console_devices.rs:255-262`); with distinct runtime roots on one host
that path belongs to the still-running source. An earlier same-host attempt
with serial `Socket` failed before migration completed (`run-b.log`:
`MigrationSourceResumed`, receiver `Migration was aborted`). Guest boot and
balloon-driver liveness were therefore proven by balloon target convergence
(`memory_actual_size` `512 -> 491 -> 465 -> 444 -> 403 -> 384 MiB` at target
`128 MiB`), not by serial console output (`console.log.last` was 0 bytes). This
run does not qualify same-host migration with a source serial `Socket` listener
or post-migration console capture.

**Run command:**
```bash
cd /tmp/opencode/chv-1254-qual
timeout -k 5 280 /tmp/opencode/chv-1258/target/debug/deps/qual_live_1254_tmp-3fcd942c77da124a \
  qual_live_1254_balloon_live_migration --ignored --nocapture
```

Run log `/tmp/opencode/qual-1254/run-b3.log`, sha256
`b524fde35318efeb41e80628a6dd039d8aed5eb757b65bddc9b66a0624f11bf6`;
ended `test qual_live_1254_balloon_live_migration ... ok` in 23.22 s.

### Observed results

- **Source before migration:** `Running`, `memory_actual_size=384 MiB`,
  balloon target `128 MiB`.
- **Migration:** destination standby created, receiver listener ready,
  `send_migration` returned `Ok(())`, `receive_migration` returned `Ok(())`.
- **Destination after migration:** `Running`, `memory_actual_size=384 MiB`,
  balloon target preserved at `128 MiB`. The destination persisted migrated
  config carried
  `{"deflate_on_oom":true,"free_page_reporting":true,"pci_segment":0,"size":134217728}`.
- **Post-migration deflate:** `update_vm_balloon_target(0)` succeeded through
  the persisted-config parser/readback, destination `memory_actual_size`
  returned `384 -> 512 MiB` with target `0` in `Running` state, and the final
  destination `vm-config.json` retained the migrated default PCI field with the
  new size:
  `{"deflate_on_oom":true,"free_page_reporting":true,"pci_segment":0,"size":0}`
  (whole file sha256 `1b86bb549cb6bc125c1234946cf53e562986b6be37b9ff3a9a44fd0a4d1a6ddd`).
  Destination stopped cleanly (`stop_vm`).

Key run-log excerpt:

```text
QUAL1254B_SOURCE_BEFORE_MIGRATE state=Running actual=384.00MiB target=128.00MiB
QUAL1254B_DEST_STANDBY_CREATED
QUAL1254B_RECEIVER_SOCKET_READY
QUAL1254B_SEND_RESULT=Ok(())
QUAL1254B_RECV_RESULT=Ok(())
QUAL1254B_DEST_AFTER_MIGRATE state=Running actual=384.00MiB target=128.00MiB
QUAL1254B_DEST_PERSISTED={"deflate_on_oom":true,"free_page_reporting":true,"pci_segment":0,"size":134217728}
QUAL1254B_DEST_DEFLATE state=Running actual=384.00MiB target=0.00MiB
QUAL1254B_DEST_DEFLATE state=Running actual=512.00MiB target=0.00MiB
QUAL1254B_DONE
```

## Regression tests and fixes verified by the live runs

- `restore_marker::normalize_balloon` now accepts Cloud Hypervisor v53's
  optional flattened PCI common fields (`id`, `iommu`, `pci_segment`,
  `pci_device_id`), strips default values (`iommu: false`, `pci_segment: 0`,
  null ids), retains non-default values for fail-closed snapshot/persisted
  comparison, validates PCI placement/IOMMU/device-id bounds, and rejects
  reserved/duplicate explicit balloon device ids. Focused restore-marker tests
  passed (`53 passed` for `restore_marker::tests`, including the new balloon
  v53-default/non-default test).
- `process::persisted_balloon_config_from_payload` now requires the canonical
  three keys, accepts only strictly validated default-valued Cloud Hypervisor
  v53 PCI common fields, preserves them when rewriting only `balloon.size`, and
  rejects unknown/missing/malformed/non-default fields fail-closed. Focused
  process tests passed (`persisted_balloon` 3 passed, `persisted_compute_update`
  3 passed, `update_vm_balloon_target` 4 passed).
- The prior failing live logs (`/tmp/opencode/qual-1254/run-a.log` with
  `BOOT_SNAPSHOT_MISMATCH` on `pci_segment`; `/tmp/opencode/qual-1254/run-b2.log`
  with the post-migration persisted-balloon parser refusal) are retained in the
  lab directory as discovery evidence. The final runs above were executed after
  both fixes.

## Explicit non-claims

- No hugepage reclaim qualification; ADR-054's hugepage/shared-memory behavior
  caveat remains open.
- Scenario B qualifies only the balloon config/target/update behavior across
  same-host `unix:` migration with `memory_shared=true` and serial `Off`, not
  cross-host/`tcp:`/TLS migration, packet capture, shared-storage disk
  migration, serial-console migration, or source restoration after failure.
- No full-stack `chvctl`/BFF/CP/agent/UI/CLI or metrics-tab live qualification.
- No automatic overcommit, scheduler accounting change, guest RSS guarantee, or
  performance claim.
