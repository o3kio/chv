# CHV VM boot contract v1

**Status:** Proposed  
**Authority:** ADR-022  
**Purpose:** define the normative VM boot-mode and boot-artifact contract

## 1. Scope

This contract defines how CHV represents and executes VM boot configuration.

It covers two modes:

- firmware boot;
- direct kernel boot.

This contract covers durable VM state, artifact identity, runtime resolution, compatibility, and qualification.

This contract does not define the root-volume format. Storage attachments remain authoritative for VM disks.

## 2. Normative terms

The key words **MUST**, **MUST NOT**, **SHOULD**, and **MAY** are normative.

Use these product terms:

| Term | Meaning |
|---|---|
| VM boot mode | The semantic method CHV uses to start the operating system. |
| Firmware boot | Cloud Hypervisor loads firmware. The VM boot loader selects the kernel and initramfs. |
| Direct kernel boot | Cloud Hypervisor loads a Linux kernel directly. CHV also supplies the optional initramfs and command line. |
| Boot artifact | Immutable boot material identified by digest. |
| Boot artifact set | Immutable manifest that binds a direct-kernel kernel and optional initramfs to image compatibility metadata. |
| Resolved boot payload | Node-local paths produced from durable artifact identities immediately before VMM mutation. |

Do not use `ISO boot`, `external kernel boot`, `fast boot`, or `normal boot` as API or contract terms.

## 3. Boot-mode values

The durable and HTTP/JSON value is:

| Mode | JSON value | CLI value |
|---|---|---|
| Firmware boot | `firmware` | `firmware` |
| Direct kernel boot | `direct_kernel` | `direct-kernel` |

A new VM definition MUST contain one explicit mode.

CHV MUST NOT infer a new VM's mode from optional field presence after the v1 cutover.

## 4. Artifact reference

A v1 boot-artifact reference has this logical shape:

~~~json
{
  "digest": "sha256:<64 lowercase hex>",
  "size_bytes": 123456,
  "media_type": "application/vnd.chv.boot.kernel",
  "architecture": "x86_64"
}
~~~

The required fields are:

| Field | Rule |
|---|---|
| `digest` | MUST use `sha256:<64 lowercase hex>`. |
| `size_bytes` | MUST be greater than zero. |
| `media_type` | MUST identify the artifact kind. |
| `architecture` | MUST match the VM execution architecture. |

The v1 media types are:

- `application/vnd.chv.boot.firmware`
- `application/vnd.chv.boot.kernel`
- `application/vnd.chv.boot.initramfs`
- `application/vnd.chv.boot-set+json`

A digest identifies content. A display name MUST NOT be used as integrity identity.

## 5. Boot artifact set

Direct kernel boot references a boot artifact set.

The manifest has this logical shape:

~~~json
{
  "version": 1,
  "architecture": "x86_64",
  "kernel_release": "6.8.0-000-generic",
  "source_image_digest": "sha256:<image digest>",
  "kernel": {
    "digest": "sha256:<kernel digest>",
    "size_bytes": 12345678,
    "media_type": "application/vnd.chv.boot.kernel",
    "architecture": "x86_64"
  },
  "initramfs": {
    "digest": "sha256:<initramfs digest>",
    "size_bytes": 23456789,
    "media_type": "application/vnd.chv.boot.initramfs",
    "architecture": "x86_64"
  }
}
~~~

`initramfs` MAY be absent.

The set itself is content-addressed. `BootArtifactSetRef.digest` is the SHA-256 digest of the canonical manifest bytes.

CHV MUST resolve the kernel and initramfs from the same set.

CHV MUST NOT combine artifacts from different sets during VM start.

The manifest MUST record the source image digest when the set came from an imported image.

## 6. Firmware boot shape

The canonical firmware shape is:

~~~json
{
  "version": 1,
  "mode": "firmware",
  "firmware": {
    "digest": "sha256:<firmware digest>",
    "size_bytes": 1234567,
    "media_type": "application/vnd.chv.boot.firmware",
    "architecture": "x86_64"
  }
}
~~~

