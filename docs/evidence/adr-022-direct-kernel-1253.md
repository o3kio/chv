# Issue #1253: ADR-022 direct-kernel and firmware boot live qualification

**Dates:** 2026-12-26 (initial live run), 2026-12-27 (boot-identity-reuse live increment and Wave 6 L3a full-stack increment), 2026-12-29 (Wave 9 L5 post-hardening full-stack increment)
**Verdict:** Live KVM direct-kernel boot and basic lifecycle smoke checks
completed for the pinned Cloud Hypervisor v53.0
`ProcessCloudHypervisorAdapter` path on Ubuntu 24.04.5 LTS (Noble). An
unmodified Ubuntu cloud image booted with its own extracted kernel and
initramfs in `direct_kernel` mode using `payload.kernel`, `payload.initramfs`,
and `payload.cmdline` (`console=ttyS0 root=/dev/vda1 rw`) resolved from one
verified managed boot-artifact-set manifest. Cloud-init user-data ran, the
guest kernel release matched the extracted kernel (`6.8.0-147-generic`), the
root filesystem mounted from `/dev/vda1`, and cloud-init static networking
reached the host TAP gateway. Reboot produced a fresh kernel banner and
graceful stop, restart, fresh-adapter re-adoption, and delete succeeded. A
firmware boot regression leg with the same image family, host, VMM, and
managed firmware artifact booted and completed its lifecycle, with separated
boot stage timings recorded for both modes. A 2026-12-27 live increment at
post-hardening baseline `6db401bb` additionally proved that the persisted
`vm-config.json` and `vm-boot-identity.json` bytes, direct-kernel boot-set
digest, payload, cmdline, and platform identity remain identical across
initial boot, reboot, graceful stop, and stop/start respawn. A separate
2026-12-27 Wave 6 L3a full-stack increment at candidate `35881aed` proved the
real `chvctl -> BFF -> CP -> agent -> nwd` direct-kernel path plus a full
`chv-agent` process restart, and completed Ubuntu and Debian firmware
lifecycle checks; see the L3a addendum below. A 2026-12-29 Wave 9 L5 addendum
at current-main candidate `2cc9c7e6b757353de729d06a9b02c3995067a3b5` re-ran a
locked release build and an isolated full-stack lifecycle on Ubuntu Noble
direct-kernel plus Ubuntu/Debian firmware, added guest gateway/HTTP
network-policy connectivity proofs, and re-proved full `chv-agent` SIGTERM
restart with byte-identical persisted state; see the Wave 9 L5 addendum below.
Debian 12 direct-kernel prepare-boot correctly refused with
`BOOT_IMAGE_UNSUPPORTED`, so second direct-kernel image-family coverage
remains unqualified.

**Support state:** Firmware boot keeps its existing support level. Direct
kernel boot remains **CODE-SUPPORTED, UNQUALIFIED** because the full
qualification matrix below is not complete; these runs provide live evidence
for the direct-boot, cloud-init, basic lifecycle, timing, reboot/stop-start
boot-identity reuse, and (in the Wave 6 L3a and Wave 9 L5 addenda) full-stack
lifecycle and full `chv-agent` process-restart items on this host/profile, but
do not claim
snapshot/migration, multi-node, or broader distro qualification.

**Scope disclosure (non-claim):** The initial live run exercised
`BootArtifactStore::register_artifact_bytes`, `register_manifest`,
`resolve_boot_set`, `register_firmware_file`, `resolve_firmware`, and the
`ProcessCloudHypervisorAdapter` create/start/reboot/stop/restart/delete,
`adopt_running_vms`, and `vm_info` paths with real Cloud Hypervisor v53.0 and
real KVM. The 2026-12-27 increment exercised `register_artifact_file`,
`register_manifest`, `resolve_boot_set`, `read_boot_identity`, and the
`ProcessCloudHypervisorAdapter` create/start/reboot/stop/start/delete paths
with real Cloud Hypervisor v53.0 and real KVM, without a NIC, cloud-init
user-data, firmware leg, or fresh-adapter adoption leg. Neither of those two
earlier runs executed a full `chvctl -> BFF -> CP -> agent -> nwd` stack, multi-node
artifact distribution, a full agent process restart, or live
snapshot/migration of a direct-kernel VM. The Wave 6 L3a addendum below did
execute the full stack and a full `chv-agent` process restart, but did not
execute multi-node artifact distribution or live snapshot/migration.
Artifact-missing, digest-mismatch, wrong-architecture, missing-set, and
no-fallback refusals are proven by automated store/spec/runtime/BFF tests
(listed below), not by booting a VMM with a bad artifact; by design those
refusals occur before VMM mutation. Control-plane destination-definition
tests cover incomplete/invalid v1 identity construction and never substitute
configured defaults, but they do not resolve artifacts. Both temporary
ignored integration tests were removed before commit; the L3a harness was
external under `/tmp/opencode/qual-1253-fullstack` and created no temporary
crate test files.

**Post-live hardening (initial full run not re-run live):** The initial live harness ran at commit
`c0d34256bf288f4c535cb5304669e3aa6ad5aa6e` (the initial implementation). The
branch then received review-hardening commits before merge: per-agent
node-local firmware registration from configured `firmware_path`, placement
architecture binding, direct-kernel create requiring a recorded image checksum,
prepare-boot persisting the computed checksum when absent and normalizing
architecture tokens for import/prepare/create, migration admission refusing
wrong-architecture destinations, fail-closed partial/cross-mode v1 row handling
in BFF/CP, durable sidecar platform sync and delete cleanup, typed `BOOT_*`
restore errors, prepare-boot source/FIFO and guestfish mode hardening,
managed boot-artifact store non-blocking opens, bounded verification reads,
and directory fsync durability, transactional rollback of persisted
config/sidecar updates, destination boot-identity reconciliation on migration
adoption with cross-node missing-sidecar fail-closed detection, stage-aware
sidecar write error classification, prior-sidecar restoration on create
rollback, stale non-regular sidecar refusal, BFF prepare-boot
architecture-conflict refusal and idempotent response shape parity, CP
direct-kernel boot-set architecture resolution scoped by `image_ref` with
digest-wide fail-closed fallback, and sidecar lifecycle tests.
Those changes were validated by automated tests and review. The 2026-12-27
increment re-ran the direct-kernel boot/reboot/stop-start identity path at
post-hardening baseline `6db401bb`; it did not re-run the initial run's
cloud-init/network, firmware regression, or fresh-adapter adoption legs, so
this evidence does not claim those initial live coverage items were repeated
after hardening.

**Explicit non-claims:** Direct-kernel v1 is Linux-only (no Windows support);
it does not provide Secure Boot or artifact signatures, automatic tracking of
kernel updates installed inside a mutable guest root filesystem, arbitrary
host-path operator escape hatches, or a boot-time SLO/default-mode change.
Firmware remains the default boot mode.

## Environment and artifacts

| Item | Value |
|------|-------|
| CHV commit under live test | `c0d34256bf288f4c535cb5304669e3aa6ad5aa6e` (`feat/1253-direct-kernel`, pre-hardening; see post-live hardening note) |
| Host | Ubuntu 24.04.5 LTS, x86_64, 32 CPUs, host kernel `6.8.0-155-generic`, `/dev/kvm` present |
| Hypervisor binary | `/usr/local/bin/cloud-hypervisor` |
| Hypervisor version | `cloud-hypervisor v53.0` |
| Hypervisor sha256 | `448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc` |
| Firmware | `/var/lib/chv/hypervisor-fw`, 4,194,304 bytes, sha256 `dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624` |
| Guest image (unmodified pristine raw) | `/tmp/opencode/qual-1259/root-pristine.raw`, sha256 `6e55839182a45da58dd41ac1fd84ee16d9b961b60a8907640e66575b9ec1d584`; fresh sparse copy per leg |
| Guest kernel release | `6.8.0-147-generic` (extracted from the same image) |
| Extracted kernel | `vmlinuz-6.8.0-147-generic`, 15,083,912 bytes, sha256 `41ba36d860aa0b0cd995f4ca8856d80249b244577e704929b55be13fbd1ebd2f` |
| Extracted initramfs | `initrd.img-6.8.0-147-generic`, 30,707,872 bytes, sha256 `bf276ffc12872256080890698b42db0dc9c5a469c896d8b59af6bc4e723cd186` |
| Managed boot-set manifest digest | `sha256:7021ac1e864d0603e31faa27605fcd03ab8eb185610621bbe48471da4ea14e5a` |
| Adapter VM config | 2 vCPUs, 4 GiB RAM, one raw root disk, one virtio-net NIC on a multiqueue TAP, cloud-init user-data running a serial-marked verification script |
| Build profile | Release (`cargo test --release`) |
| Run log | `/tmp/opencode/qual-1253/run.log`, sha256 `6e1f73d7d2e04804c9c11396b6dcaf399a185fd13d12b0d27a9f0f031b22ea3d` |
| Temporary harness | `crates/chv-agent-runtime-ch/tests/qual_live_1253_tmp.rs`, sha256 `fa240efdde499496789a2f3ef0e93a6659df87c0381dcb96cc2dbb3b6141e7b6`, removed after run |
| Lab workdir | `/tmp/opencode/qual-1253` (preserved logs/artifacts; no committed dependency) |

