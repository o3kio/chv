# Issue #1246 — Cloud Hypervisor default-seccomp TLS migration fix feasibility and requalification record (Wave 7 L1a)

**Date:** 2026-12-27
**Verdict:** **STOP — no VMM pin move, no production qualification claim; #1246 remains open.**
**Branch / baseline:** `fix/1246-migration-tls-seccomp` from
`origin/main@ed1205327ad6683d157ae39f886f2ec476786b3c`.
**Scope:** Wave 7 lane L1a — decide a production-safe fix for the Cloud
Hypervisor v53.0 default-seccomp `migration-worker` TLS blocker, add
regression coverage, and record the pin/requalification decision. This is not
the Wave 7 L1b full production-default requalification.

**Authority and historical record:** [ADR-056](../specs/adr/056-migration-memory-stream-tls.md)
§12 assumption 7 and the frozen Wave 6 finding
[`migration-memory-stream-tls-qualification-1246.md`](migration-memory-stream-tls-qualification-1246.md).
The Wave 6 falsification is preserved unchanged.

## 1. Decision summary

1. **Root cause confirmed in source:** the pinned Cloud Hypervisor v53.0
   `migration_thread_rules()` lacks x86_64 `SYS_open` (and `SYS_stat`). Upstream
   commit `2b32d3432a86` adds them, and they are present in v54.0, v54.2, and
   v55.0. The observed Wave 6 `migration-worker` TLS-file failure is therefore
   fixed in released source only by moving off v53.0.
2. **Leading candidate is v54.2, not v55.0.** v54.2 is the latest v54
   maintenance release (2026-12-15), contains fixes for the reviewed
   advisories affecting v53.0, has the migration `SYS_open`/`SYS_stat` rules,
   and avoids the v55 CLI/API removals. Limited adapter-level production-default
   live runs on staged v54.2 passed 3/3 shared-storage TLS migrations + 1/1
   pause-first local migration (plus 1/1 unchanged `unix:` migration) with no
   seccomp violation. v55.0 is rejected as this fix's candidate: the same
   production-default live scenario failed 2/2 with a seccomp `SIGSYS` on
   x86_64 syscall 219 (`restart_syscall`).
3. **The currently pinned v53.0 is affected by reviewed advisories.** Upstream
   advisory re-check on 2026-12-27: `GHSA-3r3x-6hgg-2m38` (virtio-pmem
   use-after-free) affects `<= v54.0` and is patched in `v53.1`/`v54.1`;
   `GHSA-v7p5-939x-236r` / `CVE-2026-149223` (QCOW2 metadata corruption / host
   file exfiltration) affects `<= v54.1` and is patched in `v55.0`/`v54.2`.
   Both therefore affect pinned v53.0. This supersedes the 2026-10-03 v53.0
   leg 06 statement that no advisory affected v53.0, which reflected the
   advisory list at that time; the historical leg 06 evidence file is
   preserved unchanged.
4. **No pin move is made and no qualification is claimed.** A v54.2 move
   requires the full #448 D6-(b) six-leg re-qualification campaign
   ([v53.0 campaign pattern](vmm-requalification/v53.0/README.md)). That
   campaign is not truthfully executable in this shared/concurrent environment
   (active co-tenant lab VMs, live CHV daemons, shared `/var/lib/chv-qual`,
   missing clean-install image, and frozen experiment/security legs not
   reconstructed). Partial adapter-level evidence is recorded below as
   feasibility input only, not as qualification.
5. **No isolation was weakened.** The adapter still launches Cloud Hypervisor
   with only `--no-shutdown --api-socket <path>` and the default `--seccomp
   true`. A new regression test checks the helper's exact argv and scans
   non-test production source (comments and `#[cfg(test)] mod` bodies
   excluded) for explicit `--seccomp` text, extra `Command::new` constructors,
   and argument/environment mutation between `vmm_launch_command` and
   `cmd.spawn()` on the three known spawn paths. This guards those source
   shapes; it is not a formal proof against arbitrary obfuscation.
6. **Residual seccomp risk remains for both v54.2 and v55.0:** both
   `migration_thread_rules()` and `migration_tcp_worker_thread_rules()` omit
   `SYS_restart_syscall`. v55.0 deterministically hit it in the
   freeze/resume rotation scenario; v54.2 did not in three runs, but that is
   not a proof that the rule gap cannot fire under signal/freeze paths.

