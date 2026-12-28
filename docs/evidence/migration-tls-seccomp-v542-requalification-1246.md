# Issue #1246 — Cloud Hypervisor v54.2 migration freeze/resume seccomp disposition (Wave 8 L6a)

**Date:** 2026-12-28
**Verdict:** **STOP — v54.2 rejected as the next qualified VMM candidate; no pin
move, no six-leg requalification campaign, no production-default qualification
claim; #1246 remains open.**
**Branch / baseline:** `evidence/1246-v54-requal` from
`origin/main@366fd01c8f1b3db8fa7b4d1148de9ca5ffc1b279`.
**Scope:** Wave 8 lane L6a — resolve or explicitly disposition the
`SYS_restart_syscall` migration-rule gap before selecting Cloud Hypervisor
v54.2, and execute the `#448` D6-(b) six-leg campaign only if v54.2 is
eligible. Evidence-only: no pin move, production code, proto, migration,
token, or release change was made.

**Historical inputs preserved unchanged:** [Wave 7 feasibility record](migration-tls-seccomp-fix-feasibility-1246.md),
[frozen Wave 6 qualification record](migration-memory-stream-tls-qualification-1246.md),
[ADR-056](../specs/adr/056-migration-memory-stream-tls.md), and the
[v53.0 D6-(b) campaign pattern](vmm-requalification/v53.0/README.md).

## 1. Disposition

1. **The `SYS_restart_syscall` migration-rule gap is real and reproducible on
   v54.2; it is not closed or safely dispositioned.** With the destination
   frozen and resumed while a `migrate-receive` thread is in flight during the
   rotation test, v54.2 failed **3/3** repeated production-default runs with
   `Probable seccomp violation: si_syscall=219 si_arch=0xc000003e
   thread=migrate-receive`, killing the destination VMM and aborting the
   migration.
2. **The three clean Wave 7 v54.2 runs did not exercise this path.** The Wave 7
   harness sent `SIGSTOP` as soon as `/proc/net/tcp` showed the migration TCP
   connection established, which could stop the destination before the
   `migrate-receive` receive threads existed. Wait timing was the only
   behavioral change in the Wave 8 harness: it waits until a destination
   `/proc/<pid>/task/*/comm` entry named `migrate-receive` exists (maximum 20 s)
   before freezing. The destination send was still in flight
   (`send_finished_before_freeze=false`), the same in-flight ownership rotation
   and pruning ran while the destination was stopped, and default seccomp was
   never weakened.
3. **The checked published releases and upstream `main` source still omit the
   rule.** The archived GitHub releases capture on 2026-12-28 returned v54.2
   (2026-12-15) as the newest published release among the entries returned;
   v55.0 and v53.1/v54.1/v54.0/v53.0 are older. In the checked source files
   (v54.2, v55.0, and upstream `main` fetched 2026-12-28),
   `vmm/src/seccomp_filters.rs` includes `SYS_restart_syscall` only in the
   PTY/main/VMM rules and omits it from both `migration_thread_rules()` and
   `migration_tcp_worker_thread_rules()`. v55.0 has the same omission and was
   already rejected after 2/2 failures with the same syscall-219 SIGSYS. No
   upstream PR/commit/branch search is archived, so this record makes no claim
   about unmerged upstream patches or unexamined release sources.
4. **v54.2 is not selected and the full `#448` D6-(b) six-leg campaign was not
   executed.** The plan makes the campaign conditional on resolving or
   dispositioning this gap first. Because the candidate is ineligible, running
   six legs would not produce a selectable candidate; no
   `docs/evidence/vmm-requalification/v54.2/` campaign record is created.
5. **The pin remains Cloud Hypervisor v53.0** (SHA-256
   `448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc`) and
   its reviewed advisory exposure remains visible and unresolved.
   `GHSA-3r3x-6hgg-2m38` (affected `<= v54.0`) and
   `GHSA-v7p5-939x-236r` / `CVE-2026-149223` (affected `<= v54.1`) both affect
   pinned v53.0 and are fixed in v54.2, but v54.2 cannot be qualified while its
   default migration seccomp filter kills the VMM on destination
   freeze/resume.

## 2. Source disposition

