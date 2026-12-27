# Issue #1258: pinned Cloud Hypervisor v53.0 per-disk token-bucket QoS live `fio` qualification

**Date:** 2026-12-27
**Verdict:** Qualification passed for the live guest `fio` ±10% acceptance
criterion. Two fresh runs through `ProcessCloudHypervisorAdapter` on pinned
Cloud Hypervisor v53.0 measured configured per-disk bandwidth and IOPS caps
within ±10% of their targets while uncapped control disks in the same VM
exceeded the caps by more than an order of magnitude.

**Scope disclosure (non-claim):** The live runs exercised
`ProcessCloudHypervisorAdapter::create_vm` / `start_vm` / `stop_vm` with real
Cloud Hypervisor v53.0 and `/dev/kvm`, loading raw disks through the production
adapter/config path. The persisted `vm-config.json` and real CH `vm.info` were
asserted to carry the exact `rate_limiter_config` token buckets before and
during the run. No public API, frontend, CLI, or node-to-agent create path was
driven live. Restore and migration preservation are implementation/unit-test
supported from the merged #1258 change, not re-qualified live here. No
production code was modified for this qualification; the temporary ignored
integration test was removed after the runs.

## Environment and artifacts

| Item | Value |
|------|-------|
| Host | Ubuntu 24.04.5 LTS, 32 CPUs, `/dev/kvm` present |
| Host kernel | `Linux dev 6.8.0-155-generic #155-Ubuntu SMP PREEMPT_DYNAMIC Wed Dec 2 12:32:28 UTC 2026 x86_64` |
| Hypervisor binary | `/usr/local/bin/cloud-hypervisor` |
| Hypervisor version | `cloud-hypervisor v53.0` (`Migration Protocol Versions: 0`) |
| Hypervisor sha256 | `448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc` |
| Firmware | `/var/lib/chv/hypervisor-fw`, sha256 `dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624` |
| Guest image source | `/tmp/opencode/qual-1251/root.qcow2`, sha256 `916a18848a08c74f355cd191907e8e150a2cc017909306397edaed7845c4191c` |
| Guest qualification image | fresh copy per run from `/tmp/opencode/qual-1258/root-fio-base.qcow2`, sha256 `b1ef56fea6f5f7278acc128581cb9c6800aedd208742e3adb6ad110ce6255a84`; source image untouched |
| Guest fio bundle | host `fio-3.36` plus loader/library closure added as `/opt/qual-fio` (tar sha256 `2a42e9aec7694ad47c20d167006706a75dd695a87dcac216b1fbeb85231638eb`); guest invokes `/opt/qual-fio/fio-run` and reports `fio-3.36` |
| Guest OS / kernel | Ubuntu 24.04.5 LTS / `6.8.0-147-generic`; guest `nproc=2` |
| VM config | 2 vCPUs, 2 GiB RAM, pinned firmware, serial `Socket` / console `Off`, no NIC; 2 queues (`queue_size=128`) on each disk |
| Data disks | fresh 1 GiB raw `data-bw.raw`, `data-iops.raw`, `data-ctrl.raw` per run (`fallocate -l 1G`) |
| Result disk | 16 MiB raw `result.raw` (`vol-result`, no QoS), used only to return guest measurements |
| Lab workdir | `/tmp/opencode/qual-1258` (preserved artifacts; no committed dependency) |
| Live test source tree | `/tmp/opencode/chv-1258-qual` at commit `fb866da9a13932319625e00c83fceee6646ff25b` (`origin/main`); shared Cargo target dir `/tmp/opencode/chv-1258/target` |

### Exact token-bucket configuration

`vm-config.json` was byte-identical across both runs (sha256
`e9f92c8ad3c2899c1a8075d5985e015f38c7acea3a93b7e8bd22fda8018b08ad`).
Its disk entries carried:

```json
{"id":"vol-bw","image_type":"Raw","num_queues":2,"path":".../data-bw.raw",
 "rate_limiter_config":{"bandwidth":{"refill_time":1000,"size":33554432}},
 "serial":"chvqual1258bw000001"}
{"id":"vol-iops","image_type":"Raw","num_queues":2,"path":".../data-iops.raw",
 "rate_limiter_config":{"ops":{"refill_time":1000,"size":1000}},
 "serial":"chvqual1258iops0001"}
{"id":"vol-ctrl","image_type":"Raw","num_queues":2,"path":".../data-ctrl.raw",
 "serial":"chvqual1258ctrl0001"}
```