## 2. Root cause and upstream source comparison

Wave 6 live production-default evidence showed pinned v53.0 source VMM exiting
with `SIGSYS` (signal 31) on thread `migration-worker`, x86_64 syscall 2
(`open`, arch `0xc000003e`) while loading the migration TLS directory; the
destination failed the TLS handshake before receiving any payload.

Source comparison (downloads inspected under `/tmp/opencode/ch-v53.0`,
`ch-v54.2`, `ch-v55.0`, plus v54.0 from the same tags):

| Version | `migration_thread_rules()` x86_64 file syscalls | `migration_tcp_worker_thread_rules()` x86_64 file syscalls | Notes |
|---|---|---|---|
| v53.0 (pinned) | `fstat`, `openat`, `statx`; **no `SYS_open`/`SYS_stat`/`SYS_newfstatat`** | `openat`; no `SYS_open`/`SYS_stat`/`SYS_newfstatat` | Wave 6 observed `SIGSYS` syscall 2 on `migration-worker` |
| v54.0 / v54.2 | `fstat`, `newfstatat`, `openat`, `SYS_open`, `SYS_stat`, `statx` | No file-open/stat syscalls in this filter | Upstream commit `2b32d3432a86` adds x86_64 `SYS_open`/`SYS_stat` to `migration_thread_rules()`; `SYS_newfstatat` is also added in v54.0 |
| v55.0 | `fstat`, `newfstatat`, `openat`, `SYS_open`, `SYS_stat`, `statx` | No file-open/stat syscalls in this filter | Same migration-worker file rules; has additional receive-side setup/read-timeout changes |

v53.0's `migration_thread_rules()` contains `fstat`, `openat`, and `statx`
only; `SYS_newfstatat` was added in v54.0 and is **not** present in v53.0.
`Thread::MigrationWorker` (`migration-worker`, spawned in
`vmm/src/migration/worker.rs`) is governed by `migration_thread_rules()`. The
separate `MigrationTcpWorker` filter governs the receive accept/memory worker
threads (`migrate-receive-accept-connections`, `migrate-receive-memory-*`).
Thus v54.2 contains the allowlist entry required by the observed
`migration-worker` failure; the cross-version absence of `SYS_open` from the
TCP worker rule set is noted but is not the rule set that killed the observed
Wave 6 `migration-worker`.

## 3. Candidate evaluation

### 3.1 v54.2 (leading candidate, not qualified)

| Item | Value |
|---|---|
| Version / release | Cloud Hypervisor v54.2 (released 2026-12-15) |
| `cloud-hypervisor-static` SHA-256 | `44bf32c0806710d3581b3c10f8f9818018f54b3012c4a1a4409550eadcd73839` |
| `ch-remote-static` SHA-256 | `e93f4380a790033afd2c12ebcb85eead1b3bb781309d93d8d20b0b4d2706840a` |
| Verified binaries | `/tmp/opencode/ch-v54.2-bin/cloud-hypervisor-static`, `/tmp/opencode/ch-v54.2-bin/ch-remote-static` (both report v54.2) |
| Migration-worker TLS allowlist | Present (`SYS_open`, `SYS_stat` in `migration_thread_rules()`; `SYS_openat`, `SYS_newfstatat`, `SYS_statx`, `SYS_fstat` also present) |
| Advisories reviewed | `GHSA-3r3x-6hgg-2m38` (virtio-pmem UAF): affected `<= v54.0`, fixed in `v53.1`/`v54.1`; `GHSA-v7p5-939x-236r` / `CVE-2026-149223` (QCOW2 metadata corruption): affected `<= v54.1`, fixed in `v55.0`/`v54.2`. Both affect the currently pinned v53.0. No post-v54.2 patch release or newer unpatched reviewed advisory was identified at check time. |
| Compatibility | Keeps the v53 legacy CLI/API shape used by CHV; v55.0's `--no-shutdown` deprecation warning and removed legacy `--platform` CLI flags do not appear. |
| Residual seccomp concern | Both migration rule sets omit `SYS_restart_syscall` (same as v55.0); not triggered in the limited v54.2 runs below, but not proven safe for all signal/freeze paths. |

### 3.2 v55.0 rejected for this fix