Rules:

- `firmware` is required.
- `boot_set` is forbidden.
- `cmdline` is forbidden at the CHV boot layer.
- CHV MUST map the resolved firmware path to Cloud Hypervisor `payload.firmware`.
- The VM disk owns its boot-loader, kernel, initramfs, and kernel command line.

Implementation note (not a qualification claim): the firmware shipped by
`scripts/install.sh` is the Cloud Hypervisor edk2 UEFI firmware
(`ch-97eeb7b09`: `CLOUDHV.fd` on x86_64, `CLOUDHV_EFI.fd` on aarch64). Firmware
boot therefore requires an image with an EFI system partition and a
bootloader; images that only carry a BIOS boot partition need explicit
direct-kernel boot. There is no silent fallback between the modes (§12).
Firmware boot keeps its existing evidence status; this note does not qualify
it.

### 6.1 Firmware boot image-shape preflight

A firmware-boot create MUST run this preflight before any VMM process or its
API socket is created. The create's transient runtime directory and prepared
volume/NIC sessions may already exist when the adapter refuses; the refusal
MUST unwind them, so no VMM, API socket, or attachment is left behind.

A create is refused only when **every** attached disk yields a definitive
partition-table verdict (`ESP found` or `no ESP`) and none exposes an EFI
system partition (ESP). Verdicts are applied in this order:

1. an ESP on **any** disk accepts the target, even if another disk cannot be
   probed;
2. otherwise, a probe error on any disk refuses with
   `BOOT_ARTIFACT_PROBE_FAILED`;
3. otherwise, any indeterminate disk accepts the target with a warning that
   bootability was not proven, even when another disk is a definitive no-ESP
   verdict: the boot volume may be the disk that was not inspected;
4. otherwise, every disk is a definitive no-ESP verdict, so the create is
   refused with `BOOT_ARTIFACT_MISSING_ESP`.

Data disks are allowed to have none.