Exact command and result:

```bash
cd /tmp/opencode/chv-1253
# Fresh sparse copies of root-pristine.raw and fresh runtime/boot-artifact dirs;
# tapq1253 created with `ip tuntap add dev tapq1253 mode tap multi_queue` and
# 10.253.0.1/24 assigned for guest static network validation.
CARGO_TARGET_DIR=/tmp/opencode/chv-1259-evidence/target \
  cargo test --release -p chv-agent-runtime-ch --test qual_live_1253_tmp \
  -- --ignored --nocapture
# test qual_live_1253_direct_kernel_and_firmware ... ok
# test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 85.91s
```

### Observed run markers

```text
QUAL1253_BOOT_SET_DIGEST=sha256:7021ac1e864d0603e31faa27605fcd03ab8eb185610621bbe48471da4ea14e5a
QUAL1253_KERNEL_DIGEST=sha256:41ba36d860aa0b0cd995f4ca8856d80249b244577e704929b55be13fbd1ebd2f
QUAL1253_KERNEL_SIZE=15083912
QUAL1253_INITRAMFS_DIGEST=sha256:bf276ffc12872256080890698b42db0dc9c5a469c896d8b59af6bc4e723cd186
QUAL1253_INITRAMFS_SIZE=30707872
QUAL1253_FIRMWARE_DIGEST=sha256:dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624
QUAL1253_FIRMWARE_SIZE=4194304
QUAL1253_DIRECT_CREATE_ACCEPTANCE_TO_VMM_CREATED_MS=8
QUAL1253_DIRECT_START_OBSERVATION=Observed
QUAL1253_DIRECT_START_TO_FIRST_CONSOLE_MS=Some(177)
QUAL1253_DIRECT_BOOT_START_TO_KERNEL_BANNER_MS=Some(177)
QUAL1253_DIRECT_KERNEL_BANNER_TO_USERSPACE_READY_MS=Some(11217)
QUAL1253_DIRECT_BOOT_ID=7a00a90b-3a78-4d37-bf46-0280c5cd77bf
QUAL1253_DIRECT_KERNEL=6.8.0-147-generic
QUAL1253_DIRECT_CMDLINE=console=ttyS0 root=/dev/vda1 rw
QUAL1253_DIRECT_ROOT=/dev/vda1
QUAL1253_DIRECT_CLOUD_INIT=status: running
QUAL1253_DIRECT_NET=OK
QUAL1253_DIRECT_INITRAMFS_LOG_SEEN=true
QUAL1253_DIRECT_REBOOT_BANNER_COUNT=2
QUAL1253_DIRECT_GRACEFUL_STOP=ok
QUAL1253_DIRECT_RESTART_BANNER_COUNT=1
QUAL1253_DIRECT_READOPTED_STATE=Running
QUAL1253_DIRECT_DELETE=ok
QUAL1253_FIRMWARE_CREATE_ACCEPTANCE_TO_VMM_CREATED_MS=8
QUAL1253_FIRMWARE_START_OBSERVATION=Observed
QUAL1253_FIRMWARE_START_TO_FIRST_CONSOLE_MS=Some(466)
QUAL1253_FIRMWARE_BOOT_START_TO_KERNEL_BANNER_MS=Some(1537)
QUAL1253_FIRMWARE_KERNEL_BANNER_TO_USERSPACE_READY_MS=Some(11722)
QUAL1253_FIRMWARE_BOOT_ID=2c8c2c0f-aef7-407e-9d11-9c6d34c80817
QUAL1253_FIRMWARE_KERNEL=6.8.0-147-generic
QUAL1253_FIRMWARE_CMDLINE=BOOT_IMAGE=/vmlinuz-6.8.0-147-generic root=LABEL=cloudimg-rootfs ro console=tty1 console=ttyS0
QUAL1253_FIRMWARE_ROOT=/dev/vda1
QUAL1253_FIRMWARE_CLOUD_INIT=status: running
QUAL1253_FIRMWARE_NET=OK
QUAL1253_FIRMWARE_LIFECYCLE=ok
QUAL1253_DONE
```

## 2026-12-27 live increment: boot-identity reuse across reboot and stop/start

The initial run recorded fresh kernel banners after reboot and restart but did
not re-read or assert the persisted boot-set digest and boot identity. This
increment closes that explicit qualification gap at baseline
`6db401bb69c9bead0e38d9f1636099436046283d` using the same host, pinned VMM,
Ubuntu image, and extracted kernel/initramfs artifacts. A temporary ignored
test created a direct-kernel VM through `ProcessCloudHypervisorAdapter` with
2 vCPUs, 4 GiB RAM, one raw root disk, no NIC, no cloud-init user-data, a
fixed `PlatformIdentity` (UUID `550e8400-e29b-41d4-a716-446655440000`, serial
`qual-1253-identity`), and cmdline `console=ttyS0 root=/dev/vda1 rw`. At
create, initial boot, reboot, graceful stop, and stop/start respawn it read the
raw `vm-config.json` and `vm-boot-identity.json` bytes, validated the sidecar
with `read_boot_identity`, and asserted equality of the raw bytes, parsed
`PersistedVmBootIdentity`, direct-kernel boot-set digest, cmdline, payload
kernel/initramfs/cmdline paths, and platform UUID/serial against the baseline.
It waited for fresh `Linux version` kernel banners after initial boot, reboot,
and respawn. This proves kernel execution/boot identity reuse; it did not
configure a userspace cloud-init marker or network check in this increment.

| Item | Value |
|------|-------|
| CHV commit under live test | `6db401bb69c9bead0e38d9f1636099436046283d` (`origin/main`, post-hardening baseline) |
| Host | Ubuntu 24.04.5 LTS, x86_64, host kernel `6.8.0-155-generic`, `/dev/kvm` present |
| Hypervisor binary | `/usr/local/bin/cloud-hypervisor` v53.0, sha256 `448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc` |
| Guest image | fresh sparse copy from `/tmp/opencode/qual-1259/root-pristine.raw` (sha256 `6e55839182a45da58dd41ac1fd84ee16d9b961b60a8907640e66575b9ec1d584`); post-run guest disk sha256 `c6a9a1243bc2a63f66c1a6ac33307cf14416cb6620823e2dda641c807111b59e` after guest boot writes |
| Extracted kernel | `vmlinuz-6.8.0-147-generic`, sha256 `41ba36d860aa0b0cd995f4ca8856d80249b244577e704929b55be13fbd1ebd2f` |
| Extracted initramfs | `initrd.img-6.8.0-147-generic`, sha256 `bf276ffc12872256080890698b42db0dc9c5a469c896d8b59af6bc4e723cd186` |
| Managed boot-set manifest digest | `sha256:7021ac1e864d0603e31faa27605fcd03ab8eb185610621bbe48471da4ea14e5a` |
| Adapter VM config | 2 vCPUs, 4 GiB RAM, one raw root disk, no NIC, no cloud-init user-data, fixed platform identity, cmdline `console=ttyS0 root=/dev/vda1 rw` |
| Build profile | Release (`cargo test --release`) |
| Run log | `/tmp/opencode/qual-1253-identity/run.log`, sha256 `06ab856e54e815f2740a08f5469f13fac96d5db8095a65b1552d49f6ceb8529a` |
| Temporary harness | `crates/chv-agent-runtime-ch/tests/qual_live_1253_identity_tmp.rs`, sha256 `a93487f033bcc164ca4fdf3459bc708ea077a93834868e44519053478b3c09c9`, archived at `/tmp/opencode/qual-1253-identity/qual_live_1253_identity_tmp.rs`, removed after run |
| Lab workdir | `/tmp/opencode/qual-1253-identity` (preserved logs/artifacts; no committed dependency) |

Exact command and result:

```bash
CARGO_TARGET_DIR=/root/git/chv/target \
  cargo test --release -p chv-agent-runtime-ch --test qual_live_1253_identity_tmp \
  -- --ignored --nocapture
# test qual_live_1253_boot_identity_reused_across_reboot_and_stop_start ... ok
# test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 61.25s
```

### Observed 2026-12-27 run markers