`vol-root`, `vol-ctrl`, and `vol-result` had no `rate_limiter_config` key.
Real CH `GET /api/v1/vm.info` reported `state=Running` and the effective token
buckets:

```json
{"id":"vol-bw",   "rate_limiter_config":{"bandwidth":{"size":33554432,"one_time_burst":null,"refill_time":1000},"ops":null}}
{"id":"vol-iops", "rate_limiter_config":{"bandwidth":null,"ops":{"size":1000,"one_time_burst":null,"refill_time":1000}}}
{"id":"vol-ctrl", "rate_limiter_config": omitted}
```

### Guest workloads and measurement path

The guest discovered `/dev/vdb` (bandwidth), `/dev/vdc` (IOPS), `/dev/vdd`
(control), and `/dev/vde` (result) by matching `/sys/block/vd*/serial`. All
`fio` jobs used `direct=1`, `numjobs=1`, `ioengine=psync`, `iodepth=1`, and
`group_reporting`, and ran sequentially in the same VM:

| Label | Disk | Command shape | Target |
|-------|------|---------------|--------|
| `ctrl_bw` | control | `--rw=write --bs=1m --size=512m` | uncapped reference |
| `ctrl_iops` | control | `--rw=randwrite --bs=4k --size=32m --time_based --runtime=5` | uncapped reference |
| `qos_bw` | bandwidth-capped | `--rw=write --bs=1m --size=1024m --time_based --runtime=24` | 32 MiB/s (`33,554,432` B/s) |
| `qos_iops` | IOPS-capped | `--rw=randwrite --bs=4k --size=64m --time_based --runtime=24` | 1000 IOPS |

The guest appended `QUAL1258_*` result markers to `/tmp/qual-result.txt` and
published them to the dedicated result block device with `sync` and
`dd ... conv=fsync,sync` after each workload. The host test waited for
`QUAL1258_DONE` on the raw result file, required `RC=0` for every job,
required each control measurement to exceed 2× its cap target, and required
both capped measurements to fall inside the ±10% band before copying artifacts
and stopping the VM.

**Harness and command:** The temporary ignored integration test
`crates/chv-agent-runtime-ch/tests/qual_live_1258_tmp.rs` was compiled and run
from `/tmp/opencode/chv-1258-qual` (commit
`fb866da9a13932319625e00c83fceee6646ff25b`) with:

```bash
cd /tmp/opencode/chv-1258-qual
CARGO_TARGET_DIR=/tmp/opencode/chv-1258/target \
  cargo test -p chv-agent-runtime-ch --test qual_live_1258_tmp -- --ignored --nocapture
```

The test file was removed after the runs and was not archived separately; no
production source file was modified. The shared target directory retained the
compiled artifacts under `/tmp/opencode/chv-1258/target`.

**Console-capture disclosure:** The guest measurement script wrote only to
`/tmp/qual-result.txt` and the dedicated result disk; it did not print
workload markers or results to `ttyS0`. Each run's console log therefore
contains only boot/login output (~62 KB) and was not the measurement channel.
The exact guest result blocks below were read from the dedicated result disk;
console logs are preserved alongside the run artifacts.

## Results

Both runs used a fresh root image copy, fresh preallocated data disks, and a
fresh runtime directory.

| Run | Workload | Target | Measured | Deviation | Unconstrained control |
|-----|----------|--------|----------|-----------|-----------------------|
| 1 | bandwidth | 32 MiB/s (`33,554,432` B/s) | 33.217 MiB/s (`34,830,474` B/s), 24.054 s | +3.80% | 1096.36 MiB/s (`1,149,616,513` B/s), 34.3× target |
| 1 | IOPS | 1000 | 961.864 IOPS, 24.072 s | -3.81% | 13,952.010 IOPS, 14.0× target |
| 2 | bandwidth | 32 MiB/s (`33,554,432` B/s) | 33.229 MiB/s (`34,843,374` B/s), 24.015 s | +3.84% | 1261.08 MiB/s (`1,322,342,147` B/s), 39.4× target |
| 2 | IOPS | 1000 | 960.900 IOPS, 24.041 s | -3.91% | 12,168.966 IOPS, 12.2× target |

