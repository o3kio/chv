# Issue #1259: restore options and OnDemand guard live qualification

**Date:** 2026-12-26
**Verdict:** Qualification passed for the pinned Cloud Hypervisor v53.0
`ProcessCloudHypervisorAdapter` snapshot/restore path on a 4 GiB guest. A
`memory-ranges` artifact of 4,294,967,296 bytes was snapshotted and accepted by
the bounded restore inspection. A fresh `Copy` restore reached `Paused` in
10,030 ms and resumed to `Running` in 1 ms with restored vCPU execution
confirmed by CH process CPU-tick advancement. A fresh `OnDemand` restore
reached `Paused` with a durable restore pin and confined staging directory
present, resumed to `Running` in 1 ms with vCPU execution confirmed, and
released both the pin and staging directory on stop.

**Performance non-claim:** the OnDemand fresh-restore figure below (286,528 ms)
is from a debug (unoptimized) test binary and is dominated by confined
fingerprinting of the canonical and staged 4 GiB artifacts. It is not a
production or release-build performance measurement, and this run makes no
claim that OnDemand fresh restore is faster than Copy on this host. The
OnDemand guard's lifecycle behavior (pin/staging created, restored guest
runnable, pin/staging removed on stop) is the live claim.

**Scope disclosure (non-claim):** The live run exercised
`ProcessCloudHypervisorAdapter::snapshot_vm_lifecycle`,
`restore_snapshot_fresh_with_options`, `resume_vm`, `vm_info`, and `stop_vm`
with real Cloud Hypervisor v53.0 and real KVM. The guest used a busy-loop
userspace workload and no NIC. A full `chvctl -> BFF -> CP -> agent -> nwd`
stack, shared/remote storage, cross-host restore, or database migration was
not part of this qualification. The temporary ignored integration test was
removed before commit.

## Environment and artifacts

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