```text
QUAL1253_IDENTITY_BOOT_SET_DIGEST=sha256:7021ac1e864d0603e31faa27605fcd03ab8eb185610621bbe48471da4ea14e5a
QUAL1253_IDENTITY_KERNEL_DIGEST=sha256:41ba36d860aa0b0cd995f4ca8856d80249b244577e704929b55be13fbd1ebd2f
QUAL1253_IDENTITY_INITRAMFS_DIGEST=sha256:bf276ffc12872256080890698b42db0dc9c5a469c896d8b59af6bc4e723cd186
QUAL1253_IDENTITY_RESOLVED_KERNEL=/tmp/opencode/qual-1253-identity/boot-artifacts/objects/sha256/41ba36d860aa0b0cd995f4ca8856d80249b244577e704929b55be13fbd1ebd2f
QUAL1253_IDENTITY_RESOLVED_INITRAMFS=/tmp/opencode/qual-1253-identity/boot-artifacts/objects/sha256/bf276ffc12872256080890698b42db0dc9c5a469c896d8b59af6bc4e723cd186
QUAL1253_IDENTITY_CREATED_BOOT_SET_DIGEST=sha256:7021ac1e864d0603e31faa27605fcd03ab8eb185610621bbe48471da4ea14e5a
QUAL1253_IDENTITY_CREATED_IDENTITY_CMDLINE=console=ttyS0 root=/dev/vda1 rw
QUAL1253_IDENTITY_CREATED_CONFIG_SHA256=7550fa62fd3c1d91d484b614f0aab931e8d324e17be17c1a935ad037023ae390
QUAL1253_IDENTITY_CREATED_SIDECAR_SHA256=aba8398bdb5d4c0bf91dafd63e8f05202ead3903c051da4c914984d02b2ec517
QUAL1253_IDENTITY_CREATED_PAYLOAD_KERNEL=/tmp/opencode/qual-1253-identity/boot-artifacts/objects/sha256/41ba36d860aa0b0cd995f4ca8856d80249b244577e704929b55be13fbd1ebd2f
QUAL1253_IDENTITY_CREATED_PAYLOAD_INITRAMFS=/tmp/opencode/qual-1253-identity/boot-artifacts/objects/sha256/bf276ffc12872256080890698b42db0dc9c5a469c896d8b59af6bc4e723cd186
QUAL1253_IDENTITY_CREATED_PAYLOAD_CMDLINE=console=ttyS0 root=/dev/vda1 rw
QUAL1253_IDENTITY_CREATED_PLATFORM_UUID=550e8400-e29b-41d4-a716-446655440000
QUAL1253_IDENTITY_CREATED_PLATFORM_SERIAL=qual-1253-identity
QUAL1253_IDENTITY_CREATED_BANNER_COUNT=0
QUAL1253_IDENTITY_START_OBSERVATION=Observed
QUAL1253_IDENTITY_BOOTED_BOOT_SET_DIGEST=sha256:7021ac1e864d0603e31faa27605fcd03ab8eb185610621bbe48471da4ea14e5a
QUAL1253_IDENTITY_BOOTED_IDENTITY_CMDLINE=console=ttyS0 root=/dev/vda1 rw
QUAL1253_IDENTITY_BOOTED_CONFIG_SHA256=7550fa62fd3c1d91d484b614f0aab931e8d324e17be17c1a935ad037023ae390
QUAL1253_IDENTITY_BOOTED_SIDECAR_SHA256=aba8398bdb5d4c0bf91dafd63e8f05202ead3903c051da4c914984d02b2ec517
QUAL1253_IDENTITY_BOOTED_PAYLOAD_KERNEL=/tmp/opencode/qual-1253-identity/boot-artifacts/objects/sha256/41ba36d860aa0b0cd995f4ca8856d80249b244577e704929b55be13fbd1ebd2f
QUAL1253_IDENTITY_BOOTED_PAYLOAD_INITRAMFS=/tmp/opencode/qual-1253-identity/boot-artifacts/objects/sha256/bf276ffc12872256080890698b42db0dc9c5a469c896d8b59af6bc4e723cd186
QUAL1253_IDENTITY_BOOTED_PAYLOAD_CMDLINE=console=ttyS0 root=/dev/vda1 rw
QUAL1253_IDENTITY_BOOTED_PLATFORM_UUID=550e8400-e29b-41d4-a716-446655440000
QUAL1253_IDENTITY_BOOTED_PLATFORM_SERIAL=qual-1253-identity
QUAL1253_IDENTITY_BOOTED_BANNER_COUNT=1
QUAL1253_IDENTITY_REBOOTED_BOOT_SET_DIGEST=sha256:7021ac1e864d0603e31faa27605fcd03ab8eb185610621bbe48471da4ea14e5a
QUAL1253_IDENTITY_REBOOTED_IDENTITY_CMDLINE=console=ttyS0 root=/dev/vda1 rw
QUAL1253_IDENTITY_REBOOTED_CONFIG_SHA256=7550fa62fd3c1d91d484b614f0aab931e8d324e17be17c1a935ad037023ae390
QUAL1253_IDENTITY_REBOOTED_SIDECAR_SHA256=aba8398bdb5d4c0bf91dafd63e8f05202ead3903c051da4c914984d02b2ec517
QUAL1253_IDENTITY_REBOOTED_PAYLOAD_KERNEL=/tmp/opencode/qual-1253-identity/boot-artifacts/objects/sha256/41ba36d860aa0b0cd995f4ca8856d80249b244577e704929b55be13fbd1ebd2f
QUAL1253_IDENTITY_REBOOTED_PAYLOAD_INITRAMFS=/tmp/opencode/qual-1253-identity/boot-artifacts/objects/sha256/bf276ffc12872256080890698b42db0dc9c5a469c896d8b59af6bc4e723cd186
QUAL1253_IDENTITY_REBOOTED_PAYLOAD_CMDLINE=console=ttyS0 root=/dev/vda1 rw
QUAL1253_IDENTITY_REBOOTED_PLATFORM_UUID=550e8400-e29b-41d4-a716-446655440000
QUAL1253_IDENTITY_REBOOTED_PLATFORM_SERIAL=qual-1253-identity
QUAL1253_IDENTITY_REBOOTED_BANNER_COUNT=2
QUAL1253_IDENTITY_REBOOT_BOOT_SET_DIGEST_UNCHANGED=true
QUAL1253_IDENTITY_STOPPED_BOOT_SET_DIGEST=sha256:7021ac1e864d0603e31faa27605fcd03ab8eb185610621bbe48471da4ea14e5a
QUAL1253_IDENTITY_STOPPED_IDENTITY_CMDLINE=console=ttyS0 root=/dev/vda1 rw
QUAL1253_IDENTITY_STOPPED_CONFIG_SHA256=7550fa62fd3c1d91d484b614f0aab931e8d324e17be17c1a935ad037023ae390
QUAL1253_IDENTITY_STOPPED_SIDECAR_SHA256=aba8398bdb5d4c0bf91dafd63e8f05202ead3903c051da4c914984d02b2ec517
QUAL1253_IDENTITY_STOPPED_PAYLOAD_KERNEL=/tmp/opencode/qual-1253-identity/boot-artifacts/objects/sha256/41ba36d860aa0b0cd995f4ca8856d80249b244577e704929b55be13fbd1ebd2f
QUAL1253_IDENTITY_STOPPED_PAYLOAD_INITRAMFS=/tmp/opencode/qual-1253-identity/boot-artifacts/objects/sha256/bf276ffc12872256080890698b42db0dc9c5a469c896d8b59af6bc4e723cd186
QUAL1253_IDENTITY_STOPPED_PAYLOAD_CMDLINE=console=ttyS0 root=/dev/vda1 rw
QUAL1253_IDENTITY_STOPPED_PLATFORM_UUID=550e8400-e29b-41d4-a716-446655440000
QUAL1253_IDENTITY_STOPPED_PLATFORM_SERIAL=qual-1253-identity
QUAL1253_IDENTITY_STOPPED_BANNER_COUNT=0
QUAL1253_IDENTITY_GRACEFUL_STOP=ok
QUAL1253_IDENTITY_RESTARTED_BOOT_SET_DIGEST=sha256:7021ac1e864d0603e31faa27605fcd03ab8eb185610621bbe48471da4ea14e5a
QUAL1253_IDENTITY_RESTARTED_IDENTITY_CMDLINE=console=ttyS0 root=/dev/vda1 rw
QUAL1253_IDENTITY_RESTARTED_CONFIG_SHA256=7550fa62fd3c1d91d484b614f0aab931e8d324e17be17c1a935ad037023ae390
QUAL1253_IDENTITY_RESTARTED_SIDECAR_SHA256=aba8398bdb5d4c0bf91dafd63e8f05202ead3903c051da4c914984d02b2ec517
QUAL1253_IDENTITY_RESTARTED_PAYLOAD_KERNEL=/tmp/opencode/qual-1253-identity/boot-artifacts/objects/sha256/41ba36d860aa0b0cd995f4ca8856d80249b244577e704929b55be13fbd1ebd2f
QUAL1253_IDENTITY_RESTARTED_PAYLOAD_INITRAMFS=/tmp/opencode/qual-1253-identity/boot-artifacts/objects/sha256/bf276ffc12872256080890698b42db0dc9c5a469c896d8b59af6bc4e723cd186
QUAL1253_IDENTITY_RESTARTED_PAYLOAD_CMDLINE=console=ttyS0 root=/dev/vda1 rw
QUAL1253_IDENTITY_RESTARTED_PLATFORM_UUID=550e8400-e29b-41d4-a716-446655440000
QUAL1253_IDENTITY_RESTARTED_PLATFORM_SERIAL=qual-1253-identity
QUAL1253_IDENTITY_RESTARTED_BANNER_COUNT=1
QUAL1253_IDENTITY_STOP_START_BOOT_SET_DIGEST_UNCHANGED=true
QUAL1253_IDENTITY_DELETE=ok
QUAL1253_IDENTITY_DONE
```

