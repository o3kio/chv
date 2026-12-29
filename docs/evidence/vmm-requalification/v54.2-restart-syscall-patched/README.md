# D6-(b) VMM Re-qualification — Cloud Hypervisor v54.2 (restart-syscall patched candidate)

> Campaign: [#448](https://github.com/kubedoio/chv/issues/448) (decision D6, option (b)) · Lane L1b [#1246](https://github.com/kubedoio/chv/issues/1246).
> Capability maturity vocabulary: CODED / CI-VERIFIED / KVM-VERIFIED / MULTI-HOST-VERIFIED / RELEASED / FIELD-QUALIFIED.
> Evidence root for this campaign: `docs/evidence/vmm-requalification/v54.2-restart-syscall-patched/`
> Recording baseline: `ffc0af7500458be21794724a5811161d3574c986` (clean evidence worktree, branch `evidence/1246-six-leg-campaign`).

## Campaign verdict — FAILED / STOP, pin does not move

The patched v54.2 candidate did **not** pass the full `#448` D6-(b) six-leg
requalification campaign. The campaign stopped at the M4.4 network smoke after a
genuine current-main `chv-nwd` product defect was isolated: deletable
multiqueue TAP interfaces are not detached by `detach_vm_nic()` because the
delete command omits `multi_queue` and the kernel returns `EINVAL`. M4.5 storage
and the runtime security-regression leg were therefore **not executed**.

- **No pin move was made.** The host system pin remains Cloud Hypervisor v53.0,
  sha256 `448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc`.
- **No production code, pins, default TLS configuration, or tokens were
  changed.** This record is docs/evidence only.
- **No L1c qualification, advisory closure, or #1246 closure is claimed.**
- **Required fallback:** fix the nwd multiqueue TAP detach defect (and address the
  M4.2 packaged-default boot blocker below) in separate reviewed product PRs,
  then either requalify a fixed candidate or keep the visible v53.0 pin with the
  recorded advisory-discharge items. The v53.0 pin is currently exposed to two
  high-severity advisories recorded in the fresh snapshot (see
  [06-security-regression.md](06-security-regression.md)); that exposure is
  visible and remains open, not silently discharged.

This README and the six leg documents follow the v53.0 campaign pattern and
record every leg, attempt, failure, accommodation, host-safety guard, and
explicit non-claim truthfully.

## Candidate tuple

| Artifact | Version / source | sha256 |
|---|---|---|
| Upstream source tarball `cloud-hypervisor-54.2` | `/tmp/opencode/ch-v54.2.tar.gz`; upstream tag `v54.2` → tag object `a14051db9368165034cda90b0d45db3b83894b73` → commit `0fc542a644199d4fb9427ec3506208f8c4ba0670` | `8d2c3621352ab4effa05ea60244366cbef48ee3ab90bc61f7ea2149ebd393899` |
| Restart-syscall patch | `v54.2-restart-syscall.patch` (adds `(libc::SYS_restart_syscall, vec![]),` to both migration thread rule sets) | `f5e387e967073fa35222d6b258b4c81752139e9339a48097524ada8f1aa18a6e` |
| `vmm/src/seccomp_filters.rs` pristine → patched | upstream tarball → patched candidate source | `bc1e6b6d22b244614bb758e55f5dae7a55b44897a78baaa12ba76cf09e3932e9` → `049197782924a1687c9f54c5e64e64a91a61dd3b9eb051976a3aab2c7bac99b8` |
| `cloud-hypervisor` (patched candidate) | `cloud-hypervisor v54.2.0`; 7,066,608 B, static-pie stripped ELF | `987a2323621bdde5c13db1e53a5f69796d862eb0d44530713aca890e91af7f02` |
| `ch-remote` (patched candidate) | `ch-remote v54.2.0`; 2,212,632 B | `474a08058bd1e2d41d5b15b6e96f4cda532c7dd0513e8246cb1a566007af8f64` |

The candidate was rebuilt from the verified upstream tarball plus the patch with
`rustc 1.98.1` / `cargo 1.98.1` and:

```bash
CARGO_TARGET_DIR=/tmp/opencode/qual-1246-l1b-candidate-target \
  cargo build --locked --all --release --features mshv --target x86_64-unknown-linux-musl
```

Both built binary digests matched the previously staged candidate digests before
and after every leg. Build provenance is preserved at
`/tmp/opencode/qual-1246-l1b/build/candidate/build-provenance.txt`; Cargo.lock
was unchanged before/after (`1b97f2c3f3af017febc8bf39c34890f07caa8b0716479d58a6af5b3e06899fbf`).
The patch is archived at `/tmp/opencode/qual-1246-l1b/archive/v54.2-restart-syscall.patch`.
Upstream tag/commit API captures are archived as `archive/v54.2-tag-api.json` and
`archive/v54.2-tag-commit-api.json`.

### CHV stack binaries used by stack-level legs

Built from the same clean recording baseline `ffc0af7500458be21794724a5811161d3574c986`
with `CARGO_TARGET_DIR=/tmp/opencode/qual-1246-l1b-stack-target cargo build --release --workspace --locked`
(`rustc 1.98.1`), all reporting `0.4.0 (commit ffc0af75, build 2026-12-29, channel stable)`
(`chvctl` reports `0.4.0`):

| Binary | sha256 |
|---|---|
| `chv-controlplane` | `e7d225d377035694139019032a9bac29ddf8f087ea7c520f28dce35ea7887946` |
| `chv-agent` | `daa0690c4c183999b4d065e5c4efc5c1bf480f0d9f5be469eaa76571ddcedb69` |
| `chv-stord` | `b37404e79b946210d5b7741c1411bd99e70c013a3dad94f8fe42e22d2e7de59b` |
| `chv-nwd` | `47945b0e51ffd525af82dd9862b6ae22ce9541ead87d4c96c01fcaaf6a53b51a` |
| `chvctl` | `5b5054575ac2386822b2b6ca0f3e96818b5ea3559ddcba21fd529ec87909d849` |
| `CANDIDATE_SHA` | `319c721e97ffe6538918b5f814a875e2e45e2618ad0a2b7e3e1e19c5e84c9c51` |

Qualification inputs: read-only firmware `dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624`;
guest images `noble-server-cloudimg-amd64.img` `b1c9e511d5f0e68583f7ceffb9bceffe3544727be4ce390c255685cdda179ee9`
and `ubuntu-noble-direct.raw` `6e55839182a45da58dd41ac1fd84ee16d9b961b60a8907640e66575b9ec1d584`.

## Host and isolation

- Host: `dev`, Ubuntu 24.04.5 LTS, kernel `6.8.0-155-generic`, `/dev/kvm`
  present. Pre-existing host lab VMs `/tmp/opencode/lab/node1-3` (PIDs
  `1426518`, `1426521`, `1426525`) and host CHV services were never disturbed.
- The anchor, serial-console, M4.3 lifecycle, M4.6 migration, and M4.4
  network attempts ran inside private mount+net+pid namespaces:
  `unshare --mount --propagation private --net --pid --fork --mount-proc`
  with private `/run`, `/var/lib/chv`, `/var/lib/chv-qual`, read-only images,
  and the candidate bind-mounted namespace-locally over
  `/usr/local/bin/cloud-hypervisor` and `/usr/local/bin/ch-remote`. The host
  pin file was never opened for write; the bind mount vanished on exit.
  M4.2 clean-install (in [05-smokes.md](05-smokes.md)) required the host
  system bus (`/run/dbus/system_bus_socket` and `/run/systemd`) and therefore
  ran directly on the host with a dedicated private root
  `/var/lib/chv-qual-l1b-m42` and host guards before/after. The failed
  container root state is preserved under
  `/tmp/opencode/qual-1246-l1b/archive/03-m42-legb-default-tls-blocker/root-state/`;
  `/var/lib/chv-qual-l1b-m42` was removed after preservation. M4.5 and leg 06
  (runtime security regression) did not run after the STOP.
- `host-guard.sh` captured host services, lab VMs, listeners, runtime files,
  key file digests, network namespaces, nft tables, and processes before/after
  each leg and at campaign end. Per-leg before/after diffs are zero apart from
  `captured_utc`, the initial baseline guard variant lacking
  `/usr/bin/cloud-hypervisor` and empty `--- loops ---`/`--- vgs ---` sections
  (the final guard records those), and the externally caused removal and
  restoration of host `/var/lib/chv/nwd` during the M4.4 attempts (see
  [05-smokes.md](05-smokes.md) and the concurrent-activity disclosure below).
- Host pin verified unchanged before/after every leg and at final capture:
  `/usr/local/bin/cloud-hypervisor --version` → `cloud-hypervisor v53.0`, sha256
  `448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc`;
  `/usr/bin/cloud-hypervisor` is a pre-existing symlink to that same pin.
- Final host state at `2026-12-29T17:18:08Z`: host services active
  (`chv-controlplane` PID 3566934, `chv-stord` PID 3566943, `chv-nwd` PID
  3566941, `chv-agent` PID 3567059), lab PIDs `1426518/1426521/1426525` alive,
  `/var/lib/chv/nwd` present with the exact pre-campaign topology/hosts/lock
  content, no isolated qualification processes or mounts remain, and the
  evidence worktree remains clean until the docs commit. Final guard is archived
  at `archive/final-host-guard.txt`
  (sha256 `262a9683f110c6cf4fac67450aa9b1f09885d0c31393d46b29f86a42c09030ae`).

## Legs

| Leg | Evidence | Status |
|---|---|---|
| Anchor — kvm-smoke matrix on candidate | [01-anchor-leg.md](01-anchor-leg.md) | **PASS** at harness tier (`leg_rc=0`, 21 PASS / 0 FAIL / 0 WARN, `[RESULT] PASSED`; no guest-facing claim) |
| Serial-console re-check (m2.5 e-series against patched v54.2) | [02-serial-console-recheck.md](02-serial-console-recheck.md) | **PASS with documented residual** (`leg_rc=0`, errors=0; E3 socket-late arm retains 12,444 B pre-login output and login_count=0 after 60 s late poll despite banner present; improved vs v53's 278 B but not fully closed) |
| M4.3 lifecycle & recovery | [03-m43-lifecycle.md](03-m43-lifecycle.md) | **PASS** (`leg_rc=0`, 130 PASS / 0 FAIL / 2 WARN, errors=0; `--yes` scratch harness accommodation, committed script unchanged) |
| M4.6 scoped migration (two-stord mTLS matrix) | [04-m46-migration.md](04-m46-migration.md) | **PASS** (`leg_rc=0`, 146 PASS / 0 FAIL / 0 WARN, errors=0; offline grpcurl cache + curl shim accommodation) |
| M4.2 / M4.4 / M4.5 smokes | [05-smokes.md](05-smokes.md) | **FAIL / STOP** — M4.2 Leg A static packaging PASS, **Leg B boot FAIL** (default mTLS `client_ca_path` requirement and metrics/console port collisions); M4.4 attempt 1 harness tap-discovery drift, **attempt 2 FAIL on genuine nwd multiqueue TAP detach defect**; M4.5 **not run** after STOP |
| Security regression + advisory re-check | [06-security-regression.md](06-security-regression.md) | **Records tier only** — fresh advisory snapshot recorded (two high advisories affect the v53.0 pin; v54.2 lies outside their listed vulnerable ranges); runtime security regression **not run** after STOP; **no closure claim** |

## Defects, blockers, and STOP disposition

1. **Genuine product defect (campaign-blocking), M4.4:** current-main
   `crates/chv-nwd-core/src/executor.rs::detach_vm_nic()` (line 2626; delete
   command at line 2639) invokes `ip tuntap del dev <tap> mode tap` without
   `multi_queue`. VM1 `qual-net-1` has `--cpu 2`, so
   `derive_boot_vcpu_queues()` / `net_queues_require_multi_queue()` in
   `crates/chv-agent-runtime-ch/src/process.rs:5943-6005` selects a multiqueue
   tap (`tap-3b7109fa`) while `tap_create_args()` uses `multi_queue`. The kernel
   rejects plain delete with `ioctl(TUNSETIFF): Invalid argument`. The agent's
   best-effort delete cleanup logs `delete cleanup: detach_nic failed, continuing`
   and leaves the tap behind until scenario teardown; the hard assertion fails:
   `[QUAL][FAIL] FORBIDDEN: scenario taps remain 30s after vm deletes: tap-3b7109fa`.
   An isolated netns proof confirms `plain_delete_of_multiqueue_rc=1
   multiqueue_delete_of_multiqueue_rc=0 plain_tap_delete_rc=0`. No assertion was
   masked and no product code was patched. Preserved evidence:
   `/tmp/opencode/qual-1246-l1b/archive/06-m44-network-attempt2-tap-detach-defect/`
   (including `README.md` and `isolated-netns-multiqueue-tap-proof.txt`).
2. **Packaged default-config boot blocker, M4.2 Leg B:** clean-install Leg B
   failed with `chv-controlplane` exiting
   `Internal("mTLS required: set client_ca_path for client certificate verification, or CHV_ALLOW_INSECURE=1 for dev")`,
   while `chv-stord` (metrics `127.0.0.1:9101`), `chv-nwd` (metrics `127.0.0.1:9102`),
   and `chv-agent` (console `127.0.0.1:8444`) failed with `Address already in
   use`. `CHV_ALLOW_INSECURE` and tokens were **not** enabled; no default TLS or
   config was weakened. Preserved failed root state/logs/packages:
   `/tmp/opencode/qual-1246-l1b/archive/03-m42-legb-default-tls-blocker/`.
   Leg A static packaging contract passed (`errors=0 warnings=0`); Leg B log
   totals are 46 PASS / 2 WARN / 2 FAIL.
3. **Serial E3 socket-late residual:** the file arm passed fully, and the
   socket-late arm delivered the boot banner but stalled at 12,444 B with
   `login_count=0` after a 60 s late poll (`arrival_count=1281`, first byte
   0.0 s, last byte 0.022 s, serial-manager alive). This is recorded as a
   residual defect/limitation, not a clean pass.
4. **Not executed due to STOP:** M4.5 storage smoke and all runtime
   security-regression tests (raw-CH CVE chain/locking/no-new-regressions)
   were not run once M4.4 failed. No claim is made for them.

## Harness accommodations and attempt history (committed scripts unchanged)

All raw attempts and diffs are preserved under `/tmp/opencode/qual-1246-l1b/archive/`;
no committed qualification script was modified on the recording baseline.

- **M4.2:** attempt 1 debootstrap failed in a private netns (no network);
  attempt 2 `systemd-nspawn` could not reach the host system bus because the
  private namespace hid `/run`; attempt 3 clean-install direct stopped at
  `dpkg -i` because the minimal noble base lacked `chv-node`'s declared runtime
  dependencies (`dnsmasq-base`, `genisoimage`, `qemu-utils`). The final direct
  run used a private root `/var/lib/chv-qual-l1b-m42` and a cached noble base
  tarball preseeded with those three declared dependencies (base tarball sha256
  `8f1b6f0e9f954264fe4af01b4e59d173b91389df589bf642dae0b77800bd0f4b`). All
  three aborted attempts are archived under `archive/03-m42-attempt*`.
- **M4.6:** the isolated netns has no network, so `m4.6-migration.sh` could not
  download `grpcurl`; the script was not changed. A pre-downloaded
  `grpcurl_1.9.3_linux_x86_64.tar.gz` matching the checked-in
  `grpcurl_1.9.3_checksums.txt` (sha256 `a926b62a85787ccf73ef8736b3ae554f1242e39d92bb8767a79d6dd23b11d1d5`)
  was staged in the private root `grpcurl-cache/`, and a namespace-local
  `curl` shim (`84c503ec...`) served only that verified cache; recorded in
  `archive/05-m46-migration-artifacts/m4.6-artifacts/grpcurl-provisioning.txt`.
- **M4.3:** current-main `chvctl` requires `--yes` for noninteractive destructive
  verbs. Attempt 1 failed at Leg F `vm delete` locally before any HTTP request.
  Attempt 2 aborted because running a scratch script outside the repo resolved
  `REPO_ROOT` to `/tmp`; final attempt 3 bind-mounted a scratch copy over the
  worktree path namespace-locally, adding only `--yes`. Diff archived at
  `archive/04-m43-lifecycle-attempt1-cli-confirmation/qual-scripts--yes.diff`.
- **M4.4:** attempt 1 exposed harness `tap_of()` drift (`cloud-hypervisor.stderr.log`
  no longer contained the expected `Tap tap-...` line); a scratch-only fallback
  parsed nwd/agent `attached VM NIC` log lines (diff archived at
  `archive/06-m44-network-attempt1-tap-parsing/tap_of-accommodation.diff`).
  Attempt 2 reused that scratch overlay plus `--yes` (sha256
  `a5c76717ae0ee41934318ee1097216e4982ae6d3cce8efbea6ce4a0817a78c12`; committed
  script `e6b2dffa...` unchanged) and exposed the genuine product defect.
- **M4.2 packages:** built from clean `ffc0af75` source in a scratch tree
  (`m42-src`) with UI build and `scripts/build-packages.sh`; hashes are in
  `logs/m42-artifacts.sha256` and the archive:
  tarball `52ae5917b974827b6af9ee6023b407cea0129b0edda30edb39dbbecf6c9a7750`,
  `chv-controlplane` deb `c07bf4d3dc9b9a4c6ee7c3bff89dcb9e9547494638e565329e29ff045605e9a5`,
  `chv-monitor-agent` deb `59b7892713f547aa195b1200b66ca21649608b7ce1d9d316ef3a09e770c332a5`,
  `chv-node` deb `9f996915cc984d0ac96666a30db426a99f1b61ab5e863e3bf5c298f73287c7e1`,
  `chvctl` deb `b6a56ac28de970611f0d062f13182a499619d1ae6ef7bcad96abba5be1ce4bbd`.

## Concurrent host activity and restoration (disclosed)

Other concurrent sessions on this host were active during the campaign. The
host `/var/lib/chv/nwd` directory was externally removed twice during M4.4
attempts (2026-12-29T16:56:54Z and 17:05:57Z, unrelated to this isolated
namespace work). It was restored both times from the verified pre-existing v53
backup `/tmp/opencode/qual-1253-snap-mig/system-backup-20261227T153928Z/var-lib-chv-nwd/`;
the post-restore guard matched the pre-attempt guard exactly apart from
`captured_utc`. A final host guard at **2026-12-29T17:18:08Z** confirmed
`/var/lib/chv/nwd` present with exact expected entries and hashes, host services
active, all lab VMs alive, host pin v53.0 unchanged, and no qualification
leftovers. The final guard also shows unrelated listeners added on loopback
ports `127.0.0.1:37489/39111/40761` owned by another `chv_controlplan` process
(PID 2104074) not started by this campaign; that external activity is disclosed
rather than attributed to the campaign. `/usr/bin/cloud-hypervisor` is a
pre-existing symlink to `/usr/local/bin/cloud-hypervisor` and hashes to the same
v53.0 pin.

## Raw evidence, archive paths, and checksum manifest

Campaign working archive root: `/tmp/opencode/qual-1246-l1b/`.

- Per-leg logs and metadata: `logs/01-anchor.log`, `logs/02-serial.log`,
  `logs/03-m42-clean-install-direct.log`, `logs/04-m43-lifecycle.log`,
  `logs/05-m46-migration.log`, `logs/06-m44-network.log` plus their `*-meta.txt`.
- Preserved attempts/artifacts: `archive/01-anchor-artifacts/`,
  `archive/02-serial-artifacts/` (including two aborted serial harness attempts),
  `archive/03-m42-*` (three aborted M4.2 attempts, clean-install artifacts, and
  failed Leg B root state), `archive/04-m43-lifecycle-attempt*`,
  `archive/04-m43-lifecycle-artifacts/`, `archive/05-m46-migration-artifacts/`,
  `archive/06-m44-network-attempt1-tap-parsing/`,
  `archive/06-m44-network-attempt2-tap-detach-defect/`, and the upstream
  advisory snapshot `archive/upstream-advisories.json`
  (sha256 `d451e7fd0332f0857aa9d386f24399a8540fc130a70166192fe471cfa76e9d4c`).
- Checksum manifest: `archive/SHA256SUMS` covers all non-sparse archive files
  (including preserved logs, build provenance/binaries, deb/tarball artifacts,
  scratch qual-script patches, API captures, host guards, and 28,817 files
  total; verify with `sha256sum -c archive/SHA256SUMS` from the archive root).
  Current manifest sha256:
  `e211747be4f0d377df423c2ad40f00494e8141f572f5e14038cf6ecd5845c938`.
  During review the archived derived summary
  `archive/04-m43-lifecycle-attempt1-cli-confirmation/README.txt` was corrected
  from its stale `118 PASS / 1 error` count to the raw-log totals, and its
  manifest entry was updated (`29db605f...` → `1eba4580...`; the manifest
  digest changed from `8cefd7ad...` to the digest above). No raw log or
  database file was rewritten.
- **Reviewer-side SQLite `-shm` side effect (disclosed):** after the original
  manifest was generated, an independent reviewer opened one archived failed
  deployment SQLite database; SQLite refreshed
  `archive/06-m44-network-attempt2-tap-detach-defect/artifacts/chv-qual-failed-chv-qual-pVRh3S/controlplane/controlplane.db-shm`
  (`b6f2866c1db6bcc22b4bf39456ea39ad1a2cc4f62599c036f38ff37836a3be66`
  → `04bc743be9fb79ba044512f94cd4d7c11162803aa64d636cc9cf329e205b76a3`;
  raw `controlplane.db` `ea2569ad...` and `-wal` `f819686b...` unchanged).
  That manifest entry was intentionally left unchanged so the side effect is
  not hidden: `sha256sum -c archive/SHA256SUMS` currently reports **28,816 OK**
  and **1 FAILED** for that `-shm` file only.
- **Sparse-image exclusion:** seven failed-deployment VM disk images are
  `10,737,418,240` bytes logical each, sparse (~1.8 GiB allocated each). Their
  raw files are preserved under `archive/` but intentionally excluded from
  `archive/SHA256SUMS` to avoid ~70 GiB of zero-read hashing; their apparent
  sizes, allocated 512-byte block counts, and paths are recorded in
  `archive/SHA256SUMS.sparse-images.txt`
  (sha256 `75a1050616e805301cbfed08032175744f41badac52111526f176ef5aee8e073`).
  All other archive/log/build/qual-script/patch/advisory/host-guard files are
  covered by `archive/SHA256SUMS`; apart from the disclosed reviewer-side
  `-shm` mismatch above, the remaining entries verify OK.
- Host guards: `archive/host-before.txt` (campaign baseline) and
  `archive/final-host-guard.txt` (final, 17:18:08Z, sha256
  `262a9683f110c6cf4fac67450aa9b1f09885d0c31393d46b29f86a42c09030ae`).

## Explicit non-claims

- No Cloud Hypervisor pin move; host pin remains v53.0.
- No L1c qualification, no production-default live TLS migration qualification,
  no advisory closure, and no #1246 closure.
- No production code, pin/checksum, default TLS configuration, or token changes;
  no `CHV_ALLOW_INSECURE` or weakened seccomp/launch flags; `--seccomp
  false/log/errno` was never used.
- No guest-facing or multi-host qualification claim from the anchor leg
  (kvm-smoke never boots a VM).
- No claim that the serial E3 socket-late residual is fully fixed; no claim for
  M4.2 Leg B packaged-default boot (failed) or M4.4 network qualification
  (failed on genuine product defect).
- No claim for M4.5 storage or runtime security regression, both not run after
  STOP.
- No advisory discharge claim for the exposed v53.0 pin; fallback/requalification
  is required.
