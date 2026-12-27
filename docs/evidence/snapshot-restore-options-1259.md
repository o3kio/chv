# Issue #1259: restore options and OnDemand guard live qualification

**Date:** 2026-12-27 (optimized qualification); 2026-12-26 initial evidence
**Verdict:** Functional qualification passed for the pinned Cloud Hypervisor v53.0
`ProcessCloudHypervisorAdapter` snapshot/restore path on a 4 GiB guest in
optimized release test binaries. **Performance acceptance criterion MET in the
optimized release qualification below:** with fingerprinting folded into the
existing verified staging copy, `OnDemand` fresh restore was measurably faster
than `Copy` in both alternating-order rounds across two repeated runs. A
`memory-ranges` artifact of 4,294,967,296 bytes was snapshotted and accepted by
the bounded restore inspection. Fresh `Copy` and `OnDemand` restores reached
`Paused`, retained the expected durable OnDemand pin/staging state (OnDemand
only), resumed to `Running`, advanced CH process CPU ticks after resume, and
cleaned up the pin and staging directory on stop.

**Optimized release-build performance result (2026-12-27, acceptance met):**
On the optimized `cargo test --release` test binary on this host, across two
alternating-order rounds, OnDemand restore-to-Running total averaged 8,212 ms
vs 12,493.5 ms for Copy (about 4,281.5 ms / 34.3% lower), and time to first
observed vCPU execution averaged 8,215.5 ms vs 12,496 ms (about 4,280.5 ms /
34.3% lower). A repeated run showed the same direction in both rounds:
OnDemand restore-to-Running averaged 8,294 ms vs 13,683 ms for Copy (about
5,389 ms / 39.4% lower). These are descriptive alternating-order summaries
(n=2 per mode per run), not a statistical-significance claim. The optimization
derives the required pin fingerprints from the bytes already read and verified
during confined staging instead of performing the separate full-file
fingerprint scans of the canonical and staged `memory-ranges` artifacts that
the pre-optimization path performed; the private 0700/0400 staged copy, durable
pin, delete guard, and fail-closed artifact verification are unchanged. The
resume-to-Running measurement (the `resume_vm` call plus a `vm_info` probe
confirming `Running`) was 2-5 ms in both modes in the primary run and 2-8 ms in
the confirmation run; that small call timing is reported separately and is not
used as the speedup claim.

**Pre-optimization release-build result (historical baseline, superseded):**
The earlier 2026-12-26 optimized release run did not show OnDemand faster than
Copy: across two alternating-order rounds OnDemand restore-to-Running total
averaged 10,620 ms vs about 9,564 ms for Copy (about 1,056 ms / 11.0% slower),
and time to first observed vCPU execution averaged 10,623 ms vs about 9,570 ms
for Copy. That result exposed two redundant full-file fingerprint passes over
the canonical and staged 4 GiB artifacts (eight extra GiB of reads); the
optimized qualification above supersedes its performance conclusion while the
functional lifecycle observations remain valid evidence.

**Debug-run performance non-claim (historical):** the OnDemand fresh-restore
figure in the debug section below (286,528 ms) is from an unoptimized test
binary and is dominated by confined fingerprinting of the canonical and staged
4 GiB artifacts. It is retained as historical functional evidence only and is
superseded for performance discussion by the optimized release-build
qualification above.

**Explicit performance non-claims:** this qualification measures host-side
fresh restore-to-Paused, resume-to-Running, restore-to-Running total, time to
first observed host VMM CPU-tick advancement, and initial post-resume CPU-tick
advancement on a busy-loop guest. It does not measure or claim lazy-fault or
first-access guest performance, post-resume guest workload throughput or
latency, steady-state runtime performance, or production capacity. The release
timing includes the full adapter restore path (confined inspection, staging,
fingerprinting where applicable, and hypervisor restore); it does not isolate
the individual component cost. Absolute timings vary with host I/O conditions
between runs, so the comparison uses alternating-order legs within each run.

**Scope disclosure (non-claim):** The live runs exercised
`ProcessCloudHypervisorAdapter::snapshot_vm_lifecycle`,
`restore_snapshot_fresh_with_options`, `resume_vm`, `vm_info`, and `stop_vm`
with real Cloud Hypervisor v53.0 and real KVM. The guest used a busy-loop
userspace workload and no NIC. A full `chvctl -> BFF -> CP -> agent -> nwd`
stack, shared/remote storage, cross-host restore, or database migration was
not part of this qualification. The temporary ignored integration test was
removed before commit. No ADR status was changed.

## Optimized release-build qualification (2026-12-27)