| Item | Value |
|---|---|
| Version | Cloud Hypervisor v55.0 |
| `cloud-hypervisor` SHA-256 | `ce7133bf535ed5a4e2a63ea1f26025445a5b1241f73ddfb81ff2fbcb2e803a59` |
| `ch-remote` SHA-256 | `2a77651c6a628a5a0edf9ec07b79a2996104577662489ec670ae65511f17ba69` |
| Verified binaries | `/tmp/opencode/ch-v55-bin/cloud-hypervisor`, `/tmp/opencode/ch-v55-bin/ch-remote` (both report v55.0) |
| Production-default shared TLS run | **FAILED 2/2** (`/tmp/opencode/qual-1246-v55/shared-default-run.log` SHA-256 `4e57cef270cbf52ec1f71c9d42027b0433e9b3b18b0b9096c88b4c909faad3c5`; `/tmp/opencode/qual-1246-v55-r2/shared-default-run.log` SHA-256 `510ccf9521a85b3082a603e4e387e9afbd4efb8377171c009605b514c94e298d`) |
| Destination stderr evidence | `Probable seccomp violation: si_syscall=219 si_arch=0xc000003e thread=migrate-receive` (`/tmp/opencode/qual-1246-v55/shared/runtime-dst/vms/q1246shared/cloud-hypervisor.stderr.log` SHA-256 `8ec58f910d4dc96c554eb37616d026dc6d771d47ac37b2294f71f9300cbce45d`; r2 stderr SHA-256 `4c313382e58d876a858a5d28775cbcca34ecc304e6121acee10d6e0d8bec5874`) |
| Source failure | `Migration failed: Failed to send migratable component snapshot: Error connecting to TCP socket: Connection refused (os error 111)` plus send-memory broken pipe; adapter reported send `MigrationSourceResumed`, recv `OutcomeUnknown`; no successful transfer |
| Additional observation | v55.0 emitted `'--no-shutdown' is deprecated: use '--guest-shutdown-action=shutdown-vm' instead` and no longer exposes the legacy `--platform serial_number/uuid` CLI flags (REST `PlatformConfig` remains supported). |

x86_64 syscall 219 is `restart_syscall`. The SIGSYS handler prints the
15-character task comm, so `thread=migrate-receive` is the truncated comm shared
by `migrate-receive-accept-connections` and `migrate-receive-memory-*`, not the
main `migration-worker` name. Both migration rule sets omit
`SYS_restart_syscall`. The failure was deterministic in the harness's
destination freeze/resume rotation-in-flight step; the deeper kernel/thread
trigger beyond the recorded `SIGSYS` was not established here.

## 4. Limited adapter-level production-default evidence on v54.2 (not qualification)

Environment: Ubuntu 24.04.5 LTS x86_64, 32 CPUs, kernel `6.8.0-155-generic`,
`/dev/kvm` present. Tests used the real staged v54.2 binary directly as the
production adapter `chv_binary`, launching with only `--no-shutdown
--api-socket <path>` and Cloud Hypervisor's default seccomp (no `--seccomp`
argument, no diagnostic wrapper). The temporary test harness
`crates/chv-agent-core/tests/qual_live_1246_tmp.rs` was adapted from the
archived Wave 6 harness (`/tmp/opencode/qual-1246/qual_live_1246_tmp_final.rs`
SHA-256 `ec779a50d94044508667c2ecd7aafa882eb5af8ba8efeef3efe1c34e895c0ec6`)
and was removed before commit. Guest base image
`/tmp/opencode/qual-1259/root-pristine.raw`; guest canary SHA-256
`2c4578a6ce1d25dfb79fb4f619d4264125edda10f71b3390c4739a291bc219ed`.

### 4.1 Passed production-default runs