### Run 1 exact guest result block

Artifact `/tmp/opencode/qual-1258/run1-results-active.txt`, sha256
`8963fcbe7b15db61582c84151509d7853971cd7ed14f1299b638826d57fb7b78`:

```text
QUAL1258_START
QUAL1258_FIO_VERSION=fio-3.36
QUAL1258_KERNEL=6.8.0-147-generic
QUAL1258_NPROC=2
QUAL1258_DEVICES bw=/dev/vdb iops=/dev/vdc ctrl=/dev/vdd result=/dev/vde
QUAL1258_ctrl_bw_BEGIN
QUAL1258_ctrl_bw_RC=0
QUAL1258_ctrl_bw_BW_BYTES=1149616513
QUAL1258_ctrl_bw_BW_KIB=1122672
QUAL1258_ctrl_bw_IOPS=1096.359743
QUAL1258_ctrl_bw_RUNTIME_MS=467
QUAL1258_ctrl_bw_IO_BYTES=536870912
QUAL1258_ctrl_bw_END
QUAL1258_ctrl_iops_BEGIN
QUAL1258_ctrl_iops_RC=0
QUAL1258_ctrl_iops_BW_BYTES=57147431
QUAL1258_ctrl_iops_BW_KIB=55808
QUAL1258_ctrl_iops_IOPS=13952.009598
QUAL1258_ctrl_iops_RUNTIME_MS=5001
QUAL1258_ctrl_iops_IO_BYTES=285794304
QUAL1258_ctrl_iops_END
QUAL1258_qos_bw_BEGIN
QUAL1258_qos_bw_RC=0
QUAL1258_qos_bw_BW_BYTES=34830474
QUAL1258_qos_bw_BW_KIB=34014
QUAL1258_qos_bw_IOPS=33.216929
QUAL1258_qos_bw_RUNTIME_MS=24054
QUAL1258_qos_bw_IO_BYTES=837812224
QUAL1258_qos_bw_END
QUAL1258_qos_iops_BEGIN
QUAL1258_qos_iops_RC=0
QUAL1258_qos_iops_BW_BYTES=3939796
QUAL1258_qos_iops_BW_KIB=3847
QUAL1258_qos_iops_IOPS=961.864407
QUAL1258_qos_iops_RUNTIME_MS=24072
QUAL1258_qos_iops_IO_BYTES=94838784
QUAL1258_qos_iops_END
QUAL1258_DONE
```

Run 1 test log (`run1-test-run.log`, sha256
`694967b23bfbd52c64930a1eec14e18bae0ea71dfceb48e934a83a14ad1d42fa`)
ended `test qual_live_1258_disk_qos_fio ... ok` in 71.93 s.

### Run 2 exact guest result block

Artifact `/tmp/opencode/qual-1258/run2-results-active.txt`, sha256
`cd328a1453ebe538b3c8dd9ff417173756358a4b9bc16ed4b92eff3f3552d537`:

```text
QUAL1258_START
QUAL1258_FIO_VERSION=fio-3.36
QUAL1258_KERNEL=6.8.0-147-generic
QUAL1258_NPROC=2
QUAL1258_DEVICES bw=/dev/vdb iops=/dev/vdc ctrl=/dev/vdd result=/dev/vde
QUAL1258_ctrl_bw_BEGIN
QUAL1258_ctrl_bw_RC=0
QUAL1258_ctrl_bw_BW_BYTES=1322342147
QUAL1258_ctrl_bw_BW_KIB=1291349
QUAL1258_ctrl_bw_IOPS=1261.083744
QUAL1258_ctrl_bw_RUNTIME_MS=406
QUAL1258_ctrl_bw_IO_BYTES=536870912
QUAL1258_ctrl_bw_END
QUAL1258_ctrl_iops_BEGIN
QUAL1258_ctrl_iops_RC=0
QUAL1258_ctrl_iops_BW_BYTES=49844085
QUAL1258_ctrl_iops_BW_KIB=48675
QUAL1258_ctrl_iops_IOPS=12168.966207
QUAL1258_ctrl_iops_RUNTIME_MS=5001
QUAL1258_ctrl_iops_IO_BYTES=249270272
QUAL1258_ctrl_iops_END
QUAL1258_qos_bw_BEGIN
QUAL1258_qos_bw_RC=0
QUAL1258_qos_bw_BW_BYTES=34843374
QUAL1258_qos_bw_BW_KIB=34026
QUAL1258_qos_bw_IOPS=33.229232
QUAL1258_qos_bw_RUNTIME_MS=24015
QUAL1258_qos_bw_IO_BYTES=836763648
QUAL1258_qos_bw_END
QUAL1258_qos_iops_BEGIN
QUAL1258_qos_iops_RC=0
QUAL1258_qos_iops_BW_BYTES=3935846
QUAL1258_qos_iops_BW_KIB=3843
QUAL1258_qos_iops_IOPS=960.900129
QUAL1258_qos_iops_RUNTIME_MS=24041
QUAL1258_qos_iops_IO_BYTES=94621696
QUAL1258_qos_iops_END
QUAL1258_DONE
```