The initial boot counted one fresh `Linux version` banner, reboot produced a
second fresh banner in the same active console log, and graceful stop rotated
the previous console log to `console.log.last` (active log banner count 0)
before respawn produced one fresh banner in the new active console log. Config
file sha256 `7550fa62...` and sidecar file sha256 `aba8398b...` were identical
at every snapshot, and both `...REBOOT_BOOT_SET_DIGEST_UNCHANGED=true` and
`...STOP_START_BOOT_SET_DIGEST_UNCHANGED=true` were recorded. The VM was
deleted at the end; persisted config/sidecar files are intentionally removed
on delete, while console evidence remains under the lab workdir. This
increment does not prove guest cloud-init userspace readiness/network, firmware
regression, fresh-adapter adoption, full-stack integration, snapshot/restore,
migration, or full-agent process restart, so `#1253` stays open and
**CODE-SUPPORTED, UNQUALIFIED**.

### ADR-022 §14 / contract §22 qualification items

- **Unmodified supported cloud image:** Ubuntu 24.04.5 Noble pristine raw image
  booted without modifying its boot files; direct-kernel mode used the image's
  own `/boot/vmlinuz-6.8.0-147-generic` and
  `/boot/initrd.img-6.8.0-147-generic` extracted read-only with guestfish and
  registered as one atomic boot-set manifest.
- **Matching kernel + initramfs artifact set:** engine booted with both
  artifacts from the same manifest, the guest reported kernel release
  `6.8.0-147-generic`, and the console log contained initramfs boot activity.
- **Cloud-init networking and user-data:** cloud-init NoCloud seed ran the
  supplied user-data script; it reported guest root `/dev/vda1`, cmdline with
  `root=/dev/vda1`, and `QUAL1253_NET_OK` after pinging the host TAP gateway
  using cloud-init static network-config (`10.253.0.2/24` on `eth0`). The
  script runs in cloud-init's final stage, so `cloud-init status` reports
  `running` at marker time; network configuration and user-data execution were
  already applied.
- **Lifecycle (create/start/reboot/graceful stop/restart/delete):**
  direct-kernel leg completed all six steps, with fresh kernel banners on
  reboot and restart; firmware regression leg completed create/start/stop/
  delete with the same marker/network checks. The initial run did not
  explicitly re-read the boot-set digest after reboot or restart; the
  2026-12-27 increment above records exact persisted config/sidecar bytes,
  boot-set digest, payload, cmdline, and platform-identity equality across
  reboot and stop/start respawn, closing that explicit contract §22
  identity-reuse proof gap for the direct-kernel adapter path.
- **Agent restart / VMM re-adoption:** a fresh
  `ProcessCloudHypervisorAdapter` instance ran `adopt_running_vms` against the
  persisted runtime tree and observed the direct-kernel VM still `Running`
  before stopping and deleting it. This proves persisted-state adoption by a
  fresh adapter; it is not a claim of a full `chv-agent` process restart test.
- **Failure cases / no firmware fallback:** automated tests prove typed
  refusals before VMM mutation and no fallback:
  - `chv-boot-artifacts` store tests (missing artifact/set, digest and size
    tamper, architecture mismatch);
  - `chv-agent-core` `VmSpec::resolve_boot_config` tests (missing set, corrupt
    artifact, absent firmware, no fallback);
  - `chv-agent-runtime-ch` `resolve_definition_boot_v1_failures_are_typed_and_never_fallback`
    (typed `BOOT_*` mapping and no fallback);
  - `chv-webui-bff` `vm_boot_contract` tests (unprepared image, no-checksum
    create refusal, checksum mismatch, architecture mismatch, missing boot
    set, ready-set persistence, no journaling on refusal, and fail-closed
    projection of partial/incomplete/invalid/cross-mode/unsupported-version v1
    rows); `image_prepare_boot` checksumless mixed-case import → prepare →
    direct-kernel create regression binding the computed checksum and
    canonical lowercase architecture;
  - CP destination-definition tests in `migration_core.rs` and orchestrator
    build-spec tests (missing/incomplete/invalid/partial v1 identity,
    cross-mode forbidden columns, `BOOT_ARTIFACT_SET_MISSING`,
    `BOOT_ARTIFACT_UNAVAILABLE`, invalid `boot_v1_mode`, partial columns
    without `boot_contract_version`). These tests do not resolve artifacts and
    therefore do not exercise `BOOT_ARTIFACT_DIGEST_MISMATCH` or
    `BOOT_ARCHITECTURE_MISMATCH` at destination dispatch;
  - shared migration preflight tests (wrong-architecture direct-kernel and
    firmware destinations refused with `MIGRATION_ARCHITECTURE_MISMATCH`,
    case/whitespace-tolerant matches accepted, blank destination architecture
    refused, malformed/incomplete v1 rows refused with
    `MIGRATION_BOOT_IDENTITY_INVALID`, and unknown direct-kernel digests
    refused with `MIGRATION_BOOT_ARCHITECTURE_UNRESOLVED`), placement tests
    (required architecture matching/refusal), CP boot-architecture resolution
    tests (image-id and local-source-path `image_ref` scoping over the
    composite `image_boot_sets` key, unrelated-image conflict isolation,
    no borrowing another image's set, duplicate-source ambiguity refusal,
    digest-wide fallback, blank/conflicting architecture refusal), and
    `vm_boot_identity` sidecar tests (missing/corrupt/symlinked/oversized
    sidecar, strict shape, payload/platform mismatch, snapshot mismatch,
    non-regular stale-sidecar refusal, platform sync, adopted-config
    destination-path rewrite and mismatch preservation, cross-node missing
    sidecar refusal, and pre-/post-rename sidecar write error classification).
    Persisted compute/platform update tests prove config/sidecar rollback on
    injected sidecar failures, post-rename config failures, and readback
    verification failures; create rollback tests prove previous sidecar bytes
    are restored on failure.
  The live run did not boot a VMM with bad artifacts because resolution
  refuses beforehand.
- **Snapshot / migration:** destination migration definitions preserve the
  exact v1 boot identity (direct-kernel set digest + cmdline, or full firmware
  artifact reference) and never substitute configured default firmware/kernel;
  unit tests assert typed refusals on missing/invalid/partial/cross-mode
  identities. Shared migration preflight refuses a destination whose fresh
  inventory architecture does not match the VM's v1 boot architecture, or a
  malformed/unresolved boot identity, before handoff tickets, agent dispatch,
  or VM mutation; the already-journaled shared attempt row is terminalized to
  `RolledBack`. Node re-home preflight reports the same refusal codes as a
  structured read-only refusal without journaling. Restore validation preserves
  typed `BOOT_*` codes (including `BOOT_SNAPSHOT_MISMATCH`) instead of
  collapsing them to generic invalid request errors. Live snapshot or
  cross-host migration of a direct-kernel guest was not part of this run and
  remains a qualification gap.
- **Boot-stage latency (measurements, not correctness/SLO gates):** release
  build on the same host/image family measured create acceptance to
  VMM-created at 8 ms for both modes; start request to first console output at
  177 ms direct vs 466 ms firmware; boot start to Linux kernel banner at
  177 ms direct vs 1,537 ms firmware; kernel banner to userspace-ready marker
  at 11,217 ms direct vs 11,722 ms firmware. These are single-run
  observations, not an SLO, performance guarantee, or benchmark.
- **Bounded observability:** `chv_vm_boot_operations_total{boot_mode,result}`
  and `chv_vm_boot_stage_duration_seconds{boot_mode,stage}` use only bounded
  enum labels; tests assert labels never include VM ID, image ID, digest,
  path, kernel release, or cmdline.

### Remaining qualification gaps (direct-kernel stays UNQUALIFIED)

- Live snapshot/restore and cross-host migration of a direct-kernel VM.
- Broader direct-kernel distro/image-family coverage. The Debian 12 image
  tested in the L3a addendum refused prepare-boot with
  `BOOT_IMAGE_UNSUPPORTED` because it does not expose the supported
  `/boot/vmlinuz` and `/boot/initrd.img` links; only Ubuntu Noble direct-kernel
  was qualified in these runs.
- Multi-node artifact distribution and full-stack network validation beyond
  the cloud-init user-data/marker checks exercised in the L3a run.
- Firmware lifecycle compatibility beyond the Ubuntu and Debian firmware legs
  exercised here (including firmware full-agent-restart coverage, which was
  not run).
- Post-hardening re-runs of the initial run's network-ping and boot-stage
  timing legs when those specific claims are made; the L3a addendum re-ran
  cloud-init user-data marker/boot identity and firmware lifecycle legs on
  Ubuntu and Debian.

## 2026-12-27 Wave 6 L3a addendum: full-stack direct-kernel lifecycle and full `chv-agent` restart

**Scope:** Nested-KVM live qualification of the real
`chvctl -> BFF -> CP -> agent -> nwd` path under pinned Cloud Hypervisor v53.0
for the direct-kernel boot contract, plus a full `chv-agent` process restart
(SIGTERM) while a direct-kernel VM remained `Running`. The run also exercised
firmware lifecycle checks for the Ubuntu Noble image family and a Debian 12
qcow2 image family, including an attempt to prepare Debian for direct-kernel
boot. This is an evidence/docs-only lane: no production code, migration, CLI,
UI, or capability-token behavior was changed.