The optimized evidence was collected from `/root/git/chv` at base commit
`4f8e792c294c0056c40ea1cc0bfedae743673ef2` with the OnDemand staging
fingerprint optimization applied, using the `release` test profile through
`CARGO_TARGET_DIR=/tmp/opencode/chv-1259-evidence/target`. The fresh OnDemand
path stages through `stage_confined_snapshot_with_fingerprints`; each artifact
fingerprint is computed from the already-verified staged bytes (config and
state against their validated bytes; `memory-ranges` while byte-comparing the
staged copy against the pinned source), so the pin receives the same
three-artifact canonical/staging SHA-256 records without separate post-staging
directory scans. The default Copy staging path remains unchanged and does not
compute fingerprints. One snapshot was created from the booted 4 GiB guest and
reused for four fresh restores across two alternating-order rounds (round 1
Copy then OnDemand; round 2 OnDemand then Copy), verifying pin/staging state
and cleanup after every stop. Two optimized runs were executed: the earlier
run completed at `run-opt-release.log`; the chronologically later run
(`run-opt-release-2.log`) is reported below as the primary measurement run
and its snapshot directory/artifacts were preserved. The earlier run serves as
the confirmation run.

### Optimized environment and artifacts

| Item | Value |
|------|-------|
| Host | Ubuntu 24.04.5 LTS, 32 CPUs, `/dev/kvm` present |
| Worktree / base | `/root/git/chv`, base `4f8e792c294c0056c40ea1cc0bfedae743673ef2` plus OnDemand staging fingerprint optimization |
| Build profile | `cargo test --release` (`release` profile optimized; test binary `/tmp/opencode/chv-1259-evidence/target/release/deps/qual_live_1259_tmp-3de63a7348dd8c97`, sha256 `90ce1a5774b82f740a6cb3ed67ad87ff420cbd08684486e2e29e25595d24a0df`) |
| Hypervisor binary | `/usr/local/bin/cloud-hypervisor`, `cloud-hypervisor v53.0`, sha256 `448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc` |
| Firmware | `/var/lib/chv/hypervisor-fw`, sha256 `dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624` |
| Guest disk | `/tmp/opencode/qual-1259/root-release.raw`, sparse copy of `/tmp/opencode/qual-1259/root-pristine.raw` reset before each run |
| Adapter VM config | 2 vCPUs, 4 GiB RAM, pinned firmware, one raw root disk, no NIC, cloud-init user-data starting a serial-marked busy loop |
| Snapshot directory (primary run log) | `/tmp/opencode/qual-1259/runtime-release/vms/qual-1259/snapshots/snap-1` |
| Snapshot artifacts (primary run) | `config.json` 1,327 bytes sha256 `53f8b7a9fa6915f91cf0c076758338dca6249e51939b38452076604604c88c9f`; `state.json` 65,450 bytes sha256 `b3c3e942a5be3ae9e133d6dc961fd0af0d1352c1d3c58a055a69c2a5b2741d00`; `memory-ranges` 4,294,967,296 bytes sha256 `4c1843584cf95b56df3307e7742222e9dfb849fcc77e004faa4339eb713daddb` |
| Primary run log (chronologically second; preserved snapshot artifacts) | `/tmp/opencode/qual-1259/run-opt-release-2.log`, sha256 `d901568148f2751339dc2105560518776775bd3c88e5265d7f2b99043cd5db65` |
| Confirmation run log (chronologically first) | `/tmp/opencode/qual-1259/run-opt-release.log`, sha256 `f39abeea2f3c1091fec42b76b96824237f0735534d2dd78dcdb3ed256f85bb95` |
| Temporary harness | `crates/chv-agent-runtime-ch/tests/qual_live_1259_tmp.rs`, updated for the current `VmConfig` fields, sha256 `3b1044d3c801a93fb9af82302e7e7074585ee096d4099a29dab18885f121051d`; removed after run and archived at `/tmp/opencode/qual-1259/qual_live_1259_tmp_opt.rs` with the same sha256 |
| Lab workdir | `/tmp/opencode/qual-1259` (preserved logs/artifacts; no committed dependency) |

Exact optimized release qualification command and result (primary run log):

```bash
cd /root/git/chv
set -o pipefail
rm -rf /tmp/opencode/qual-1259/runtime-release
cp --sparse=always /tmp/opencode/qual-1259/root-pristine.raw /tmp/opencode/qual-1259/root-release.raw
CARGO_TARGET_DIR=/tmp/opencode/chv-1259-evidence/target timeout -k 10 300 cargo test --release -p chv-agent-runtime-ch --test qual_live_1259_tmp -- --ignored --nocapture 2>&1 | tee /tmp/opencode/qual-1259/run-opt-release-2.log
rc=$?
if [ -f /tmp/opencode/qual-1259/runtime-release/vms/qual-1259/ch.pid ]; then
  kill -KILL "$(cat /tmp/opencode/qual-1259/runtime-release/vms/qual-1259/ch.pid)" 2>/dev/null || true
fi
printf 'RC=%s\n' "$rc" | tee -a /tmp/opencode/qual-1259/run-opt-release-2.log
exit "$rc"
```