The inspection is bounded to partition-table metadata (LBA0, the GPT header,
the GPT entry array, and a GPT partition's first sector for FAT detection).
It recognises:

- a raw GPT whose entry array contains the ESP type GUID
  `C12A7328-F81F-11D2-BA4B-00A0C93EC93B`;
- a raw MBR with partition type `0xEF`;
- a direct ext4 filesystem (magic `0xEF53` at offset 1024) as definitive
  no-ESP evidence, because ext4 cannot be an ESP.

The GPT header is located at byte 512 for 512-byte logical sectors. If the
signature is absent there, the parser also tries byte 4096 (4Kn) and scales
the entry-array and partition LBAs by 4096. The parser reads the 92-byte
header prefix, accepts a `HeaderSize` from 92 up to the selected logical
sector size, then reads and CRCs the full header (a 4Kn header may be 4096
bytes). This is parser support only: 4Kn is not real-KVM qualified by this
contract.

The following shapes are **indeterminate**, not rejections:

- a partitionless, zeroed, unknown, or FAT-like image other than a direct
  ext4 filesystem (a FAT superfloppy may itself be an ESP). A plausible FAT
  BPB at LBA0 (valid bytes-per-sector, power-of-two sectors-per-cluster,
  non-zero reserved sectors, one or two FATs, and a non-zero total sector
  count) plus the `0x55AA` signature is classified as a FAT superfloppy
  before bytes `446..510` are interpreted as an MBR partition table;
- a qcow2 container (magic or declared) or a disk with a declared non-raw
  image type;
- an MBR partition of a FAT type;
- a GPT partition that is not the ESP type but whose first sector carries a
  FAT boot sector (`FAT12`/`FAT16`/`FAT32` label plus the `0x55AA`
  signature), because edk2 may boot a removable-media FAT partition;
- a GPT partition whose first sector could not be read for FAT inspection.

Only a GPT with no ESP and no FAT-like (or uninspectable) partition is a
definitive no-ESP verdict. When every attached disk is indeterminate, the
create is accepted but the agent logs the indeterminate disk(s) and that
bootability was not proven.

The typed refusal codes are:

| Code | Meaning | gRPC status |
|---|---|---|
| `BOOT_ARTIFACT_MISSING_ESP` | Every attached disk is a definitive no-ESP verdict. | `FAILED_PRECONDITION` |
| `BOOT_ARTIFACT_PROBE_FAILED` | No disk exposed an ESP, and at least one artifact was unreadable or a protective-MBR GPT was malformed/truncated. | `INTERNAL` |

Both are deterministic pre-VMM refusals and MUST NOT be treated as retryable
create failures. The legacy authority records the exact code (with no display
suffix) in the runtime `last_error`, because the control plane persists that
value as `operations.error_code` when it terminally fails a non-retryable
create. Its direct create status message keeps a human-readable `"{code}:
{display}"` prefix and maps the ESP refusal to `FAILED_PRECONDITION`. These
surfaces are text, not a structured machine-typed field.

This preflight is an artifact-shape inspection, not a boot guarantee: an
image that exposes an ESP can still fail to boot, and this contract makes no
real-KVM qualification claim for the preflight. Boot-liveness enforcement is
a separate concern.

## 7. Direct kernel boot shape

The canonical direct-kernel shape is:

~~~json
{
  "version": 1,
  "mode": "direct_kernel",
  "boot_set": {
    "digest": "sha256:<manifest digest>"
  },
  "cmdline": "console=ttyS0 console=hvc0 root=/dev/vda1 rw"
}
~~~

Rules:

- `boot_set` is required.
- `cmdline` is required and MUST NOT be empty after trimming.
- `firmware` is forbidden.
- The referenced set MUST contain a kernel.
- The referenced set MAY contain an initramfs.
- CHV MUST map the kernel to Cloud Hypervisor `payload.kernel`.
- CHV MUST map the initramfs to `payload.initramfs` when present.
- CHV MUST map `cmdline` to `payload.cmdline`.
- CHV MUST NOT add `payload.firmware`.

Direct kernel boot is Linux-only in v1.

## 8. Root volume separation

The VM boot contract never owns the root volume.

The root volume remains a normal storage attachment.

A direct-kernel boot definition can therefore use the same root volume as firmware boot.

Changing boot mode MUST NOT copy or rewrite the root volume as an implicit side effect.

Image preparation MAY read an image to extract boot artifacts. It MUST NOT patch the image to satisfy direct kernel boot.

### 8.1 Seed image sizing

When the root volume is provisioned from a seed image, the requested capacity
(`disk_size_gb` at the VM-create surface, `size_bytes` on the agent disk spec)
MUST be at least the length the seed will occupy once materialized:

- a raw seed's on-disk length;
- a qcow2 seed's **virtual** size (the conversion output), not its smaller
  container length.

A smaller request MUST be refused before the agent journals the create (the API
has already accepted the operation): on the `legacy` authority path the agent's
generation-1 preflight returns an in-band `Failed` / `INVALID_ARGUMENT` ack
naming the requested and seed sizes; the core-managed path already refuses
deterministically at create. The VM MUST NOT be advertised as `Running` when the
seed cannot be materialized, and a terminal create failure MUST release only
boot volumes that were never materialized (see the #792 retention contract).

The preflight applies only when the destination artifact does not exist yet —
the same condition under which stord seeds a volume. An already-materialized
volume is left untouched and is not compared against the seed.

The preflight and the stord materialization guard MUST use the same shared
sizing rule so they cannot drift. A qcow2 seed requires `qemu-img`
(`qemu-utils`) on the node; a raw seed is stat-only.

## 9. Artifact materialization

The node resolves artifacts into a managed artifact root.

The exact root is deployment configuration. It is not part of the public API.

Materialization MUST follow these rules:

1. Validate the reference syntax.
2. Resolve or fetch into a temporary file inside the managed root.
3. Reject path traversal and symlink escape.
4. Verify size when known.
5. Compute SHA-256 over the completed file.
6. Compare the digest with the expected digest.
7. Make the completed object visible atomically.
8. Resolve the final managed path.
9. Build the Cloud Hypervisor payload only after every required artifact passes.

A digest mismatch MUST fail before VM mutation.

A missing artifact MUST fail before VM mutation unless the resolver can materialize the exact referenced digest.

## 10. Runtime-only resolved form

The hypervisor-facing layer MAY use this logical type:

~~~rust
enum ResolvedVmBootPayload {
    Firmware {
        firmware_path: PathBuf,
    },
    DirectKernel {
        kernel_path: PathBuf,
        initramfs_path: Option<PathBuf>,
        cmdline: String,
    },
}
~~~

This type is runtime-only.

The control plane MUST NOT persist it.

The Core journal MUST NOT write new host paths from this type.

The public API MUST NOT return these paths as the VM boot identity.

## 11. Image capability metadata

An imported image can report:

- `firmware` capability;
- `direct_kernel` capability;
- both;
- neither.

`direct_kernel` capability requires a verified boot artifact set.

Firmware capability means the image is bootable through the selected firmware profile. It does not require CHV to extract a kernel.

The image API SHOULD expose capability state without exposing node-local paths.

A VM-create request for `direct_kernel` MUST fail before scheduling or host mutation when the selected image lacks a compatible verified boot set.

## 12. Selection and fallback

Firmware boot is the default while direct kernel boot is unqualified.

A request for direct kernel boot is explicit.

CHV MUST NOT silently fall back between modes.

This rule applies to:

- missing artifacts;
- digest mismatch;
- unsupported architecture;
- invalid command line;
- node cache failure;
- VMM payload rejection.

The returned error SHOULD identify the failed precondition without exposing sensitive host paths.

## 13. Reboot and kernel-update semantics

Firmware boot delegates kernel selection to the VM boot loader.

Direct kernel boot pins the boot artifact set.

A reboot MUST use the same direct-kernel boot set unless an explicit CHV mutation changes it.

An in-VM package update MUST NOT silently modify CHV's pinned boot set.

The API MUST expose enough boot identity to let an operator determine which mode and boot set a VM uses.

Automatic reconciliation of mutable in-VM kernel package updates is outside v1.

## 14. Recovery and respawn

The authoritative VM definition includes:

- boot contract version;
- boot mode;
- firmware digest or boot-set digest;
- direct-kernel command line when applicable;
- the optional stable platform identity (`system_uuid` and optional
  `oem_strings`; `system_serial_number` is the durable VM id).

VMM respawn MUST reconstruct the same logical boot payload.

The stable platform identity is metadata-only when added to an existing VM
definition: it does not mutate a live VMM and becomes guest-visible on the next
cold boot or respawn. The control plane backfills `vm_desired_state.platform_uuid`
once with a canonical RFC-4122 v4 UUID (CP migration `0110_vm_platform_identity.sql`),
and dispatch/migration preserves that persisted UUID rather than regenerating
it. Cloud Hypervisor `/vm.create` emits the canonical v53 `platform` keys
`system_uuid`, `system_serial_number` (the CHV VM id), and optional
`oem_strings`; legacy `uuid`/`serial_number` aliases are not emitted. A
pre-#1250 no-identity definition preserves its payload shape (only optional
`kvm_hyperv`). Agents must be upgraded with the control plane for new VMs to
receive identity; older agents ignore the additive field.

`chv-agent` restart MUST NOT choose a different local artifact because it is newer.

A missing required artifact after restart produces a recoverable precondition failure. It does not authorize fallback.

A respawn is a fresh boot. It MUST also satisfy the guest-execution liveness
gate in §20.1 before the start is reported successful.

## 15. Snapshot and restore

A snapshot that claims VM recreation support MUST preserve the boot identity.

The preserved identity includes:

- boot contract version;
- boot mode;
- firmware digest or boot-set digest;
- direct-kernel command line;
- the stable platform identity when present.

Restore MUST resolve the same artifacts before VM execution.

Restore/snapshot comparison MUST compare normalized platform identity values
(accepting canonical keys and legacy aliases for equality only) and MUST fail
closed on identity mismatch or removal. Pre-existing snapshots whose
snapshot/persisted configs retain a no-identity shape remain fail-closed; they
are not silently rewritten to a new identity.

A restore implementation that does not preserve this identity MUST state that limitation.

## 16. Migration

Before accepting VM execution, the destination node MUST resolve every required boot artifact.

The destination MUST verify the same digests as the source definition.

The destination MUST NOT substitute its configured default firmware or kernel.

The destination definition MUST carry the same stable platform identity as the
source; migration MUST NOT regenerate or drop it.

Artifact prefetch MAY happen before migration cutover.

Artifact transfer is not the same as memory or disk migration. The implementation MAY use a separate content-addressed distribution path.

## 17. Legacy compatibility

The legacy shape is path-based:

~~~json
{
  "kernel": "/path/to/kernel",
  "firmware": null,
  "initial_disk": null
}
~~~

(`firmware` and `initial_disk` are optional and absent-or-null unless set; the interpretation table below carries the semantics.)

Legacy readers remain required during the migration window.

Interpretation is:

| Legacy state | Semantic mode |
|---|---|
| `firmware != null` | firmware |
| `firmware == null` | direct kernel |

This mapping is for compatibility only.

A legacy direct-kernel entry without initramfs and command-line data does not satisfy the v1 direct-kernel qualification contract.

New authoritative writes MUST stop using the legacy shape after the cutover gate.

Existing immutable journal records MUST NOT be edited in place.

A migration process MAY register legacy files as managed artifacts after it verifies their content digests.

## 18. Public API behavior

The normal create surface accepts `boot_mode`.

Example:

~~~json
{
  "image_id": "img-123",
  "boot_mode": "direct_kernel"
}
~~~

The control plane resolves image capability metadata into the durable boot identity before it accepts the VM definition.

Normal users select a mode. They do not supply host paths.

Low-level kernel, initramfs, or firmware path injection is not part of this contract.

## 19. CLI behavior

The CLI uses:

~~~text
chvctl vm create ... --boot-mode firmware
chvctl vm create ... --boot-mode direct-kernel
~~~

`chvctl vm show` SHOULD display:

- boot mode;
- boot artifact-set digest for direct kernel boot;
- firmware digest for firmware boot;
- kernel release when known.

The CLI MUST NOT print node-local managed artifact paths as normal VM identity.

## 20. Error classes

The implementation SHOULD distinguish these failures:

| Class | Example |
|---|---|
| invalid boot request | unknown mode or forbidden field combination |
| unsupported boot capability | image has no direct-kernel set |
| artifact unavailable | exact digest cannot be materialized |
| artifact integrity failure | resolved bytes do not match digest |
| architecture mismatch | artifact architecture differs from execution architecture |
| VMM boot payload rejected | Cloud Hypervisor rejects an otherwise resolved payload |
| guest execution not observed | VMM accepted the boot and reports Running/Paused, but no Linux kernel banner appeared on the serial console within the liveness window (`BOOT_DID_NOT_EXECUTE`) |
| console generation unprovable | the previous console writer did not acknowledge the generation barrier within the bound (or its channel closed), so no boot/reboot was issued; retryable (`BACKEND_UNAVAILABLE`, Core `RuntimeUnavailable`) with the VMM/storage retained |
| console capture not re-established after reboot | `vm.reboot` succeeded but the replacement console endpoint could not be opened/read; retryable observation gap (`BACKEND_UNAVAILABLE`, Core `RuntimeUnavailable`), never `BOOT_DID_NOT_EXECUTE`, with the VMM/storage retained |
| legacy boot state incomplete | old direct-kernel record lacks required v1 data |

Errors MUST fail closed before VMM mutation when the failure is known before mutation.

### 20.1 Guest-execution liveness

A successful `vm.boot` request, a successful `vm.reboot` request, and a VMM
that reports `Running`/`Paused`, prove only that Cloud Hypervisor accepted the
request. They do not prove the guest executed. After a fresh boot — the normal
start path, a reboot, and a VMM respawn — the agent MUST observe guest execution
on the serial console before reporting the start/reboot successful.

The observation is a bounded liveness proof:

- the console log must contain a Linux kernel banner (`Linux version`);
- the banner must appear at or after the watermark recorded immediately before
  `vm.boot`, so output from an earlier boot generation is not evidence;
- the agent polls the console for a bounded window (default 60 seconds,
  operator-configurable with the agent's `boot_liveness_timeout_secs` in the
  range `1..=120`; `0` and larger values are refused at startup). The control
  plane's legacy start/reboot dispatch deadline is 150 seconds, above the
  maximum window. This is a liveness gate, not a boot-time SLO, and the window
  is not a qualified latency;
- the console-log generation boundary is ordered and generation-tagged. Every
  fresh boot (create's first boot, a start after a previous guest boot, a VMM
  respawn, and a reboot) owns a console generation. Generation is a property of
  the producer, not of a read: a broadcaster captures the generation once, when
  it starts, and tags every byte it later reads with that fixed value. Before
  sampling the watermark the agent retires the old producer, advances the
  shared generation, and flushes the writer; the writer acknowledges only after
  every queued message is written or dropped as stale. Because the old producer
  keeps its retired tag, a read already in flight when the generation advanced —
  or any later read by that producer — is dropped at the source and by the
  writer, which excludes the producer, not merely its queue. A retired producer
  stands down instead of reconnecting and stealing the new listener. A VMM
  respawn retires the producer and installs a fresh fan-out/writer/broadcaster;
  a start after shutdown and a reboot start a new-generation broadcaster (a
  reboot forces the old read to EOF only after the VMM has torn down the peer,
  and connects the replacement reader after `vm.reboot`). An earlier
  generation's `Linux version` line therefore cannot satisfy the new boot,
  whether it is still queued, arrives after the barrier, or is emitted by a
  retired producer.
- the boundary fails closed. If the writer does not acknowledge the barrier
  within the 2 s bound, or its channel is closed, the agent MUST NOT issue
  `vm.boot`/`vm.reboot`. It returns the retryable
  `BACKEND_UNAVAILABLE`/`RuntimeFailure::RuntimeUnavailable` failure instead;
  the VMM and its attached storage are retained, and no positive liveness
  observation is constructed. The same fail-closed rule applies to a VMM
  respawn's retirement/flush.
- a failed reboot MUST NOT restore the retired generation or its broadcaster
  handle: that producer may already have exited, which would leave the
  still-running guest with no console producer. The agent instead retires any
  remaining producer, advances to a fresh generation, flushes (fail closed),
  re-opens the current VMM's endpoint, and starts a replacement broadcaster
  before returning the reboot failure. Capture therefore survives without
  another lifecycle call.
- a reboot on the Pty transport MUST re-open the endpoint Cloud Hypervisor
  reports in the CURRENT `vm.info` (`/config/serial/file`), because the pinned
  v53 reboot drops and re-creates console devices and allocates a new pty.
  Re-duping the pre-reboot slave would read a dead pty and turn a successful
  reboot into a false `BOOT_DID_NOT_EXECUTE`. Output written to the old pty
  after the boundary is ignored. If the reboot succeeded but the replacement
  endpoint cannot be opened, the operation returns the retryable
  `BACKEND_UNAVAILABLE` observation gap above; the running VMM is retained and
  health is not promoted.
- an idempotent start of an already-running VM MUST repair console capture
  from the endpoint the VMM reports in the CURRENT `vm.info` before returning
  success. On the Pty transport it MUST NOT re-dup a stored slave that a
  failed post-reboot open left behind. If no broadcaster can be established
  (the endpoint cannot be opened/duplicated, or the generation is still
  retired), the start MUST return the retryable
  `BACKEND_UNAVAILABLE`/`RuntimeFailure::RuntimeUnavailable` error instead of
  `AlreadyRunning` success with capture dead.
- console capture MUST be tracked by an explicit producer lifecycle
  (`Starting`, `Draining`, `Reconnecting`, `Exited`), not an alive flag.
  `Draining` alone proves a producer passed the generation/staleness checks
  and entered its read loop. It MUST be published by the blocking reader
  itself, immediately before its first read, so a cycle that is still queued
  (for example behind a saturated blocking pool) is not reported as
  established capture. The reader MUST also publish the endpoint-loss state
  (Socket: `Reconnecting`; Pty: the terminal `Exited`) before it returns, so a
  concurrent retry cannot observe a stale `Draining` over an endpoint that is
  already lost. A producer that exits at startup settles as `Exited` and MUST
  NOT be reported as established. A superseded producer (or its RAII guard)
  MUST NOT publish over the replacement that took over the endpoint. A retry
  that arrives during `Starting` awaits the acknowledgement (bounded) and
  re-evaluates; one that arrives during `Reconnecting` waits for that attempt
  and MUST return the retryable `BACKEND_UNAVAILABLE` error if the reconnect
  exhausts, never idempotent success. An observed `Exited` producer may be
  replaced with a fresh endpoint.
- if a failed reboot's re-establishment flush also fails, the agent MUST leave
  the generation usable for a later retry (the old producer is already stale);
  it MUST NOT leave the fan-out permanently retired, because a later
  broadcaster would exit immediately and an idempotent start could report
  success with no producer.

If no banner is observed within the window, the start or reboot MUST fail with
the typed `BOOT_DID_NOT_EXECUTE` code (`FAILED_PRECONDITION`; Core
`RuntimeFailure::BootDidNotExecute`). The VMM and its attached storage are
retained for an explicit delete or retry; the VM MUST NOT be reported as a
healthy `Running` guest.

A reboot is gated exactly like a start. A non-2xx `vm.reboot` response is only
accepted when `vm.info` proves the VM is `Running`/`Paused` (and still carries
every requested NIC); otherwise the reboot MUST fail. A liveness timeout,
including on a reboot, returns `BOOT_DID_NOT_EXECUTE` and records the pending
generation for the already-running re-probe.

#### Serial-mode exemption (unverified liveness)

Serial modes `Off` and `Null` create no host-side console endpoint, so a kernel
banner can never be observed. They are a deliberate, documented exemption from
the gate rather than a qualified boot:

- the boot is not failed for lack of a banner and no liveness wait is run;
- the outcome is explicitly reported as unobservable, and observed health is
  never promoted to `Healthy` by that boot (a fresh VM stays `Unknown`);
- the condition is logged once per VM process lifetime with a warning that
  guest execution cannot be observed;
- a reboot or respawn under `Off`/`Null` follows the same exemption.

Operators relying on `Off`/`Null` MUST verify guest health in-band; the agent
cannot distinguish a running guest from a VMM that accepted a boot it never
executed.

The gate does not require a userspace or `systemd-logind` marker. A kernel
banner proves the guest began executing; it does not prove userspace readiness
or application health.

An already-running or adopted VM keeps idempotent start success
(`AlreadyRunning`). That outcome proves only that the VM is running; it is NOT
positive health evidence. It preserves the existing `health_status`,
`last_error`, and failure bookkeeping. An adopted VM therefore stays `Unknown`,
and a previously `Unhealthy` VM stays `Unhealthy` with its prior error until a
fresh boot actually observes guest execution. Only `Observed` may set
`Healthy` or clear the error/failure bookkeeping. Only a previous start of the
same VMM generation (identified by the VMM pid and boot watermark) that timed
out makes a repeated start re-check once, without blocking: a banner that
appeared after the window clears the pending state; otherwise the same typed
failure is returned.

Legacy telemetry reports the runtime record's observed health (`Unknown` before
a start is observed, `Healthy` only after guest execution was observed,
`Unhealthy` after a recorded failure). Every explicit start/reboot failure
records `Unhealthy` with its stable error code, and the runtime status is
derived from the adapter's observed `vm.info` state when available (otherwise
the previous status is preserved — a paused VM is not reported `Running` merely
because an operation failed). A `resume` of an already-running VM is an adapter
no-op, not evidence of guest execution, so it never clears a prior `Unhealthy`
verdict. The migration completion hook (`mark_running`) likewise changes only
the runtime status and preserves the source record's observed health and
failure bookkeeping. Core-managed telemetry continues to report observed health
as `Unknown`; it does not infer health from the gate.

