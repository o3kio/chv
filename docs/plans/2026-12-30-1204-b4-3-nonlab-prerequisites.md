# B4.3 non-lab prerequisite implementation and preparation (#1204 QP-1/QP-2/QP-4)

**Status:** non-lab implementation and design preparation (2026-12-30). This
document records the bounded non-lab prerequisites from
[`2026-12-30-1204-b4-3-qualification-prep.md`](2026-12-30-1204-b4-3-qualification-prep.md)
§2.1. It does **not** run B4.3, boot a guest, use `/dev/kvm`, enable or
advertise a capability, change production defaults, mutate a database, approve
a claim, close an issue, re-pin a release, or change
[`docs/release/status.yaml`](../release/status.yaml). The lab-only fault
injection design is in
[`2026-12-30-1204-b4-3-lab-fault-injection-harness-design.md`](2026-12-30-1204-b4-3-lab-fault-injection-harness-design.md).

**Baseline:** `origin/main@f76c3706` (fresh worktree branch
`feat/1204-b43-nonlab-prereqs`). Existing B4.2 default-off gates, refusal
codes, reservation checks, and the existing B4.3 qualification plan are
unchanged.

## 1. Non-claims and preserved boundaries

- QP-3 (reservation-bearing CP/BFF carrier/route scope) and QP-6 (second
  node/CP full-stack snapshot/migration boundary) remain **maintainer decisions
  and are unclaimed** by this slice.
- QP-7 entry gates, exclusive-lab coordination, G0–G4 approval, and B4.4
  enablement are unchanged and unclaimed.
- No proto field, generated Rust, migration, `Cargo.lock`, capability token,
  `HostCapabilities` flag, UI/CLI flow, CP/BFF route, support matrix, release
  status, or production default changes.
- `live-update-vcpus`, `live-update-memory`, `HostCapabilities.live_update_vcpus`,
  and `HostCapabilities.live_update_memory` remain absent/`false`.
- The QP-2 validator checks **alignment only**. It does **not** prove guest
  online behavior, guest `MemTotal`/CPU enumeration, or qualification; those
  still require the guest evidence in the S2/S3 matrix after an approved live
  run.
- The QP-4 script prepares an offline image recipe only. No guest was booted,
  no image was built in this slice, and no output-image digest is invented or
  claimed below.
- Automated unit/integration tests are regression evidence, not B4.3 live
  qualification.

## 2. QP-1 — default-off internal enablement design (not implemented)

### 2.1 Constraints

A future reviewed lab path must enable the **exact pinned candidate build** for
B4.3 without:

- adding a public capability token, `HostCapabilities` flip, UI control, CLI
  flow, or CP/BFF route;
- making an environment variable or hidden flag in the production binary able
  to flip gates;
- mutating the DB, patching the candidate binary, or substituting direct
  Cloud Hypervisor `resize_vm` compatibility;
- changing production-default refusals or release artifacts.

### 2.2 Proposed reviewed design (future separate change)

1. **Compile-time, non-default feature gate.** Add an internal Cargo feature
   (working name `b43-qual-enablement`) to the crates that need the internal
   gates (`cellhv-core-operations`, `cellhv-core-executor`,
   `chv-agent-runtime-ch`, and the internal CP cache wiring if S13 requires
   it). The feature must:
   - be absent from every `default` feature list, workspace default, package
     build, installer, and release/tarball build;
   - compile the enablement module and activation path out completely when
     absent, so a production/default binary has no runtime switch, env var, or
     file input that can enable live compute;
   - require a reviewed, separately hashed candidate build command and commit
     for the lab binary; the S0 production-default checks still run on a
     separate default build.

2. **Root-owned activation manifest, checked at startup.** When the feature is
   compiled in, startup reads one fixed root-owned manifest path under the
   qualification root (for example `/var/lib/chv-qual/b43-enablement.json`).
   The manifest must be a non-symlink regular root-owned file with no
   group/other-writable ancestor and must strictly parse (unknown/missing/
   duplicate fields refused) with:
   - `schema_version = 1`, `candidate_commit`, clean `candidate_tree` /
     `CANDIDATE_SHA`, `run_id`, `role` (`agent`/`core`/`controlplane`),
     `expires_utc`, and the expected staged binary SHA-256;
   - the QP-2 `measured_memory_block_size_bytes` (validated by the QP-2 parser;
     zero/missing/invalid refuses enablement);
   - explicit booleans listing only the reviewed internal gates to set.

   Startup verifies the manifest ownership/mode/anchor and its own executable
   SHA-256 against the manifest. Absent/mismatched/expired manifests fail
   closed (no enablement; lab startup should refuse loudly rather than silently
   run a different mode). The manifest is never persisted into VM config,
   Core/CP DB rows, or API responses.

