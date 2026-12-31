# ISO fixture boot-proof preparation (#1213)

**Status: offline preparation only.** No live lab leg, firmware boot, VM boot,
UI/browser run, capability enablement, qualification, approval, or issue
closure is claimed here. This document prepares the `#1213` valid bootable ISO
fixture and later firmware boot-manager/order proof lane that is tracked in
[`W11`](../plans/2026-12-29-wave11-open-issue-analysis-and-next-phase-plan.md)
and [`Q9`](../plans/2026-12-30-claim-approval-and-qualification-plan.md). It
does not modify existing evidence, plans, release/status records, or tokens.

Related repository artifacts:

- Deterministic offline builder/validator:
  [`iso_fixture.py`](../../scripts/labs/iso-fixture/iso_fixture.py)
- Offline synthetic tests:
  [`test_1213_iso_fixture.py`](../../tests/test_1213_iso_fixture.py)
- Prior #1213 evidence (including the failed Wave 9 fixture validation):
  [`iso-media-boot-order-1213.md`](../evidence/iso-media-boot-order-1213.md)
- Nested-lab coordination/safety boundaries:
  [`nested-lab.md`](nested-lab.md) and
  [`nested-lab-matrix.md`](nested-lab-matrix.md)

## 1. Why this prep exists

The Wave 9 bootable fixture (`bootable.iso`, 17,825,792 bytes, sha256
`64492dcda9dab7e89d5ff7160f8854034e390bd4309abc2821f900e003070b56`) failed
offline partition validation after the live run: `xorriso` reported a GPT
entry-array overlap (`ISOHybrid` start 0, `ISOHybrid1` start 136), and `sgdisk`
reported invalid partition data, overlapping MBR partitions, and main-table /
first-partition overlap. No standalone fixture boot or firmware boot-manager
enumeration was archived, and all serials showed only Ubuntu `Boot0007`.

That run proves non-selection of an unproven fixture; it does **not** prove
whether firmware honors or ignores valid boot order. A future live proof needs:

1. a structurally valid ISO9660/El Torito fixture with non-overlapping GPT/MBR
   structures and an EFI System Partition (ESP) containing a real boot payload
   plus distinct markers;
2. a standalone boot proof that firmware enumerates and executes the fixture
   payload (independent of the CHV product boot-order flow); and
3. firmware boot-manager enumeration/order evidence comparing media-first and
   OS-disk-first product boots with the valid fixture.

## 2. Offline fixture builder and validator

`scripts/labs/iso-fixture/iso_fixture.py` is a pure-Python standard-library
builder and structural validator. It does not require `xorriso`,
`grub-mkrescue`, `sgdisk`, `mtools`, or any privileged/host tooling, and it
never mounts, boots, or executes the image.

The generated fixture is deterministic and tiny (262,144 bytes, 128 ISO
logical blocks of 2048 bytes / 512 GPT logical blocks of 512 bytes):

| Structure | Layout / property |
|---|---|
| MBR | 512-byte LBA 0; single protective `0xEE` partition at LBA 1..511; no hybrid MBR overlap |
| GPT | Primary header LBA 1, primary entries LBA 2..33; backup entries LBA 479..510, backup header LBA 511; valid header/entry CRC32; first usable LBA 34, last usable LBA 478 |
| GPT partition | One EFI System Partition (`C12A7328-F81F-11D2-BA4B-00A0C93EC93B`) at LBA 128..383 (128 KiB), outside all GPT metadata |
| ISO9660 | PVD (`CD001`) at block 16, El Torito boot record block 17, terminator block 18, Type-L/M path tables blocks 19/20, root directory block 21 (`root_record_len=34`, `root_id=00`) |
| Files | `/BOOT.CAT`, `/EFI.IMG`, `/MARKER.TXT` with deterministic extents; no UDF (plain ISO9660) |
| El Torito | Boot catalog at block 22, EFI platform `0xEF`, no-emulation bootable entry `0x88`, checksummed validation entry, load RBA 32, 256 virtual sectors |
| ESP | FAT12, cluster count 251, `/EFI/BOOT/BOOTX64.EFI` (1,536 bytes) |
| Payload | Minimal PE32+ x86_64 EFI application that prints `CHV-ISO-FIXTURE-PAYLOAD-BOOTED-1213` to UEFI ConOut and COM1, then loops (`jmp $`) so firmware does not silently fall through to an OS disk |
| ISO marker | `/MARKER.TXT` contains `CHV-ISO-FIXTURE-MARKER-1213-PRESENT` (distinct from payload marker) |

Run offline build and validation (writes only to an explicit output path; do
not commit generated ISO binaries):

```bash
python3 -B scripts/labs/iso-fixture/iso_fixture.py build \
  --output /tmp/opencode/iso-fixture-1213/iso-fixture-1213.iso \
  --manifest /tmp/opencode/iso-fixture-1213/manifest.json

python3 -B scripts/labs/iso-fixture/iso_fixture.py validate \
  /tmp/opencode/iso-fixture-1213/iso-fixture-1213.iso --json

sha256sum /tmp/opencode/iso-fixture-1213/iso-fixture-1213.iso \
  /tmp/opencode/iso-fixture-1213/manifest.json
```