## 21. Observability

A bounded label MAY use:

~~~text
boot_mode="firmware"
boot_mode="direct_kernel"
~~~

Do not use these as metric labels:

- VM ID;
- image ID;
- digest;
- host path;
- kernel release.

Logs MAY include a shortened digest for correlation. Security-sensitive paths SHOULD remain out of user-facing errors.

A boot-liveness failure is logged with the VM id, boot watermark and bounded
window. The typed code `BOOT_DID_NOT_EXECUTE` is stable across the agent and
the Core executor; the human-readable message says the guest execution was not
observed.

## 22. Qualification contract

A boot mode is not qualified by code presence alone.

Firmware boot retains its existing evidence status.

Direct kernel boot requires real-KVM evidence.

The minimum direct-kernel campaign must prove:

| Area | Required proof |
|---|---|
| image | unmodified supported cloud image |
| boot set | matching kernel and initramfs, with verified digests |
| create/start | VMM starts and reaches Linux kernel plus userspace marker |
| cloud-init | network and user-data apply |
| reboot | same boot-set digest is used |
| stop/start | VMM respawn uses the same boot identity |
| agent restart | recovery preserves mode and digests |
| integrity | corrupt artifact fails before mutation |
| availability | missing artifact fails without fallback |
| compatibility | firmware boot still passes its existing lifecycle path |
| timing | both modes measured on the same host and image family |

