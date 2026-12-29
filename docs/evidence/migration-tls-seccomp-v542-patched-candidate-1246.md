# Issue #1246 — Cloud Hypervisor v54.2 patched seccomp candidate provenance and freeze/resume reproduction (Wave 9 L1a)

**Date:** 2026-12-29
**Verdict:** candidate provenance recorded and repeated production-default
freeze/resume rotation passed **3/3** on the narrow patched v54.2 candidate.
**No pin move, no six-leg requalification campaign, no production-default TLS
qualification, no advisory-closure claim, and no `#1246` closure; pinned v53.0
remains unchanged.**
**Branch / baseline:** `evidence/1246-patched-candidate` from
`origin/main@20d2904398aa8835cc7a718518a7d02a2672218a`.
**Scope:** Wave 9 lane L1a — upstream re-check, narrow reproducible candidate
build/provenance, and repeated production-default destination freeze/resume
rotation reproduction. No production code, pin, default-TLS, or lockfile change
was made.

**Historical inputs preserved unchanged:** [Wave 8 v54.2 seccomp disposition](migration-tls-seccomp-v542-requalification-1246.md)
(3/3 `SIGSYS` syscall 219 failures), [Wave 7 feasibility record](migration-tls-seccomp-fix-feasibility-1246.md),
[ADR-056](../specs/adr/056-migration-memory-stream-tls.md), [Wave 9 maintainer decisions §3.1](../plans/2026-12-29-wave9-maintainer-decisions.md),
and [Wave 9 L1a plan §6](../plans/2026-12-29-wave9-open-issue-analysis-and-next-phase-plan.md).

## 1. Disposition

1. **No published upstream release closes the gap as of 2026-12-29.** GitHub
   releases newest-first start with `v54.2` (published 2026-12-15, tag commit
   `0fc542a644199d4fb9427ec3506208f8c4ba0670`); `v55.0` is older
   (2026-11-19). The v54.2, v54.1, v54.0, v55.0, `main`, and returned
   non-stable development branch `vmm/src/seccomp_filters.rs` sources all omit
   `SYS_restart_syscall` from both `migration_thread_rules()` and
   `migration_tcp_worker_thread_rules()`. The latest published release v54.2
   also still has that omission. Upstream PR/commit searches for
   `restart_syscall` returned only the 2023 PTY-process change (PR `#5524`,
   commit `0809e7f675d351708daad74d295dee69ed6bbaed`), not a migration fix.
   No upstream issue/PR was filed or coordinated in this lane; that remains a
   follow-up.
2. **The narrow patched candidate is authorized by the recorded decision and
   was produced reproducibly.** Starting from the exact v54.2 source tarball
   (`sha256 8d2c3621352ab4effa05ea60244366cbef48ee3ab90bc61f7ea2149ebd393899`),
   the only source change is adding `(libc::SYS_restart_syscall, vec![]),` to
   `migration_thread_rules()` and `migration_tcp_worker_thread_rules()`.
   Both `SYS_open` and `SYS_stat` remain present in the former as in v54.2; no
   other rule or source file was changed. The patch, build instructions,
   toolchain, and artifact checksums are recorded in §3. This custom build is
   not an upstream release artifact and is not qualified.
3. **Repeated production-default freeze/resume rotation passed 3/3.** With the
   destination frozen (`SIGSTOP`) only after a `migrate-receive` thread existed,
   TLS ownership rotated/pruned in flight, and `SIGCONT` resumed, all three
   runs completed shared-storage TLS migration with send/recv `ok=true`,
   destination `Running`, unchanged guest canary/boot identity/PID, clean
   cleanup/orphan sweep, and no `Probable seccomp violation` or syscall-219
   `SIGSYS` in any log/stderr. The prior Wave 8 v54.2 binary failed this exact
   scenario 3/3 with syscall-219 `SIGSYS` on `migrate-receive`.
4. **This is not a qualification and does not move the pin.** Pinned v53.0
   (`sha256 448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc`)
   remains in place with its reviewed advisory exposure visible. The next gate
   is independent candidate provenance/artifact review, then the full L1b
   `#448` D6-(b) six-leg campaign, then conditional L1c pin move and
   production-default TLS qualification. The six-leg campaign and L1b/L1c
   were not run here.

## 2. Upstream release, branch, and PR re-check (2026-12-29)

Raw API captures are archived under `/tmp/opencode/qual-1246-wave9-*.json` and
`/tmp/opencode/qual-1246-wave9-upstream/` with checksums in the manifest below.