| Source | SHA-256 | `SYS_restart_syscall` locations | Migration rule sets |
|---|---|---|---|
| v54.2 `vmm/src/seccomp_filters.rs` | `bc1e6b6d22b244614bb758e55f5dae7a55b44897a78baaa12ba76cf09e3932e9` | lines 662, 716, 831 (PTY/main/VMM rules) | Omitted from `migration_thread_rules()` (line 1146) and `migration_tcp_worker_thread_rules()` (line 1210) |
| v55.0 `vmm/src/seccomp_filters.rs` | `8a2965b0a42d08a26dfc31f8d00ed02b1d732e1a99fe5347d8b3c8b1ba1542a2` | lines 666, 720, 835 | Omitted from both migration rule sets (lines 1151, 1215) |
| Upstream `main` `vmm/src/seccomp_filters.rs` (fetched 2026-12-28) | `5aed44e8a86248bdcac98485a3722b2b3296c48d9b060971606c479be2429c74` | lines 666, 720, 835 | Omitted from both migration rule sets (lines 1156, 1225) |

`Thread::MigrationTcpWorker` governs both the migration receive accept thread
(`migrate-receive-accept-connections`) and receive memory workers
(`migrate-receive-memory-*`). Linux truncates `/proc/<pid>/task/<tid>/comm` (and
the seccomp SIGSYS task comm) to 15 characters, so both appear as
`migrate-receive`.

The x86_64 `poll` syscall (7) is allowed by `migration_tcp_worker_thread_rules()`,
but Linux may restart an interrupted blocking `poll` via `restart_syscall`
(syscall 219) after `SIGSTOP`/`SIGCONT`. Syscall 219 is absent from that filter,
so the restarted call is killed with `SIGSYS`. A generic kernel-mechanism probe
archived alongside this record (`strace -f` of a multithreaded process blocked
in `poll`) showed `poll` returning `ERESTART_RESTARTBLOCK` on stop and entering
`restart_syscall(... resuming interrupted poll ...)` on continue. This probe
supports the mechanism only; the Cloud Hypervisor evidence is the three live
runs below.

## 3. v54.2 candidate tuple and live reproduction

| Artifact | Value |
|---|---|
| `cloud-hypervisor-static` | `/tmp/opencode/ch-v54.2-bin/cloud-hypervisor-static`, reports `cloud-hypervisor v54.2`, SHA-256 `44bf32c0806710d3581b3c10f8f9818018f54b3012c4a1a4409550eadcd73839` |
| `ch-remote-static` | `/tmp/opencode/ch-v54.2-bin/ch-remote-static`, reports `ch-remote v54.2`, SHA-256 `e93f4380a790033afd2c12ebcb85eead1b3bb781309d93d8d20b0b4d2706840a` |
| Host / kernel | Ubuntu 24.04 x86_64, 32 vCPU AMD EPYC 9554P, 62 GiB RAM, Linux `6.8.0-155-generic` |
| Guest image / firmware | `/tmp/opencode/qual-1259/root-pristine.raw` (SHA-256 `6e55839182a45da58dd41ac1fd84ee16d9b961b60a8907640e66575b9ec1d584`); `/var/lib/chv/hypervisor-fw` (SHA-256 `dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624`) |
| Launch shape | Production adapter direct binary launch (`QUAL1246_CH_MODE seccomp=default ... binary=/tmp/opencode/ch-v54.2-bin/cloud-hypervisor-static`), only `--no-shutdown --api-socket <path>`; no `--seccomp false/log/errno`, wrapper, diagnostic flag, or mock |
| Temporary harness | Adapted from archived Wave 7 `qual_live_1246_tmp_final.rs` (SHA-256 `ec779a50d94044508667c2ecd7aafa882eb5af8ba8efeef3efe1c34e895c0ec6`) to target the staged v54.2 binary and isolated `/tmp/opencode/qual-1246-wave8/live` work root, wait for the `migrate-receive` thread, log `/proc` thread state, and log destination stderr; SHA-256 `967683ed7f7ce891522696e2334674b36c52ee6cac56b33cffe604b42d2c672f`. Removed before commit. |

Command used for each run:

```bash
QUAL1246_DEFAULT_SECCOMP=1 \
QUAL1246_FREEZE_WAIT_COMM=migrate-receive \
cargo test -p chv-agent-core --release --test qual_live_1246_tmp \
  qual_live_1246_shared_tls -- --ignored --nocapture
```

Each run booted the source guest, completed the adapter-level TLS-material
refusal matrix, started a 2-connection shared-storage TLS migration, waited for
`QUAL1246_FREEZE_WAIT_COMM needle=migrate-receive found=true
send_finished=false`, sent destination `SIGSTOP`, rotated/pruned source TLS
material in flight (`pinned_unchanged=true`, `send_finished_mid_rotation=false`),
then sent `SIGCONT`. Every run observed at least one `migrate-receive` thread
stopped in syscall 7 (`poll`) after rotation, then failed with the destination
seccomp violation below.

| Run | Log (SHA-256) | Destination stderr (SHA-256, bytes) | Capture (SHA-256, bytes) | Outcome |
|---|---|---|---|---|
| 1 | `/tmp/opencode/qual-1246-wave8/v54.2-run1-waitcomm.log` (`9ce37649ec5be5d098512c9c8a78a3dea67ae9594012ba022986ddb33908ec9d`) | `/tmp/opencode/qual-1246-wave8/run1-dst-stderr.log` (`85b71bdbb29bbb2fe2c032923c3ac86a87610fff2138ba9f2edacd33dfefd32c`, 194) | `/tmp/opencode/qual-1246-wave8/run1-shared-migration.pcap` (`04d853fa2262a3274166fc085f9006caccb5c76157412d9d11bd19388f65738e`, 281,323) | **FAIL** 36.25 s; stopped thread `tid=661483 comm=migrate-receive state=T syscall=7`; send `MigrationSourceResumed`, recv `OutcomeUnknown`; destination stderr syscall 219 |
| 2 | `/tmp/opencode/qual-1246-wave8/v54.2-run2-waitcomm.log` (`14b99bb1e7756879cb73688ec64007f88edb1b8a5a5aef8df419992485a92c38`) | `/tmp/opencode/qual-1246-wave8/run2-dst-stderr.log` (`3c2cec5d7d2d428242950250fe30c36b12511f50922a3000f6625615c30f7e08`, 194) | `/tmp/opencode/qual-1246-wave8/run2-shared-migration.pcap` (`f985af2891f3f2658305851468cdb0bf81b3bd5edec0b55290abc9330f3cf742`, 337,430) | **FAIL** 38.43 s; stopped thread `tid=670017 comm=migrate-receive state=T syscall=7`; send `MigrationSourceResumed`, recv `OutcomeUnknown`; destination stderr syscall 219 |
| 3 | `/tmp/opencode/qual-1246-wave8/v54.2-run3-waitcomm.log` (`3a7aa2359fb7e33b6ed1237e24ab19eacff317b0da5739a82be02579ebe4ab70`) | `/tmp/opencode/qual-1246-wave8/run3-dst-stderr.log` (`4411098b69acd191519a27ec63619d13723ffe6a77aa317c2c385867480c7ff2`, 194) | `/tmp/opencode/qual-1246-wave8/run3-shared-migration.pcap` (`568a7c91b1df6c92038e0a1b9afea4314bbc4e5760f7581ff697753b56d8d93b`, 337,429) | **FAIL** 36.22 s; stopped thread `tid=674156 comm=migrate-receive state=T syscall=7`; send `MigrationSourceResumed`, recv `OutcomeUnknown`; destination stderr syscall 219 |

Destination stderr content for all three runs (identical suffix; full files
archived above):

```text
Probable seccomp violation: si_syscall=219 si_arch=0xc000003e thread=migrate-receive
```

Run results in the logs:

```text
QUAL1246_SHARED_SEND_RESULT ok=false err=Some("MigrationSourceResumed { vm_id: \"q1246shared\" }")
QUAL1246_SHARED_RECV_RESULT ok=false err=Some("OutcomeUnknown { operation: \"receive-migration for vm q1246shared\", reason: \"connection closed before a complete response was read\" }")
test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 2 filtered out
```