| Item | Value |
|------|-------|
| Candidate commit | `35881aed689bbef505b81083bf0c9783ec061888` (`origin/main`, branch `evidence/1253-fullstack-lifecycle`) |
| Release candidate binaries | Staged at `/var/lib/chv-qual/bin` from a release build of the candidate worktree (`CANDIDATE_SHA=35881aed689bbef505b81083bf0c9783ec061888`) |
| Host | Ubuntu 24.04.5 LTS, x86_64, host kernel `6.8.0-155-generic`, 32 CPUs, `/dev/kvm` present |
| Hypervisor binary | `/usr/local/bin/cloud-hypervisor` v53.0, sha256 `448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc` |
| Firmware | sha256 `dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624`, size 4,194,304 bytes |
| Direct-kernel image | `/var/lib/chv-qual/images/ubuntu-noble-direct.raw`, sha256 `6e55839182a45da58dd41ac1fd84ee16d9b961b60a8907640e66575b9ec1d584` |
| Ubuntu firmware image | `/var/lib/chv-qual/images/noble-server-cloudimg-amd64.img`, sha256 `b1c9e511d5f0e68583f7ceffb9bceffe3544727be4ce390c255685cdda179ee9` |
| Debian firmware image | `/var/lib/chv-qual/images/debian-12-genericcloud-amd64.qcow2`, sha256 `bb108e06add4bcab69b0a4d2129d5cdb9024c51a996d9b8c0ff83993e07db3cb` |
| Wrapper run interval (UTC) | `2026-12-27T14:00:26Z` to `2026-12-27T14:07:16Z`; scenario export finished `14:07:09Z` |
| Run log | `/tmp/opencode/qual-1253-fullstack/live-run.log`, sha256 `9a9946e473e8d5fd365c6daf329011d2366069d0b6604115d67b5e5fe583f9f2` |
| Evidence export | `/tmp/opencode/qual-1253-fullstack/artifacts/run-20261227T140109Z/` (consoles, markers, persisted state/config/store snapshots, VM dirs, DB backups, logs) |
| Scenario result | `scenario_rc=0`, `qual_errors=0`, `qual_warnings=0`, 255 `[QUAL][PASS]` lines before teardown (260 total in `live-run.log`, including 5 teardown PASS lines) |
| Lab workdir | `/tmp/opencode/qual-1253-fullstack` (external harness/logs/artifacts; no committed dependency) |

Candidate release binary sha256 values:
`chv-controlplane` `e9246d946bc486674e973c0496b45cea518ed60e28af1aecd671da48926382a6`,
`chv-agent` `489b2518484f3ed835c8e5311849cf8f31ec916d9b2c79efd8aceafa65a6281c`,
`chv-stord` `0f7638b1e98bd8d970882e04628f1d395f1049a85b51c2d3e7be46f7563c8da7`,
`chv-nwd` `34b91333d5259e2e084c43b3a41aad254eca99be7ae08f9ff6f04c2f055dc979`,
`chvctl` `842377e4afdcd03acb91db6dc196958214abe0ea901cef315ef1ca1713ae0496`.

Exact command and result:

```bash
cd /tmp/opencode/chv-1253-fullstack
/tmp/opencode/qual-1253-fullstack/run-qualification.sh
# wrapper stops/backs up the host CHV stack and /run/chv/nwd + /var/lib/chv/nwd,
# runs:
#   GUEST_IMAGE=noble-server-cloudimg-amd64.img \
#     scripts/integration/qual/deploy.sh --exec \
#     /tmp/opencode/qual-1253-fullstack/fullstack-lifecycle.sh
# deploy rc=0; scenario rc=0; errors=0; warnings=0
```

The wrapper restored the host system CHV services (`chv-controlplane`,
`chv-stord`, `chv-nwd`, `chv-agent` active) and `/run/chv/nwd` and
`/var/lib/chv/nwd` after the run. Pre-existing lab Cloud Hypervisor processes
PIDs `1426518`, `1426521`, and `1426525` were unchanged and alive. The harness
teardown's host-wide `assert_no_ch_residue` reported `[QUAL][FAIL] teardown
(FORBIDDEN: 3 cloud-hypervisor process(es) remain)` because it counts those
three unrelated lab VMs; no qualification `cloud-hypervisor` process remained,
and the failure is a harness artifact, not a product failure. Teardown
therefore preserved `/var/lib/chv-qual/deployments/chv-qual-failed-chv-qual-CROMxv`
for post-mortem; its exported evidence is in the run artifact directory.
An earlier 2026-12-27 harness attempt (`artifacts/run-20261227T131230Z`,
`live-run-run1.log`) had only harness defects (direct verifier mode-string and
shell default-expansion bugs, and firmware marker persistence timing after a
hard reset before guest writes flushed). The external harness was corrected
with `sync` before the guest marker and after unit enablement; the clean rerun
above recorded zero scenario errors. This does not claim crash consistency of
un-synced guest writes and made no product change.

### Direct-kernel full-stack proof

- **Import and prepare-boot through BFF:** raw image import returned HTTP 200
  with `image_id=bc09e50f5d231c63b978294034e2f38f`; the image row recorded
  format `raw`, architecture `x86_64`, the source checksum, and initially
  capability `0`. BFF `prepare-boot` returned HTTP 200 with
  `boot_mode=direct_kernel`, `architecture=x86_64`,
  `initramfs_present=true`, `created=true`, and
  `boot_set_digest=sha256:7021ac1e864d0603e31faa27605fcd03ab8eb185610621bbe48471da4ea14e5a`
  (regression match to prior evidence), kernel release
  `6.8.0-147-generic` (regression match), manifest kernel digest
  `sha256:41ba36d860aa0b0cd995f4ca8856d80249b244577e704929b55be13fbd1ebd2f`
  (15,083,912 bytes) and initramfs digest
  `sha256:bf276ffc12872256080890698b42db0dc9c5a469c896d8b59af6bc4e723cd186`
  (30,707,872 bytes). The CP DB image capability became `1` and an
  `image_boot_sets` row recorded the set digest, architecture, kernel release,
  and source image digest.
- **Create/start through chvctl and CP/agent/nwd:** VM
  `a8eda8570bd622134b95f15e64dbdd19` (`qual-direct-1253`) was created via
  `chvctl` with response `boot_mode=direct_kernel`, boot-set digest above, and
  kernel release `6.8.0-147-generic`; `chvctl vm start` transitioned it to
  `Running`. BFF VM views at initial boot, reboot, stop/start, and after agent
  restart reported `boot_mode=direct_kernel`, the same boot-set digest,
  kernel release `6.8.0-147-generic`, cmdline
  `console=ttyS0 root=/dev/vda1 rw`, and empty `firmware_digest`.
  Persisted `vm-config.json` sha256 was
  `9253f4eb3afd9523eb86088504e3abeb1d81d4ae83feab27ede365ee25d86f8c` and
  `vm-boot-identity.json` sha256 was
  `8a2ae1e5b3fa81aef95e52e3ee6a5d8cc6d83b881fa6b21272f76b25edfc6c51` at every
  snapshot; seed files and the boot-artifact store hashes were unchanged.
  Platform identity UUID `967c7c57-b6b7-4ff2-b6d2-398f1352dec0` and serial
  `a8eda8570bd622134b95f15e64dbdd19` matched config, sidecar, and guest DMI.
- **Guest lifecycle stages:** the external `verify_state.py` re-read persisted
  `vm-config.json`, `vm-boot-identity.json`, manifest/object bytes, payload
  kernel/initramfs paths, cmdline, platform identity, and the guest marker at
  every stage (`verify_ok=1`):
  - Initial boot: CH process PID `2975056`; fresh kernel banner and userspace
    marker boot_id `fa2c760f-48cb-4a74-a070-cb5f1ac574c0`; guest kernel
    `6.8.0-147-generic`, cmdline `console=ttyS0 root=/dev/vda1 rw`, root
    `/dev/vda1`, DMI identity matching platform config.
  - Reboot: same CH PID `2975056`, second fresh kernel banner, fresh marker
    boot_id `4bef058d-3ad9-476e-8c7d-21c5125b3bee`; persisted bytes unchanged.
  - Graceful stop: scoped CH process gone, BFF power state `Stopped`,
    `console.log` rotated to `console.log.last`; persisted bytes unchanged.
  - Second start: fresh CH process PID `2979500`; fresh kernel banner and
    marker boot_id `c270ed2c-4536-4a88-a637-b7f866438f36`; persisted bytes
    unchanged.
- **Full `chv-agent` process restart:** the initial agent PID `2972529` exited
  after graceful SIGTERM (`agent_stop_mode=graceful-sigterm`). During the
  complete agent outage the VM's CH process PID `2979500` remained alive with
  the same PID and the Cloud Hypervisor API `vm.info` reported state `Running`
  with the same kernel/initramfs/cmdline and platform identity. A new agent
  process PID `2980777` was started against the same candidate binary/config;
  agent API/core sockets came back, the node reported `TenantReady` and
  healthy with a fresh health report, the VM remained `Running` on the same CH
  PID `2979500`, persisted config/sidecar/seed/store bytes matched the
  baseline, and guest marker boot_id remained
  `c270ed2c-4536-4a88-a637-b7f866438f36`. Operation history was unchanged
  before/after (`ops=5 events=15 tasks_sha=803959f91450ef4b`), with no new
  operations/tasks journaled by the restart.

### Additional image family and firmware lifecycle checks

- **Ubuntu Noble firmware lifecycle:** VM
  `d0ba87df3f28b7a906d7d687a1d1dbe4` (`qual-fw-ubuntu-1253`) booted through
  firmware with fresh markers on initial boot
  (`b6bb4637-ee38-4711-afa6-84bcbf46be95`), guest reboot on the same CH PID
  `2983191` (`deb6fafd-c4c4-4783-b156-f01562893bdb`), and second start on
  fresh CH PID `2986449` (`663d80bf-08b2-4b18-b336-b8c0aaa4dd39`). Graceful
  stop reaped the CH process and retained the post-reboot manifest/marker
  (boot_id `deb6fafd-c4c4-4783-b156-f01562893bdb`) for stopped-stage
  verification, while stop/start preserved persisted identity. Persisted
  `vm-config.json` sha256
  `4c7a09b272dfb33007a994ca855e5c0722f782502dbe59f684c65142234f3112` and
  `vm-boot-identity.json` sha256
  `dacf31c5e662bd61c5e69b81e4ba4387b9173877cb60bdf1d1c691474b64c2ac`
  stayed byte-identical at every stage, with firmware digest/size, platform
  UUID/serial `d67766f1-d247-4e50-917e-2c4e96be0623` /
  `d0ba87df3f28b7a906d7d687a1d1dbe4`, guest kernel `6.8.0-147-generic`,
  cmdline `BOOT_IMAGE=/vmlinuz-6.8.0-147-generic root=LABEL=cloudimg-rootfs ro console=tty1 console=ttyS0`,
  and `verify_ok=1` at each stage.
- **Debian 12 direct-kernel gap:** image import
  `2c3d4ef4c0997f7d3383aa6b07c3377e` (`debian-12-genericcloud`, qcow2)
  returned HTTP 200, but BFF `prepare-boot` returned HTTP 422 with
  `{"code":"BOOT_IMAGE_UNSUPPORTED","message":"image does not expose the supported Linux boot links",...}`.
  The image does not expose the supported `/boot/vmlinuz` and
  `/boot/initrd.img` links, so Debian direct-kernel boot is explicitly
  **unqualified and refused**; this is the expected typed refusal, not a
  product regression and not a second direct-kernel family qualification.
- **Debian 12 firmware lifecycle:** VM
  `2c5f64671a05734cb70e6994d34b41e7` (`qual-fw-debian-1253`) booted firmware
  with fresh markers on initial boot
  (`4886f38a-1bb4-4377-af08-f942c65ac63f`, kernel
  `6.1.0-59-cloud-amd64`, root `/dev/vda1`), guest reboot on the same CH PID
  `2987952` (`6e99f823-ce28-4b38-9d49-cf5dc9ef0ead`), and second start on
  fresh CH PID `2992147` (`679929c1-bc70-4eb6-9b98-90ad609045e1`). Graceful
  stop reaped the CH process and retained the post-reboot manifest/marker
  (boot_id `6e99f823-ce28-4b38-9d49-cf5dc9ef0ead`) for stopped-stage
  verification, while stop/start preserved persisted identity. Persisted
  `vm-config.json` sha256
  `575d8575749a86b4d50bc3422d87adcd68209156ca5c8a255bc3217489e7bc84` and
  `vm-boot-identity.json` sha256
  `067e84fef6ed3b5ff4534fcde0fdab57c48f936c5289524ddf6939e8b96b670c`
  stayed byte-identical at every stage, with firmware digest/size, platform
  UUID/serial `1ae6fb25-30da-4a96-bbdb-33647eac4654` /
  `2c5f64671a05734cb70e6994d34b41e7`, and `verify_ok=1` at each stage.

### Proven / not proven

**Proven by this increment:** real full-stack
`chvctl -> BFF -> CP -> agent -> nwd` direct-kernel import, prepare-boot,
create, start, guest userspace marker/boot-identity verification, guest reboot,
graceful stop/start, and full `chv-agent` SIGTERM process restart with VMM
survival and persisted config/sidecar/boot-set/payload/cmdline/platform
identity reuse; firmware create/reboot/graceful-stop/start lifecycle with
fresh guest markers and persisted identity reuse on Ubuntu Noble and Debian 12;
and typed `BOOT_IMAGE_UNSUPPORTED` refusal for Debian direct-kernel
prepare-boot.

**Not proven / remaining gaps:** Debian or any second image family in
direct-kernel mode; live snapshot/restore; cross-host migration; multi-node
artifact distribution; full-stack network connectivity (only cloud-init
user-data and marker/boot identity were exercised in this increment);
firmware full-agent-restart; un-synced guest crash consistency; and the
initial run's timing measurements. Direct-kernel remains **CODE-SUPPORTED,
UNQUALIFIED**, and `#1253` stays open.

