# Issue #1252a: pinned Cloud Hypervisor v53.0 virtio multiqueue live qualification

**Date:** 2026-12-26
**Verdict:** Qualification passed for the pinned Cloud Hypervisor v53.0 adapter
boot path: a 4-vCPU Linux guest booted through
`ProcessCloudHypervisorAdapter` with derived multiqueue queue values showed
multiple virtio-blk queues on both data disks and multiple virtio-net channels
on its NIC. A legacy persisted payload with queue keys stripped remained
byte-identical and respawned on a plain TAP with single-queue devices, matching
Cloud Hypervisor's default queue layout. No performance claim is made because
`fio` and `iperf3` were unavailable in the qualification guest.

**Scope disclosure (non-claim):** The live run exercised
`ProcessCloudHypervisorAdapter::create_vm` / `start_vm` / `stop_vm` with real
Cloud Hypervisor v53.0 and real TAPs. The TAPs were pre-created manually with
the exact plain vs `multi_queue` `ip tuntap` arguments emitted by the nwd
executor; a full `chvctl -> BFF -> CP -> agent -> nwd` create path was not run
live. nwd argument selection, handler forwarding, runtime queue derivation,
payload persistence, replay/refusal, and restore/snapshot behavior are covered
by the tests listed below. No production code, plan, lockfile, DB migration,
or CHANGELOG was modified for this qualification.

## Environment and artifacts

| Item | Value |
|------|-------|
| Host | Ubuntu 24.04.5 LTS, 32 CPUs, `/dev/kvm` present |
| Host kernel | `Linux dev 6.8.0-155-generic #155-Ubuntu SMP PREEMPT_DYNAMIC Wed Dec 2 12:32:28 UTC 2026 x86_64` |
| Hypervisor binary | `/usr/local/bin/cloud-hypervisor` |
| Hypervisor version | `cloud-hypervisor v53.0` (`Migration Protocol Versions: 0`) |
| Hypervisor sha256 | `448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc` |
| Firmware | `/var/lib/chv/hypervisor-fw` (4,194,304 bytes), sha256 `dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624` |
| Guest image (source) | `/tmp/opencode/qual-1251/root.qcow2`, sha256 `916a18848a08c74f355cd191907e8e150a2cc017909306397edaed7845c4191c` |
| Guest image copies | reflink copies `root-mq.qcow2` / `root-legacy.qcow2` under `/tmp/opencode/qual-1252a`; source image untouched |
| Guest kernel / OS | `6.8.0-147-generic #147-Ubuntu` / Ubuntu 24.04.5 LTS (cloud image) |
| Data disk | 512 MiB raw `data-mq.raw` / `data-legacy.raw` (separate per VM) |
| Adapter VM config | 4 vCPUs, 1 GiB RAM, pinned firmware, cloud-init seed ISO, one NIC; two data disks (qcow2 root + raw data) |
| Cloud-init user-data | `/tmp/opencode/qual-1252a/user-data` (serial output of `nproc`, disk `mq_count`, NIC queues, `ethtool -l`, tool availability, then `QUAL1252_READY`) |
| Lab workdir | `/tmp/opencode/qual-1252a` (preserved logs/artifacts; no committed dependency) |

### TAP creation (live)

The qualification created two TAPs on the host before the adapter run, matching
the nwd executor's plain and `multi_queue` arg lists:

```bash
ip tuntap add dev tapq1252 mode tap multi_queue
ip link set dev tapq1252 up
ip tuntap add dev tapq1252legacy mode tap
ip link set dev tapq1252legacy up
```

Host `tun_flags` after teardown confirm the difference is exactly
`IFF_MULTI_QUEUE` (0x100):

```text
tapq1252       0x5902
tapq1252legacy 0x5802
```

### Pinned Cloud Hypervisor v53 TAP/queue rule

The pinned source `net_util/src/open_tap.rs::check_mq_support` requires an
existing TAP's `IFF_MULTI_QUEUE` flag to match whether
`net.num_queues / 2 > 1`:

```rust
let mq = queue_pairs > 1;
...
if (tun_flags & libc::IFF_MULTI_QUEUE != 0) && !mq {
    return Err(Error::MultiQueueNoDeviceSupport);
} else if (tun_flags & libc::IFF_MULTI_QUEUE == 0) && mq {
    return Err(Error::MultiQueueNoTapSupport);
}
```

Live probes against the pinned binary reproduced this contract: a plain TAP
booted `num_queues=2` (and failed `num_queues` 4/6/8 with
`MultiQueueNoTapSupport`), while a `multi_queue` TAP booted `num_queues`
4/6/8 (and failed default/`num_queues=2` with `MultiQueueNoDeviceSupport`).
CH also rejects odd/zero net queues (`VnetQueueLowerThan2` and validation
errors) and `num_queues / 2 > boot_vcpus` (`TooManyQueues`). This is why nwd
must create a plain TAP for default/single-pair layouts and `multi_queue` only
for multi-pair layouts, and why the node API carries an explicit per-attach
`multi_queue` flag.

## Live adapter qualification

The temporary ignored integration test
`crates/chv-agent-runtime-ch/tests/qual_live_1252a_tmp.rs` (sha256
`83d0679fb470620475ec1c02a95152ee91cb65e8f3bab7577d5c2895696c35f4`, removed
after the run) used `ProcessCloudHypervisorAdapter::new("/usr/local/bin/cloud-hypervisor")`
and `adopt_running_vms` with runtime root `/tmp/opencode/qual-1252a/adapter`.

Exact command and result (`/tmp/opencode/qual-1252a/test-run-2.log`, sha256
`4fb54c417516ad8b48ede02774164fc3ccf8568db1298153b293ba4d39e814b5`):

```bash
cd /root/chv-1252a
cargo test -p chv-agent-runtime-ch --test qual_live_1252a_tmp -- --ignored --nocapture
# test qual_live_1252a_multiqueue_and_legacy_respawn ... ok
# test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 36.06s
```

### Primary 4-vCPU multiqueue boot

`create_vm` + `start_vm` for VM `qual-1252a-mq` on `tapq1252` produced the
persisted payload `/tmp/opencode/qual-1252a/vm-config-mq.json` (sha256
`e76f30e0a3e7368b801fb876196b53331fef1ce6c39a1c8df358d53a7ceee7b9`):

```json
{
  "cpus": {"boot_vcpus": 4, "max_vcpus": 4},
  "disks": [
    {"id": "vol-root-mq", "image_type": "Qcow2", "num_queues": 4, "serial": "chv462e0bd0274987c8b"},
    {"id": "vol-data-mq", "image_type": "Raw", "num_queues": 4, "serial": "chvaccf8a02d0e18e7a5"},
    {"image_type": "Raw", "path": ".../seed.iso", "readonly": true}
  ],
  "net": [{"mac": "52:54:00:12:52:0a", "num_queues": 8, "tap": "tapq1252"}]
}
```

Default `queue_size` (128 disks, 256 net) is omitted from the persisted
payload, and the seed ISO remains queue-key-free. Real CH `GET /api/v1/vm.info`
(`/tmp/opencode/qual-1252a/vm-info-mq.json`, sha256
`2ff07d9c305646ca85cb15622125339fddf7360a384a66be446ae00c172c4fde`) reported
`state=Running`, effective data-disk `num_queues=4 queue_size=128`, seed ISO
`num_queues=1 queue_size=128`, and NIC `num_queues=8 queue_size=256`.

Guest serial evidence (from the same test log, console copy
`/tmp/opencode/qual-1252a/console-mq.log`):

```text
NPROC=4
DISK vda mq_count=4 serial=chv462e0bd0274987c8b
DISK vdb mq_count=4 serial=chvaccf8a02d0e18e7a5
DISK vdc mq_count=1 serial=204905559715
NET ens4 queues=rx-0 rx-1 rx-2 rx-3 tx-0 tx-1 tx-2 tx-3
Channel parameters for ens4:
...
Combined: 4
...
Combined: 4
QUAL1252_READY
```

Thus both data disks exposed four virtio-blk queues and the guest NIC exposed
four RX/TX queue channels (`Combined` max/current 4).

### Legacy no-queue persisted payload respawn