Result lines recorded in `run-opt-release-2.log`:

```text
test qual_live_1259_ondemand_vs_copy_restore ... ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 65.72s

RC=0
```

### Observed optimized run markers (primary run)

```text
QUAL1259_START_OBSERVATION=Observed
QUAL1259_BOOT_READY
QUAL1259_SNAPSHOT_MS=2725
QUAL1259_SNAPSHOT_ENTRIES=["config.json", "memory-ranges", "state.json"]
QUAL1259_MEMORY_RANGES_BYTES=4294967296
QUAL1259_SRC_STOPPED
QUAL1259_ROUNDS=2
QUAL1259_R1_COPY_RESTORE_TO_PAUSED_MS=11495 STATE=Paused
QUAL1259_R1_COPY_PIN_EXISTS=false PIN_BYTES=0 STAGING=[]
QUAL1259_R1_COPY_RESUME_TO_RUNNING_MS=2
QUAL1259_R1_COPY_RESUMED_STATE=Running
QUAL1259_R1_COPY_RESTORE_TO_RUNNING_TOTAL_MS=11497
QUAL1259_R1_COPY_RESUME_TO_FIRST_TICK_MS=7
QUAL1259_R1_COPY_TIME_TO_FIRST_OBSERVED_VCPU_EXECUTION_MS=11502
QUAL1259_R1_COPY_CPU_TICKS_PAUSED=544 FIRST_OBSERVED=545
QUAL1259_R1_COPY_RESUMED_CPU_TICKS_BEFORE=544 AFTER=782
QUAL1259_R1_COPY_STOPPED PIN_AFTER_STOP_EXISTS=false STAGING_AFTER_STOP=[]
QUAL1259_R1_ONDEMAND_RESTORE_TO_PAUSED_MS=8255 STATE=Paused
QUAL1259_R1_ONDEMAND_PIN_EXISTS=true PIN_BYTES=987 STAGING=[".restore-staging-1990173.5"]
QUAL1259_R1_ONDEMAND_RESUME_TO_RUNNING_MS=2
QUAL1259_R1_ONDEMAND_RESUMED_STATE=Running
QUAL1259_R1_ONDEMAND_RESTORE_TO_RUNNING_TOTAL_MS=8257
QUAL1259_R1_ONDEMAND_RESUME_TO_FIRST_TICK_MS=8
QUAL1259_R1_ONDEMAND_TIME_TO_FIRST_OBSERVED_VCPU_EXECUTION_MS=8264
QUAL1259_R1_ONDEMAND_CPU_TICKS_PAUSED=2 FIRST_OBSERVED=4
QUAL1259_R1_ONDEMAND_RESUMED_CPU_TICKS_BEFORE=2 AFTER=477
QUAL1259_R1_ONDEMAND_STOPPED PIN_AFTER_STOP_EXISTS=false STAGING_AFTER_STOP=[]
QUAL1259_R2_ONDEMAND_RESTORE_TO_PAUSED_MS=8161 STATE=Paused
QUAL1259_R2_ONDEMAND_PIN_EXISTS=true PIN_BYTES=987 STAGING=[".restore-staging-1990173.9"]
QUAL1259_R2_ONDEMAND_RESUME_TO_RUNNING_MS=5
QUAL1259_R2_ONDEMAND_RESUMED_STATE=Running
QUAL1259_R2_ONDEMAND_RESTORE_TO_RUNNING_TOTAL_MS=8167
QUAL1259_R2_ONDEMAND_RESUME_TO_FIRST_TICK_MS=5
QUAL1259_R2_ONDEMAND_TIME_TO_FIRST_OBSERVED_VCPU_EXECUTION_MS=8167
QUAL1259_R2_ONDEMAND_CPU_TICKS_PAUSED=1 FIRST_OBSERVED=2
QUAL1259_R2_ONDEMAND_RESUMED_CPU_TICKS_BEFORE=1 AFTER=480
QUAL1259_R2_ONDEMAND_STOPPED PIN_AFTER_STOP_EXISTS=false STAGING_AFTER_STOP=[]
QUAL1259_R2_COPY_RESTORE_TO_PAUSED_MS=13484 STATE=Paused
QUAL1259_R2_COPY_PIN_EXISTS=false PIN_BYTES=0 STAGING=[]
QUAL1259_R2_COPY_RESUME_TO_RUNNING_MS=5
QUAL1259_R2_COPY_RESUMED_STATE=Running
QUAL1259_R2_COPY_RESTORE_TO_RUNNING_TOTAL_MS=13490
QUAL1259_R2_COPY_RESUME_TO_FIRST_TICK_MS=5
QUAL1259_R2_COPY_TIME_TO_FIRST_OBSERVED_VCPU_EXECUTION_MS=13490
QUAL1259_R2_COPY_CPU_TICKS_PAUSED=715 FIRST_OBSERVED=716
QUAL1259_R2_COPY_RESUMED_CPU_TICKS_BEFORE=715 AFTER=965
QUAL1259_R2_COPY_STOPPED PIN_AFTER_STOP_EXISTS=false STAGING_AFTER_STOP=[]
QUAL1259_DONE
```