## 2026-12-29 Wave 9 L5 addendum: post-hardening full-stack lifecycle, guest network proof, firmware regression, and full `chv-agent` restart

**Scope:** Evidence/docs-only Wave 9 Lane L5 residual qualification for `#1253`
on current `origin/main` candidate
`2cc9c7e6b757353de729d06a9b02c3995067a3b5` (tree
`5f784bc76d661d333256331eba34ed484aa080c4`, branch
`evidence/1253-direct-kernel-qual`) using the pinned Cloud Hypervisor v53.0
process adapter and real nested KVM. No production code, proto, CLI, UI,
capability-token, migration, or host-service changes were made; no GitHub
issue edits, push, or PR were performed. This addendum preserves all prior
2026-12-26/2026-12-27 evidence and non-claims above.

### Build, environment, and isolation

| Item | Value |
|------|-------|
| Candidate commit | `2cc9c7e6b757353de729d06a9b02c3995067a3b5` (`origin/main`) |
| Build command | `cargo build --release --workspace --locked`; `locked_rc=0`, `2026-12-29T14:00:29Z` to `2026-12-29T14:03:11Z` |
| `Cargo.lock` integrity | Before/after sha256 `b1fa14887d31d80d6b72c73ba9f0666ac2ffa1a45b750983b908c2b447e78793` (byte-identical; no lock normalization) |
| Build provenance | `/tmp/opencode/qual-1253-wave9-build/build-provenance.txt`, sha256 `7b956b34b40b130e3db949a267b5fe2a1e763f8dc8afecfa78fcf7f95d92bb87` |
| Host | Ubuntu 24.04.5 LTS, x86_64, host kernel `6.8.0-155-generic`, 32 CPUs, `/dev/kvm` present |
| Hypervisor binary | `/usr/local/bin/cloud-hypervisor` v53.0, sha256 `448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc` |
| Firmware | sha256 `dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624`, 4,194,304 bytes |
| Direct-kernel image | `/var/lib/chv-qual/images/ubuntu-noble-direct.raw`, sha256 `6e55839182a45da58dd41ac1fd84ee16d9b961b60a8907640e66575b9ec1d584` |
| Ubuntu firmware image | `/var/lib/chv-qual/images/noble-server-cloudimg-amd64.img`, sha256 `b1c9e511d5f0e68583f7ceffb9bceffe3544727be4ce390c255685cdda179ee9` |
| Debian firmware image | `/var/lib/chv-qual/images/debian-12-genericcloud-amd64.qcow2`, sha256 `bb108e06add4bcab69b0a4d2129d5cdb9024c51a996d9b8c0ff83993e07db3cb` |
| Wrapper run interval (UTC) | `2026-12-29T14:36:36Z` to `2026-12-29T14:42:24Z`; scenario export `2026-12-29T14:42:17Z` |
| Authoritative run dir | `/tmp/opencode/qual-1253-wave9-artifacts/run-20261229T143659Z/` |
| Run log | `/tmp/opencode/qual-1253-wave9-live-run.log`, sha256 `c25afaa87bc067108b6d3740b0776745cfd5a1aeae028ca6cfcd054e816abee8` |
| Scenario result | `deploy_rc=0`, `scenario_rc=0`, `qual_errors=0`, `qual_warnings=0`, 274 `[QUAL][PASS]` lines in `live-run.log` (including 6 teardown PASS lines) |
| Host guard | Pre-run sha256 `94ade322a4cebb8d0a81e9ca3e48d200e0a32943a1698b517144c480157ace7a`; after sha256 `83775ed67c03baba33aba35d1c5e2c12a376061c971069991bf39caedf2b33c9`; normalized `diff` 0 bytes (empty diff file sha256 `e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855`) |
| Archive checksum manifest | `/tmp/opencode/qual-1253-wave9-artifacts/SHA256SUMS`, sha256 `5299cfd16ddc3406fe2cf4dd510c3cff6a48c07fca474081d65130b799ece4c9` (1209 paths; verify from `/tmp/opencode` with `sha256sum -c qual-1253-wave9-artifacts/SHA256SUMS`) |
| Archive README | `/tmp/opencode/qual-1253-wave9-artifacts/ARCHIVE-README.txt`, sha256 `95d249791e451bd6d0770e0067d10ea7c2df5df39d7b380fe96e9ed4ec18cf84` |

Candidate release binary sha256 values:
`chv-controlplane` `997a909487d0e9041dac4a5f1378991ca131329fbefb5d53d2b2bcc7f6c27b53`,
`chv-agent` `ad79791ff2311d82c536c35a0801510d4cfde76019f1d753eb058c59446a2a48`,
`chv-stord` `7616257533c2fb1d896c1981787c59e5669d3b461b43f0708c1768805472f6bc`,
`chv-nwd` `1ddbb49ea31bf5ef1cff46647759b06383e1ac9c6983c9a00f6a644da59164a3`,
`chvctl` `61f439e4c7e4bce3c36be3b78fc20cad0caa96ecea217b4c4d984b601d0cae2e`.