3. **Only existing internal setters are used.** When every check passes, the
   startup wiring may call only the existing internal seams:
   `OperationService::set_live_compute_update_support`,
   `JournalExecutor::set_live_compute_update_support`,
   `CloudHypervisorCoreRuntime::set_live_compute_update_support`, and
   `ProcessCloudHypervisorAdapter::with_live_compute_measured_memory_block_size_bytes`
   (never a token/route/capability). CP cache/gate wiring remains the existing
   internal cache fence; any CP route remains stopped-only until QP-3 is
   separately decided. No new API endpoint can toggle a gate, and no CLI/UI
   command exposes the manifest.

4. **Non-leak checks.** CI/release checks assert the feature is not in default
   features or package/release build scripts; S0 runs on a default build and
   proves flags `false`, refusals before side effects, and no token/UI/CLI
   control; the lab candidate build is recorded with its distinct hash and
   build command. A later implementation PR must add focused tests that
   default builds ignore the feature path and cannot enable from env/file.

### 2.3 Rejected alternatives

- **Runtime env var or hidden CLI flag in production binaries:** leaks into
  production defaults and is hard to audit.
- **Direct DB row mutation or patching candidate binaries/harness:** forbidden
  by the B4.3 qualification plan and not truth-preserving.
- **Using legacy direct `resize_vm`:** bypasses the reviewed Core/runtime seam
  and cannot qualify B4.3.
- **Adding a token/UI/CLI/CP route for the lab:** would create public
  enablement/advertisement that belongs only to a separately approved B4.4
  decision.

This section is design only; this slice implements none of QP-1.

## 3. QP-2 — measured memory block-size alignment validator (implemented internal seam)

### 3.1 Implementation

Added the internal default-off module
[`live_compute_granularity.rs`](../../crates/chv-agent-runtime-ch/src/live_compute_granularity.rs)
and wired it into the CH process adapter:

- `MeasuredMemoryBlockSize::parse_sysfs_bytes` parses the hexadecimal contents
  of the guest's `/sys/devices/system/memory/block_size_bytes` (trimmed,
  optional `0x` prefix). Empty, non-hex, out-of-range, zero, or non-power-of-two
  values fail closed with the existing
  `LIVE_COMPUTE_UPDATE_GRANULARITY_UNPROVEN` refusal.
- `MeasuredMemoryBlockSize::new` applies the same fail-closed validation to a
  directly supplied byte count.
- `validate_live_memory_alignment(target_memory_bytes, block_size)` rejects an
  unaligned target before durable progress or any `/vm.resize` send with typed
  refusal `LIVE_COMPUTE_UPDATE_MEMORY_GRANULARITY_UNALIGNED` and a reason that
  says it is refusing to round. No rounding path exists.
- `ProcessCloudHypervisorAdapter` now has a default `0` atomic measurement
  field and the internal builder
  `with_live_compute_measured_memory_block_size_bytes(block_size_bytes)`. The
  existing `with_live_compute_granularity_proof(true)` boolean seam is retained
  for B4.2 test continuity, but proof with a missing measurement still fails
  closed with `LIVE_COMPUTE_UPDATE_GRANULARITY_UNPROVEN`. Production wiring
  never calls either opt-in setter.
- In the live update path, the measurement is validated right after the
  default-off gate (before any VM socket request). Alignment is validated only
  when the target memory differs from live observed memory (so a CPU-only
  update does not reject an unchanged baseline memory value), after existing
  `validate_live_compute_transition` checks and before durable progress or VMM
  side effects.
- `core_runtime` maps the new unaligned refusal to the existing
  `RuntimeFailure::LiveComputeUpdateGranularityUnproven` class so the
  executor's closed failure set stays unchanged.
- The mock adapter and existing B4.2 runtime tests are untouched; the existing
  B4.2 process tests now opt in via the measured block size (`1024` bytes for
  their toy values) instead of the bare boolean.

### 3.2 Focused tests

- `crates/chv-agent-runtime-ch/tests/live_compute_granularity_test.rs`:
  - `qp2_parses_sysfs_block_size_and_accepts_aligned_target`
  - `qp2_unaligned_target_is_rejected_not_rounded`
  - `qp2_missing_zero_and_invalid_measurements_fail_closed_unproven`