| Upstream source inspected | SHA-256 of `vmm/src/seccomp_filters.rs` | `SYS_restart_syscall` in `migration_thread_rules()` / `migration_tcp_worker_thread_rules()` | `SYS_open` / `SYS_stat` in `migration_thread_rules()` |
|---|---|---|---|
| `v54.2` tag `0fc542a6…` (latest published release, 2026-12-15) | `bc1e6b6d22b244614bb758e55f5dae7a55b44897a78baaa12ba76cf09e3932e9` | omitted / omitted | present / present |
| `v55.0` tag `96bd3afd…` (2026-11-19) | `8a2965b0a42d08a26dfc31f8d00ed02b1d732e1a99fe5347d8b3c8b1ba1542a2` | omitted / omitted | present / present |
| `v54.1` / `v54.0` tags | `bc1e6b6d…` (same content) | omitted / omitted | present / present |
| `v53.1` tag `e255f69f…` | `159805268496af79f0d394ab4c5db4e6a80b4e12a4c8b38c19165b2773ff3b34` | omitted / omitted | omitted / omitted |
| `main` commit `b43b121281f70fdd77c13fe7dadebc7013edb3ea` (2026-12-29 capture) | `683d0101b0a4f63daab71e470eec27c3a34d8d6566548369c66485c614bfc8ac` | omitted / omitted | present / present |
| returned branch `dev/rbradford/vfio-musl-ci` (`1690c790…`) | `5aed44e8a86248bdcac98485a3722b2b3296c48d9b060971606c479be2429c74` | omitted / omitted | present / present |

Releases returned (newest first) begin `v54.2`, `v55.0`, `v53.1`, `v54.1`,
`v54.0`, `v53.0`, `v52.0`, `v51.2`, `v50.2`, `v51.1` (80 release entries in the
archived capture). The 30 returned branches contain `main`, stable branches,
Dependabot branches, a read-only merge-queue ref, and
`dev/rbradford/vfio-musl-ci`; no returned branch introduces the migration
`SYS_restart_syscall` rule. PR/commit searches for `restart_syscall` returned
total count 1 each: PR `#5524` ("vmm: allow restart_syscall() in PTY process",
closed) and commit `0809e7f675d351708daad74d295dee69ed6bbaed` (2023-06-19).
The broader archived `seccomp migration` PR search was also reviewed; no
migration-rule patch for this gap was found. This record makes no claim about
source not fetched or about unmerged upstream work beyond these archived
checks.

Advisories returned by the 2026-12-29 capture are unchanged from Wave 8:
`GHSA-v7p5-939x-236r` / `CVE-2026-149223` (affected `<= v54.1`, patched
`v55.0, v54.2`) and `GHSA-3r3x-6hgg-2m38` (affected `<= v54.0`, patched
`v53.1, v54.1`). Both affect pinned v53.0 and are patched by v54.2 source, but
this lane ran no advisory/CVE runtime leg and makes no closure claim.

## 3. Candidate source, patch, build, and artifact provenance

