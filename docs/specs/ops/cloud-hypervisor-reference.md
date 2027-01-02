# Cloud Hypervisor Reference

Version: v53.0 (qualified pin; downloaded by the CHV installers with sha256 verification)

The qualified integration and KVM-qualification pin is v53.0
(`scripts/integration/kvm-smoke.sh`, `scripts/integration/qual/env-preflight.sh`).
`scripts/install.sh` downloads the same v53.0 for fresh installs and verifies
the qualified sha256 digests before install. The installer/qualification
version split previously recorded as a reconciliation item (see the M2.5 KVM
qualification evidence under
`docs/evidence/production-readiness/v0.3.0-rc1/02-single-authority-cutover/`)
was resolved by pinning the installer to the qualified version.

**Pin history (disclosed):** the qualified pin was v43.0 until 2026-10-03,
when the #448 re-qualification campaign (decision D6, option (b)) moved it to
v53.0 after six evidence legs (anchor, serial re-check, M4.3 lifecycle, M4.6
migration, M4.2/M4.4/M4.5 smokes, security regression — campaign evidence:
`docs/evidence/vmm-requalification/v53.0/`). The former v43.0 pin's exposure
to CVE-2026-27211 and CVE-2026-45782 is closed at v53.0 (runtime proof for
CVE-2026-27211 — leg 06); no advisory affects v53.0 as of 2026-10-03.
"Upstream-only" annotations in this document refer to features present in
upstream releases **at or above the listed version** and absent from the
pinned v53.0; nothing here is a claim that CHV exercises them.