A second VM `qual-1252a-legacy` was created, stopped, and its persisted
`vm-config.json` had `num_queues` and `queue_size` keys stripped from all
disks and net (the resulting legacy payload is preserved at
`/tmp/opencode/qual-1252a/vm-config-legacy-persisted.json`, sha256
`2114dd163894b0ba5f03f7b2e4d38586f9b74e1402c02c271633508595361ff5`). The
adapter then respawned it on the plain `tapq1252legacy` with no config
rewrite; the persisted file after start was byte-identical (same sha256,
also preserved as `/tmp/opencode/qual-1252a/vm-config-legacy.json`).

Real CH `vm.info` (`/tmp/opencode/qual-1252a/vm-info-legacy.json`, sha256
`8c0b2c1b365221d82ddab5fe53b8dbfdc4cbee090dac4dd3805eb59d7c1bd682`)
reported `state=Running`, data-disk `num_queues=1 queue_size=128`, and NIC
`num_queues=2 queue_size=256` (CH defaults). Guest serial
(`/tmp/opencode/qual-1252a/console-legacy.log`) confirmed:

```text
NPROC=4
DISK vda mq_count=1 serial=chve60cb195778dbe232
DISK vdb mq_count=1 serial=chv2e0dcb95c53fb6502
DISK vdc mq_count=1 serial=204906840320
NET ens4 queues=rx-0 tx-0
...
Combined: 1
...
Combined: 1
QUAL1252_READY
```

### Benchmark status

The guest reported `fio=unavailable iperf3=unavailable dd=/usr/bin/dd`, so the
harness printed `FIO_UNAVAILABLE` and no throughput/latency comparison was
run. This evidence makes **no performance claim**; it verifies queue
configuration, guest-visible queue/channel fan-out, and legacy payload
compatibility only.

## Unit-test and build evidence (worktree)

- nwd `tap_create_args` unit test asserts exact plain vs `multi_queue` `ip
  tuntap` argument vectors; nwd daemon test asserts
  `AttachVmNicRequest.multi_queue` is forwarded to the executor.
- runtime helper tests cover 1/2/3/4+ vCPU derivation, persisted-config
  fail-closed behavior, and legacy absent-queue normalization to plain.
- Core runtime mock tests assert 1-vCPU attaches pass `multi_queue=false` and
  4-vCPU stopped/online attaches pass `multi_queue=true`, persist derived net
  queues, and fail closed before nwd on malformed persisted `cpus`. Rollback
  tests cover same-port legacy plain-TAP restoration (detach the newly created
  multiqueue TAP before reattaching the old port), same-port attach-failure
  queue changes, success-path same-port replace recreating a pre-existing TAP
  when the queue layout changes, pre-detach failure restoration, and preflight
  refusal of malformed persisted net queue fields with zero nwd/topology side
  effects.
- Stopped-VM compute-update TAP reconciliation tests cover per-entry effective
  old-flag derivation from normalized persisted queue layouts (legacy 4→2,
  legacy 2→4, unchanged explicit 4→2 with zero nwd calls, and mixed
  legacy-default/explicit-queue entries where only the differing NIC is
  touched). Rollback tests assert per-NIC old-flag restoration, best-effort
  detach of a target TAP left behind by a failed target attach before old-flag
  restore, restoration of the current NIC after a post-delete detach failure,
  original error classification with rollback details, and cancellation during
  TAP reconciliation spawning detached rollback while keeping the per-VM
  lifecycle lock held until restoration completes.
- Create-time identity/metadata and compute-update hardening tests cover:
  Core and legacy creates persist the encoded `net[].id` plus matching
  `network-attachments.json` sidecar (with create failure/rollback on
  persistence errors), and an end-to-end mock create-then-stopped-compute-update
  test crosses 1↔2 vCPUs through the production persistence path without
  hand-seeded fixtures. Valid memory-only/no-op updates preserve payload and
  device bytes with zero nwd calls, while malformed persisted disk/NIC/queue
  projections fail closed before any write or nwd call. Cancellation during
  rollback old-flag attach keeps the per-VM lifecycle lock held and completes
  the single restore without replaying detach/reattach.