| Item | Value |
|---|---|
| Source release / tag | Cloud Hypervisor `v54.2`, release published `2026-12-15T22:41:19Z`, tag commit `0fc542a644199d4fb9427ec3506208f8c4ba0670` |
| Exact source tarball | `/tmp/opencode/ch-v54.2.tar.gz`, `sha256 8d2c3621352ab4effa05ea60244366cbef48ee3ab90bc61f7ea2149ebd393899` (extracts to `cloud-hypervisor-54.2/`) |
| Pristine `vmm/src/seccomp_filters.rs` | `sha256 bc1e6b6d22b244614bb758e55f5dae7a55b44897a78baaa12ba76cf09e3932e9`; identical to upstream tag contents fetched via API |
| Patch file (committed evidence copy) | [`patches/1246-v54.2-restart-syscall.patch`](patches/1246-v54.2-restart-syscall.patch), `sha256 f5e387e967073fa35222d6b258b4c81752139e9339a48097524ada8f1aa18a6e`; archived at `/tmp/opencode/qual-1246-wave9-candidate/patch/v54.2-restart-syscall.patch` |
| Patched `vmm/src/seccomp_filters.rs` | `sha256 049197782924a1687c9f54c5e64e64a91a61dd3b9eb051976a3aab2c7bac99b8`; `diff -qr` against pristine source shows only this file differs; `git apply --check` against a pristine copy passed |
| `Cargo.lock` | Unchanged from v54.2 tarball, `sha256 1b97f2c3f3af017febc8bf39c34890f07caa8b0716479d58a6af5b3e06899fbf` |
| Build tree | `/tmp/opencode/qual-1246-wave9-candidate/src` (target dir `/tmp/opencode/qual-1246-wave9-candidate/target`) |
| Build command | `CARGO_TARGET_DIR=/tmp/opencode/qual-1246-wave9-candidate/target cargo build --locked --all --release --features mshv --target x86_64-unknown-linux-musl` |
| Toolchain | `rustc 1.98.1 (48a229cea 2026-09-01)`, `cargo 1.98.1 (797e8a9bc 2026-08-05)`, `x86_64-unknown-linux-musl` target added; `musl-tools 1.2.4-2` (`musl-gcc` reports gcc 13.3.0). Upstream v54.2 release workflow uses the same x86_64-unknown-linux-musl `--all --release --features mshv` arguments with its pinned `1.89.0` toolchain; this custom build used host `1.98.1`. |
| Candidate `cloud-hypervisor` binary | `/tmp/opencode/qual-1246-wave9-candidate/bin/cloud-hypervisor`, 7,066,608 bytes, static-pie linked stripped ELF, reports `cloud-hypervisor v54.2.0`, `sha256 987a2323621bdde5c13db1e53a5f69796d862eb0d44530713aca890e91af7f02` |
| Candidate `ch-remote` binary | `/tmp/opencode/qual-1246-wave9-candidate/bin/ch-remote`, 2,212,632 bytes, static-pie linked stripped ELF, reports `ch-remote v54.2.0`, `sha256 474a08058bd1e2d41d5b15b6e96f4cda532c7dd0513e8246cb1a566007af8f64` |
| Upstream release binaries (distinct, unpatched) | `cloud-hypervisor-static` `sha256 44bf32c0806710d3581b3c10f8f9818018f54b3012c4a1a4409550eadcd73839` (reports `v54.2`), `ch-remote-static` `sha256 e93f4380a790033afd2c12ebcb85eead1b3bb781309d93d8d20b0b4d2706840a`; not used for these runs |

Patch content (the only source delta):

```diff
--- a/vmm/src/seccomp_filters.rs
+++ b/vmm/src/seccomp_filters.rs
@@ -1187,6 +1187,7 @@
         (libc::SYS_readv, vec![]),
         (libc::SYS_recvfrom, vec![]),
         (libc::SYS_recvmsg, vec![]),
+        (libc::SYS_restart_syscall, vec![]),
         (libc::SYS_rseq, vec![]),
         (libc::SYS_rt_sigreturn, vec![]),
         (libc::SYS_sched_getaffinity, vec![]),
@@ -1233,6 +1234,7 @@
         (libc::SYS_readv, vec![]),
         (libc::SYS_recvfrom, vec![]),
         (libc::SYS_recvmsg, vec![]),
+        (libc::SYS_restart_syscall, vec![]),
         (libc::SYS_rseq, vec![]),
         (libc::SYS_rt_sigreturn, vec![]),
         (libc::SYS_sched_getaffinity, vec![]),
```

Reproduction steps from a clean directory:

```bash
mkdir -p /tmp/opencode/ch-v54.2-candidate
tar -xzf /tmp/opencode/ch-v54.2.tar.gz -C /tmp/opencode/ch-v54.2-candidate
mv /tmp/opencode/ch-v54.2-candidate/cloud-hypervisor-54.2 /tmp/opencode/ch-v54.2-candidate/src
cd /tmp/opencode/ch-v54.2-candidate/src
patch -p1 < /path/to/1246-v54.2-restart-syscall.patch
rustup target add x86_64-unknown-linux-musl
# Ubuntu 24.04 prerequisite: sudo apt-get install -y musl-tools
CARGO_TARGET_DIR=/tmp/opencode/ch-v54.2-candidate/target \
  cargo build --locked --all --release --features mshv --target x86_64-unknown-linux-musl
```

Build log: `/tmp/opencode/qual-1246-wave9-candidate/build.log` (`sha256
b931901d860eaa1325dccaa6a3e29f698932362e8915993a7ae17564af77d521`);
archive provenance: `/tmp/opencode/qual-1246-wave9-runs/BUILD-PROVENANCE.txt`
(`sha256 76403318ce8d61490cbe4c1c0f4785f05e170ffda363635c215d1f8e2f54e670`).
Full archive checksum manifest:
`/tmp/opencode/qual-1246-wave9-runs/SHA256SUMS` (`sha256
6d282edfd8bf84713e12783b2e6a4afea750b27a20fe81a248720b7c51f7bf0d`). The
build used crates.io/git dependencies resolved by the pinned `Cargo.lock`; no
source or lockfile edit was made.