### Optimized measurements (primary run)

| Mode / round | Restore to Paused (ms) | Resume to Running (ms) | Restore to Running total (ms) | Resume to first tick (ms) | Time to first observed vCPU execution (ms) | CPU ticks paused -> first; paused -> after 2s |
|--------------|------------------------|------------------------|-------------------------------|---------------------------|--------------------------------------------|-----------------------------------------------|
| Copy, round 1 (Copy then OnDemand) | 11,495 | 2 | 11,497 | 7 | 11,502 | 544 -> 545; 544 -> 782 |
| OnDemand, round 1 (Copy then OnDemand) | 8,255 | 2 | 8,257 | 8 | 8,264 | 2 -> 4; 2 -> 477 |
| OnDemand, round 2 (OnDemand then Copy) | 8,161 | 5 | 8,167 | 5 | 8,167 | 1 -> 2; 1 -> 480 |
| Copy, round 2 (OnDemand then Copy) | 13,484 | 5 | 13,490 | 5 | 13,490 | 715 -> 716; 715 -> 965 |
| **Copy average** | **12,489.5** | **3.5** | **12,493.5** | **6** | **12,496** | — |
| **OnDemand average** | **8,208** | **3.5** | **8,212** | **6.5** | **8,215.5** | — |

Averages are arithmetic means of the two displayed per-round marker values for
each mode (n=2 per mode). Displayed markers truncate each duration to integer
milliseconds, so a displayed total can differ by 1 ms from adding displayed
components.

### Optimized confirmation run (chronologically first)

The confirmation run is `/tmp/opencode/qual-1259/run-opt-release.log`, executed
before the primary run from a fresh runtime directory and reset guest disk.
Round 1 (Copy then OnDemand): restore-to-Running total 14,802 ms vs 8,406 ms.
Round 2 (OnDemand then Copy): 8,182 ms vs 12,564 ms. Averages: Copy 13,683 ms,
OnDemand 8,294 ms (about 5,389 ms / 39.4% lower for OnDemand). Time to first
observed vCPU execution averaged 13,692 ms for Copy vs 8,298 ms for OnDemand.
Both runs passed all functional lifecycle, pin/staging, resume, CPU-tick, and
stop-cleanup checks.

### Optimized findings and non-claims

- **OnDemand is measurably faster on the compared fresh restore metrics:**
  OnDemand restore-to-Running total was lower than Copy in both alternating
  rounds of both runs, and averaged 34.3% lower in the primary run and 39.4%
  lower in the confirmation run. The compared metrics remain host-side fresh
  restore-to-Running total and time to first observed vCPU execution.
- **Private staging and guard invariants preserved:** every leg used a fresh
  private `.restore-staging-*` directory; Copy left no pin/staging after
  restore, OnDemand retained the 987-byte durable pin and its staged directory
  at `Paused`, and stop removed both. Automated unit/integration tests verify
  that the durable pin's canonical and staging fingerprints match the
  canonical snapshot and retained staging directories, and that tamper/restart
  validation and typed snapshot-delete refusal still fail closed; the live
  harness validated pin/staging presence and stop cleanup. No snapshot deletion
  guard, fail-closed restart validation, staging permission, or cleanup
  behavior was relaxed by the fingerprint-during-staging change.
- **Restored vCPU execution confirmed in every leg:** host VMM CPU ticks
  advanced in all eight legs across both runs (for example primary-run Copy
  round 1 from 544 to 782 and OnDemand round 2 from 1 to 480 over the
  2-second post-first-tick observation). These tick counts are liveness
  evidence, not a throughput metric.
- **No broader performance claims:** lazy-fault/first-access guest
  performance, post-resume guest workload throughput/latency, steady-state
  performance, production capacity, shared/remote storage, cross-host restore,
  and the full control-plane/data-plane stack were not measured and are not
  claimed. Absolute timings varied with host I/O conditions across runs; only
  the within-run alternating-order comparisons support the faster-OnDemand
  conclusion.

## Pre-optimization release-build qualification (historical baseline)

Release evidence was collected in worktree `/tmp/opencode/chv-1259-evidence`
at base commit `a6a260a2591d0495e6257fad32e34442ca3ea5cf` (`origin/main`) using
the `release` test profile (optimized). One snapshot was created from the
booted 4 GiB guest and reused for four fresh restores across two rounds with
alternating mode order: round 1 Copy then OnDemand, round 2 OnDemand then Copy.
Each leg performed a fresh restore into a newly spawned Cloud Hypervisor process
after the previous leg's stop, and verified pin/staging cleanup after every
stop. Alternating order controls for ordering and page-cache effects.