- `crates/chv-agent-runtime-ch/src/process.rs` unit tests:
  - `b4_3_qp2_default_false_production_gate_refuses_before_socket`
  - `b4_3_qp2_missing_zero_and_invalid_measurements_fail_closed`
  - `b4_3_qp2_measured_memory_block_size_accepts_aligned_target_without_rounding`
  - `b4_3_qp2_unaligned_memory_target_refuses_without_rounding_or_side_effects`

### 3.3 Qualification-use caveat

Before S3/S4 positive rows, the qualification operator must capture the actual
guest measurement verbatim (already in the plan's guest commands) and record
it in the run manifest. In a future QP-1 enablement implementation, that
measured value is supplied internally; it is not inferred from host
`vm.info`, not defaulted, and not a guest-online proof.

## 4. QP-4 — deterministic guest ACPI online-policy preparation

### 4.1 Script and exact patch recipe

Added
[`scripts/qual/1204/build-guest-online-policy-image.sh`](../../scripts/qual/1204/build-guest-online-policy-image.sh)
(not executed in this slice). From a pinned stock qcow2 it deterministically:

1. Requires root, a lowercase 64-hex `EXPECTED_INPUT_SHA256`, root-owned
   input/output paths, no symlinks, and no group/other-writable qualification
   tree; refuses to overwrite an existing output without `--force`. Output
   directory mode is parsed as octal with `8#$mode` (stat prints `755`, not
   `0755`), so `755`/`750`/`700` are accepted while `775`/`777` are refused.
   `--self-test` exercises this mode matrix and the symlink/mount guards
   offline without mounting anything.
2. Converts the stock qcow2 to raw in a temporary directory, loop-mounts the
   `cloudimg-rootfs` and ext4 `BOOT` partitions with
   `noatime,nodev,nosuid,noexec,nosymfollow`, verifies those options via
   `findmnt`, and guards the host `/boot/efi` against the cloud image ESP label
   collision exactly as the existing patch script does. It refuses to proceed
   if the kernel/mount tooling cannot provide `nosymfollow`.
3. Before any root-side guest write, rejects symlink/non-directory components
   and symlink/non-regular leaves beneath the mounted guest root/boot; GRUB
   paths are rechecked after `sed -i` temp creation and the udev directory is
   created one component at a time (never unvalidated `mkdir -p`) with the
   rule written to a same-directory temp file and renamed after revalidation.
   This is defense in depth beside `nosymfollow`, keeping writes beneath the
   mounted guest trees even for a hostile image containing symlinked
   `/boot/grub`, `/etc/udev`, or rule-leaf paths.
4. Applies the historical GRUB base patch (`root=LABEL=cloudimg-rootfs` →
   `root=/dev/vda1`, remove all `initrd` lines).
5. Adds exactly `memhp_default_state=online` to every GRUB `linux` entry
   (refusing conflicting pre-existing `memhp_default_state=` values and
   verifying every entry carries `online`).
6. Writes the exact root-owned `0644` udev rule
   `/etc/udev/rules.d/90-chv-hotplug-online.rules`:

   ```udev
   # #1204 B4.3 QP-4 deterministic ACPI CPU/memory online policy.
   # Guest cmdline also carries memhp_default_state=online.
   SUBSYSTEM=="cpu", ACTION=="add", TEST=="online", ATTR{online}="1"
   SUBSYSTEM=="memory", ACTION=="add", TEST=="state", ATTR{state}="online"
   ```

7. Converts back to qcow2, verifies `EXPECTED_OUTPUT_SHA256` before replacing
   the target output when supplied, and writes a root-owned `.manifest.txt`
   beside the output with stock/output/script hashes, Linux entry count,
   `grub.cfg` hash, udev rule path/hash (including the pinned rule digest),
   guest mount options, and `qemu-img`/`blkid` versions. The script stores no
   guest binary in the repo.
8. The exit trap verifies guest unmounts, loop detach, and `/boot/efi`
   restoration. Any cleanup failure forces a non-zero exit (preserving an
   existing non-zero original status) and preserves the work directory instead
   of `rm -rf`-ing a potentially still-mounted tree.

### 4.2 Note on the GRUB patch

The udev rule and `memhp_default_state=online` are online **policy**
preparation only. Whether the guest actually onlines hot-added CPUs/memory
remains unproven until the approved S2/S3 live guest commands show updated
`nproc`/`/proc/cpuinfo`, `/sys/devices/system/cpu/online`, `/proc/meminfo`, and
memory block states. Host `vm.info` is never guest-online proof.

### 4.3 Pinned input/output hashes and reproduction commands

Historical evidence recorded the stock Ubuntu noble amd64 cloud image digest
`b1c9e511d5f0e68583f7ceffb9bceffe3544727be4ce390c255685cdda179ee9` and the old
GRUB-only patched image digest
`37f7c34075044e8c78f3c9bd8987f4f063bddd91a67b6408ef8daae53dabd22a`. Neither
is claimed here as the new QP-4 image: the Ubuntu `current/` URL can move, and
the old patched image lacks the online policy. The operator must record and pin
the actual selected stock digest as `EXPECTED_INPUT_SHA256`. The new output
digest is intentionally not fabricated in this prep slice; build the image,
record the manifest and resulting digest in provenance, and pin that digest as
`EXPECTED_OUTPUT_SHA256` for the qualification run.

The recipe is deterministic in **content and policy** (fixed byte transformation
of every `linux` line, exact udev rule digest
`cb42bc8099404d89a6ee25992e19355ec45c3fc95ab87e45606a25eef45a4bbc`, and
root/manifest checks). Byte-identical rebuilds are **not** claimed here because
mounting ext4 read-write and writing qcow2 can embed build-time filesystem/qcow2
metadata timestamps. Pinning is therefore on the actual built artifact digest
plus the manifest's recipe/policy digests, not on an invented rebuild hash.

Reproduction commands (future operator only, on the exclusive lab host; none
run for this document):

```bash
# 1) Pin the actual selected stock image digest (record in provenance).
sha256sum /var/lib/chv-qual/images/noble-server-cloudimg-amd64.img

# 2) Build the online-policy image with the verified stock digest.
sudo env CHV_QUAL_ROOT=/var/lib/chv-qual \
  EXPECTED_INPUT_SHA256='<recorded 64-hex stock digest>' \
  ./scripts/qual/1204/build-guest-online-policy-image.sh
sha256sum /var/lib/chv-qual/images/noble-b43-online-patched.img
cat /var/lib/chv-qual/images/noble-b43-online-patched.img.manifest.txt

# 3) Record provenance hashes (never include large images in git) and pin the
#    actual built output digest for the selected qualification image.
sha256sum scripts/qual/1204/build-guest-online-policy-image.sh \
  /var/lib/chv-qual/images/noble-b43-online-patched.img \
  /var/lib/chv-qual/images/noble-b43-online-patched.img.manifest.txt \
  | tee "$ARCHIVE_ROOT/provenance/guest-online.sha256"
```

Before any live run, verify the selected image matches the recorded digest
(for example with `sha256sum -c` from the provenance record). If a rebuild is
required, either accept the newly recorded/pinned digest through provenance or
supply `EXPECTED_OUTPUT_SHA256` when the build must fail closed on a digest
mismatch; never substitute a different image without a reviewed provenance
update. The manifest's pinned policy/udev digests and `grub.cfg` hash plus guest
boot outputs remain the content check for the selected image.

## 5. Validation executed for this non-lab slice

No live lab/KVM/host-mutating command was run. Executed validation:

```bash
# Focused QP-2 / Core mapping tests (all passed)
cargo test -p chv-agent-runtime-ch unaligned_live_memory_refusal_maps_to_granularity_unproven  # 1 passed
cargo test -p chv-agent-runtime-ch --test live_compute_granularity_test  # 3 passed
cargo test -p chv-agent-runtime-ch b4_3_qp2_                            # 4 passed
cargo test -p chv-agent-runtime-ch b4_2_process_                        # 7 passed

# QP-4 offline self-test (no root/mount/host mutation)
./scripts/qual/1204/build-guest-online-policy-image.sh --self-test

cargo clippy -p chv-agent-runtime-ch --all-targets -- -D warnings
cargo fmt --all -- --check
bash -n scripts/qual/1204/build-guest-online-policy-image.sh
git diff --check
make docs-check
```

All listed checks passed. Automated tests are regression evidence, not B4.3
live qualification or guest-online proof.

## 6. Explicitly unclaimed maintainer decisions

- **QP-3** reservation-bearing CP/BFF carrier and live route scope: unclaimed.
- **QP-6** second-node/CP full-stack snapshot/migration boundary: unclaimed.
- **QP-1 implementation:** only the design above; no compile-time feature,
  manifest reader, or startup wiring was added.
- **QP-5 implementation:** design only; see the linked fault-injection harness
  design document.
- **QP-7 / G0–G4 / B4.3 qualification / B4.4 enablement:** unchanged and
  unclaimed.