### Production-default seccomp guard

Production launch remains unchanged: `vmm_launch_args` in
`crates/chv-agent-runtime-ch/src/process.rs` supplies only `--no-shutdown`,
`--api-socket`, and the socket path. The guard test was run against this
worktree:

```bash
CARGO_TARGET_DIR=/tmp/opencode/chv-wave9-1246-target \
  cargo test -p chv-agent-runtime-ch --release \
  vmm_launch_command_keeps_default_seccomp_and_production_shape -- --nocapture
```

It passed (`test process::tests::vmm_launch_command_keeps_default_seccomp_and_production_shape ... ok`;
log `/tmp/opencode/qual-1246-wave9-runs/seccomp-guard-test.log`, `sha256
2f735877b1d1e2e9bd221b74e554a22799ff468c247a96d11b71f75d96962a24`). In the
live harness, `QUAL1246_DEFAULT_SECCOMP=1` selected the direct candidate binary
path (the wrapper functions that contain `--seccomp false` are diagnostic-only
and were bypassed); every run logged `QUAL1246_CH_MODE seccomp=default ...`.
No run log or stderr contains `--seccomp`, `Probable seccomp violation`, or
SIGSYS/syscall-219 output.

## 4. Repeated production-default freeze/resume rotation runs

Environment: Ubuntu 24.04 x86_64 host `dev`, Linux
`6.8.0-155-generic`, 32 vCPU AMD EPYC 9554P, 62 GiB RAM, `/dev/kvm` present.
Guest base image `/tmp/opencode/qual-1259/root-pristine.raw` (`sha256
6e55839182a45da58dd41ac1fd84ee16d9b961b60a8907640e66575b9ec1d584`);
firmware `/var/lib/chv/hypervisor-fw` (`sha256
dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624`).
Each run used an isolated private network/mount namespace
(`unshare --net --mount --propagation private`, `ip link set lo up`) and the
isolated work root `/tmp/opencode/qual-1246-wave9-live`; the candidate binary
was launched through the production adapter with default seccomp.

Temporary harness: adapted from Wave 8's archived
`/tmp/opencode/qual-1246-wave8/harness-v542-waitcomm.rs` (`sha256
967683ed7f7ce891522696e2334674b36c52ee6cac56b33cffe604b42d2c672f`) only to
retarget the candidate binary and isolated work root; archived as
`/tmp/opencode/qual-1246-wave9-runs/harness-v542-patched.rs` (`sha256
1127ee08d928993c1c1a68a81d2a9c17babb4740fed7ca83f613dcb826f3eeb3`) and
removed from the worktree before commit. It was built with:

```bash
cd /tmp/opencode/chv-wave9-1246-candidate
CARGO_TARGET_DIR=/tmp/opencode/chv-wave9-1246-target \
  cargo test -p chv-agent-core --release --test qual_live_1246_tmp --no-run
```

Each run executed the compiled test binary as:

```bash
unshare --net --mount --propagation private bash -euo pipefail -c '
  ip link set lo up
  cd /tmp/opencode/chv-wave9-1246-candidate
  export QUAL1246_DEFAULT_SECCOMP=1
  export QUAL1246_FREEZE_WAIT_COMM=migrate-receive
  exec /tmp/opencode/chv-wave9-1246-target/release/deps/qual_live_1246_tmp-15a90cebea1d4f84 \
    qual_live_1246_shared_tls --ignored --nocapture
'
```

Before each run the host was checked for other active qualification/harness
processes and namespaces; none were launched by this lane, and only the
existing CHV service namespace remained. Each run booted the source guest,
completed the adapter-level TLS conflict/refusal matrix, started a 2-connection
shared-storage TLS migration, waited until `migrate-receive` threads existed
(`QUAL1246_FREEZE_WAIT_COMM needle=migrate-receive found=true
send_finished=false`), sent destination `SIGSTOP`, rotated/pruned TLS material
in flight (`pinned_unchanged=true`, `send_finished_mid_rotation=false`), and
sent `SIGCONT`. Every run stopped at least one `migrate-receive` thread in
syscall 7 (`poll`) and resumed cleanly.