### Release environment and artifacts

| Item | Value |
|------|-------|
| Host | Ubuntu 24.04.5 LTS, 32 CPUs, `/dev/kvm` present |
| Worktree / base | `/tmp/opencode/chv-1259-evidence`, `a6a260a2591d0495e6257fad32e34442ca3ea5cf` |
| Build profile | `cargo test --release` (`release` profile optimized; test binary `target/release/deps/qual_live_1259_tmp-a2691e4a18d0a5de`) |
| Hypervisor binary | `/usr/local/bin/cloud-hypervisor`, `cloud-hypervisor v53.0`, sha256 `448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc` |
| Firmware | `/var/lib/chv/hypervisor-fw`, sha256 `dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624` |
| Guest disk | `/tmp/opencode/qual-1259/root-release.raw`, sparse copy of `/tmp/opencode/qual-1259/root-pristine.raw` (initial sha256 `6e55839182a45da58dd41ac1fd84ee16d9b961b60a8907640e66575b9ec1d584`) before the run |
| Adapter VM config | 2 vCPUs, 4 GiB RAM, pinned firmware, one raw root disk, no NIC, cloud-init user-data starting a serial-marked busy loop |
| Snapshot directory | `/tmp/opencode/qual-1259/runtime-release/vms/qual-1259/snapshots/snap-1` |
| Snapshot artifacts | `config.json` 1,327 bytes sha256 `53f8b7a9fa6915f91cf0c076758338dca6249e51939b38452076604604c88c9f`; `state.json` 66,311 bytes sha256 `b502e2b8352ec00faf0689e2fd68e79173aa8a6db5d2dc0cf659a08604ec1955`; `memory-ranges` 4,294,967,296 bytes sha256 `b793fb6659066adafd71387f49e43a1d9491f83183d845c0f840761784c88f0b` |
| Run log | `/tmp/opencode/qual-1259/run-release.log`, sha256 `c680518e0cd2bb5f63d29080a004f1d80c3d9534edb39577a45d77e3fbf08ce8` |
| Temporary harness | `crates/chv-agent-runtime-ch/tests/qual_live_1259_tmp.rs`, sha256 `fbb6bff9dbdb5af2a71628e2f691a827cfd9dd7095862ca706a81a31645b7bee`; removed after run and archived at `/tmp/opencode/qual-1259/qual_live_1259_tmp.rs` with the same sha256 |
| Lab workdir | `/tmp/opencode/qual-1259` (preserved logs/artifacts; no committed dependency) |

Exact release qualification command and result:

```bash
cd /tmp/opencode/chv-1259-evidence
set -o pipefail
rm -rf /tmp/opencode/qual-1259/runtime-release
cp --sparse=always /tmp/opencode/qual-1259/root-pristine.raw /tmp/opencode/qual-1259/root-release.raw
timeout -k 10 300 cargo test --release -p chv-agent-runtime-ch --test qual_live_1259_tmp -- --ignored --nocapture 2>&1 | tee /tmp/opencode/qual-1259/run-release.log
rc=$?
if [ -f /tmp/opencode/qual-1259/runtime-release/vms/qual-1259/ch.pid ]; then
  kill -KILL "$(cat /tmp/opencode/qual-1259/runtime-release/vms/qual-1259/ch.pid)" 2>/dev/null || true
fi
printf 'RC=%s\n' "$rc" | tee -a /tmp/opencode/qual-1259/run-release.log
exit "$rc"
```

Result lines recorded in `run-release.log`:

```text
test qual_live_1259_ondemand_vs_copy_restore ... ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 63.23s

RC=0
```

The `timeout -k 10 300` wrapper was a safety guard only; the test completed in
63.23s and did not time out. The conditional `kill -KILL` was a post-run
cleanup guard; it had no effect on the logged measurements.

### Observed release run markers

