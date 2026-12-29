# D6-(b) VMM Re-qualification — Cloud Hypervisor v54.2 (restart-syscall patched candidate), fresh six-leg re-run r2

> Campaign: [#448](https://github.com/kubedoio/chv/issues/448) (decision D6, option (b)) · Lane L1b [#1246](https://github.com/kubedoio/chv/issues/1246).
> Capability maturity vocabulary: CODED / CI-VERIFIED / KVM-VERIFIED / MULTI-HOST-VERIFIED / RELEASED / FIELD-QUALIFIED.
> Evidence root for this campaign: `docs/evidence/vmm-requalification/v54.2-restart-syscall-patched-requal-r2/`
> Recording baseline: `59c4cd754003fd25b2c86e135587504847b32352` (clean evidence worktree, branch `evidence/1246-six-leg-requal-r2`; baseline includes `#1355` multiqueue TAP detach fix).

## Campaign verdict — NOT QUALIFIED, pin does not move

The patched v54.2 candidate ran through all `#448` D6-(b) six legs, but the
campaign is **not a full pass** because M4.2 Leg B (packaged-default clean
install) genuinely fails on a current-baseline packaged-config product defect:
`docs/examples/controlplane.toml` ships `[tls]` without
`client_ca_path = "/etc/chv/certs/ca.crt"`. With netns isolation removing the
previous campaign's metrics/console port-collision confounding, the
control-plane fails closed with the earlier, untyped
`Internal("mTLS required: set client_ca_path ...")` instead of the contracted
typed CA-certificate validation, while `chv-stord`, `chv-nwd`, and `chv-agent`
are active under systemd.

All other executed legs/checks passed:

- anchor: PASS at harness tier (21 PASS / 0 FAIL / 0 WARN);
- serial-console re-check: PASS with the documented E3 socket-late residual (0 errors);
- M4.3 lifecycle: PASS (130 PASS / 0 FAIL / 2 WARN);
- M4.6 migration: PASS (146 PASS / 0 FAIL / 0 WARN);
- M4.4 network smoke: PASS (110 PASS / 0 FAIL / 1 WARN), plus the `#1355` multiqueue detach proof;
- M4.5 storage smoke: PASS on rerun (166 PASS / 0 FAIL / 2 WARN); attempt 1
  failures were preserved and traced to harness/environment only;
- runtime security regression and advisory re-check: completed rc=0 on the
  clean third attempt (first two harness-only attempts preserved).

- **No pin move was made.** The host system pin remains Cloud Hypervisor v53.0,
  sha256 `448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc`.
- **No production code, packaged config, pins, default TLS, or tokens were
  changed.** This record is docs/evidence only.
- **No L1c/TLS qualification, advisory closure, or #1246 closure is claimed.**
- **Minimal proposed product fix (separate PR, not this evidence branch):**
  restore `client_ca_path = "/etc/chv/certs/ca.crt"` under `[tls]` in
  `docs/examples/controlplane.toml` (the installer paths already set this in
  `scripts/install.sh`, `scripts/quick-install.sh`, and
  `packaging/config/chv.yaml`), and add a packaging test assertion in
  `tests/test_cellhv_core_packaging.py` that `[tls]` contains
  `client_ca_path` while `[http_tls]` does not.

This README and the six leg documents record every leg, attempt, failure,
accommodation, host-safety guard, and explicit non-claim truthfully. The host
pin remains v53.0 and is visibly exposed to two high-severity advisories in the
fresh snapshot (see [06-security-regression.md](06-security-regression.md)).

## Candidate tuple

| Artifact | Version / source | sha256 |
|---|---|---|
| Upstream source tarball `cloud-hypervisor-54.2` | `/tmp/opencode/ch-v54.2.tar.gz`; upstream tag `v54.2` → tag object `a14051db9368165034cda90b0d45db3b83894b73` → commit `0fc542a644199d4fb9427ec3506208f8c4ba0670` | `8d2c3621352ab4effa05ea60244366cbef48ee3ab90bc61f7ea2149ebd393899` |
| Restart-syscall patch | `v54.2-restart-syscall.patch` (adds `(libc::SYS_restart_syscall, vec![]),` to both migration thread rule sets) | `f5e387e967073fa35222d6b258b4c81752139e9339a48097524ada8f1aa18a6e` |
| `vmm/src/seccomp_filters.rs` patched candidate | candidate source | `049197782924a1687c9f54c5e64e64a91a61dd3b9eb051976a3aab2c7bac99b8` |
| `cloud-hypervisor` (patched candidate) | `cloud-hypervisor v54.2.0`; 7,066,608 B | `987a2323621bdde5c13db1e53a5f69796d862eb0d44530713aca890e91af7f02` |
| `ch-remote` (patched candidate) | `ch-remote v54.2.0` | `474a08058bd1e2d41d5b15b6e96f4cda532c7dd0513e8246cb1a566007af8f64` |

The patched candidate was reused from the prior L1b staging and re-verified in
this campaign root before execution: expected vs observed binary digests and
versions matched, as did the restart-syscall patch, patched seccomp source,
upstream tarball, and byte-identical private `quiet-base.raw`
(`f5c4a822149a232683d8220094ca977930f7f726211075e2760b65618029de2a`). The
record is archived at
`/tmp/opencode/qual-1246-l1b-r2/archive/candidate-provenance/reuse-verification.txt`
(sha256 `6dd7c0087d11fafbed06bbb45ce88f98223e0eb3ec0791726156ef2dec14ff52`),
alongside `build-provenance.txt`, `expected-candidate.sha256`, and patch-apply
logs. Candidate and `ch-remote` digests matched before and after every
raw-CH/stack leg that used them (legs 01, 02, and 04–09; M4.2 used the packaged
baseline stack packages whose digests are recorded in `archive/03-m42-*`).
The patch is archived at `archive/v54.2-restart-syscall.patch`; upstream
tag/commit API captures are archived as `archive/v54.2-tag-api.json` and
`archive/v54.2-tag-commit-api.json`.

### CHV stack binaries used by stack-level legs

Built from the clean recording baseline `59c4cd754003fd25b2c86e135587504847b32352`
with `CARGO_TARGET_DIR=/tmp/opencode/qual-1246-l1b-r2/build/stack-target cargo build --release --workspace --locked`
(`rustc 1.98.1`, `cargo 1.98.1`; the first build invocation was interrupted by
a harness 120 s timeout during linking and resumed with the same target dir;
final `build_rc=0` at `2026-12-29T19:26:41Z`, worktree clean, `Cargo.lock`
sha256 `b1fa14887d31d80d6b72c73ba9f0666ac2ffa1a45b750983b908c2b447e78793`
unchanged). Binaries report `0.4.0 (commit 59c4cd75, build 2026-12-29, channel stable)`
(`chvctl` reports `0.4.0`):

| Binary | sha256 |
|---|---|
| `chv-controlplane` | `c1f6f129c05a10c78e1040fce6678e1330767d46148deaf524a671a7a2f6d3fe` |
| `chv-agent` | `dab815054402afd68a3dfd1722cae0993e88afe5b0599b52fa23fd9a5dde06e2` |
| `chv-stord` | `71080a96de36507873257abf01bc4628860aaff0afd5fa7d61586385d1a83075` |
| `chv-nwd` | `89e30c03179f16b693c5b425cf46e6469e9a1b01e955c8ebc1de068fa2f8c180` |
| `chvctl` | `be5caa94204f6cc066657dc7b804f01650ad50d8b86c4bd234fb9f70891d2b93` |
| `CANDIDATE_SHA` | `55a4659cbe075ecb1745470f311efbee70280002e507b07a2379aa4a53966b90` |

Qualification inputs: firmware `dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624`;
guest images `noble-server-cloudimg-amd64.img`
`b1c9e511d5f0e68583f7ceffb9bceffe3544727be4ce390c255685cdda179ee9`
and `ubuntu-noble-direct.raw`
`6e55839182a45da58dd41ac1fd84ee16d9b961b60a8907640e66575b9ec1d584`.

### M4.2 package build

M4.2 packages were built from clean baseline source in scratch `m42-src`
(`git archive HEAD` of `59c4cd75`) with a fresh UI build. The first UI build
attempt at 19:23:35Z returned `npm_build_rc=1` with zero files; its failed log
was not preserved (the rc=1 record is in `logs/m42-src-meta.txt`). A retry at
19:24:23Z succeeded (`npm ci` rc=0, `npm run build` rc=0, 275 files,
`index.html` sha256
`b65691dcb631c4afdbc4f5219384c782f383144736ebab6d8a9674c2dcc9a4a9`; the
preserved `logs/m42-ui-build.log` is from the successful retry) and
`scripts/build-packages.sh --skip-build` built the packages. Packaged
`docs/examples/controlplane.toml`
sha256 `d9d6301789219471290e04afe968184d8d3be56431251774859f305aafc7695f`
contains **0** `client_ca_path` lines under `[tls]`.

| Package | sha256 |
|---|---|
| `chv-controlplane_0.4.0_amd64.deb` | `60252bf999d4e3908aa21dbff155f55cd40e8533b2ee71ea679ba7cf268c2d37` |
| `chv-monitor-agent_0.4.0_amd64.deb` | `d94829b7fbdad3253281c9f62d546c0eb72810e4dd04c70d22939a9e551ea674` |
| `chv-node_0.4.0_amd64.deb` | `2db21abe9715a45e71ee67b30f7e3cf988287c24444dba8d28ca54a5f927d265` |
| `chvctl_0.4.0_amd64.deb` | `979bdf3a039c4200b2f40a88d22b5dda7a11d5271f1ce48d1c6fcc480f218efe` |

## Host and isolation

- Host: `dev`, Ubuntu 24.04.5 LTS, kernel `6.8.0-155-generic`, `/dev/kvm`
  present. Pre-existing host lab VMs `/tmp/opencode/lab/node1-3` (PIDs
  `1426518`, `1426521`, `1426525`) and host CHV services were never disturbed.
- Anchor, serial-console, M4.3 lifecycle, M4.6 migration, M4.4 network, and
  M4.5 storage ran inside private mount+net+pid namespaces:
  `unshare --mount --propagation private --net --pid --fork --mount-proc`
  with private `/run`, `/var/lib/chv`, `/var/lib/chv-qual`, read-only images,
  and the candidate bind-mounted namespace-locally over
  `/usr/local/bin/cloud-hypervisor` and `/usr/local/bin/ch-remote`. The host
  pin file was never opened for write; bind mounts vanished on exit.
  - **M4.5 udev accommodation:** from the M4.5 rerun onward, `launch.sh` also
    bind-mounted the host `/run/udev` read-only into the otherwise private
    `/run/udev` so real-LVM commands could reach `systemd-udevd`; the rest of
    `/run` remained isolated. The diff is archived at
    `archive/qual-script-overlays/launch.sh.udev-mount.diff` (overlay sha256
    `7a4b77d5b09385741c13192be2dc8fc3d44f4473f0ba89356c47b3337ddc89a0`).
- M4.2 clean-install ran with isolated network namespace
  (`unshare --net --fork`, loopback only; host services unreachable) and a
  dedicated private root `/var/lib/chv-qual-r2-m42`, preserving host
  `/run/dbus/systemd` for `systemd-nspawn`. Host guard before/after normalized
  diff was zero. The failed container root state was preserved under
  `archive/03-m42-legb-default-tls-blocker/root-state/`; the private root was
  removed after archival.
- Security regression ran in a private mount+net+pid namespace, executing the
  candidate by path and the host pin read-only by path for A/B comparison.
- The `#1355` multiqueue detach proof ran the root-gated `chv-nwd-core` test
  inside `unshare --net --fork` with loopback only; only `lo` was present and
  the test ran in a distinct netns (`net:[4026532696]` vs init
  `net:[4026531840]`).
- `host-guard.sh` captured host services, lab VMs, listeners, runtime files,
  key file digests, network namespaces, nft tables, loops, VGs, and processes
  before/after each leg and at campaign end. Per-leg before/after guards
  differed only in `captured_utc`, including the M4.2 host before/after pair.
  Baseline guard (`archive/00-campaign-host-before.txt`, sha256
  `71e990cfa5f3256848395ea91022820fe5bb59209d1c7f0dc293365824645e58`) versus
  final guard differs only in systemd socket-fd numbers reported by `ss` for
  pre-existing `sshd`/`rpcbind`; all substantive state is identical.
- Host pin verified unchanged before/after every leg and at final capture:
  `/usr/local/bin/cloud-hypervisor --version` → `cloud-hypervisor v53.0`, sha256
  `448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc`;
  `/usr/bin/cloud-hypervisor` is a pre-existing symlink hashing to that same pin.
- Final host state at `2026-12-29T20:02:58Z`: host services active
  (`chv-controlplane` PID 3566934, `chv-stord` PID 3566943, `chv-nwd` PID
  3566941, `chv-agent` PID 3567059), lab PIDs `1426518/1426521/1426525` alive,
  10 host TAP links, only the pre-existing lab netns
  `ns-4f10802abc15edcfcb37d5d076d7afcb` (and its nft table), no loop devices or
  VGs, no qualification processes, and worktree clean until the docs commit.
  Final guard is archived at `archive/final-host-guard.txt`
  (sha256 `59edbadd329c52246f896ec437f92837e3e98a26d53443b1ac78968278f2b494`).
- **Disclosed external baseline condition:** host `/var/lib/chv/nwd` was
  **missing** at campaign start (`archive/00-campaign-host-before.txt`) and
  remained missing at final capture. It was not created or restored by this
  campaign; this is recorded as an external/concurrent baseline condition, not
  silent host repair.

## Legs

| Leg | Evidence | Status |
|---|---|---|
| Anchor — kvm-smoke matrix on candidate | [01-anchor-leg.md](01-anchor-leg.md) | **PASS** at harness tier (`leg_rc=0`, 21 PASS / 0 FAIL / 0 WARN, `[RESULT] PASSED`; no guest-facing claim) |
| Serial-console re-check (m2.5 e-series against patched v54.2) | [02-serial-console-recheck.md](02-serial-console-recheck.md) | **PASS with documented residual** (`leg_rc=0`, errors=0; E3 socket-late arm retains 25,791 B with `banner_count=1`, `login_count=0` after 60 s late poll) |
| M4.3 lifecycle & recovery | [03-m43-lifecycle.md](03-m43-lifecycle.md) | **PASS** (`leg_rc=0`, 130 PASS / 0 FAIL / 2 WARN; `--yes` scratch overlay, committed script unchanged) |
| M4.6 scoped migration (two-stord mTLS matrix) | [04-m46-migration.md](04-m46-migration.md) | **PASS** (`leg_rc=0`, 146 PASS / 0 FAIL / 0 WARN; offline grpcurl cache + curl shim accommodation) |
| M4.2 / M4.4 / M4.5 smokes | [05-smokes.md](05-smokes.md) | **NOT PASS as a group** — M4.2 Leg A PASS, **Leg B FAIL** on genuine packaged-config defect (`[tls].client_ca_path` missing); M4.4 PASS (110/0/1) + `#1355` proof; M4.5 attempt 1 harness/env only, **rerun PASS** (166/0/2) |
| Security regression + advisory re-check | [06-security-regression.md](06-security-regression.md) | **COMPLETED rc=0 on attempt 3** (candidate A/B, backing-default-off, raw posture, live disk locking); fresh advisory snapshot recorded; v53.0 pin remains exposed to two high advisories; **no closure claim** |

## Defects, blockers, attempts, and accommodations

1. **Genuine packaged-config product defect (campaign-blocking), M4.2 Leg B:**
   clean-install Leg B failed with `chv-controlplane` exiting
   `Internal("mTLS required: set client_ca_path for client certificate verification, or CHV_ALLOW_INSECURE=1 for dev")`
   (restart loop observed at 19:59:01/06/11Z, `NRestarts=2`). The contract in
   `scripts/integration/qual/clean-install.sh` expects a bare install with the
   packaged config to fail closed via the typed
   `failed to read CA certificate` validation; the missing `[tls].client_ca_path`
   short-circuits before that typed read. Netns isolation removed the previous
   campaign's port collisions: `chv-stord`, `chv-nwd`, and `chv-agent` were all
   active under systemd, and the agent durable `/run` contract held. No
   `CHV_ALLOW_INSECURE`/tokens were enabled and no packaged config was weakened.
   Log totals: **49 PASS / 1 FAIL / 0 WARN** (`errors=1 warnings=0`); Leg A
   static packaging was PASS (`errors=0 warnings=0`, 116 migrations, conffiles,
   versions, units/hardening). Preserved under
   `archive/03-m42-legb-default-tls-blocker/` (including full root state; packaged
   `controlplane.toml` hash `cb3e5987...`). Proposed minimal fix is the
   separate-PR change described in the verdict above; not patched here.
2. **Serial E3 socket-late residual:** file arm passed fully (56,022 B, login
   prompt, quiet at 30.267 s). Socket-late arm delivered 25,791 B
   (`arrival_count=1280`, first byte 0.0 s, last byte 0.046 s,
   `banner_count=1`) but stalled with `login_count=0` after a 60 s late poll;
   serial-manager alive, no SIGSYS. Recorded as an open residual, not claimed
   fixed.
3. **M4.4 known-defect warning policy:** the committed script records known
   candidate defects N1/N2/N4/N5 as WARN-level findings. In this run all
   corresponding operator-network, own-subnet, last-detach, and network-delete
   checks passed and no `DEFECT` warning fired. The sole WARN was
   `no ARP entry for 10.200.0.186 (check ip neigh evidence)`. Teardown was clean.
4. **M4.5 attempt 1 (preserved, harness/environment only; rc=1):** counts
   **121 PASS / 12 FAIL / 2 WARN / 1 FATAL**. Causes, none product/VMM:
   - 2 FAIL: legacy BFF restore/delete-snapshot refusal-message drift after
     current main implemented Core-managed paths requiring a positive
     `expected_generation`; responses were still HTTP 400 pre-journal with no
     operation row, no snapshot intent, and no side effect.
   - 7 FAIL: root-gated real-LVM tests failed because private `/run` hid
     `/run/udev`; `lvcreate` failed with `...: not found: device not cleared`.
   - 1 FATAL + scenario/teardown FAILs: Leg G lvm-class create reached
     `Failed|CREATE_REDRIVE_EXHAUSTED` with last failure `RUNTIME_UNAVAILABLE`
     from the same `lvcreate`/udev failure (`BackendUnavailable ... device not
     cleared`).
   - 2 WARN: known M2.5 residual volume row/backing retained after VM delete.
   All attempt-1 logs, artifacts, and failed root state are preserved under
   `archive/08-m45-storage-attempt1-udev-run/` (packages are archived under
   `archive/03-m42-packages/`).
5. **M4.5 rerun (passing, rc=0):** **166 PASS / 0 FAIL / 2 WARN** after two
   scratch-only accommodations (committed scripts unchanged): read-only host
   `/run/udev` bind in the private `/run` (launch overlay), and acceptance of
   both the legacy and current pre-journal refusal messages while retaining the
   HTTP 400/no-op/no-intent/no-side-effect checks (`--yes` plus BFF message
   regex in the M4.5 scratch overlay). LVM 10/10 passed; Leg G green with no
   VG/LV/loop/backing residue; warnings are the same two known M2.5 residual
   volume row/backing retention findings. Preserved under
   `archive/08-m45-storage-artifacts/` and `logs/08-m45-storage.log`.
6. **M4.2 attempts:** no aborted clean-install attempts were needed in r2; the
   direct clean run used the isolated netns with the cached noble base tarball
   preseeded with declared `chv-node` dependencies (base sha256 `8f1b6f0e...`)
   and produced the genuine Leg B result above. The package-build stage did
   have one initial UI build retry (`npm run build` rc=1 at 19:23:35Z, zero
   files; failed log not preserved; `logs/m42-src-meta.txt` records both
   attempts), followed by the successful retry described under M4.2 package
   build above.
7. **Security attempts 1 and 2 (preserved harness-only runs):**
   - attempt 1 (`archive/06-security-artifacts/attempt1-harness-api-read-bug/`):
     `api_request` waited for EOF on Cloud Hypervisor's keep-alive micro-http
     connection, timed out, and misclassified `api_ok`; fixed to parse HTTP
     `Content-Length`. Its log/meta/results and `NOTE.txt` are preserved; the
     attempt-1 script copy was not preserved.
   - attempt 2 (`archive/06-security-artifacts/attempt2-premature-shutdown/`):
     fixed 0.3 s settle read the candidate log before the async warning flushed,
     making the candidate A/B log appear empty; fixed to wait up to 8 s for the
     `Request failed` marker (diff between attempt-2 and final script archived
     at `archive/06-security-artifacts/security_qual.attempt2-to-final.diff`).
   - attempt 3 (`archive/06-security-artifacts/out/`): clean run rc=0; archived
     `archive/06-security-artifacts/security_qual.py` matches the live script
     (`a7797e24b3d58c62b6f6240ece388ba864404f8557661563b0777934bca5bc93`).

## Harness accommodations and committed-script invariance

Raw attempt logs/results, preserved script copies, and diffs are archived under
`/tmp/opencode/qual-1246-l1b-r2/archive/`; no committed qualification script was
modified on the recording baseline. Two intermediate harness artifacts were not
preserved and are disclosed above: the attempt-1 security script (its raw
log/meta/results and NOTE are preserved) and the failed initial M4.2 UI-build
log (the rc=1 record is in `logs/m42-src-meta.txt`; the successful retry log is
archived). Scratch overlays were bind-mounted namespace-locally:

| Script | Committed sha256 | Executed overlay sha256 | Accommodation |
|---|---|---|---|
| `m4.3-lifecycle.sh` | `b1a728df...` | `41e91627...` | `--yes` on destructive delete |
| `m4.4-network.sh` | `e6b2dffa...` | `a5c76717...` | `tap_of()` fallback to nwd/agent log lines + `--yes` |
| `m4.5-storage.sh` attempt 1 | `ea3963bd...` | `26c54a62...` | `--yes` on destructive deletes |
| `m4.5-storage.sh` rerun | `ea3963bd...` | `5f4d512b...` | `--yes` + accept legacy/current pre-journal refusal message (asserting HTTP 400/no side effect) |
| `launch.sh` rerun | `a66ea60c...` | `7a4b77d5...` | read-only host `/run/udev` bind into private `/run/udev` |
| `serial_qual.py` | n/a (path-fixed scratch copy) | `42bfd5b7...` (`serial/serial_qual.py` and archived copy identical) | private paths only |
| `security_qual.py` | n/a (scratch campaign script) | `a7797e24...` | HTTP Content-Length parse + 8 s stop-marker settle; prior attempts archived |

Diffs and checksums are archived under `archive/qual-script-overlays/`
(`m4.3-lifecycle.sh.diff`, `m4.4-network.sh.diff`,
`m4.5-storage.sh.diff`, `m4.5-storage.sh.r2-overlay.diff`,
`launch.sh.udev-mount.diff`, `serial_qual.paths.diff`, committed copies,
attempt-1 `m4.5-storage.sh.pre-m45-rerun`, the exact executed rerun
`m4.5-storage.sh.r2-executed-overlay`, and relative-path `SHA256SUMS` that
verifies with `cd archive/qual-script-overlays && sha256sum -c SHA256SUMS`),
and full campaign scripts under `archive/campaign-scripts/`.

## Concurrent activity and baseline drift (disclosed)

- `origin/main` advanced externally by 8 commits during/after the campaign to
  `23621fdad2c994b615c47d069e31e54297e18ff9` (evidence branch reports `behind 8`).
  The evidence branch remains on baseline `59c4cd75` and was not rebased or
  merged; all results apply to that baseline.
- Host `/var/lib/chv/nwd` was absent throughout (see host disclosure above).
- No other campaign-caused host mutation was observed; all leg host guards
  matched apart from `captured_utc`.

## Raw evidence, archive paths, and checksum manifest

Campaign working archive root: `/tmp/opencode/qual-1246-l1b-r2/` (53 GiB total,
including preserved sparse VM disk images).

- Per-leg logs and metadata: `logs/01-anchor.log`, `logs/02-serial.log`,
  `logs/03-m42-clean-install-direct.log`, `logs/04-m43-lifecycle.log`,
  `logs/05-m46-migration.log`, `logs/06-security.log`,
  `logs/07-m44-network.log`, `logs/08-m45-storage.log`,
  `logs/09-m44-multiqueue-1355.log`, each with `*-meta.txt`; build logs
  `logs/stack-build.log`, `logs/m42-packages.log`, `logs/m42-src-meta.txt`,
  `logs/m42-ui-build.log`, `logs/stack-binaries-meta.txt`.
- Serial raw results and E1–E6 captures: `serial/out/` (including
  `results.json` sha256 `8a3bbf4b...`, `quiet-base.raw` provenance note,
  `serial-inner.sh`, `serial_qual.py`), archived copy under
  `archive/02-serial-artifacts/`.
- Leg artifacts: `archive/01-anchor-artifacts/`,
  `archive/02-serial-artifacts/`, `archive/03-m42-legb-default-tls-blocker/`
  (+ `root-state/` and per-file `SHA256SUMS`), `archive/03-m42-packages/`,
  `archive/04-m43-lifecycle-artifacts/`,
  `archive/05-m46-migration-artifacts/`,
  `archive/06-security-artifacts/` (clean run under `out/`, attempts 1/2 under
  their own subdirs, script copies), `archive/07-m44-network-artifacts/`,
  `archive/08-m45-storage-artifacts/`,
  `archive/08-m45-storage-attempt1-udev-run/`,
  `archive/09-m44-multiqueue-1355-artifacts/`.
- Advisories and upstream provenance: `archive/upstream-advisories.json`
  (sha256 `d451e7fd...`), `archive/v54.2-tag-api.json`,
  `archive/v54.2-tag-commit-api.json`, `archive/v54.1-v54.2-compare.json`,
  `archive/v54.2-fix-commit-5b8ecd4eeb30.json` and `.patch`.
- Candidate/stack/build inputs: `build/candidate/`, `build/qual-scripts-l1b/`,
  `root/` (binaries, firmware, images, grpcurl cache, `bin-shim/curl`),
  `security/`, `archive/campaign-scripts/`, `archive/candidate-provenance/`.
- Host guards: `archive/00-campaign-host-before.txt` and per-leg
  `*-host-before/after.txt` under `archive/`, plus final
  `archive/final-host-guard.txt` (sha256 `59edbadd...`).
- Checksum manifest: `archive/SHA256SUMS` covers **14,916 entries** across
  archive, logs, serial output, build/candidate/root/security, and campaign
  scripts; sha256
  `3f77c23481e6383c0aa4b2abbea43c86a51466b7cab69fcd04ab464239358b10`.
  Verified with `cd /tmp/opencode/qual-1246-l1b-r2 && sha256sum -c archive/SHA256SUMS`
  → all entries OK. It excludes itself and the 8 preserved sparse 10 GiB VM
  disk images (apparent size/allocated blocks recorded in
  `archive/SHA256SUMS.sparse-images.txt`, sha256
  `744a1ee948668a70e6e86b513f6b5d5ffe95f1149d02120faee879fb17428c51`,
  with 4 comment header lines + 8 image records; that sparse-image manifest is
  itself listed in `archive/SHA256SUMS`). All 14,436 regular files under
  `archive/03-m42-legb-default-tls-blocker/root-state/nspawn-root/` are listed
  (its 1,764 symlinks are not hashed), along with the surrounding root-state
  configs, logs, base tarball, and packages. It does not enumerate scratch
  source/build trees `build/m42-src/` and `build/stack-target/`;
  `serial/quiet-base.raw` (3,758,096,384 B; its sha256 `f5c4a822...` is
  recorded in the candidate/serial provenance above and in
  `archive/02-serial-artifacts/quiet-base-prep.reused-from-l1b.txt`);
  transient `security/work/` and `security/__pycache__/`; duplicate
  `security/out/` and `root/m4.5-artifacts/` copies whose canonical archived
  copies are listed; and campaign-local runtime state under `run/` and
  `varlibchv/`.

## Explicit non-claims

- No Cloud Hypervisor pin move; host pin remains v53.0.
- No L1c qualification, no production-default live TLS migration qualification,
  no advisory closure, and no #1246 closure.
- No production code, packaged config, pin/checksum, default TLS configuration,
  or token changes; no `CHV_ALLOW_INSECURE` or weakened seccomp/launch flags;
  `--seccomp false/log/errno` was never used.
- No guest-facing or multi-host qualification claim from the anchor leg
  (kvm-smoke never boots a VM).
- No claim that the serial E3 socket-late residual is fixed.
- No claim that the full six-leg campaign passed: M4.2 Leg B failed on the
  genuine packaged-config `[tls].client_ca_path` defect.
- No advisory discharge claim for the exposed v53.0 pin; a separate product fix
  and requalification are required.