These are failure/disposition runs, not qualification runs. The source VM
processes left running by the intentionally panicking harness were terminated
by matching only the isolated `/tmp/opencode/qual-1246-wave8/live` work-root
command lines; no host CHV service or lab node was touched.

## 4. Upstream release and advisory re-check

Fresh GitHub API captures on 2026-12-28 are archived at
`/tmp/opencode/qual-1246-wave8/upstream-releases.json` (SHA-256
`3d52a24941039a17bc4abc1ca87309db939650b2d4bf8feafa73efa3899b43b1`) and
`/tmp/opencode/qual-1246-wave8/upstream-advisories.json` (SHA-256
`d451e7fd0332f0857aa9d386f24399a8540fc130a70166192fe471cfa76e9d4c`).

Releases returned (newest first): `v54.2` (2026-12-15), `v55.0`, `v53.1`,
`v54.1`, `v54.0`, `v53.0`, `v52.0`, `v51.2`, `v50.2`, `v51.1`. The checked
GitHub releases capture therefore shows v54.2 as the newest published release
in its returned set. The migration `SYS_restart_syscall` rule was checked only
in the v54.2, v55.0, and upstream `main` source files listed in §2; no source
search of the other releases, and no upstream PR/commit/branch search, is
archived here, so no claim is made about unexamined release sources or
unmerged upstream patches.

Advisories returned include:

- `GHSA-v7p5-939x-236r` / `CVE-2026-149223` (high, QCOW2 metadata corruption /
  host file exfiltration): vulnerable `<= v54.1`, patched `v55.0`, `v54.2`.
- `GHSA-3r3x-6hgg-2m38` (high, virtio-pmem UAF): vulnerable `<= v54.0`,
  patched `v53.1`, `v54.1`.
- Older `GHSA-f47p-p25q-83rh` / `CVE-2026-45782` and
  `GHSA-jmr4-g2hv-mjj6` / `CVE-2026-27211` are patched before v53.0.

Thus v54.2 contains both advisory fixes, but its default migration seccomp
filter remains incompatible with the freeze/resume rotation path. Pinned v53.0
remains affected by both post-v53.0 advisories.

## 5. Why the six D6-(b) legs were not run

| D6-(b) leg | Status | Reason |
|---|---|---|
| 01 Anchor kvm-smoke matrix | Not run | Candidate ineligible before campaign selection |
| 02 Serial-console re-check | Not run | Candidate ineligible before campaign selection |
| 03 M4.3 full-stack lifecycle | Not run | Candidate ineligible before campaign selection |
| 04 M4.6 scoped migration | Not run | Candidate ineligible before campaign selection |
| 05 M4.2/M4.4/M4.5 smokes | Not run | Candidate ineligible before campaign selection |
| 06 Security regression | Not run as a leg | Only the advisory/release re-check above was performed; no v54.2 campaign evidence exists |

## 6. Validation, cleanliness, and explicit non-claims

- Host state was captured before and after under isolated lab use:
  `/tmp/opencode/qual-1246-wave8/host-before.txt` (SHA-256
  `7cd53ecde68a2c7d5e7a962ce1d7deaad6ca5e05344c14ccab7e7f9a01942377`) and
  `/tmp/opencode/qual-1246-wave8/host-after.txt` (SHA-256
  `7d5e86d769cc5b5b963164ce233ed67be4da4591a611fe1945f3facc2f96943e`).
  `diff` shows only the capture timestamp changed: all CHV service PIDs,
  start times, listeners, runtime file hashes, system pin hash, and lab node
  PIDs/state were unchanged.
- The temporary test harness and build tree were removed from the worktree.
  Only this evidence document is changed. `make docs-check` and
  `git diff --check` pass.
- **Non-claims:** this record makes no Cloud Hypervisor v54.2 qualification or
  selection claim, no v53.0 qualification refresh, no advisory closure claim for
  pinned v53.0, no six-leg pass claim, no production/default-TLS migration
  scope expansion, no capability/token claim, and no claim that the upstream
  `SYS_restart_syscall` gap is fixed. The migration freeze/resume failure is
  recorded as a blocker for v54.2; a rule fix and a future full `#448` D6-(b)
  six-leg campaign remain required before any pin move. `#1246` stays open.