```text
QUAL1259_START_OBSERVATION=Observed
QUAL1259_BOOT_READY
QUAL1259_SNAPSHOT_MS=2531
QUAL1259_SNAPSHOT_ENTRIES=["config.json", "memory-ranges", "state.json"]
QUAL1259_MEMORY_RANGES_BYTES=4294967296
QUAL1259_SRC_STOPPED
QUAL1259_ROUNDS=2
QUAL1259_R1_COPY_RESTORE_TO_PAUSED_MS=9278 STATE=Paused
QUAL1259_R1_COPY_PIN_EXISTS=false PIN_BYTES=0 STAGING=[]
QUAL1259_R1_COPY_RESUME_TO_RUNNING_MS=2
QUAL1259_R1_COPY_RESUMED_STATE=Running
QUAL1259_R1_COPY_RESTORE_TO_RUNNING_TOTAL_MS=9281
QUAL1259_R1_COPY_RESUME_TO_FIRST_TICK_MS=8
QUAL1259_R1_COPY_TIME_TO_FIRST_OBSERVED_VCPU_EXECUTION_MS=9287
QUAL1259_R1_COPY_CPU_TICKS_PAUSED=395 FIRST_OBSERVED=396
QUAL1259_R1_COPY_RESUMED_CPU_TICKS_BEFORE=395 AFTER=631
QUAL1259_R1_COPY_STOPPED PIN_AFTER_STOP_EXISTS=false STAGING_AFTER_STOP=[]
QUAL1259_R1_ONDEMAND_RESTORE_TO_PAUSED_MS=10547 STATE=Paused
QUAL1259_R1_ONDEMAND_PIN_EXISTS=true PIN_BYTES=986 STAGING=[".restore-staging-448374.5"]
QUAL1259_R1_ONDEMAND_RESUME_TO_RUNNING_MS=2
QUAL1259_R1_ONDEMAND_RESUMED_STATE=Running
QUAL1259_R1_ONDEMAND_RESTORE_TO_RUNNING_TOTAL_MS=10549
QUAL1259_R1_ONDEMAND_RESUME_TO_FIRST_TICK_MS=2
QUAL1259_R1_ONDEMAND_TIME_TO_FIRST_OBSERVED_VCPU_EXECUTION_MS=10549
QUAL1259_R1_ONDEMAND_CPU_TICKS_PAUSED=1 FIRST_OBSERVED=2
QUAL1259_R1_ONDEMAND_RESUMED_CPU_TICKS_BEFORE=1 AFTER=474
QUAL1259_R1_ONDEMAND_STOPPED PIN_AFTER_STOP_EXISTS=false STAGING_AFTER_STOP=[]
QUAL1259_R2_ONDEMAND_RESTORE_TO_PAUSED_MS=10689 STATE=Paused
QUAL1259_R2_ONDEMAND_PIN_EXISTS=true PIN_BYTES=986 STAGING=[".restore-staging-448374.9"]
QUAL1259_R2_ONDEMAND_RESUME_TO_RUNNING_MS=1
QUAL1259_R2_ONDEMAND_RESUMED_STATE=Running
QUAL1259_R2_ONDEMAND_RESTORE_TO_RUNNING_TOTAL_MS=10691
QUAL1259_R2_ONDEMAND_RESUME_TO_FIRST_TICK_MS=8
QUAL1259_R2_ONDEMAND_TIME_TO_FIRST_OBSERVED_VCPU_EXECUTION_MS=10697
QUAL1259_R2_ONDEMAND_CPU_TICKS_PAUSED=1 FIRST_OBSERVED=3
QUAL1259_R2_ONDEMAND_RESUMED_CPU_TICKS_BEFORE=1 AFTER=508
QUAL1259_R2_ONDEMAND_STOPPED PIN_AFTER_STOP_EXISTS=false STAGING_AFTER_STOP=[]
QUAL1259_R2_COPY_RESTORE_TO_PAUSED_MS=9844 STATE=Paused
QUAL1259_R2_COPY_PIN_EXISTS=false PIN_BYTES=0 STAGING=[]
QUAL1259_R2_COPY_RESUME_TO_RUNNING_MS=1
QUAL1259_R2_COPY_RESUMED_STATE=Running
QUAL1259_R2_COPY_RESTORE_TO_RUNNING_TOTAL_MS=9846
QUAL1259_R2_COPY_RESUME_TO_FIRST_TICK_MS=8
QUAL1259_R2_COPY_TIME_TO_FIRST_OBSERVED_VCPU_EXECUTION_MS=9852
QUAL1259_R2_COPY_CPU_TICKS_PAUSED=413 FIRST_OBSERVED=414
QUAL1259_R2_COPY_RESUMED_CPU_TICKS_BEFORE=413 AFTER=657
QUAL1259_R2_COPY_STOPPED PIN_AFTER_STOP_EXISTS=false STAGING_AFTER_STOP=[]
QUAL1259_DONE
```

### Compared metric definitions

- `RESTORE_TO_PAUSED_MS`: wall time of the
  `restore_snapshot_fresh_with_options` call, from immediately before the call
  until it returns with the fresh VM left in `Paused`; the subsequent
  `vm_info` `STATE=Paused` check occurs after this timer stops.
- `RESUME_TO_RUNNING_MS`: wall time from immediately before the `resume_vm`
  call through the subsequent `vm_info` response proving `Running` (resume
  call plus one state probe).