Source of truth (pinned to the v53.0 tag so it does not silently track main):
[Cloud Hypervisor API docs](https://github.com/cloud-hypervisor/cloud-hypervisor/blob/v53.0/docs/api.md)
OpenAPI spec (same v53.0 pin):
https://raw.githubusercontent.com/cloud-hypervisor/cloud-hypervisor/v53.0/vmm/src/api/openapi/cloud-hypervisor.yaml

## Binaries

| Binary | Download | Install path |
|--------|----------|-------------|
| `cloud-hypervisor-static` | https://github.com/cloud-hypervisor/cloud-hypervisor/releases/download/v53.0/cloud-hypervisor-static | `/usr/local/bin/cloud-hypervisor` |
| `ch-remote-static` | https://github.com/cloud-hypervisor/cloud-hypervisor/releases/download/v53.0/ch-remote-static | `/usr/local/bin/ch-remote` |

## Architecture

The CLI can only be used for **launching** cloud-hypervisor. Once running, all
control goes through the REST API (on the Unix socket) or ch-remote (which wraps
the REST API). The CLI cannot control a running VM.

```
              REST API                    Internal API
User ------> micro_http ----+
                             |
User ------> ch-remote -----+----------> VMM control loop
                             |
CLI  ------> clap ----------+
```

## CLI Options

```
cloud-hypervisor [OPTIONS]
```

| Flag | Description | Default |
|------|-------------|---------|
| `--cpus <cpus>` | `boot=<boot_vcpus>,max=<max_vcpus>,topology=<t>:<c>:<d>:<p>,kvm_hyperv=on\|off,max_phys_bits=<n>,affinity=<list>,features=<list>` | `boot=1,max_phys_bits=46` |
| `--platform <platform>` | `num_pci_segments=<n>,iommu_segments=<list>,serial_number=<sn>,uuid=<uuid>,oem_strings=<list>` (the v53 REST API `PlatformConfig` uses the canonical keys `system_serial_number`, `system_uuid`, and `oem_strings`; CHV emits only those canonical keys) | |
| `--memory <memory>` | `size=<size>,mergeable=on\|off,shared=on\|off,hugepages=on\|off,hugepage_size=<size>,hotplug_method=acpi\|virtio-mem,hotplug_size=<size>,hotplugged_size=<size>,prefault=on\|off,thp=on\|off` | `size=512M` |
| `--memory-zone <zone>` | Per-zone: `size=<size>,file=<path>,shared=on\|off,hugepages=on\|off,host_numa_node=<id>,id=<id>,hotplug_size=<size>,prefault=on\|off` (repeatable) | |
| `--firmware <firmware>` | Path to firmware (architecture-specific load, e.g. CLOUDHV.fd) | |
| `--kernel <kernel>` | Path to kernel or PVH-capable firmware (e.g. vmlinux) | |
| `--initramfs <initramfs>` | Path to initramfs image | |
| `--cmdline <cmdline>` | Kernel command line | |
| `--disk <disk>` | `path=<path>,readonly=on\|off,direct=on\|off,iommu=on\|off,num_queues=<n>,queue_size=<n>,vhost_user=on\|off,socket=<path>,bw_size=<bytes>,bw_one_time_burst=<bytes>,bw_refill_time=<ms>,ops_size=<io_ops>,ops_one_time_burst=<io_ops>,ops_refill_time=<ms>,id=<device_id>,pci_segment=<id>` (repeatable) | |
| `--net <net>` | `tap=<name>,ip=<ip>,mask=<mask>,mac=<mac>,fd=<fds>,iommu=on\|off,num_queues=<n>,queue_size=<n>,id=<id>,vhost_user=<bool>,socket=<path>,vhost_mode=client\|server,pci_segment=<id>,offload_tso=on\|off,offload_ufo=on\|off,offload_csum=on\|off` (repeatable) | |
| `--rng <rng>` | `src=<path>,iommu=on\|off` | `src=/dev/urandom` |
| `--balloon <balloon>` | `size=<size>,deflate_on_oom=on\|off,free_page_reporting=on\|off` | |
| `--fs <fs>` | virtio-fs: `tag=<tag>,socket=<path>,num_queues=<n>,queue_size=<n>,id=<id>,pci_segment=<id>` (repeatable) | |
| `--pmem <pmem>` | `file=<path>,size=<size>,iommu=on\|off,discard_writes=on\|off,id=<id>,pci_segment=<id>` (repeatable) | |
| `--serial <serial>` | `off\|null\|pty\|tty\|file=<path>\|socket=<path>` | `null` |
| `--console <console>` | `off\|null\|pty\|tty\|file=<path>,iommu=on\|off` | `tty` |
| `--device <device>` | VFIO passthrough: `path=<path>,iommu=on\|off,id=<id>,pci_segment=<id>` (repeatable) | |
| `--user-device <dev>` | Userspace device: `socket=<path>,id=<id>,pci_segment=<id>` (repeatable) | |
| `--vdpa <vdpa>` | `path=<path>,num_queues=<n>,iommu=on\|off,id=<id>,pci_segment=<id>` (repeatable) | |
| `--vsock <vsock>` | `cid=<cid>,socket=<path>,iommu=on\|off,id=<id>,pci_segment=<id>` | |
| `--pvpanic` | Enable pvpanic device | |
| `--numa <numa>` | `guest_numa_id=<id>,cpus=<ids>,distances=<list>,memory_zones=<list>,sgx_epc_sections=<list>,pci_segments=<list>` (repeatable; `sgx_epc_sections` removed upstream v48.0 — not in the pinned v53.0) | |
| `--watchdog` | Enable virtio-watchdog | |
| `-v` | Increase debug output level (repeatable) | |
| `--log-file <path>` | Log file path (stderr if not set) | |
| `--api-socket <socket>` | HTTP API Unix socket: `path=<path>` or `fd=<fd>` | |
| `--no-shutdown` | Keep the VMM process alive after a guest-triggered shutdown | disabled |
| `--event-monitor <monitor>` | Event file: `path=<path>` or `fd=<fd>` | |
| `--restore <restore>` | Restore from snapshot: `source_url=<url>,prefault=on\|off` | |
| `--seccomp <mode>` | `true\|false\|log` | `true` |
| `--tpm <tpm>` | TPM device: `socket=<path>` | |
| `--sgx-epc <epc>` | SGX EPC: `id=<id>,size=<size>,prefault=on\|off` (repeatable) — **removed upstream v48.0; not in the pinned v53.0** | |

**The CLI does NOT have `--user-data` or any cloud-init flag.** Cloud-init userdata must be injected via a seed disk image.

## REST API

Available as soon as cloud-hypervisor starts, on the Unix socket from `--api-socket`.

### VMM Actions

| Action | Endpoint | Request Body | Response Body | Prerequisites |
|--------|----------|-------------|---------------|---------------|
| Ping | `/vmm.ping` | N/A | `VmmPingResponse` | N/A |
| Shutdown VMM | `/vmm.shutdown` | N/A | N/A | VMM running |

### VM Actions

| Action | Endpoint | Request Body | Response Body | Prerequisites |
|--------|----------|-------------|---------------|---------------|
| Create VM | `/vm.create` | `VmConfig` | N/A | VM not created yet |
| Delete VM | `/vm.delete` | N/A | N/A | N/A |
| Boot VM | `/vm.boot` | N/A | N/A | Created but not booted |
| Shutdown VM | `/vm.shutdown` | N/A | N/A | VM booted |
| Reboot VM | `/vm.reboot` | N/A | N/A | VM booted |
| Power button | `/vm.power-button` | N/A | N/A | VM booted |
| Pause VM | `/vm.pause` | N/A | N/A | VM booted |
| Resume VM | `/vm.resume` | N/A | N/A | VM paused |
| Snapshot VM | `/vm.snapshot` | `VmSnapshotConfig` | N/A | **VM paused** |
| Coredump VM | `/vm.coredump` | `VmCoredumpData` | N/A | **Not supported by the pinned v53.0 build** — upstream requires x86_64, a paused VM, and a VMM built with `guest_debug`, which the pinned binary lacks (see note 8); intentionally not exposed via BFF/CLI/UI, and the legacy agent handler fails closed in core-managed mode |
| Restore VM | `/vm.restore` | `RestoreConfig` | N/A | Created but not booted |
| Resize VM | `/vm.resize` | `VmResize` | N/A | VM booted |
| Resize disk (available in the pinned v53.0 — added upstream v50.0, #7476; sent by the legacy `resize_disk` / attached-volume `resize_volume` paths — core-managed B3 step 1 offline attached resize grows storage without hot-plugging and never calls this endpoint; ADR-053 O2a implements a Core online path behind a default-false internal gate that calls this via `adapter.resize_disk` only after durable storage growth and authority recheck, where the agent does not advertise `online-volume-resize` and CP/BFF require the owning node's exact durable capability report (additive CP migration `0107_node_feature_capabilities.sql`), no UI/CLI, and no live-KVM qualification; default online resize remains refused; this endpoint is unit-tested against a fake VMM rather than live-KVM-qualified; `VmResizeDisk` body is `{"id":"<disk_id>","desired_size":<bytes>}` per the pinned v53.0 OpenAPI) | `/vm.resize-disk` | `VmResizeDisk` | N/A | VM created |
| Resize memory zone | `/vm.resize-zone` | `VmResizeZone` | N/A | VM booted |
| VM info | `/vm.info` | N/A | `VmInfo` | VM created |
| VM counters | `/vm.counters` | N/A | `VmCounters` | VM booted |
| Inject NMI | `/vm.nmi` (the v43.0 OpenAPI file carried a typo listing `/vmm.nmi`, corrected upstream; the real endpoint was always `/vm.nmi` — the pinned v53.0 OpenAPI carries the correct path) | N/A | N/A | VM booted |
| Add VFIO device | `/vm.add-device` | `VmAddDevice` | `PciDeviceInfo` | VM booted |
| Add disk (used by the existing dynamic `AttachVolume` runtime hotplug path; ADR-053 O2b implements the explicit online disk-attach path behind a default-false internal gate with exact attachment identity, observed device presence requirement, no stopped staging fallback, proven-not-applied unwind vs ambiguous `InspectRequired`, no UI/CLI, no token advertisement, and no live-KVM qualification) | `/vm.add-disk` | `DiskConfig` | `PciDeviceInfo` | VM booted |
| Add fs | `/vm.add-fs` | `FsConfig` | `PciDeviceInfo` | VM booted |
| Add pmem | `/vm.add-pmem` | `PmemConfig` | `PciDeviceInfo` | VM booted |
| Add net (ADR-053 O2c implements the distinct running-VM live NIC attach path behind a default-false internal gate: after nwd transactional port/tap/DHCP attach, runtime calls `adapter.add_net` with exact NIC id/tap/MAC, requires observed device presence, and atomically converges `vm-config.json`; no token advertisement, UI/CLI control, or live-KVM/guest-network qualification is claimed; default Core `AttachNetwork` remains stopped-only with stopped-only detach/replace) | `/vm.add-net` | `NetConfig` | `PciDeviceInfo` | VM booted |
| Add user device | `/vm.add-user-device` | `VmAddUserDevice` | `PciDeviceInfo` | VM booted |
| Add vdpa | `/vm.add-vdpa` | `VdpaConfig` | `PciDeviceInfo` | VM booted |
| Add vsock | `/vm.add-vsock` | `VsockConfig` | `PciDeviceInfo` | VM booted |
| Remove device | `/vm.remove-device` | `VmRemoveDevice` | N/A | VM booted |
| Receive migration | `/vm.receive-migration` | `ReceiveMigrationData` (`receiver_url`, optional additive `tls_dir` for `tcp:` mTLS — see note 9) | N/A | N/A |
| Send migration | `/vm.send-migration` | `SendMigrationData` (`destination_url`, optional additive `tls_dir` for `tcp:` mTLS, plus CHV tuning fields — see note 9) | N/A | VM booted + shared mem or hugepages |

### REST API Examples

Create a VM:
```bash
curl --unix-socket /tmp/ch.sock -i \
     -X PUT 'http://localhost/api/v1/vm.create' \
     -H 'Accept: application/json' \
     -H 'Content-Type: application/json' \
     -d '{
         "cpus":{"boot_vcpus": 4, "max_vcpus": 4},
         "payload":{"kernel":"/opt/clh/kernel/vmlinux", "cmdline":"console=ttyS0 root=/dev/vda1 rw"},
         "disks":[{"path":"/opt/clh/images/focal.raw"}],
         "rng":{"src":"/dev/urandom"},
         "net":[{"ip":"192.168.10.10", "mask":"255.255.255.0", "mac":"12:34:56:78:90:01"}]
     }'
```

Boot, info, reboot, shutdown:
```bash
curl --unix-socket /tmp/ch.sock -i -X PUT 'http://localhost/api/v1/vm.boot'
curl --unix-socket /tmp/ch.sock -i -X GET 'http://localhost/api/v1/vm.info'
curl --unix-socket /tmp/ch.sock -i -X PUT 'http://localhost/api/v1/vm.reboot'
curl --unix-socket /tmp/ch.sock -i -X PUT 'http://localhost/api/v1/vm.shutdown'
```

## How CHV launches Cloud Hypervisor

CHV does not configure the VM on the cloud-hypervisor command line. The agent
spawns the VMM with `--no-shutdown` and the API socket, with stdout discarded
and stderr appended to `cloud-hypervisor.stderr.log` in the VM runtime directory
(`crates/chv-agent-runtime-ch/src/process.rs`):

```bash
cloud-hypervisor --no-shutdown --api-socket /var/lib/chv/agent/vms/{vm_id}/vm.sock
```

With this option, a **guest-initiated** poweroff leaves Cloud Hypervisor running
and reports the VM in a terminal state. A later start calls `/vm.boot` on that
same VMM; the agent still re-spawns and re-creates the VM when the VMM itself
exited unexpectedly.

An **explicit operator `StopVm`** is different: after the bounded ACPI graceful
window it requests `/vmm.shutdown`, verifies actual process death, and falls
back to the identity-checked SIGKILL path if needed. A successful stop removes
the runtime entry and vsock relay and rotates `console.log` to
`console.log.last`; the next start re-derives the VM from the persisted create
payload and spawns a fresh VMM. Delete uses the same verified VMM teardown,
with artifact removal. Force stop continues to use the verified kill path. A
refused or ineffective kill restores the live runtime entry and fails the
operation rather than reporting success over a surviving VMM.

The lifecycle regression tests are in
[`process.rs`](../../../crates/chv-agent-runtime-ch/src/process.rs); the KVM
lifecycle qualification checks explicit-stop VMM absence and fresh-VMM respawn
in [`m4.3-lifecycle.sh`](../../../scripts/integration/qual/m4.3-lifecycle.sh).
Verification status and the high-risk lifecycle disclosure are recorded in
[`issue-457-no-shutdown.md`](../../evidence/issue-457-no-shutdown.md).

The VM itself is then created over the **REST API**: the agent builds the full
`VmConfig` JSON (cpus, memory, payload — firmware or kernel —, disks including
the cloud-init seed ISO, net `tap`/`mac` pairs, serial, and console) and PUTs
it to `/api/v1/vm.create` on that socket via its HTTP client
(`ch_api_request_with_body` → `PUT /api/v1/vm.create`,
`crates/chv-agent-runtime-ch/src/process.rs`; any non-200/204 response kills
the child — a half-created VM is never left running). Before the create call
the agent waits up to 10 s for the API socket to appear and persists the VMM
pid plus the exact `vm.create` payload, so adoption and respawn can recover a
VM whose agent died between spawn and create.

### Stable SMBIOS platform identity (#1250)

CHV owns one stable SMBIOS platform identity per VM. The control plane stores
the canonical lowercase RFC-4122 v4 `system_uuid` in
`vm_desired_state.platform_uuid` (CP migration
`0110_vm_platform_identity.sql` adds the nullable column and backfills every
existing row once). BFF/gRPC create paths assign the UUID at create time, and
dispatch/migration guarantees an existing row receives one exactly once; a
persisted UUID is never regenerated or overwritten by later upserts.

The identity travels through the control-plane agent spec, Core
`VmDefinition.platform`, agent `VmSpec.platform`, cache projection, migration
destination definitions, and `vm-config.json`. When present, the agent emits a
single `platform` object in the `/vm.create` payload using the canonical v53
REST API keys:

```json
{
  "platform": {
    "system_uuid": "<canonical lowercase UUID>",
    "system_serial_number": "<chv vm_id>",
    "oem_strings": ["<optional printable ASCII string>"]
  }
}
```

`system_serial_number` is always the durable CHV VM id (`1..=64` printable
ASCII bytes, no controls/NUL). `oem_strings` is optional, at most 8 entries of
`1..=64` printable ASCII bytes each, and is omitted when empty. CHV never
emits the legacy REST aliases `uuid` or `serial_number`. An existing
`platform.kvm_hyperv` setting is merged into the same `platform` object rather
than overwriting it; when a VM has no platform identity (pre-#1250 state), the
create payload keeps its pre-change bytes and contains only the optional
`kvm_hyperv` shape.

Identity applies to guest-visible SMBIOS at VM creation/cold boot or VMM
respawn. Assigning identity to an existing VM is a metadata-only Core update:
the agent atomically rewrites only the persisted next-boot `vm-config.json`
(and retires a tracked non-running VMM so the next start respawns from it); it
does not touch a live VMM, and the guest sees the new UUID/serial on its next
cold boot or respawn; no running guest is retroactively changed. Pre-existing
matching no-identity snapshot/persisted pairs remain accepted unchanged rather
than being silently rewritten. New snapshots, restores, and migrations preserve
and compare the canonical identity (legacy aliases normalize for comparison, but
drift, introduction, or removal is refused).

Rollout boundary: older agents ignore the additive `platform` field in
`VmSpec`, so control plane and agents must be upgraded together for newly
created VMs to receive identity. This change does not claim or perform an
agent rollout, and live guest qualification of `dmidecode -s system-uuid` /
`dmidecode -s system-serial-number` remains a separate KVM qualification step.

**Console/display scope:** pinned Cloud Hypervisor v53 exposes serial and
virtio-console configuration in this tree but no emulated VGA/graphical
display or VNC/SPICE endpoint. CHV's agent, console server, BFF, and WebUI are
serial-only; graphical VGA/display support requires a separate display/VFIO
architecture decision and is explicitly out of scope. Do not infer guest
keyboard Ctrl-Alt-Del from serial bytes.

### Per-disk I/O QoS (#1258)

CHV enforces storage I/O QoS with **Cloud Hypervisor per-disk token buckets**
(`DiskConfig.rate_limiter_config` emitted in `/vm.create` disk objects and in
live `/vm.add-disk` bodies), **not** host cgroups or any agent-side limiter.
The durable intent is stored per volume in CP migration
`0111_volume_disk_qos.sql` (`volumes.max_bytes_per_sec`, `max_iops`,
`max_bytes_burst`, `max_iops_burst`) and is carried through CP desired-state
refresh/dispatch, `volume_spec_json`, agent `DiskSpec`,
`StorageAttachmentRef`, `vm-config.json`, clone materialization, and
restore/migration comparison.

Units and mapping:

- All rates are **per second**. `max_bytes_per_sec` is bytes/s and maps to
  `rate_limiter_config.bandwidth.size`; `max_iops` is I/O operations/s and
  maps to `rate_limiter_config.ops.size`.
- Every emitted bucket includes `refill_time: 1000` (milliseconds), so bucket
  `size` is numerically the declared per-second rate.
- `max_bytes_burst` / `max_iops_burst` are optional one-time allowances mapped
  to `bandwidth.one_time_burst` / `ops.one_time_burst`. A burst requires its
  matching sustained rate and must be positive. `one_time_burst` is omitted
  when unset.
- Values must be positive and fit SQLite's signed 64-bit integer.
- Absent, null, or all-absent QoS means **no QoS configured**; CHV omits the
  `rate_limiter_config` key entirely so unconfigured disk payloads and
  persisted `vm-config.json` bytes are unchanged from pre-#1258 behavior.

Exact Cloud Hypervisor shape when both dimensions and one burst are set:

```json
{
  "rate_limiter_config": {
    "bandwidth": {
      "size": 104857600,
      "one_time_burst": 2097152,
      "refill_time": 1000
    },
    "ops": {
      "size": 5000,
      "refill_time": 1000
    }
  }
}
```

Backend support and refusal boundaries:

- Qualified here at the configuration/serialization layer for **virtio-blk**
  disks created by CHV (`/vm.create` and `/vm.add-disk`). The runtime validates
  QoS when building create payloads, when live-adding a disk, and when
  persisting/verifying `vm-config.json`; malformed or incoherent QoS fails
  closed before any VMM mutation.
- Cloud Hypervisor v53 does not support `rate_limiter_config` on vhost-user
  disks. Restore/snapshot normalization keeps the presence of an explicit
  rate-limiter object (even an empty object) observable and rejects
  `rate_limiter_config` on vhost-user devices; CHV never emits QoS into a
  vhost-user disk payload.
- Live replay / restore / migration compare the **normalized** token-bucket
  JSON (defaults omitted, `one_time_burst` null normalized away). A persisted
  vs requested QoS mismatch fails closed (`RefuseRateLimiterMismatch` on live
  replay, `MIGRATION_DISK_SPEC_UNRESOLVED` on migration source validation)
  rather than silently changing a live/guest-visible device.

Live-change limitation and update behavior:

- QoS changes (BFF `POST /v1/volumes/mutate` action `update_qos`, `chvctl
  volume update-qos`, and the volume UI) update durable volume desired state
  only. CHV emits QoS into a disk payload when the disk is created or newly
  attached; start/respawn replays the existing `vm-config.json` and reboot uses
  the existing VMM config, so changes for an existing attached disk take effect
  only after **detach/re-attach** or **VM recreation/new attachment**. CHV does
  **not** apply QoS changes to a live running disk and does not claim
  live-change support.
- `chvctl vm disk add` and `chvctl volume create` accept `--max-bytes-per-sec`,
  `--max-iops`, `--max-bytes-burst`, and `--max-iops-burst`; QoS is optional.
  `chvctl volume update-qos <volume_id> ...` replaces the whole configuration
  (all fields absent clears it; `--clear` is explicit and mutually exclusive
  with QoS flags) and optionally accepts `--expected-generation`.

Rollback and qualification boundary:

- Migration `0111_volume_disk_qos.sql` is additive (nullable columns only);
  historical migrations and pinned hashes are untouched. Rolling back to a
  pre-#1258 build leaves the extra columns harmless and inert; any QoS already
  written into `vm-config.json` stops being regenerated once disks are
  recreated by the older build, and durable QoS can be cleared first with
  `update_qos` (`qos: null`) if desired. No destructive schema rollback is
  required.
- **Qualification non-claim:** this change adds unit/contract coverage for
  validation, persistence, exact token-bucket JSON, create and live
  `/vm.add-disk`, and restore/migration mismatch refusal. It does **not**
  claim live guest `fio` ±10% cap qualification; that KVM/guest measurement
  has not been performed and remains a separate qualification step.

**Serial console:** the shipped default serial mode is **Socket**, not tty —
the `vm.create` payload carries
`{"mode": "Socket", "socket": "/var/lib/chv/agent/vms/{vm_id}/serial.sock"}`,
and cloud-hypervisor binds that listener during `vm.create` while the agent
connects to it as a client right after (`DEFAULT_SERIAL_MODE`, `crates/chv-common/src/hypervisor.rs`;
seeded Pty defaults were flipped to Socket by control-plane migration
`cmd/chv-controlplane/migrations/0055_serial_socket_default.sql`). Pty remains
available as an explicit global/per-VM tuning (`hv.serial_mode`) for
interactive kernel debugging. Console mode defaults to `Off`.

After spawning, the VM is controlled entirely via the HTTP API on the Unix socket.
The CHV agent uses direct HTTP requests; operators can use `ch-remote` for manual interaction.

## Important Notes for CHV Development

1. The CLI is for **launching only**. All runtime control uses the REST API.
2. There is **no `--user-data` flag**. Cloud-init must use a seed disk.
3. `--firmware` is for UEFI boot (CLOUDHV.fd); `--kernel` is for direct kernel boot (vmlinux).
4. `--net` requires a pre-created tap device (nwd creates these via `ip tuntap add`).
5. `--api-socket` creates the Unix socket used by ch-remote and the CHV agent.
6. **Snapshots require the VM to be paused first** (`/vm.pause` then `/vm.snapshot`).
7. **Restore requires the VM to be in Created-but-not-booted state** (`/vm.restore`).
8. **VM coredump is not supported by the pinned v53.0 binary.** Upstream
   `/vm.coredump` requires x86_64, a paused VM, and a VMM built with the
   `guest_debug` feature. Verified on 2026-12-25 against
   `/usr/local/bin/cloud-hypervisor` (v53.0, sha256
   `448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc`):
   a temporary `--api-socket` VMM started with no VM booted answered
   `/api/v1/vmm.ping` with `"features":["io_uring","kvm","mshv"]` — no
   `guest_debug`. CHV therefore treats `vm.coredump` / `CoredumpVm` as
   unsupported: it is intentionally not exposed via BFF, CLI, or UI, and the
   legacy `coredump_vm` agent handler fails closed (`unimplemented`) in
   core-managed mode.
9. **Native TLS migration (`tls_dir`) is available in the pinned v53.0.** Both
   `SendMigrationData` and `ReceiveMigrationData` accept an additive optional
   `tls_dir` (pinned v53.0 OpenAPI; `vm-migration/src/tls.rs`), used only with
   `tcp:` migration URLs — v53 rejects combining `tls_dir` with `unix:`. The
   source directory requires regular readable `ca-cert.pem`,
   `client-cert.pem`, `client-key.pem`; the destination requires `ca-cert.pem`,
   `server-cert.pem`, `server-key.pem`. v53 uses mutual TLS: the client verifies
   the destination chain against `ca-cert.pem` and verifies the destination host
   from the TCP URL (IPv4/hostname or bracketed IPv6) against the server
   certificate SAN; the server verifies the client chain against `ca-cert.pem`
   (no client CN/node-id pinning in v53). Private keys should be mode `0600`.
   CHV adoption is governed by
   [ADR-056](../adr/056-migration-memory-stream-tls.md) (implemented
   fail-closed in #1246; unqualified). The current tree requires native mTLS
   for every `tcp:` stream under mandatory D-CL7 isolation with no plaintext
   fallback, and `unix:` is unchanged. The 2026-12-30 lab run is historical
   partial supporting evidence only: an unmanaged direct-CH D-CL7 cross-host
   TLS migration passed with 47,136 parsed TLS records, zero plaintext/canary
   hits, and guest continuity (346 heartbeats); wrong-CA and live CP
   `MIGRATION_NETWORK_UNISOLATED` refusals were captured; and
   restart-triggered rotation and advertise/inventory ordering were observed.
   A full-stack Core-managed shared-storage migration failed pre-send on two
   baseline `93c7afe9` defects (fixed later by `#1380`). On 2027-01-01, PR
   `#1428` merged the
   [Q1/W1.3 evidence](../../evidence/migration-tls-q1-qualification-1efaf7d0.md)
   on tested baseline `1efaf7d0`: exercised narrowed Core-managed shared-storage
   scope PASS (including migration with PCAP/plaintext scans, cancel,
   failure/cleanup/retry, isolation and mismatched-CA refusals,
   rotation/advertise ordering, orphan sweep/reaper convergence, D-CL7
   direct-CH TLS/wrong-CA/boundary/seccomp/guest continuity, host security
   regression, and fresh advisory snapshot); `#1396` closed 2027-01-01; `#1427`
   fixed clean-install CP-role firmware provisioning. W1.3/Q1 remains **NOT
   QUALIFIED** pending G1 approver dispositions, G2 review/security acceptance,
   advisory-discharge plan §5 exit criteria disposition, G3 maintainer
   approval, and D1. The production-default pin remains v53.0 with visible
   high-severity advisory exposure (`GHSA-3r3x-6hgg-2m38`;
   `GHSA-v7p5-939x-236r` / `CVE-2026-149223`), and no qualification claim, pin
   move, advisory closure, or `#1262` row adoption is made. The historical lab
   record is in the plan merged via
   [PR #1374](https://github.com/o3kio/chv/pull/1374) (branch
   `evidence/1246-live-lab-20261230`, commit `4ce01b58`; merged to `main` as
   `2a24e669`).

## Post-v53 upstream feature tracking (`#1262`)

The upstream `main` OpenAPI contains capabilities absent from the pinned
v53.0. The 2026-12-29 maintainer decision
([`2026-12-29-wave9-maintainer-decisions.md`](../../plans/2026-12-29-wave9-maintainer-decisions.md)
§3.7) folds per-row evaluation into the next deliberate `#1246` candidate/re-pin
decision, records each row's final disposition here as adopt/defer/won't-do,
and authorizes no independent `#1262` code lane or feature implementation.

**Candidate/re-pin decision — 2026-12-30 r4:** the patched v54.2 candidate
completed the r4 six-leg campaign at leg/harness tier, including the fixed
M4.2 clean-install leg and adapter/runtime-level live migration TLS, but the
full `#1246` L1 exit criteria are **not** satisfied. The 2026-12-30 lab run
recorded unmanaged direct-CH D-CL7 cross-host TLS migration plus wrong-CA and
CP isolation-preflight refusals and restart-triggered rotation/advertise
ordering as historical partial supporting evidence only; the full-stack
Core-managed shared-storage attempt failed pre-send on baseline defects fixed
later by `#1380`. On 2027-01-01, PR `#1428` merged the
[Q1/W1.3 evidence](../../evidence/migration-tls-q1-qualification-1efaf7d0.md)
on `1efaf7d0`: exercised narrowed Core-managed shared-storage scope PASS, not
qualified pending G1 approver dispositions, G2 review/security acceptance,
advisory-discharge plan §5 exit criteria disposition, G3 maintainer approval,
and D1. The production-default pin remains **v53.0** with visible advisory
exposure. See the
[r4 evidence record](../../evidence/vmm-requalification/v54.2-restart-syscall-patched-requal-r4/README.md).
Because the candidate is not qualified and the pin does not move, **no row is
adopted** at this decision. The table below records the final per-row
disposition (adopt/defer/won't-do) at this candidate/re-pin decision with
rationale and non-claims. `Defer` rows require a future qualified re-pin
decision and named operator need before any implementation is scheduled;
`Won't-do` rows are rejected for the CHV product surface at this decision.
No independent `#1262` code lane or feature implementation is authorized.

| Upstream feature (post-v53.0) | Value for CHV | Final disposition at 2026-12-30 r4 candidate/re-pin decision |
|---|---|---|
| `GET /vm.balloon-stats` | Guest memory pressure metrics; complements the balloon (#1254) | **Defer** — not present in pinned v53.0; complement to balloon #1254 is not a qualified need yet. No balloon-stats API/capability/claim now. |
| `PUT /vm.cancel-migration` | Clean operator cancel for E09 (#871), instead of relying on timeout | **Defer** — not present in pinned v53.0; E09 remains gated on its prerequisites and a qualified live migration baseline. No cancel-migration surface/claim now. |
| `SendMigrationData.memory_mode = MemFDs` + `preserve_source` | Fast same-node VMM upgrade/handoff; relevant to rolling upgrade (#872) | **Defer** — not present in pinned v53.0; E10 waits for qualified E09 and migration TLS qualification. No MemFDs/preserve-source handoff claim. |
| `VmSnapshotConfig.mode = Delta` | Incremental VM snapshots; relevant to backup (#873) | **Defer** — not present in pinned v53.0; E11 route fence retained and incremental snapshot backup is not implemented. No delta-snapshot claim. |
| `MemoryRestoreMode = CopyOnWrite`, `OnDemandNoBackgroundFetchPages` | Faster clones from snapshot | **Defer** — not present in pinned v53.0; no qualified clone/restore performance need or evidence. No CoW/on-demand restore claim or default change. |
| Console modes `Tcp`, `Tee` | Tee keeps the durable console log while serving interactive I/O | **Defer** — not present in pinned v53.0; existing BFF console relay/boot-log path is unchanged. No console `Tcp`/`Tee` adoption or capability advertisement. |
| `CpusConfig.profile`, `x-cpuid-overrides` | Stable CPU model across heterogeneous hosts, for a migration-compatibility baseline | **Defer** — not present in pinned v53.0 and requires a qualified cross-host migration baseline and named operator need. No CPU-model compatibility claim. |
| `cpus.kvm_hint_realtime` | Latency-sensitive guests | **Won't-do** — rejected for the CHV product surface at this decision: no named operator requirement or realtime host-qualification plan, and it would add host latency-tuning coupling. Revisit only with a separate named need, ADR, and qualification plan; no realtime claim. |
| `platform.vm_type = SevSnp`, extended SMBIOS fields | Replaces deprecated `sev_snp`; richer identity | **Defer** — not present in pinned v53.0; `#1261` AMD SEV-SNP remains deferred pending hardware/firmware lab and product decision. No SEV-SNP or extended-SMBIOS claim. |
| `MemoryZoneConfig.snapshot_policy = Skip` | Exclude zones from snapshots | **Defer** — not present in pinned v53.0; snapshot-policy zones are not adopted and slice 4 NUMA/zones remains deferred. No snapshot-policy feature claim. |
| `ImageType.FlatVmdk`, `LockGranularity` | VMware import (#186), safer shared-disk locking | **Defer** — neither is present in pinned v53.0; `#186` VMware adoption remains deferred after the baseline, and shared-disk locking is not adopted now. No VMDK-import or lock-granularity claim. |
| `DiskConfig.guest_block_size`, `pci_device_id` | 4K-native disks, stable PCI addressing | **Defer** — not present in pinned v53.0; no named operator need or migration/PCI-identity qualification evidence. No 4K-disk or PCI-identity claim. |

These rows are tracking notes only: no feature is advertised, implemented, or
qualified by this section, and any future adopted row requires its own
implementation issue, ADR/qualification plan, and evidence before a capability
claim. The `#1262` umbrella remains open for tracking; no independent `#1262`
code lane is authorized, and no feature work starts from these dispositions
without a qualified re-pin decision.

## CHV dual VM boot model (ADR-022 / boot contract v1)

CHV maps two Cloud Hypervisor boot paths through the durable
[`chv-vm-boot-contract-v1`](../contracts/chv-vm-boot-contract-v1.md) contract
([ADR-022](../adr/022-dual-vm-boot-model.md)):

- **Firmware boot** remains the default and maps only to Cloud Hypervisor
  `payload.firmware` from a verified firmware artifact reference
  (`application/vnd.chv.boot.firmware`). New v1 firmware VM rows persist the
  firmware content identity (digest, size, media type, architecture), not the
  configured host path. Firmware boot keeps its existing qualification status;
  ADR-022 does not upgrade or downgrade it.
- **Direct kernel boot** (`boot_mode = direct_kernel`) is Linux-only v1 and
  maps to `payload.kernel`, optional `payload.initramfs`, and `payload.cmdline`
  from one atomic verified boot-set manifest. It is **CODE-SUPPORTED,
  UNQUALIFIED** until the real-KVM qualification gates in contract §22 pass.
  Firmware remains the default. Direct-kernel failures (missing artifact,
  digest/size mismatch, wrong architecture, missing set) fail closed with typed
  preconditions before VMM mutation and never fall back to firmware.

Boot artifacts are resolved from a node-local managed content-addressed store
(default `/var/lib/chv/boot-artifacts`, derived from the agent runtime
directory). The public API/CLI selects artifacts by durable image/boot-set
identity only; it does not accept kernel, initramfs, or firmware host paths.

**High-risk disclosure / non-claims:** boot artifact trust, digest verification,
snapshot/restore, and migration destination resolution are high-risk paths.
Verification here proves local content identity and fail-closed refusal, not
supply-chain signatures. Direct-kernel v1 does not claim Windows support,
Secure Boot, artifact signatures, automatic tracking of in-kernel updates
installed inside a mutable guest root, arbitrary host-path operator escape
hatches, or a boot-time SLO/default-mode change. Multi-node artifact
distribution/remote fetch is not implemented in v1: a destination or restored
node without the exact referenced local artifact refuses with a typed
precondition. See [`docs/evidence/adr-022-direct-kernel-1253.md`](../../evidence/adr-022-direct-kernel-1253.md)
for the qualification evidence and exact blockers. Live snapshot/restore and
cross-host migration qualification evidence (including the current
snapshot-destination-directory blocker and unproven restore/migration scope) is
in [`docs/evidence/adr-022-direct-kernel-1253-snapshot-migration.md`](../../evidence/adr-022-direct-kernel-1253-snapshot-migration.md).