| Run | Log / SHA-256 | Result |
|---|---|---|
| Shared-storage TLS migration, run 1 | `/tmp/opencode/qual-1246-v542/shared-default-run.log` / `9b2e92ce8725879863d88be7b444e62653897f68b396849130e6a6bc376286a6` | Passed; send/recv Ok; 2924 ms; destination `Running`; canary/boot_id/pid matched; rotation freeze completed; cleanup and orphan sweep clean; refusal matrix passed; no seccomp violation |
| Shared-storage TLS migration, run 2 | `/tmp/opencode/qual-1246-v542-r2/shared-default-run.log` / `1cab9e839b82cf1461ab8968610211c99d4ffeb3117f801980d2376c6c25feb8` | Passed; send/recv Ok; 2817 ms; destination `Running`; canary/boot_id/pid matched; rotation freeze completed; cleanup and orphan sweep clean; refusal matrix passed; no seccomp violation |
| Shared-storage TLS migration, run 3 | `/tmp/opencode/qual-1246-v542-r3/shared-default-run.log` / `52eb6c9500a1d7e3179df342a952533de6328ea539ebd1dff1e37b967b95b0cf` | Passed; send/recv Ok; 3767 ms; destination `Running`; canary/boot_id/pid matched; rotation freeze completed; cleanup and orphan sweep clean; refusal matrix passed; no seccomp violation |
| Pause-first `local_precopy` TLS migration | `/tmp/opencode/qual-1246-v542/local-default-run.log` / `1be4a7f2ffea51edbc94f4ed973fcad86026ca880e89766a816bdd515cfebfbf` | Passed; mismatched-CA probe failed with `unknown_ca` while source stayed `Running`/resumable; local send/recv Ok; 1795 ms; destination `Running`; canary matched; cleanup clean; no seccomp violation |
| `unix:` same-node migration regression | `/tmp/opencode/qual-1246-v542-unix/unix-default-run.log` / `9ed101c0358f4461d29ad28d3b06d3273f7ba7d5ba34ae95f9954ab1bd6101e0` | Passed; `tls_dir` + `unix:` refused; send/recv Ok; 949 ms; destination `Running`; canary matched; no seccomp violation |

All runs exercised adapter-level refusal checks (missing/malformed/extra-file/
wrong-mode TLS material, unsupported scheme, `unix:` with `tls_dir`, destination
missing TLS) with VM state untouched, plus in-flight rotation/prune snapshot
isolation and cleanup/orphan sweep. Captures were taken in the first shared and
local runs:
`/tmp/opencode/qual-1246-v542/shared/shared-migration.pcap` (805,183,452 bytes,
SHA-256 `515bf848b3d1ad4db8b2f929dcb226256a61ff32b5cbe8c11df405c336c61997`)
and `/tmp/opencode/qual-1246-v542/local/local-migration.pcap` (762,993,538
bytes, SHA-256 `4d46dfed292d3c1631686ee252d31c7c29a156c959e60eaf956f4112f34cc901`).
An exploratory parser run observed TLS 1.3 ClientHello/ServerHello records and
zero canary hits in parsed payload; because this is not a qualification-grade
stream-complete capture audit, it is not used for any D-CL7/no-plaintext claim.

### 4.2 Non-claims for this evidence

This is adapter-level feasibility evidence only. It does not cover full
`chvctl -> BFF -> CP -> agent -> stord/nwd` orchestration, cross-host/two-node
behavior, non-root VMM access, CP preflight/live orchestration, wrong/missing
IP SAN and EKU/chain handshake rejections, fault/late-connection TLS, CSR /
advertise-address ordering, upgrade compatibility, D-CL7 isolation proof, or
support-table qualification. Passing these runs is **not** a VMM
re-qualification, and no pin move or capability claim follows from them.

## 5. Why full #448 D6-(b) requalification was not executed

A pin move requires a new versioned evidence directory with all six D6-(b)
legs, advisory/CVE re-check, and atomic update of every class-(i) pin
reference (Dockerfile ARGs, installers, qual/kvm-smoke preflight, reference
docs, checksum tests). The following table records the missing legs and why
they were not truthfully run here:

| D6-(b) leg | Status for v54.2 | Blocker |
|---|---|---|
| 01 Anchor kvm-smoke matrix | Not run | Requires staged candidate inside isolated mount namespace and clean harness state; shared host has concurrent lanes |
| 02 Serial-console re-check (m2.5 e-series) | Not run | Requires reconstructing the frozen raw-CH e-series experiment suite and replaying raw-CH cases; not available as a ready-to-run harness in this lane |
| 03 M4.3 full-stack lifecycle | Not run | Requires exclusive full-stack systemd deployment (~7 min), ports, and daemons; live `/usr/bin/chv-controlplane`, `chv-agent`, `chv-stord`, `chv-nwd` and nested lab VMs from concurrent lanes are active and must not be disturbed |
| 04 M4.6 scoped migration | Not run | Full stord-layer matrix (~3 min) needs exclusive stack/host state and clean deployment; shared `/var/lib/chv-qual` contains failed deployment dirs and binaries built from an older candidate SHA (`35881aed689bbef505b81083bf0c9783ec061888`), not v54.2 |
| 05 M4.2 / M4.4 / M4.5 smokes | Not run | M4.2 clean install needs exclusive debootstrap/systemd-nspawn environment; `/var/lib/chv-qual` lacks `noble-qual-patched.img`; historical leg 05 Leg B was host-inotify-blocked; M4.4/M4.5 need exclusive full-stack network/storage resources |
| 06 Security regression | Advisory records re-check only | Upstream advisory check on 2026-12-27 confirmed v54.2 includes fixes for both reviewed advisories affecting pinned v53.0 (`GHSA-3r3x-6hgg-2m38`, `GHSA-v7p5-939x-236r` / `CVE-2026-149223`), but the leg's runtime A/B CVE reproduction, process/socket surface sweep, and frozen v53-style controls were not recreated/run |

Concurrent host facts observed: nested lab VMs running on Cloud Hypervisor
v55.0 under `/tmp/opencode/lab/bin/cloud-hypervisor` with `tap-n{1,2,3}-*`
interfaces, live CHV system daemons, and libvirt/dnsmasq processes. The
installed system pin `/usr/local/bin/cloud-hypervisor` (v53.0, SHA-256
`448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc`) and
`/usr/bin/cloud-hypervisor` symlink were not modified; candidate runs used
staged binaries and isolated runtime directories/ports only. Executing the
full six-leg campaign without exclusive lab ownership would risk other lanes
and could not produce clean isolation evidence, so the lane stops here rather
than claiming an unqualified pin move.

## 6. Changes made on this branch

- `crates/chv-agent-runtime-ch/src/process.rs`: all three production VMM spawn
  sites (fresh create, fresh restore, persisted-payload re-spawn) now build
  their command through `vmm_launch_command` / `vmm_launch_args`, which emit
  exactly `--no-shutdown --api-socket <path>` and never pass `--seccomp` (so
  Cloud Hypervisor's default `--seccomp true` stays in force). Added regression
  test `vmm_launch_command_keeps_default_seccomp_and_production_shape` asserting
  the exact helper argv; checking non-test production source (comments and
  `#[cfg(test)] mod` bodies excluded) contains no `--seccomp` text and only the
  two approved `Command::new(binary)` constructors; and checking each of the
  three `vmm_launch_command` callsites reaches `cmd.spawn()` without argument/
  environment mutation or another command constructor. This guards those
  source shapes and is not a formal proof against arbitrary obfuscation. It is
  a behavior-preserving guard/refactor, not a seccomp weakening.
- `docs/specs/adr/056-migration-memory-stream-tls.md`: updated status, §12
  assumption 7, and the seccomp risk row to record the pinned v53.0
  falsification, the v54.2 feasibility assessment, the v55.0
  `restart_syscall` failure, pinned v53.0 exposure to the two reviewed
  advisories, and the fact that no pin move/qualification has occurred.
- This evidence record. No VMM pin, installer, preflight, Dockerfile, release
  checksum, capability token, migration, `Cargo.lock`, or historical evidence
  was changed. The temporary live harness was removed before commit.

## 7. Recommended next steps

1. In an exclusive qualification lab, execute the full #448 D6-(b) six-leg
   campaign for v54.2 (or a later release that also closes the
   `SYS_restart_syscall` migration-rule gap) and record it under a new
   `docs/evidence/vmm-requalification/<version>/` directory.
2. Before selecting v54.2, reproduce the destination freeze/resume rotation
   scenario repeatedly and/or file/fix upstream's missing `SYS_restart_syscall`
   allowlist in migration thread rules. Do not treat the absence of a hit in
   three v54.2 runs as proof that the gap is closed.
3. Only after all six legs pass, move all class-(i) v53.0 pin references
   atomically per #448 D6-(b), update the Cloud Hypervisor reference and
   installer/preflight/checksum inputs, and run Wave 7 L1b production-default
   live qualification. Keep #1246 open until then.