The current deterministic image sha256 is
`aceb2794196671c42528f194f866d5db991c167ed22cd1e8645e78f963f993bb`;
the manifest records size, sha256, layout fields, builder script sha256, the
actual build markers (including custom `--payload-marker`/`--iso-marker`
values), and provenance instructions. Recompute and record both digests at
runtime; do not treat the digest above as a substitute for generated
provenance.

Optional offline cross-check on hosts that have the tools (still no mount or
boot):

```bash
sgdisk -v /tmp/opencode/iso-fixture-1213/iso-fixture-1213.iso
sgdisk -p /tmp/opencode/iso-fixture-1213/iso-fixture-1213.iso
xorriso -indev /tmp/opencode/iso-fixture-1213/iso-fixture-1213.iso \
  -report_el_torito plain -report_system_area plain
```

### Structural validity is not boot proof

The builder/validator prove ISO9660/El Torito/GPT/MBR/FAT/PE **structure** and
marker presence only. They do not prove that the pinned UEFI firmware
(`/var/lib/chv/hypervisor-fw`, Cloud Hypervisor edk2) parses this GPT/FAT12
ESP, accepts the minimal PE32+ application, executes it, or emits its marker.
Actual firmware boot proof must be captured later as described below.

### Negative/regression coverage

The offline tests construct a valid fixture in memory and reject malformed
variants without mounting/booting anything:

- known invalid GPT entry-array overlap shape (partition starting inside GPT
  metadata / before first usable LBA);
- overlapping GPT partitions;
- overlapping hybrid MBR partitions (protective `0xEE` plus overlapping
  `0xEF` entry);
- bad GPT header CRC, primary/backup GPT mismatch, bad El Torito checksum,
  missing ISO marker, and truncated image;
- ISO file extents overlapping volume descriptors, path tables, root
  directory, GPT metadata, or the El Torito catalog;
- duplicate ISO root file names, including a hidden duplicate extent
  overlapping another file;
- El Torito catalog path/content inconsistencies with `/BOOT.CAT`, and GPT
  ESP first-LBA/size/content mismatches against `/EFI.IMG` and the El Torito
  load RBA;
- malformed/truncated PE optional headers and non-ASCII/oversized markers
  returning structured validation errors rather than exceptions; and
- complete JSON reports (`ok`/`errors`) for truncated or unaligned images.

Run the unit tests offline:

```bash
python3 -B -m unittest tests/test_1213_iso_fixture.py -v
```

## 3. Artifact and provenance policy

- Do **not** commit generated ISO binaries or extracted ESP/EFI payloads.
  Only the small deterministic builder/validator and synthetic tests are
  committed; generated fixtures are created at runtime outside the repository.
- Record for each generated fixture: builder git commit, builder script
  sha256, exact build command, image size and sha256, manifest sha256,
  validator JSON summary/result, and any optional `xorriso`/`sgdisk`/`fsck.fat`
  output.
- For a future live run, also record firmware path/size/sha256, Cloud Hypervisor
  binary path/version/sha256, host kernel, guest OS image hash, raw firmware
  serial log, and the exact command line. Preserve failed attempts unchanged.
- If a host-tool-built fallback fixture is used instead (for example
  `grub-mkrescue`/`xorriso` with a real GRUB EFI image), it must pass the same
  offline GPT/MBR/El-Torito/ESP structural validation and be recorded with the
  same provenance before any live boot claim. Never reuse the invalid Wave 9
  `bootable.iso` as a bootable fixture.

## 4. Future live standalone fixture boot-proof procedure

**Do not run these commands in this prep slice.** They are the exact sequence
for a later isolated lab slot with exclusive coordination.

### 4.1 Preconditions and exclusive-slot safety

- Obtain the explicit exclusive lab slot/lane owner first. Do not run while
  another `/dev/kvm` or deployment-root leg (including W1.3 or another #1213
  run) is active; no concurrent live KVM legs.
- Use an isolated private mount/net/pid namespace and disposable binds over
  `/run`, `/var/lib/chv`, `/etc/chv`, and `/var/lib/chv-qual`, as in prior
  Wave 9 evidence. Never mutate host `/etc/chv`, `/var/lib/chv`, host services,
  `/dev/kvm`, the host management NIC (`eth0`), `10.1.199.0/24`, default route,
  DNS, or SSH path.
- Stage binaries from the recorded candidate commit and record all hashes.
  Keep production-shape non-root daemons and default seccomp where the product
  flow is exercised. Keep both tokens `iso-media-attach` and
  `boot-order-ordering` default-off/unadvertised; any isolated qualification
  DB-only injector must be disclosed, stopped, and reverted to the exact base
  capability hash before final probes.
- Generate the fixture into a fresh lab-owned media directory under the
  isolated root, validate it offline, and record its hash before booting.
- Preserve every failed attempt (logs, serials, DB/config/sidecar snapshots,
  command lines, hashes) and never rewrite prior evidence to turn a failure
  into a pass.

### 4.2 Standalone firmware boot proof (fixture first, product second)