When migration or snapshot is claimed for direct kernel boot, the corresponding evidence must also prove artifact identity preservation.

The evidence records:

- CHV commit;
- Cloud Hypervisor version;
- host architecture;
- source image digest;
- boot mode;
- kernel release;
- firmware or boot-set digest;
- kernel digest;
- initramfs digest when present.

## 23. Support-state language

Use these support labels:

- `DESIGN-ONLY` before implementation;
- `CODE-SUPPORTED, UNQUALIFIED` after deterministic and integration tests pass;
- `QUALIFIED — KVM-VERIFIED` only after the real-KVM gate passes.

Do not describe direct kernel boot as production-ready because Cloud Hypervisor supports it upstream.

## 24. Non-goals

This contract does not define:

- Secure Boot for direct kernel boot;
- a general-purpose artifact registry;
- automatic in-VM kernel package tracking;
- a boot-time service-level objective;
- a guest userspace or application readiness probe (the liveness gate stops at
  the Linux kernel banner);
- Windows direct kernel boot;
- arbitrary host-path injection;
- another VMM backend.

## 25. Related documents

- [ADR-022 — Dual VM boot model](../adr/022-dual-vm-boot-model.md)
- [Cloud Hypervisor reference](../ops/cloud-hypervisor-reference.md)
- [ADR-014 — API evolution and compatibility](../adr/014-api-evolution.md)
- [ADR-016 — Evolve `chv-agent` into CellHV Core](../adr/016-evolve-chv-agent-into-cellhv-core.md)
- [ADR-017 — Core compatibility invariants](../adr/017-core-compatibility-invariants.md)