Isolation was enforced without stopping host CHV services or touching host lab
VMs. The wrapper verified no other live qualification harness or `unshare`
qualification namespace before launch, then ran `deploy.sh` inside
`unshare --mount --propagation private --net --pid --fork --mount-proc`.
Inside the private namespace, `/var/lib/chv-qual/images` was bind-mounted
read-only, isolated roots were bind-mounted over `/run`, `/var/lib/chv`, and
`/var/lib/chv-qual`, `lo` was brought up in the private netns, and a private
HTTP token endpoint bound `0.0.0.0:18080` served `/chv-qual-net.txt` containing
the exact 26-byte token `CHV-QUAL-NET-OK-WAVE9-1253` (token file sha256
`335c422d229d9d75137fcab9674627b15201f52cebcd574e62055555c1e9f8c5`).
Preflight recorded no active qual harness/unshare process; the pre-existing
stale host netns `ns-4f10802abc15edcfcb37d5d076d7afcb` was recorded with no
pids and was left untouched. Host guard snapshots confirmed host CHV services
stayed active/running, lab Cloud Hypervisor PIDs `1426518`, `1426521`,
`1426525` remained alive with unchanged start times and cmdline hashes, host
image metadata and firmware hashes were unchanged, and normalized pre/post
host state diff was zero
bytes. Volatile host-service sqlite DB/WAL byte sizes were intentionally
excluded from the tree-shape guard; an earlier raw guard diff in attempt 1
contained only those unrelated host-service size changes and no CHV
qualification residue.

### Guest network-policy connectivity proof

The qualification network `default` (`network_id`
`b731f1783f9dde752fdf46b370926684`, CIDR `10.200.0.0/24`, gateway
`10.200.0.1`) was updated through the operator-reachable BFF endpoint
`POST /v1/networks/update` before VM creation. The request added inbound ICMP
accept, outbound ICMP accept, and inbound TCP dest_port `18080` accept, all
scoped to `source_cidr` `10.200.0.0/24`. BFF returned HTTP 200 with
`accepted=true` and journaled task `796379fbc67e46af7ce3ae4880e795fd`; the
`UpdateNetworkPolicy` operation reached terminal `Succeeded`, and the CP
desired-state row persisted all three rules at generation `1798555019460`
(`network/update-request.json`, `network/update-response.json`,
`network/network-desired-state-row.txt` in the run archive).

Every live guest boot stage proved real L3 guest connectivity through the nwd
firewall boundary: `ping 10.200.0.1` succeeded and `curl` of
`http://10.200.0.1:18080/chv-qual-net.txt` returned the exact 26-byte token
(`net_status=OK`, `net_ping=OK`, `net_http=OK`, `gw=10.200.0.1`,
`http_bytes=26`). `verify_state.py` checked token, byte count, gateway, guest
IPv4/prefix, boot_id alignment with the userspace marker, and kernel banner at
every state; all detail outputs ended with `verify_ok=1`. Stopped-stage
verification re-read the retained preceding boot marker/network line from
`console.log.last` rather than claiming a live network probe while powered off.

### Direct-kernel full-stack proof

- **Import and prepare-boot through BFF:** raw direct image import returned
  HTTP 200 with `image_id=8ec55678d000982fb2ea511b5c8fcbf7`; the CP image row
  recorded `ubuntu-noble-direct|raw|x86_64|sha256:6e55839182a45da58dd41ac1fd84ee16d9b961b60a8907640e66575b9ec1d584|available|0`.
  BFF `prepare-boot` returned HTTP 200 with `created=true`,
  `initramfs_present=true`, `architecture=x86_64`, `boot_mode=direct_kernel`,
  `boot_set_digest=sha256:7021ac1e864d0603e31faa27605fcd03ab8eb185610621bbe48471da4ea14e5a`
  (regression match), and `kernel_release=6.8.0-147-generic` (regression
  match). The image capability became `1`; the `image_boot_sets` row recorded
  the boot-set digest, architecture, kernel release, source image digest,
  kernel digest `sha256:41ba36d860aa0b0cd995f4ca8856d80249b244577e704929b55be13fbd1ebd2f`
  (15,083,912 bytes), and initramfs digest
  `sha256:bf276ffc12872256080890698b42db0dc9c5a469c896d8b59af6bc4e723cd186`
  (30,707,872 bytes).
- **Create/start through chvctl and CP/agent/nwd:** VM
  `7ba65f24b99140ec8bd58542d9d5f190` (`qual-direct-1253`) was created via
  `chvctl` with task `0442f55886dddcf9bb60d05fd171dffc`; create response
  carried `boot_mode=direct_kernel`, the same boot-set digest, and kernel
  release `6.8.0-147-generic`. BFF VM views at initial boot, reboot,
  stop/start, and after agent restart reported `boot_mode=direct_kernel`, the
  same boot-set digest, kernel release `6.8.0-147-generic`, cmdline
  `console=ttyS0 root=/dev/vda1 rw`, and empty `firmware_digest`. Persisted
  `vm-config.json` sha256 was
  `5c394e58112d13b387149e1d167997eb314ffbba0538c657effb67c29e4ff00a` and
  `vm-boot-identity.json` sha256 was
  `b0b2182786f4475427d73cb09b55b458ca89620a2ab8c6666a2e9c9e5f9b78c5` at every
  stage; seed hashes (`user-data`
  `937212a5f755fc5cbb866d5f7d7a5c2ca0c17ea24a0fc53b2dfca1680a9ff20e`,
  `meta-data`
  `36fb555dbfd3752d34aeaacbcdb43bc517a138d6843f42f54faf560e7166dfbd`,
  `network-config`
  `ecb9cfabdeaf76eef644df37a410b456e365129a7115b00feeaf6707284df6fc`) and
  boot-artifact store object/set hashes were unchanged. Platform identity
  UUID `227749d3-e9ec-4a3e-b28b-c4e6a93fee6c` and serial
  `7ba65f24b99140ec8bd58542d9d5f190` matched config, sidecar, and guest DMI.
- **Guest lifecycle stages:** the external `verify_state.py` re-read persisted
  config, sidecar, manifest/object bytes, payload kernel/initramfs paths and
  sizes, cmdline, platform identity, and guest marker at every stage
  (`verify_ok=1`):
  - Initial boot: CH process PID `2228`; fresh kernel banner and userspace
    marker boot_id `73b3945a-c477-46d7-8b21-5f542368414d`; guest network proof
    `ens3=10.200.0.9/24`, gateway `10.200.0.1`, ping/HTTP OK, 26-byte token;
    guest kernel `6.8.0-147-generic`, cmdline
    `console=ttyS0 root=/dev/vda1 rw`, root `/dev/vda1`, DMI identity matching
    platform config.
  - Reboot: same CH PID `2228`, second fresh kernel banner, fresh marker
    boot_id `545ebbb6-b0d8-44de-919d-f872bd5ea6f2`; persisted bytes unchanged;
    network proof OK with the same guest IPv4.
  - Graceful stop: scoped CH process gone, BFF power state `Stopped`,
    `console.log` rotated to `console.log.last`; persisted bytes unchanged;
    stopped-stage verification retained post-reboot boot_id
    `545ebbb6-b0d8-44de-919d-f872bd5ea6f2`.
  - Second start: fresh CH process PID `3485`; fresh kernel banner and marker
    boot_id `815fa110-ff2c-4bfb-9a4e-0e67ed22da46`; persisted bytes unchanged;
    network proof OK with the same guest IPv4.
- **Full `chv-agent` process restart:** the initial agent PID `752` exited
  after graceful SIGTERM (`agent_stop_mode=graceful-sigterm`, not SIGKILL).
  During the complete agent outage the VM's CH process PID `3485` remained
  alive with the same PID and the Cloud Hypervisor API `vm.info` reported state
  `Running`. A new agent process PID `4151` was started against the same
  candidate binary/config; agent API/core sockets came back, the node
  `qual-node-1` reported `TenantReady` and healthy with a fresh health report
  (`stale=false`, observed `2026-12-29T14:38:59Z`), the VM remained `Running`
  on the same CH PID `3485`, persisted config/sidecar/seed/store bytes matched
  the baseline, and guest marker boot_id remained
  `815fa110-ff2c-4bfb-9a4e-0e67ed22da46` with network proof still OK.
  Operation history was unchanged before/after
  (`ops=5 events=15 tasks_sha=c1135bf53e9d7e6d`), with no new operations/tasks
  journaled by the restart.

### Firmware regression and second direct-kernel image-family refusal