- Follow-up create/delete/restart identity hardening tests cover: Core
  NodeCache projection/attach/replace/detach all converge on the encoded nwd
  port id; a create→restart→delete test with persisted artifacts asserts the
  encoded port id and TAP hash match between create and delete (and differ from
  the legacy bare-id TAP), sidecar DHCP/addressing metadata is present before
  delete and removed with `vm-config.json` after delete, and delete forwards the
  same network/MAC to nwd so its DHCP reservation is released. A pre-#1252a
  id-less persisted payload resolves by MAC to the legacy bare nwd id and
  detaches the legacy TAP. Migration-authority metadata fallback tests cover
  encoded new identities, legacy id-less identities, conflicting/missing/
  ambiguous persisted identities failing closed typed `Conflict`, and a
  NodeCache migration validator round-trip that accepts both encoded and legacy
  observed NIC ids without false migration errors.
- Final workspace gates in `/root/chv-1252a`: `cargo fmt --all -- --check`,
  `cargo build --workspace`, `cargo clippy --workspace -- -D warnings`,
  `cargo nextest run --workspace --no-fail-fast` (6904 passed, 33 skipped,
  0 failed), and `cargo test --workspace --doc` all passed. Targeted
  `clippy --all-targets -D warnings` also passed for the affected packages
  during implementation. Full workspace gates were rerun after the final
  review fixes.

## Compatibility and deployment caveats

- New payloads persist derived queue values only when non-default; existing
  persisted payloads without queue keys are not retroactively rewritten and
  keep single-queue behavior until a cold boot/config regeneration.
- `AttachVmNicRequest.multi_queue` is additive and defaults to `false` (plain
  TAP), preserving older producers. An older nwd ignores it and continues
  creating plain TAPs; a newer multiqueue payload then fails CH boot with
  `MultiQueueNoTapSupport` until nwd is upgraded.
- Existing TAPs are reused as-is and cannot be upgraded/downgraded in place.
  A TAP created by an older nwd as plain must be deleted/recreated before a
  multiqueue cold boot. Stopped-VM compute updates that change the derived TAP
  flag now detach/recreate only NICs whose per-entry normalized effective flag
  differs (a legacy entry omitting queue keys is treated as plain) and roll
  back each touched NIC to its own old flag on failure. Same-port runtime
  replace pre-detaches and recreates the TAP when the derived queue layout
  changes, so forward replace cannot leave a TAP flag contradictory to the
  persisted queues; it still cannot mutate a running device.
- New creates carry the stable encoded NIC identity in both `vm-config.json`
  and `network-attachments.json`. Pre-existing legacy id-less persisted VMs
  (no encoded `net[].id` and no matching sidecar metadata) remain readable for
  normal boot and valid memory-only/no-op updates, but fail closed with zero
  nwd calls when a queue-flag change requires resolving their NIC identity;
  they must be recreated or have identity/sidecar metadata rebuilt before
  crossing the TAP flag boundary. The payload builder still emits the legacy
  id-less shape when a `VmConfig` has no id, but durable create persistence
  requires an emitted NIC id and fails closed when it is absent.
- Delete/restart cleanup resolves the authoritative nwd port identity from
  durable `vm-config.json` / `network-attachments.json` artifacts, not from the
  cache alone. Ambiguous or conflicting persisted identities fail closed with
  typed `Conflict` rather than leaking the actual encoded TAP/DHCP reservation;
  legacy id-less payloads remain compatible by mapping uniquely by MAC to the
  legacy bare `{vm_id}-{network_id}` nwd id. The migration-authority metadata
  fallback uses the same resolver: encoded attachments synthesize the encoded
  port id, legacy id-less attachments keep the bare legacy id, and missing or
  ambiguous identity evidence fails closed. Delete/orphan cleanup removes the
  attachment sidecar alongside the persisted config.

## Explicit non-claims

- Lab evidence only on the pinned CH v53.0 binary, host kernel, guest kernel,
  and Ubuntu cloud image recorded above.
- No full-stack `chvctl/BFF/CP/agent/nwd` live create path was executed; TAPs
  were pre-created manually with the same `ip tuntap` semantics as nwd.
- No benchmark throughput/latency result and no Windows guest qualification.
- No live queue mutation of an already-running device; no per-VM override.