Step 1: build/validate and record provenance as in section 2, then optionally
cross-check with `sgdisk -v` / `xorriso` offline. Confirm no overlap output and
record sha256 values.

Step 2: boot **only** the ISO fixture under isolated Cloud Hypervisor with the
pinned firmware, no OS disk, and capture the full serial console from firmware
startup (serial socket or `--serial` capture; do not truncate before UEFI boot
manager output):

```bash
# Placeholders: set LAB_ROOT to a fresh isolated path and verify CH binary args
# against the staged pinned binary before execution.
ISO="$LAB_ROOT/media-1213/iso-fixture-1213.iso"
FW="$LAB_ROOT/hypervisor-fw"
SERIAL="$LAB_ROOT/standalone-serial.log"

/usr/local/bin/cloud-hypervisor \
  --api-socket path="$LAB_ROOT/standalone-vm.sock" \
  --firmware "$FW" \
  --cpus boot=2 \
  --memory size=1024M \
  --disk path="$ISO",image_type=raw,readonly=on \
  --serial file="$SERIAL" \
  --console off
```

Stop/cleanup only the recorded VM/process after capture. Required standalone
evidence:

- full raw firmware serial log (and its sha256) showing firmware boot-manager
  enumeration/entry for the fixture ESP/`\EFI\BOOT\BOOTX64.EFI` (or equivalent
  firmware message identifying the ISO ESP/boot image);
- `CHV-ISO-FIXTURE-PAYLOAD-BOOTED-1213` in the serial/console output from the
  fixture's EFI payload, with no fallback to any OS disk;
- fixture sha256 unchanged after the boot; isolated cleanup confirmed with no
  leaked VMM/process/mount/namespace residue.

If pinned firmware does not enumerate or execute this valid fixture, record
that as a blocker/failed fixture-boot proof and preserve all logs; do not
silently alter the firmware, fixture, or evidence to obtain a pass.

Step 3: only after standalone payload boot is proven, run the CHV product flow
(stopped VM, media attachment, boot order media-first vs volume-first) with
the same valid fixture and an OS disk image, capturing for every leg:

| Boot leg | Required capture |
|---|---|
| baseline (OS disk only) | firmware boot-manager enumeration/selection line; OS boot id; ISO payload marker absent |
| media-first (`[iso-id, volume-id]`) | persisted `vm-config.json` disk order and live CH `vm.info` disk order matching; firmware serial line showing the selected boot entry (fixture ESP/BOOTX64.EFI vs OS disk entry); whether the guest ran the ISO payload marker or an OS boot id |
| volume-first (`[volume-id, iso-id]`) | same captures in reversed order; prove whether fixture vs OS entry was selected and why |

For firmware ordering claims, the evidence must distinguish valid-fixture
selection from firmware ignoring the hint:

- If media-first boots the ISO payload marker (with matching firmware
  boot-manager selection/enumeration evidence) and volume-first boots the OS
  disk, the run supports firmware-order discrimination for this pinned
  firmware/fixture; token enablement remains a separate maintainer decision.
- If both orders select the same entry even with a valid, independently
  booted fixture, record firmware-order belief as unproven/unsupported for
  this firmware and keep `boot-order-ordering` unadvertised/no-op per the
  recorded split-enablement decision.
- Do not infer firmware ordering from persisted config/CH disk order alone,
  and do not infer firmware recognition of the ISO ESP from a non-bootable
  fixture.

## 5. Preserved-failure and reporting rules

- Never delete or overwrite raw serial logs, failed deployment directories,
  DB/config/sidecar snapshots, or command transcripts from a failed attempt.
- Archive each attempt outside the repository under a timestamped evidence
  directory with SHA256SUMS; record failed harness/product distinction and do
  not promote a failed attempt to qualification evidence.
- Treat invalid/inconclusive fixture validation or missing standalone boot
  proof as a blocker for any #1213 boot-order claim; do not report
  "firmware ignored ordering" or "fixture booted" without the corresponding
  captured raw evidence.
- No production token enablement/advertisement, release/status edit, issue
  closure, or claim rewrite is performed by this prep slice or by an evidence
  branch without explicit maintainer decision.

## 6. Explicit non-claims

1. **No live boot, firmware, VM, KVM, or UI/browser proof was run.** Only
   offline byte construction, pure-Python structural validation, and offline
   synthetic tests were run here.
2. **Structural validity is not firmware boot proof.** Whether pinned
   firmware enumerates the fixture ESP or executes `BOOTX64.EFI` is unproven
   until the standalone proof in section 4 is archived.
3. **Firmware boot-order ordering remains unqualified and default-off.**
   `boot-order-ordering` must remain default-off/unadvertised; nothing here
   shows firmware honors or ignores disk order.
4. **`iso-media-attach` remains default-off/unadvertised.** No token
   enablement or default change was made.
5. **#1213 remains open.** No issue closure, closing keyword, PR, or push is
   part of this prep slice, and existing evidence/plans/release status were
   not modified.
6. **No ATAPI/CD-ROM/eject, cloud-init editing, boot-success guarantee, or O4
   claim.** Media remains a read-only raw virtio block disk; boot order remains
   a next-boot generated-config hint only.