| Run | Run log (SHA-256, bytes) | Destination stderr (SHA-256, bytes) | Source stderr (SHA-256, bytes) | Capture (SHA-256, bytes) | Outcome |
|---|---|---|---|---|---|
| 1 | `/tmp/opencode/qual-1246-wave9-runs/run1/run1.log` (`c5ae8e71089cae6747306ba254da8e9df65f4c6f8f903ed669eb9450bd449a6a`, 9,829) | `/tmp/opencode/qual-1246-wave9-runs/run1/dst-stderr.log` (`131dd7b970d4d2a4a00ecae431d5e33f7df2ed9ce7c36f1e128737d3bd0fd564`, 109) | `/tmp/opencode/qual-1246-wave9-runs/run1/src-stderr.log` (`ce6da10c69937113f79b7f36c00fbdfed5c849757faa4573a339ab38a719dbc7`, 342) | `/tmp/opencode/qual-1246-wave9-runs/run1/shared-migration.pcap` (`e79dc530cd0e2755284320480c47b59b2fe07c1ae2ab16fc097a065900fba7bd`, 753,595,047) | **PASS** 41.14 s; migration 2576 ms; send/recv `ok=true`; destination `Running`; canary/boot/PID matched; cleanup/orphan sweep clean |
| 2 | `/tmp/opencode/qual-1246-wave9-runs/run2/run2.log` (`6fc3b7901026c958134e4c191872dd1a9593fa76183976e8a6a48319d39817e4`, 9,745) | `/tmp/opencode/qual-1246-wave9-runs/run2/dst-stderr.log` (`4178ae17f6a836c10ea97c2cf14242361bd90a0eb2431861de70ca7da0422e43`, 109) | `/tmp/opencode/qual-1246-wave9-runs/run2/src-stderr.log` (`f731407eb30963d836079003990bee6550c8efe7ff356446173da9e22c389421`, 342) | `/tmp/opencode/qual-1246-wave9-runs/run2/shared-migration.pcap` (`c2e4442cfd1facaed0f86bcae18a285b0022f48ee5ffc1d86ca3619337146b54`, 755,700,781) | **PASS** 30.83 s; migration 2768 ms; send/recv `ok=true`; destination `Running`; canary/boot/PID matched; cleanup/orphan sweep clean |
| 3 | `/tmp/opencode/qual-1246-wave9-runs/run3/run3.log` (`696ec6f96850cc0522115c07d3fb3209aac0e750e31dbec030ca90314cdeed67`, 9,669) | `/tmp/opencode/qual-1246-wave9-runs/run3/dst-stderr.log` (`84ec844f4c2f2732a47a153c089fe108211cfe5ade5251732130f6e98430a05c`, 109) | `/tmp/opencode/qual-1246-wave9-runs/run3/src-stderr.log` (`f695ce70e575b70632bd80375ed6915e66430dd25d2e1198b7de13dc1382c460`, 342) | `/tmp/opencode/qual-1246-wave9-runs/run3/shared-migration.pcap` (`962f6a600188b72d31dcb463191d6619502a14bfd93f25a11ace240a16e090e0`, 767,911,478) | **PASS** 35.08 s; migration 2522 ms; send/recv `ok=true`; destination `Running`; canary/boot/PID matched; cleanup/orphan sweep clean |

Common markers from all three runs:

```text
QUAL1246_CH_MODE seccomp=default reason=production-baseline binary=/tmp/opencode/qual-1246-wave9-candidate/bin/cloud-hypervisor
QUAL1246_FREEZE_WAIT_COMM needle=migrate-receive found=true send_finished=false ...
QUAL1246_ROTATION_INFLIGHT frozen_role=destination ... send_finished_before_freeze=false
QUAL1246_ROTATION_SNAPSHOT pinned_unchanged=true ... send_finished_mid_rotation=false ...
QUAL1246_SHARED_SEND_RESULT ok=true err=None
QUAL1246_SHARED_RECV_RESULT ok=true err=None
QUAL1246_SHARED_DEST_AFTER state=Running
QUAL1246_SHARED_CANARY ... same_sha=true boot_same=true pid_same=true
QUAL1246_CLEANUP source_exists=false new_exists=false dest_exists=false
QUAL1246_ORPHAN_SWEEP removed=1 orphan_exists=false active_exists=true live_exists=true ambiguous_symlink_retained=true
```