- `RESTORE_TO_RUNNING_TOTAL_MS`: full-precision sum of
  `restore_to_paused + resume_to_running`; this is the compared fresh
  restore-to-Running metric. Like the first-observed-execution total below, it
  excludes the harness's pin/staging inspection and logging between restore
  returning `Paused` and initiating resume. Displayed markers truncate each
  duration to integer milliseconds, so a displayed total can differ by 1 ms
  from adding displayed components.
- `RESUME_TO_FIRST_TICK_MS`: wall time from immediately before the `resume_vm`
  call until the first sample (5 ms polling) showing the restored VMM process
  CPU ticks (`utime + stime` from `/proc/<pid>/stat` for `ch.pid`) above the
  `Paused` baseline. Kernel CPU-accounting granularity is 10 ms, so this
  detection time is resolution-limited and includes the resume call and
  `Running` probe.
- `TIME_TO_FIRST_OBSERVED_VCPU_EXECUTION_MS`: full-precision sum of
  `restore_to_paused + resume_to_first_tick`; this is the compared time to
  first observed vCPU execution from initiation of the fresh restore call,
  excluding the test's pin/staging inspection between `Paused` and resume. It
  is operational host VMM CPU-tick advancement evidence, not a guest
  instruction trace.
- `CPU_TICKS_PAUSED` / `FIRST_OBSERVED` / `RESUMED_CPU_TICKS_BEFORE` /
  `AFTER`: host VMM process `utime + stime` ticks at the `Paused` baseline,
  first observed advance after resume, and 2 seconds after that first observed
  advance, respectively.

### Release measurements

| Mode / round | Restore to Paused (ms) | Resume to Running (ms) | Restore to Running total (ms) | Resume to first tick (ms) | Time to first observed vCPU execution (ms) | CPU ticks paused -> first; paused -> after 2s |
|--------------|------------------------|------------------------|-------------------------------|---------------------------|--------------------------------------------|-----------------------------------------------|
| Copy, round 1 (Copy then OnDemand) | 9,278 | 2 | 9,281 | 8 | 9,287 | 395 -> 396; 395 -> 631 |
| OnDemand, round 1 (Copy then OnDemand) | 10,547 | 2 | 10,549 | 2 | 10,549 | 1 -> 2; 1 -> 474 |
| OnDemand, round 2 (OnDemand then Copy) | 10,689 | 1 | 10,691 | 8 | 10,697 | 1 -> 3; 1 -> 508 |
| Copy, round 2 (OnDemand then Copy) | 9,844 | 1 | 9,846 | 8 | 9,852 | 413 -> 414; 413 -> 657 |
| **Copy average** | **9,561** | **1.5** | **9,563.5** | **8** | **9,569.5** | — |
| **OnDemand average** | **10,618** | **1.5** | **10,620** | **5** | **10,623** | — |

Averages are arithmetic means of the two displayed per-round marker values for
each mode (n=2 per mode). They are descriptive run summaries; no variance,
confidence interval, or statistical-significance claim is made.

### Release findings and non-claims

- **No OnDemand speedup observed:** OnDemand fresh restore-to-Running total was
  slower than Copy in both alternating-order rounds: +1,268 ms in round 1 and
  +845 ms in round 2. Averaging the two rounds, OnDemand was about 1,056.5 ms
  (11.0%) higher for restore-to-Running total and about 1,053.5 ms (11.0%)
  higher for time to first observed vCPU execution. The release evidence
  therefore makes no claim that OnDemand fresh restore is measurably faster
  than Copy on this host; in this qualification it was measurably slower.
- **Resume is not the comparison:** the resume-to-Running measurement
  (`resume_vm` call plus `vm_info` probe confirming `Running`) was 1-2 ms in
  both modes. That tiny duration is reported separately but is not described as
  a speedup; the compared metrics are restore-to-Running total and time to first
  observed vCPU execution.
- **Restored vCPU execution confirmed in every leg:** host VMM CPU ticks
  advanced in all four post-resume observations (for example Copy round 1 from
  395 to 631 and OnDemand round 2 from 1 to 508 over the 2-second post-first-tick
  observation), confirming the restored vCPU executed. These tick counts are
  liveness evidence, not a throughput metric.
- **Snapshot bound and restore-option behavior:** the 4 GiB snapshot
  (`config.json`, `state.json`, `memory-ranges` = 4,294,967,296 bytes) was
  accepted by the bounded confined inspection path. Copy legs restored with
  explicit `RestoreOptions { prefault: Some(false), memory_restore_mode:
  Some(Copy) }` and left no durable pin or staging directory. OnDemand legs
  restored with explicit `RestoreOptions { prefault: Some(false),
  memory_restore_mode: Some(OnDemand) }`, retained `ondemand-restore-pin.json`
  (986 bytes) and one confined `.restore-staging-*` directory at `Paused`, and
  removed both on `stop_vm` in every round. Pin/staging presence after resume
  was not separately sampled before stop.