Run 2 test log (`run2-test-run.log`, sha256
`0c66f33dd4a2c87e101d1cb3f7fae21d1edd90a26ae553a608c7924b3c7e0821`)
ended `test qual_live_1258_disk_qos_fio ... ok` in 68.95 s.

### Additional preserved artifacts

- `run1-vm-info.json` / `run2-vm-info.json`, sha256
  `a2a026e55cdee7255f58a8fb2d0f4e77bffe70b1641f66e6ee7cfc52701e418e` /
  `a05aea7b6cc6335136e59c77cb90278785638139f5d7bd01578c65f9a4641f2a`.
- `run1-vm-config.json` / `run2-vm-config.json`, both sha256
  `e9f92c8ad3c2899c1a8075d5985e015f38c7acea3a93b7e8bd22fda8018b08ad`.
- `run1-console-active.log` / `run2-console-active.log` preserved for
  transparency; not used as the measurement channel.

## Acceptance-criteria cross-walk

- **Decision recorded:** Cloud Hypervisor per-disk token buckets (not host
  cgroups) is recorded in `docs/specs/ops/cloud-hypervisor-reference.md`
  §Per-disk I/O QoS (#1258).
- **Guest `fio` capped within ±10%:** measured twice at +3.80% / +3.84%
  bandwidth and -3.81% / -3.91% IOPS, with uncapped controls at 34–39×
  bandwidth target and 12–14× IOPS target.
- **Restore and migration preserve QoS:** migration source disk-spec checks
  against the authoritative `DiskQos` are covered by
  `source_applied_disk_spec_is_required_and_must_prove_direct_io` in
  `crates/chv-agent-runtime-ch/tests/migration_core_runtime_test.rs` (valid
  QoS source accepted; missing, divergent, or malformed `rate_limiter_config`
  refused). Restore preservation rides the shared `rate_limiter_config`
  token-bucket normalization/validation in
  `crates/chv-agent-runtime-ch/src/restore_marker.rs` /
  `crates/chv-agent-runtime-ch/src/core_runtime.rs`; no dedicated
  snapshot-restore QoS test or live restore/migration run is claimed by this
  document.
- **Unit tests assert token-bucket JSON (`size`, `refill_time`,
  `one_time_burst`):** `crates/chv-common/src/disk_qos.rs` tests plus adapter
  tests `disk_qos_emits_exact_token_buckets_on_create_and_live_add` and
  `hot_added_disk_qos_is_persisted_verified_and_replay_checked` in
  `crates/chv-agent-runtime-ch/src/process.rs`.

## Non-claims and remaining limits

- No live qualification of burst (`one_time_burst`) behavior; both live runs
  used sustained buckets without burst.
- No live qualification of bandwidth and IOPS caps on the **same** disk, or
  of shared `rate_limit_groups`; the two dimensions were measured on separate
  disks.
- No claim of multi-VM/noisy-neighbor isolation, other backends (NFS,
  vhost-user, qcow2 data disks), or host cgroup behavior.
- No live `vm.add-disk` QoS measurement, restore, or migration run; those
  paths remain covered by code/tests only.
- No claim for the #1252 `iperf3` guest-performance item or any release
  support-table entry.