- **Ubuntu Noble firmware lifecycle:** image_id
  `1408a667c7275e4c897c4b60e2dbad1f` (`ubuntu-noble`); VM
  `6b8eadcf6696132dc667ffb4ab443afa` (`qual-fw-ubuntu-1253`) booted through
  firmware with fresh markers on initial boot
  (`ffbf916f-bfd1-4103-9bbd-bb99c56d672c`), guest reboot on the same CH PID
  `5033` (`1d8f613a-05c0-4417-9993-7212020a5a1b`), and second start on fresh CH
  PID `6200` (`e1bb4e40-7511-4189-8956-ea188d9cfaaf`). Graceful stop reaped the
  CH process and retained the post-reboot marker for stopped-stage
  verification, while stop/start preserved persisted identity. Persisted
  `vm-config.json` sha256
  `850b2d64f4d75242fa20f322e91338227ed2e3a6d1a0ad153686508d569eab95` and
  `vm-boot-identity.json` sha256
  `d95c9a62b67373dff35e71509cbbef54f8f015f77ae68521cf5e60e26d96612c` stayed
  byte-identical at every stage; seed files and firmware store object/set
  hashes were unchanged. Firmware digest/size
  `sha256:dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624` /
  `4194304`, platform UUID/serial
  `abe354fe-5a59-45f7-924f-66f810e8addc` /
  `6b8eadcf6696132dc667ffb4ab443afa`, guest kernel `6.8.0-147-generic`,
  cmdline `BOOT_IMAGE=/vmlinuz-6.8.0-147-generic root=LABEL=cloudimg-rootfs ro console=tty1 console=ttyS0`,
  network proof at `ens3=10.200.0.178/24` (`ping=OK`, `http=OK`, 26 bytes),
  and `verify_ok=1` held at each stage.
- **Debian 12 direct-kernel typed refusal:** Debian image import
  `ae1a6b345a2ed83a54d590a5288be2a1` (`debian-12-genericcloud`, qcow2) returned
  HTTP 200; BFF `prepare-boot` returned HTTP 422 with typed error
  `{"code":"BOOT_IMAGE_UNSUPPORTED","message":"image does not expose the supported Linux boot links","request_id":"4de5bc097830d55305b0083746a4f92a"}`.
  The image remained `boot_direct_kernel_capable=0`. The pristine Debian image
  lacks the supported `/boot/vmlinuz` and `/boot/initrd.img` links; no
  synthetic image mutation, symlink injection, or unsupported extraction was
  performed. This is the expected truthful typed refusal and does **not**
  qualify a second direct-kernel image family.
- **Debian 12 firmware lifecycle:** VM
  `e895b8d65502b0535335bad2a3864cc2` (`qual-fw-debian-1253`) booted firmware
  with fresh markers on initial boot
  (`40d7aa7c-5899-49df-9b03-ab48a4f7022c`, kernel `6.1.0-59-cloud-amd64`, root
  `/dev/vda1`), guest reboot on the same CH PID `6978`
  (`d4259859-9fdd-464e-a49d-aa56e6252997`), and second start on fresh CH PID
  `8211` (`acfc37e5-fcdc-4e4b-a72e-63ed2d3fd78e`). Graceful stop reaped the CH
  process and retained the post-reboot marker for stopped-stage verification,
  while stop/start preserved persisted identity. Persisted `vm-config.json`
  sha256 `cd4d1a6fc9675ff00ae4dba35b3080be698bd29309502c474b6d57af59e6bd77` and
  `vm-boot-identity.json` sha256
  `e6c919781f365ccc9c38ccd13220d800b9701f5a888a49bea2bab36645b35060` stayed
  byte-identical at every stage; seed files and firmware store object/set
  hashes were unchanged. Platform UUID/serial
  `1d3964ce-0c49-415d-8941-bdbffecc3ed8` /
  `e895b8d65502b0535335bad2a3864cc2`, cmdline
  `BOOT_IMAGE=/boot/vmlinuz-6.1.0-59-cloud-amd64 root=PARTUUID=30da5cb0-52c1-44b5-a826-a7958e6f6a33 ro console=tty0 console=ttyS0,115200 earlyprintk=ttyS0,115200 consoleblank=0`,
  network proof at `ens3=10.200.0.102/24` (`ping=OK`, `http=OK`, 26 bytes),
  and `verify_ok=1` held at each stage.
- Firmware full-`chv-agent`-restart was not separately repeated in this
  increment; the full agent SIGTERM restart proof above applies to the
  direct-kernel VM and its direct boot identity/config/payload state.

### Preserved harness-only attempt failures (no product failure)

Three earlier attempts of the same external harness failed only in harness or
verifier parsing; their raw artifacts are preserved under
`/tmp/opencode/qual-1253-wave9-artifacts/` and included in `SHA256SUMS`. None
was a product defect and no production code was patched:

- `attempt-20261229T140454Z-harness-cr-bug` (`run-20261229T140454Z`): guest
  markers and network proofs actually passed (`status=OK ping=OK http=OK`) on
  all three VMs, but the shell verifier did not strip serial-console `\r`
  before exact token comparison.
- `attempt-20261229T142310Z-harness-ip4-parse-bug` (`run-20261229T142310Z`):
  all lifecycle/network/agent-restart legs passed, but the external verifier's
  IPv4 regex rejected the marker's `ip4="ens3=10.200.0.x/24"` form.
- `attempt-20261229T142956Z-harness-marker-prefix-bug`
  (`run-20261229T142956Z`): all lifecycle/network/agent-restart legs passed,
  but the external verifier's anchored marker regex failed on an interleaved
  serial getty login-prompt prefix on direct-reboot/direct-stopped.

The external harness was fixed with robust substring extraction and the
authoritative clean rerun above then recorded zero scenario errors/warnings.
The failed-attempt `failed-deployment-*` archive copies contain only metadata
(logs, maps/pids, link/nft snapshots, configs, sqlite DBs, image listings);
guest disks/seed keys were deliberately excluded. No synthetic image or host
state was created.

### Proven / not proven (Wave 9)

**Proven by this increment:** on current-main candidate `2cc9c7e6` built with
`cargo build --release --workspace --locked` and byte-identical `Cargo.lock`,
the real `chvctl -> BFF -> CP -> agent -> nwd` direct-kernel import,
prepare-boot, create, start, cloud-init/userspace marker, guest gateway ping
and HTTP token fetch through an operator-updated nwd firewall ruleset,
guest IPv4 address/prefix, reboot, graceful stop/start, and full `chv-agent`
SIGTERM restart with VMM survival and byte-verified persisted
config/sidecar/boot-set/payload/cmdline/platform identity; Ubuntu Noble and
Debian 12 firmware lifecycle regression with fresh markers, network proofs,
and persisted identity reuse; and Debian 12 direct-kernel typed
`BOOT_IMAGE_UNSUPPORTED` refusal. Isolation/host-guard evidence shows zero host
state diff and untouched host services/lab VMs.

**Not proven / remaining gaps:** a second direct-kernel image family (Ubuntu
Noble remains the only booted direct-kernel family; Debian 12 pristine image
is refused as unsupported); live snapshot/restore (covered separately by Wave
8b evidence, not re-run here); cross-host migration, explicitly
**blocked/unqualified** pending L1 `#1246` and a second node/artifact
distribution lane (not attempted; no seccomp/plaintext bypass); multi-node
artifact distribution; firmware full-agent-restart; the initial run's timing
measurements; and un-synced guest crash consistency (the guest marker calls
`sync` before emitting its line, and hard-reset consistency of un-synced guest
writes remains a non-claim). Direct-kernel remains **CODE-SUPPORTED,
UNQUALIFIED**, and `#1253` stays open until all remaining acceptance gaps,
including migration, are genuinely proven.

### Proposed issue text/comment (not posted)

The following comment/status text is proposed for `#1253` separately from this
evidence commit; it was not posted and the issue was not modified:

```text
Wave 9 L5 residual direct-kernel qualification evidence is recorded in
docs/evidence/adr-022-direct-kernel-1253.md (2026-12-29 addendum).

Candidate: 2cc9c7e6b757353de729d06a9b02c3995067a3b5, built with
`cargo build --release --workspace --locked` (Cargo.lock byte-identical).
Authoritative isolated run: /tmp/opencode/qual-1253-wave9-artifacts/run-20261229T143659Z
(deploy_rc=0, scenario_rc=0, 0 errors/warnings, 274 PASS; host guard diff 0
bytes; checksum manifest SHA256SUMS verified).

Proven on this run:
- full-stack chvctl -> BFF -> CP -> agent -> nwd direct-kernel import,
  prepare-boot, create/start/reboot/stop/start, cloud-init/userspace marker,
  and operator-updated nwd firewall policy with guest ping + exact HTTP token
  proof (26 bytes, gateway 10.200.0.1);
- full chv-agent SIGTERM restart with VMM survival and byte-verified persisted
  config, sidecar, boot-set manifest/objects, payload, cmdline, and platform
  identity;
- Ubuntu Noble and Debian 12 firmware lifecycle regression with guest network
  proofs;
- Debian 12 direct-kernel prepare-boot truthful typed refusal:
  HTTP 422 BOOT_IMAGE_UNSUPPORTED ("image does not expose the supported Linux
  boot links"); no synthetic image mutation.

Still unqualified / non-claims:
- second direct-kernel image family (Ubuntu Noble remains the only booted
  direct-kernel family);
- cross-host migration is blocked pending L1 #1246 and a second node/artifact
  distribution lane (no seccomp/plaintext bypass attempted);
- multi-node artifact distribution and firmware full-agent-restart;
- un-synced guest crash consistency remains a non-claim.

Direct-kernel remains CODE-SUPPORTED, UNQUALIFIED; #1253 stays open.
```