- **Explicit non-claims:** lazy-fault/first-access guest performance,
  post-resume guest workload throughput/latency, steady-state performance, and
  production capacity were not measured and are not claimed. The full control
  plane/data plane stack, shared/remote storage, and cross-host restore were
  not exercised.

## Debug-build qualification (historical evidence)

> Historical debug-build functional evidence. The release-build measurement
> above supersedes its performance figure; the functional lifecycle
> observations remain valid evidence for the same pinned hypervisor.

### Environment and artifacts

| Item | Value |
|------|-------|
| Host | Ubuntu 24.04.5 LTS, 32 CPUs, `/dev/kvm` present |
| Hypervisor binary | `/usr/local/bin/cloud-hypervisor` |
| Hypervisor version | `cloud-hypervisor v53.0` |
| Hypervisor sha256 | `448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc` |
| Firmware | `/var/lib/chv/hypervisor-fw`, sha256 `dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624` |
| Guest disk (pristine raw source) | `/tmp/opencode/qual-1259/root-pristine.raw`, sha256 `6e55839182a45da58dd41ac1fd84ee16d9b961b60a8907640e66575b9ec1d584`; reset between legs |
| Adapter VM config | 2 vCPUs, 4 GiB RAM, pinned firmware, one raw root disk, no NIC, cloud-init user-data starting a serial-marked busy loop |
| Run log | `/tmp/opencode/qual-1259/run14.log`, sha256 `c9048d2a36beb3680a3a72d045231f0d86e57a165765f053a5f92192e6a0d14e` |
| Temporary harness | `crates/chv-agent-runtime-ch/tests/qual_live_1259_tmp.rs`, sha256 `e8a1f5a51e82510058ab0a92a233d900078678643072fd9582a037934ab87596`, removed after run |
| Lab workdir | `/tmp/opencode/qual-1259` (preserved logs/artifacts; no committed dependency) |

Exact command and result:

```bash
cd /tmp/opencode/chv-1259
cp --sparse=always /tmp/opencode/qual-1259/root-pristine.raw /tmp/opencode/qual-1259/root.raw
rm -rf /tmp/opencode/qual-1259/runtime2
cargo test -p chv-agent-runtime-ch --test qual_live_1259_tmp -- --ignored --nocapture
# test qual_live_1259_ondemand_vs_copy_restore ... ok
# test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 318.34s
```

### Observed run markers

```text
QUAL1259_BOOT_READY
QUAL1259_SNAPSHOT_MS=2679
QUAL1259_SNAPSHOT_ENTRIES=["config.json", "memory-ranges", "state.json"]
QUAL1259_MEMORY_RANGES_BYTES=4294967296
QUAL1259_SRC_STOPPED
QUAL1259_COPY_RESTORE_MS=10030 STATE=Paused
QUAL1259_COPY_RESUME_MS=1
QUAL1259_COPY_RESUMED_STATE=Running
QUAL1259_COPY_RESUMED_CPU_TICKS_BEFORE=427 AFTER=668
QUAL1259_COPY_STOPPED
QUAL1259_ONDEMAND_RESTORE_MS=286528 STATE=Paused
QUAL1259_ONDEMAND_PIN_EXISTS=true PIN_BYTES=972 STAGING=[".restore-staging-304608.5"]
QUAL1259_ONDEMAND_RESUME_MS=1
QUAL1259_ONDEMAND_RESUMED_STATE=Running
QUAL1259_ONDEMAND_RESUMED_CPU_TICKS_BEFORE=2 AFTER=555
QUAL1259_ONDEMAND_STOPPED PIN_AFTER_STOP_EXISTS=false STAGING_AFTER_STOP=[]
QUAL1259_DONE
```

### Restore-option behavior qualified

- **Snapshot artifact bound:** the CH v53 snapshot contained
  `config.json`, `memory-ranges`, and `state.json`; `memory-ranges` was exactly
  4 GiB, matching the 4 GiB configured guest memory. Because the snapshot
  directory was accepted by the confined inspection path, this exercised the
  config-derived bound (instead of the former fixed 256 MiB metadata cap) on a
  real snapshot.
- **Copy leg:** fresh restore with explicit
  `RestoreOptions { prefault: Some(false), memory_restore_mode: Some(Copy) }`
  produced `Paused`, resumed to `Running`, and the restored CH process CPU
  ticks advanced from 427 to 668 over a 2-second observation, confirming the
  restored vCPU executed.
- **OnDemand leg:** fresh restore with explicit
  `RestoreOptions { prefault: Some(false), memory_restore_mode: Some(OnDemand) }`
  produced `Paused`; `ondemand-restore-pin.json` existed (972 bytes) and the
  confined `.restore-staging-*` directory remained present while the restored
  VM held the snapshot. Resume reached `Running`, CPU ticks advanced from 2 to
  555, and `stop_vm` removed both the pin file and the staging directory.
