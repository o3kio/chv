# D6-(b) VMM Re-qualification — Cloud Hypervisor v54.2 (restart-syscall patched candidate), fixed-baseline six-leg re-run r4

> Campaign: [#448](https://github.com/kubedoio/chv/issues/448) (decision D6, option (b)) · Lane L1b [#1246](https://github.com/kubedoio/chv/issues/1246).
> Capability maturity vocabulary: CODED / CI-VERIFIED / KVM-VERIFIED / MULTI-HOST-VERIFIED / RELEASED / FIELD-QUALIFIED.
> Evidence root for this campaign: `docs/evidence/vmm-requalification/v54.2-restart-syscall-patched-requal-r4/`
> Recording baseline: `abefae39e7e1409d8e030d26c5b902dffbb054a5` (clean evidence worktree, branch `evidence/1246-fixed-baseline-six-leg-r4`).
> Fixed qualification baseline for every r4 leg: `a806cf8b085022e7529bc6cf26ab5ebf81b99ec8` (tree `694ad8faefaaf8f1587ee363453d23c58f9f23ce`; includes the `#1362` packaged-config fix, the `#1368` M4.2 TLS startup-order fix, and `#1355`).

## Campaign verdict — six legs PASS at leg/harness tier; full L1 exits NOT satisfied, pin stays v53.0

The patched v54.2 candidate ran through all `#448` D6-(b) six legs on the
fixed baseline `a806cf8b`, including the previously failing M4.2 packaged
clean-install leg. The six leg/harness checks passed:

- anchor: PASS at harness tier (21 PASS / 0 FAIL / 0 WARN, `[RESULT] PASSED`);
- serial-console re-check: PASS with the documented E3 socket-late residual
  (0 errors, 0 leftover processes);
- M4.3 lifecycle: PASS (131 PASS / 0 FAIL / 1 WARN);
- M4.6 migration: PASS (146 PASS / 0 FAIL / 0 WARN);
- M4.4 network smoke: PASS (110 PASS / 0 FAIL / 1 WARN);
- M4.5 storage smoke: PASS on rerun (166 PASS / 0 FAIL / 2 WARN); attempt 1
  failed on a harness/helper race only, is preserved, and the rerun used the
  same helper with no script change;
- M4.2 clean install: PASS (50 PASS / 0 FAIL / 0 WARN, 116 migrations); the
  packaged-default control plane now fails closed with the contracted typed
  `failed to read CA certificate: No such file or directory (os error 2)` and
  the clean container root is preserved;
- runtime security regression and advisory re-check: COMPLETED rc=0 on the
  first r4 attempt; the fresh 2026-12-30 snapshot still lists the same five
  advisories, including two high-severity advisories affecting the pinned
  v53.0.

An additional live TLS qualification campaign ran against the same candidate
and baseline, at **adapter/runtime level**, for both root and non-root VMMs
(uid 997 `chv`, zero capabilities for the Cloud Hypervisor child) under
production-default seccomp. All six scenario runs passed (root and non-root ×
shared-storage TCP, `local_precopy` TCP, `unix:` unchanged), with packet-capture
analysis and raw-payload scans showing TLS records and zero canary/prefix
plaintext hits. Evidence is recorded separately in
[TLS qualification](07-migration-tls-qualification.md).

**Full L1 exit criteria are nevertheless NOT satisfied, so this candidate is
not qualified and the pin does not move:**

- The live TLS harness exercised the migration TLS adapter/runtime paths
  (materialization, refusal matrix, rotation, orphan sweep, CH send/receive,
  packet capture) inside an isolated lab namespace. It did **not** run full
  `chvctl → BFF → control plane → agent → stord/nwd` orchestration, a live CP
  preflight-before-journaling/`migration_intent` flow, or CP-orchestrated
  rotation/CSR/advertise ordering; those properties are covered by automated
  tests, not live end-to-end orchestration.
- No dedicated D-CL7 cross-host migration was executed; the TLS runs used
  loopback TCP inside a private network namespace. D-CL7 configuration remains
  enforced in code/tests, but the live isolation proof required by ADR-056 is
  not provided by these runs.
- Accordingly, production-default TLS qualification is **not** claimed at
  full-stack/L1 level.

- **No pin move was made.** The host system pin remains Cloud Hypervisor v53.0,
  sha256 `448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc`.
- **No production code, packaged config, pins, default TLS, tokens, seccomp
  settings, or release status were changed.** This record is docs/evidence
  only.
- **No advisory closure and no #1246 closure are claimed.** The v53.0 pin
  remains exposed to the two high-severity advisories in the fresh snapshot.
  See [06-security-regression.md](06-security-regression.md) and the
  [v53.0 advisory-discharge plan](../../../plans/2026-12-29-1246-v53-advisory-discharge-plan.md),
  which remains in force.
- **No `#1262` feature was adopted or implemented.** Per-row final
  dispositions at this candidate/re-pin decision are recorded in the
  [Cloud Hypervisor reference](../../../specs/ops/cloud-hypervisor-reference.md#post-v53-upstream-feature-tracking-1262).

This README and the six leg documents plus the TLS qualification document
record every leg, attempt, failure, accommodation, host-safety guard, missing
archive artifact, and explicit non-claim truthfully.

## Candidate tuple

| Artifact | Version / source | sha256 |
|---|---|---|
| Upstream source tarball `cloud-hypervisor-54.2` | `/tmp/opencode/ch-v54.2.tar.gz`; upstream tag `v54.2` → tag object `a14051db9368165034cda90b0d45db3b83894b73` → commit `0fc542a644199d4fb9427ec3506208f8c4ba0670` | `8d2c3621352ab4effa05ea60244366cbef48ee3ab90bc61f7ea2149ebd393899` |
| Restart-syscall patch | `v54.2-restart-syscall.patch` (adds `(libc::SYS_restart_syscall, vec![]),` to both migration thread rule sets) | `f5e387e967073fa35222d6b258b4c81752139e9339a48097524ada8f1aa18a6e` |
| `vmm/src/seccomp_filters.rs` patched candidate | candidate source | `049197782924a1687c9f54c5e64e64a91a61dd3b9eb051976a3aab2c7bac99b8` |
| Pristine `vmm/src/seccomp_filters.rs` | upstream v54.2 before patch | `bc1e6b6d22b244614bb758e55f5dae7a55b44897a78baaa12ba76cf09e3932e9` |
| Candidate `Cargo.lock` | patched candidate build | `1b97f2c3f3af017febc8bf39c34890f07caa8b0716479d58a6af5b3e06899fbf` |
| `cloud-hypervisor` (patched candidate) | `cloud-hypervisor v54.2.0`; 7,066,608 B | `987a2323621bdde5c13db1e53a5f69796d862eb0d44530713aca890e91af7f02` |
| `ch-remote` (patched candidate) | `ch-remote v54.2.0` | `474a08058bd1e2d41d5b15b6e96f4cda532c7dd0513e8246cb1a566007af8f64` |

The patched candidate binary is the same build as r2, staged at
`/tmp/opencode/qual-1246-wave11-r4/build/candidate/` (candidate build
`2026-12-29T15:52:38Z..15:54:03Z`, `cargo build --locked --all --release
--features mshv --target x86_64-unknown-linux-musl`) and re-verified in the r4
campaign root before each leg: candidate version/digests matched before and
after every raw-CH/stack/TLS leg. Upstream tag/commit API captures, the
compare capture, and the upstream QCOW2 fix-commit capture/patch are archived
under `archive/` (see [06-security-regression.md](06-security-regression.md)).
Supporting signatures are unchanged from r2: r4 `build-r4-meta.txt` records
the candidate and stack build inputs.

### CHV stack binaries used by stack-level legs

Built from clean fixed baseline `a806cf8b085022e7529bc6cf26ab5ebf81b99ec8`
with `CARGO_TARGET_DIR=/tmp/opencode/qual-1246-wave11-r4/build/stack-target
cargo build --release --workspace --locked` (`started_utc=2026-12-30T08:37:29Z`,
`finished_utc=2026-12-30T08:38:02Z`, `rustc 1.98.1`, `cargo 1.98.1`; worktree
clean; `Cargo.lock` sha256
`c96c1605f7bc65566bbfbee7960cfda4d194604d724b76c2a6205a8538e2179a`
unchanged). Binaries report `0.4.0 (commit a806cf8b, build 2026-12-30, channel
stable)` (`chvctl` reports `0.4.0`):

| Binary | sha256 |
|---|---|
| `chv-controlplane` | `0b33bae05f9d1b6d5fa7cf7f4fc00d88ceeaf5fef30ae671b0a91cc24e08d51b` |
| `chv-agent` | `86cbf04fa34b9e3768cb13b51572cf9af1fb641b26ff712dcbfa5cedeaa52fd1` |
| `chv-monitor-agent` | `282be51abfe9c8403dceccc37591f3bfb7d38f01f31c07d91641d8d6323b451c` |
| `chv-stord` | `323b1e8957b378c8dd021eacdbb8ee59a7cda3e2fb298f5bc59ad0f2be347065` |
| `chv-nwd` | `a6b111892f7c7af6a1c1087cb27d1d30e0243a5130ac5f225f4a4109dd1d0f9c` |
| `chvctl` | `6fc0d0a1a47cfdce32fa2a589dbaaa8fee7b2891e83f69e709d1d5306ed61507` |
| `CANDIDATE_SHA` | `2e72296cc7cc259374e6bb8b7783fdba24199250c1a6dea8b3f0a330a1d7322c` |

Qualification inputs: firmware `dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624`;
guest images `noble-server-cloudimg-amd64.img`
`b1c9e511d5f0e68583f7ceffb9bceffe3544727be4ce390c255685cdda179ee9`,
`ubuntu-noble-direct.raw`
`6e55839182a45da58dd41ac1fd84ee16d9b961b60a8907640e66575b9ec1d584`,
and the byte-identical private `quiet-base.raw`
`f5c4a822149a232683d8220094ca977930f7f726211075e2760b65618029de2a`
used by the serial re-check.

### M4.2 package build

M4.2 packages were built from clean baseline source in scratch `m42-src`
(`git archive HEAD` of `a806cf8b`) with a fresh UI build (`275` files,
`index.html` sha256
`4716748e790146a80476bc5c69371688d542aff1e661cbfc5ee7c47d9c90657a`)
and `scripts/build-packages.sh --skip-build`. Packaged
`docs/examples/controlplane.toml` sha256
`7a6b8fe1d0adf0bb09ad333e3bd6201f8539d43356d587b02c0b35125d816e57`
contains `[tls]` at line 205, `client_ca_path = "/etc/chv/certs/ca.crt"` at
line 215, and `[http_tls]` at line 234 (1 `client_ca_path` line under `[tls]`).

| Package | sha256 |
|---|---|
| `chv-controlplane_0.4.0_amd64.deb` | `a22263658a1a757c590ff2337828a9d910d1affd83bb18427c1e28d7c7735c5f` |
| `chv-monitor-agent_0.4.0_amd64.deb` | `57e4a88fd18d3623cc9bc0172069a83e7de3f2c699b5be92c094d1f55143335d` |
| `chv-node_0.4.0_amd64.deb` | `5204b34352d7b16b4f323debf164ba69b34c3d6b49a7ed4d01b2045166943b45` |
| `chvctl_0.4.0_amd64.deb` | `fef148204d0c3070f5fb388bfe3a503f8532d88e42aa59baa5baf22c26934147` |

## Host and isolation

- Host: `dev`, Ubuntu 24.04.5 LTS, kernel `6.8.0-155-generic`, `/dev/kvm`
  present. Pre-existing host lab VMs `/tmp/opencode/lab/node1-3` and host CHV
  services were never disturbed.
- Anchor, serial-console, M4.3 lifecycle, M4.6 migration, M4.4 network, M4.5
  storage, and security regression ran inside private mount+net+pid namespaces
  (`unshare --mount --propagation private --net --pid --fork --mount-proc`)
  with private `/run`, `/var/lib/chv`, `/var/lib/chv-qual`, read-only images,
  and the candidate bind-mounted namespace-locally over
  `/usr/local/bin/cloud-hypervisor` and `/usr/local/bin/ch-remote`.
  `launch.sh` bind-mounted host `/run/udev` read-only into the otherwise
  private `/run/udev` for real-LVM qualification commands (same accommodation
  as r2; committed scripts unchanged).
- M4.2 clean-install ran with isolated network namespace
  (`unshare --net --fork`, loopback only; host services unreachable) and a
  dedicated private root `/var/lib/chv-qual-r4-m42`, preserving host
  `/run/dbus`/`/run/systemd` for `systemd-nspawn`. Host guard before/after
  normalized diff was zero. The clean container root was **preserved** at
  `/var/lib/chv-qual-r4-m42/nspawn-root` (768 MiB), including
  `var/chv-qual-results.txt` sha256
  `2374b95bde42bca61f206730b46be2d2dd9bd6e56049b1295b935c5274fc1bb0`
  and installed `etc/chv/controlplane.toml` sha256
  `44c6772f616bd4d654fcb93391ca41cee27f95cb4feee51aa73440c675a2e923`.
- Security regression ran in a private mount+net+pid namespace, executing the
  candidate by path and the host pin read-only by path for A/B comparison.
- TLS qualification ran in private mount+net+pid namespaces with loopback
  TCP, production-default seccomp (`QUAL1246_DEFAULT_SECCOMP=1`; no
  `--seccomp` weakening), and both root and non-root VMMs. The non-root run
  executed the harness as uid 997 (`chv`, supplementary caps
  `net_raw`, `sys_admin` needed for tap/namespace setup) and launched the
  Cloud Hypervisor child via `setpriv --inh-caps=-all --ambient-caps=-all`
  (zero capabilities). Because host `/dev/null` is `0644 root:root`, the
  non-root launch bind-mounted an owned `0666` `/dev/null` into the private
  mount namespace only. Material directories were `0700` and files `0600`
  owned by uid 0 (root run) or uid 997 (non-root run).
- `host-guard.sh` captured host services, lab VMs, listeners, runtime files,
  key file digests, network namespaces, nft tables, loops, VGs, and processes
  before/after each leg and TLS scenario. Per-leg encrypted-key/identity
  digests and host pin checks are archived. Normalized before/after diffs were
  zero for `01-anchor`, `03-m42-clean-install-direct`, `05-m46-migration`,
  `06-security`, `07-m44-network`, `08-m45-storage`, `tls-shared`,
  `tls-nonroot-shared`, `tls-nonroot-local`, and `tls-nonroot-unix`.
  `02-serial` and `04-m43-lifecycle` differed only by transient concurrently
  started `cargo`/`check` processes from another worktree
  (`/tmp/opencode/w11-1348-console-relay`), not qualification residue.
- **Disclosed archive gaps:** the r4 archive
  (`/tmp/opencode/qual-1246-wave11-r4/archive`, 739 files, 73 GiB) contains
  per-leg artifact dirs, TLS artifact dirs/PCAPs/analysis/raw-scan/markers,
  `archive/m4.5-storage-r4-overlay.diff`,
  `archive/r4-packages-SHA256SUMS`, `archive/upstream-advisories.json`, and
  v54.2 provenance JSONs. It does **not** contain a top-level
  `archive/SHA256SUMS` manifest, `archive/campaign-scripts/`,
  `archive/qual-script-overlays/`, `archive/final-host-guard.txt`, or
  `archive/00-campaign-host-before.txt`; those r2 artifacts are not claimed
  here. Live campaign scripts remain under
  `/tmp/opencode/qual-1246-wave11-r4/` with hashes recorded in the leg docs.
  No archived host-guard pair exists for root `tls-local`; non-root TLS
  markers were captured in the logs only, not as separate archived marker
  files. The root TLS marker files are subsets (20/17/9 lines for
  shared/local/unix) of the full marker sets in the logs.
  `archive/02-serial-artifacts/` contains only the serial log, meta, and host
  guards; serial `results.json` and per-arm E1–E6 captures remain in the live
  campaign tree `serial/out/` and are not archived.
- Host pin verified unchanged before/after every leg and at final inspection:
  `/usr/local/bin/cloud-hypervisor --version` → `cloud-hypervisor v53.0`,
  sha256 `448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc`;
  `/usr/bin/cloud-hypervisor` is a pre-existing symlink hashing to that same
  pin. Inside the isolated TLS namespaces the candidate was bind-mounted over
  `/usr/local/bin/cloud-hypervisor` (`987a2323...`, `cloud-hypervisor
  v54.2.0`); outside-namespace per-leg guards show host v53.0 unchanged.

## Legs

| Leg | Evidence | Status |
|---|---|---|
| Anchor — kvm-smoke matrix on candidate | [01-anchor-leg.md](01-anchor-leg.md) | **PASS** at harness tier (`leg_rc=0`, 21 PASS / 0 FAIL / 0 WARN, `[RESULT] PASSED`; no guest-facing claim) |
| Serial-console re-check (m2.5 e-series against patched v54.2) | [02-serial-console-recheck.md](02-serial-console-recheck.md) | **PASS with documented residual** (`leg_rc=0`, errors=0; E3 socket-late arm retains 18,691 B with `banner_count=1`, `login_count=0` after 60 s late poll) |
| M4.3 lifecycle & recovery | [03-m43-lifecycle.md](03-m43-lifecycle.md) | **PASS** (`leg_rc=0`, 131 PASS / 0 FAIL / 1 WARN; `--yes` scratch overlay, committed script unchanged) |
| M4.6 scoped migration (two-stord mTLS matrix) | [04-m46-migration.md](04-m46-migration.md) | **PASS** (`leg_rc=0`, 146 PASS / 0 FAIL / 0 WARN; offline grpcurl cache + curl shim accommodation) |
| M4.2 / M4.4 / M4.5 smokes | [05-smokes.md](05-smokes.md) | **PASS as a group** — M4.2 50 PASS / 0 FAIL / 0 WARN (typed CA boundary on fixed baseline); M4.4 110/0/1; M4.5 attempt 1 harness race only, rerun PASS 166/0/2 |
| Security regression + advisory re-check | [06-security-regression.md](06-security-regression.md) | **COMPLETED rc=0** (candidate A/B, backing-default-off, raw posture, live disk locking); fresh 5-entry advisory snapshot; v53.0 pin remains exposed to two high advisories; **no closure claim** |
| Production-default live TLS qualification (root + non-root) | [07-migration-tls-qualification.md](07-migration-tls-qualification.md) | **PASS at adapter/runtime tier** (shared/local TCP + `unix:` × root/non-root, PCAP/raw-scan TLS proof, refusal/rotation/orphan matrix); **not full-stack CP-orchestrated/D-CL7 cross-host** — no full L1 claim |

## Defects, blockers, attempts, and accommodations

1. **M4.2 clean-install fixed-baseline result (PASS):** the r2 packaged-config
   defect is resolved on `a806cf8b`. With the packaged config installed
   (`[tls]` at line 205, `client_ca_path` at line 215), `chv-controlplane`
   fails closed with the contracted typed
   `Error: Internal("failed to read CA certificate: No such file or directory (os error 2)")`
   (`NRestarts=2`, `Result=exit-code`, `ExecMainStatus=1`,
   `ActiveState=activating`), while `chv-agent`, `chv-stord`, and `chv-nwd`
   are active under systemd with `Result=success`, `NRestarts=0`. Totals:
   **50 PASS / 0 FAIL / 0 WARN**, `errors=0 warnings=0`, 116 migrations
   checked. Preserved root and results hashes are listed under Host and in
   [05-smokes.md](05-smokes.md).
2. **Serial E3 socket-late residual:** file arm passed fully (55,828 B, login
   prompt, quiet at 30.267 s). Socket-late arm delivered 18,691 B
   (`arrival_count=1,616`, `banner_count=1`) but stalled with `login_count=0`
   after a 60 s late poll; serial-manager alive, no SIGSYS. Recorded as an
   open residual, not claimed fixed.
3. **M4.4 known-defect warning policy:** all corresponding operator-network,
   own-subnet, last-detach, and network-delete checks passed and no `DEFECT`
   warning fired. The sole WARN was
   `no ARP entry for 10.200.0.68 (check ip neigh evidence)`. Teardown was
   clean.
4. **M4.5 attempt 1 (preserved, harness-only; rc=1):** the runner's
   `wait_vm_guest_stopped` polls process-gone while the agent rotates
   `console.log` after the VMM process exits; the completed rotation landed
   just after the poll, and Leg G failed with `BootDidNotExecute` (no kernel
   banner within 60 s). Agent log proof (rotations at 08:56:25/08:57:09 and
   Leg G rotations at 09:00:22.416/09:01:18.505) is preserved in
   `archive/08-m45-attempt1-console-rotation-race-failed-root/logs/agent.log`
   (sha256 `fb815d44...`) and its failed root/config snapshot. The successful
   rerun used the same helper with no script change and passed 166 PASS / 0
   FAIL / 2 WARN; its log is `logs/08-m45-storage.log`. The attempt-1
   top-level driver log was not separately preserved (the rerun log occupies
   `logs/08-m45-storage.log`); the attempt-1 failed deployment directory
   `archive/08-m45-storage-artifacts/chv-qual-failed-chv-qual-g9ZHYE` and
   component logs are preserved. Both warnings are the known M2.5 residual
   volume row/backing retention after VM delete.
5. **M4.3 sole WARN:** Leg F BFF retains the VM row after delete (authority-side
   delete only; documented M2.5 deferred scope). All 131 checks otherwise
   passed.
6. **Security run:** clean first attempt in r4, rc=0; no failed security
   attempts were needed. The crafted QCOW2 candidate A/B showed the candidate
   rejecting the crafted mapping (`Request failed`, settle 1.003 s, image hash
   changed) while host pin v53.0 had empty log/image unchanged (settle
   8.019 s); the backing-default-off probe failed closed with
   `MaxNestingDepthExceeded`; raw posture and live disk lock probe passed.
7. **TLS campaign:** all six scenario runs passed on the first attempt (no
   retries). One analyzer limitation: stream-reassembly gap counters are
   nonzero on high-volume shared/local connections due to packet-drop
   handling in the analyzer; the raw-payload scan accounts every payload byte
   (`truncated_packets=0`, `non_ipv4_tcp=0`) and reports zero canary/prefix
   hits. Root `tls-local` has no archived host-guard pair; non-root marker
   files were not archived separately (full markers are in the logs).

## Harness accommodations and committed-script invariance

No committed qualification script was modified on the recording baseline.
Scratch bind-mounted overlays were reused from r2:

| Script | Committed sha256 | Executed overlay sha256 | Accommodation |
|---|---|---|---|
| `m4.3-lifecycle.sh` | `b1a728df78a0ae17e82a6d20d7243148433ed2015bec3ab7ee169e6d8d84efb1` | `41e91627c97e78b97f4e6fdf9bbbaf22e12078e752e67a971d52c7b6430d6d15` | `--yes` on destructive delete |
| `m4.4-network.sh` | `e6b2dffa9afc7cd0437bc0b80164794dd8c2a9a5b5598e5cd97199dae04c0ca1` | `a5c76717ae0ee41934318ee1097216e4982ae6d3cce8efbea6ce4a0817a78c12` | `tap_of()` fallback to nwd/agent log lines + `--yes` |
| `m4.5-storage.sh` | `ea3963bdefd1254a4aab43b40bf3efbee8f103250e3f5c11a948f3c07c673345` | `5f4d512b587f8b3ae3a4410c6a168a45a1671148d5f9ee1608dd0542982e775b` | `--yes` + accept legacy/current pre-journal refusal message (asserting HTTP 400/no side effect) |
| `launch.sh` | n/a (launch `b24e40a4c7ad857e99b2e61da417b07b0fac18e398bb85cf64939d8567f243d2`; wrapper `run-leg.sh` `c8a4e9ba...`) | n/a | read-only host `/run/udev` bind into private `/run/udev`; candidate bind mounts |
| `serial/serial_qual.py` | n/a (scratch path-fixed copy) | `c714d4f53d11422a00855dde8f1aa37e2c34947c076309d9d898f4db2b9c2afb` | private paths only |
| `security/security_qual.py` | n/a (scratch campaign script) | `465fc2be6fac34c631015c3a0f1d2eadbe82725a2e2905b06df82548dc6884f9` | r4 archive copy matches live script |

`archive/m4.5-storage-r4-overlay.diff` (sha256
`d8948fa60c296b046df492aebc987bf4fff5637a75ba6365bf6185d059886ce9`)
preserves the executed M4.5 overlay diff. The r4 archive does not contain
`archive/qual-script-overlays/` or `archive/campaign-scripts/`; the r2 archive
has the corresponding earlier overlay/diff set. Live r4 scripts under
`/tmp/opencode/qual-1246-wave11-r4/` include:
`run-all-r4.sh` `5229ef93...`, `run-leg.sh` `c8a4e9ba...`,
`anchor-inner.sh` `1da2b511...`, `m43-inner.sh` `69353ae8...`,
`m44-inner.sh` `3f33b297...`, `m45-inner.sh` `3b0d0e7c...`,
`m46-inner.sh` `e297fd8d...`, `serial/serial-inner.sh` `d14de886...`,
`tls-launch.sh` `d49880e5...`, `tls-inner.sh` `3b097a82...`,
`tls-nonroot-launch.sh` `b23d3417...`, `tls-nonroot-inner.sh` `add75a41...`,
`scan_pcap_raw.py` `cd8e904a...`, `host-guard.sh` `0338e0bd...`.

## Raw evidence, archive paths, and manifest disclosure

Campaign working root: `/tmp/opencode/qual-1246-wave11-r4/` (archive 739 files,
73 GiB; no top-level archive checksum manifest — see disclosed gaps above).

- Per-leg logs and metadata: `logs/01-anchor.log`, `logs/02-serial.log`,
  `logs/03-m42-clean-install-direct.log`, `logs/04-m43-lifecycle.log`,
  `logs/05-m46-migration.log`, `logs/06-security.log`,
  `logs/07-m44-network.log`, `logs/08-m45-storage.log`, each with
  `*-meta.txt`; build logs `logs/r4-stack-build.log`,
  `logs/r4-ui-build.log`, `logs/r4-packages.log`, `logs/build-r4-meta.txt`,
  `logs/campaign-r4-summary.txt`. Key log hashes:
  `01-anchor 7cb155f5...`, `02-serial d719f216...`,
  `03-m42 14488ca0...`, `04-m43 8d12ee94...`,
  `05-m46 38de46d3...`, `06-security 348e3d7d...`,
  `07-m44 60880123...`, `08-m45 52ff1fa0...`.
- Serial raw results and E1–E6 captures: live campaign tree
  `serial/out/results.json` (sha256
  `1df9e70eb5198227ca3c881755ea85c34114f179e05a220001e961a096b1b249`) and
  `serial/out/{e1_pty,e2_fd_leak,e3_file,e3_socket_late,e4_thread_death,e5a_firstboot_power,e5b_reboot_power,e5c_sigterm,e6_thread_seccomp}/`;
  they are **not** copied into `archive/02-serial-artifacts/`, which contains
  only the serial log, meta, and host guard pair.
- Leg artifacts: `archive/01-anchor-artifacts/`,
  `archive/02-serial-artifacts/` (log/meta/host guards only),
  `archive/04-m43-lifecycle-artifacts/`,
  `archive/05-m46-migration-artifacts/`,
  `archive/06-security-artifacts/` (`out/results.json` sha256
  `fd9f7f9e...`, script sha256 `465fc2be...`),
  `archive/07-m44-network-artifacts/`,
  `archive/08-m45-storage-artifacts/`,
  `archive/08-m45-attempt1-console-rotation-race-failed-root/`.
- M4.2 clean root: `/var/lib/chv-qual-r4-m42/nspawn-root` (preserved live,
  not copied into the 73 GiB archive); packages under
  `/var/lib/chv-qual-r4-m42/packages/` with hashes in
  `archive/r4-packages-SHA256SUMS` (sha256 `46c8061f...`).
- TLS artifacts: `archive/tls-shared_tls-artifacts/`,
  `archive/tls-local_precopy_tls-artifacts/`,
  `archive/tls-unix_unchanged-artifacts/`,
  `archive/tls-nonroot-shared_tls-artifacts/`,
  `archive/tls-nonroot-local_precopy_tls-artifacts/`,
  `archive/tls-nonroot-unix_unchanged-artifacts/`, plus PCAP analyses
  (`tls-shared_pcap-analysis.json` `a177d536...`, `tls-local` `59cdb01d...`,
  `tls-nonroot-shared` `bc1cf3d3...`, `tls-nonroot-local` `556d4998...`) and
  raw scans (`tls-shared_raw-scan.json` `9b5706d6...`, `tls-local`
  `16d769fd...`, `tls-nonroot-shared` `d933b8da...`, `tls-nonroot-local`
  `f343c662...`). Logs: root shared `1afe137c...`, root local `37d2f5be...`,
  root unix `498b9b46...`, non-root shared `60cebe39...`, non-root local
  `f1edc12f...`, non-root unix `670023c9...`.
- Advisories and upstream provenance: `archive/upstream-advisories.json`
  (sha256 `b77f51ab...`), `archive/v54.2-tag-api.json` (`a3f74f5e...`),
  `archive/v54.2-tag-commit-api.json` (`413ff590...`),
  `archive/v54.1-v54.2-compare.json` (`2358359c...`),
  `archive/v54.2-fix-commit-5b8ecd4eeb30.json` (`ca32735c...`) and
  `.patch` (`c061c6f2...`).
- Host guards: per-leg `*-host-before/after.txt` under `archive/` for legs
  01–08 and public TLS scenarios (`tls-shared`, `tls-nonroot-shared`,
  `tls-nonroot-local`, `tls-nonroot-unix`); no root `tls-local` pair and no
  final campaign guard are present.
- Earlier r2 evidence remains unchanged at
  [`../v54.2-restart-syscall-patched-requal-r2/`](../v54.2-restart-syscall-patched-requal-r2/README.md);
  the earlier patched campaign is at
  [`../v54.2-restart-syscall-patched/`](../v54.2-restart-syscall-patched/README.md).

## Explicit non-claims

- No Cloud Hypervisor pin move; host pin remains v53.0.
- No full L1 qualification, no full-stack production-default live TLS
  migration qualification, no CP-orchestrated live preflight/journaling or
  rotation/CSR/advertise ordering claim, and no dedicated D-CL7 cross-host
  migration claim.
- No advisory closure, CVE-fix qualification, and no #1246 closure.
- No production code, packaged config, pin/checksum, default TLS configuration,
  or token changes; no `CHV_ALLOW_INSECURE` or weakened seccomp/launch flags;
  `--seccomp false/log/errno` was never used.
- No guest-facing or multi-host qualification claim from the anchor leg
  (kvm-smoke never boots a VM).
- No claim that the serial E3 socket-late residual is fixed.
- No claim that the r4 archive has a top-level checksum manifest, archived
  campaign scripts/overlays, final host guard, baseline campaign guard, root
  `tls-local` host-guard pair, or separate non-root marker files.
- No `#1262` feature adoption or independent `#1262` code lane.