Destination stderr in every run contained only the existing config-overwrite
warning (`The existing VM config will be overwritten`) and no seccomp
violation. Source stderr contains the expected expired-role refusal-probe line
(`Migration failed: ... Connection refused`); the harness logged that probe as
`QUAL1246_EXPIRED_ROLE_PROBE result_ok=false error=Some("MigrationSourceResumed
{ vm_id: \"q1246shared\" }") before=Some("Running") after=Some("Running")`, and
the subsequent real shared migration returned `ok=true` on both sender and
receiver. This is adapter-level shared-storage evidence only; raw pcap archives
were captured but not parser-audited for any D-CL7/no-plaintext claim.

## 5. Teardown, host guard, validation, and non-claims

- **Isolated teardown:** after each run the teardown check matched only
  processes whose executable was the candidate binary and whose command line
  referenced `/tmp/opencode/qual-1246-wave9-live`; it reported
  `KILL_ISOLATED_VMMS none` in all three runs (teardown logs hash
  `f67f45b5590e9d0368728177b284d2c14f703ff87e1ae65754b70b1e61aad4d7`).
  Final checks found no isolated processes, no isolated mounts or mountinfo
  references, and the isolated live work root was removed. No new network
  namespace was created; the existing `ns-4f10802abc15edcfcb37d5d076d7afcb`
  remained.
- **Host guard:** full before/after captures are
  `/tmp/opencode/qual-1246-wave9-runs/host-before.txt` (`sha256
  a1e317eb74fbb9b738008d1bebfb320e52055e7694ef26f1233353980b406f0c`) and
  `host-after.txt` (`sha256
  1f38a1e4f905b63ff20e9472f7dc62028a522b91a29867437f67ed37e4cf1dd1`);
  their full process lists differ due to unrelated host/kworker activity during
  the window, so the protected sections were compared separately: `HOST`,
  `NETNS`, `LISTENERS`, `LAB PIDS`, `LAB CMDLINES`, `PINS AND RUNTIME HASHES`,
  and `CHV PROCESSES` are byte-identical
  (`b844f95939b46778ae84eef6247f3e1bbfa11958cd928a2d7f470796b99c1d33` for both
  `host-before-protected.txt` and `host-after-protected.txt`). CHV service PIDs
  `3566934`, `3566941`, `3566943`, `3567059`; lab VMM PIDs `1426518`,
  `1426521`, `1426525`; `/usr/local/bin/cloud-hypervisor` pin hash
  `448af3d4…`; firmware and configuration hashes; listeners; and the existing
  netns were unchanged. No host-side workaround or agent restart was used.
- **Repository cleanliness:** the temporary harness was removed before commit.
  Only this evidence document and the text patch under `docs/evidence/patches/`
  were added; no production source, pin, default TLS, proto, migration,
  lockfile, or binary was changed. `python3 -B scripts/check-docs-links.py` on
  the changed docs and `git diff --check` passed.
- **No failed reproduction attempts in this wave:** all three runs passed. The
  Wave 8 failure logs/archives remain preserved unchanged under
  `/tmp/opencode/qual-1246-wave8/`. The full Wave 9 raw archive manifest is
  `/tmp/opencode/qual-1246-wave9-runs/SHA256SUMS` (`sha256
  6d282edfd8bf84713e12783b2e6a4afea750b27a20fe81a248720b7c51f7bf0d`).
- **Explicit non-claims:** this record makes no Cloud Hypervisor v54.2 or
  patched-candidate qualification, selection, or release-artifact claim; no
  six-leg D6-(b) pass or L1b/L1c claim; no production-default TLS qualification
  claim; no advisory-closure or CVE-runtime claim; no v53.0 pin move; no
  capability/token claim; no `#1262` evaluation claim; and no claim that all
  migration syscall gaps are proven closed. It records only that the narrow
  migration-rule patch closes the observed syscall-219 freeze/resume failure in
  the three repeated adapter-level runs above.
- **Next gate:** independent read-only candidate provenance/artifact review to
  `NO FINDINGS`, then L1b full `#448` D6-(b) six-leg requalification campaign
  for this candidate under `docs/evidence/vmm-requalification/` (clean
  `cargo build --release --locked` recording per plan), then conditional L1c
  atomic pin move and production-default TLS qualification only if all legs
  pass. If review or the six-leg campaign fails, keep pinned v53.0 unchanged
  with advisory exposure visible and write the advisory-discharge fallback plan
  required by decision §3.1. `#1246` stays open.
