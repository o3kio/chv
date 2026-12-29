# D6-(b) Leg 05 — M4.2 / M4.4 / M4.5 smoke re-qualification on patched Cloud Hypervisor v54.2 (r2)

> Campaign: [#448](https://github.com/kubedoio/chv/issues/448) (D6, option (b)) · [Campaign index](README.md)
> Date: 2026-12-29 (M4.4 19:41:08–19:44:09 UTC; M4.5 attempt 1 19:44:23–19:48:19 UTC and rerun 19:51:57–19:58:48 UTC; M4.2 direct 19:58:55–19:59:21 UTC; #1355 proof 20:00:10–20:00:36 UTC)
> Host: `dev`, kernel `6.8.0-155-generic`, Ubuntu 24.04.5, `/dev/kvm`
> Candidate: patched v54.2 `cloud-hypervisor` sha256 `987a2323...`; stack built from clean baseline `59c4cd754003fd25b2c86e135587504847b32352`

## Verdict

**NOT PASS as a six-smoke group** because M4.2 Leg B (packaged-default clean
install) genuinely fails on a current-baseline packaged-config product defect.
Per-smoke results:

- **M4.2**: Leg A static packaging **PASS** (`errors=0 warnings=0`); Leg B
  packaged-default boot **FAIL** (`49 PASS / 1 FAIL / 0 WARN` total;
  `errors=1 warnings=0`). Genuine defect: packaged
  `docs/examples/controlplane.toml` omits `[tls].client_ca_path`, so
  `chv-controlplane` fails closed with the untyped
  `Internal("mTLS required: set client_ca_path ...")` instead of the contracted
  typed `failed to read CA certificate` validation. Netns isolation removed
  the prior campaign's port-collision confounding; `chv-stord`, `chv-nwd`, and
  `chv-agent` were active under systemd and the agent durable `/run` contract
  held.
- **M4.4**: **PASS** (`leg_rc=0`, `110 PASS / 0 FAIL / 1 WARN`); sole WARN was
  the ARP observation `no ARP entry for 10.200.0.186 (check ip neigh evidence)`.
  All scenario taps were removed by VM delete and last-detach passed. The
  separate `#1355` multiqueue-detach proof also passed 1/1 in an isolated
  netns.
- **M4.5**: attempt 1 failed (`leg_rc=1`, `121 PASS / 12 FAIL / 2 WARN /
  1 FATAL`) for harness/environment-only reasons (preserved). The rerun
  **PASSED** (`leg_rc=0`, `166 PASS / 0 FAIL / 2 WARN`, `0 FATAL`); both
  warnings are the known M2.5 residual volume row/backing retention after VM
  delete.

The host pin did not move, and no product code/config/script on the recording
baseline was changed.

## 1. Provenance and pin safety

- Candidate, stack, firmware, and image digests are recorded in
  `/tmp/opencode/qual-1246-l1b-r2/logs/*-meta.txt` and each leg log; candidate
  identities matched README digests before and after every run. Host pin
  stayed v53.0 `448af3d4...`; per-leg host guards differed only in
  `captured_utc`; namespace process/mount checks were zero and worktree status
  was 0.
- M4.2 packages were built from clean baseline `59c4cd75` in scratch
  `m42-src` (`git archive HEAD`) with a fresh UI build. The first
  `npm run build` attempt at 19:23:35Z returned rc=1 with zero files (failed
  log not preserved; both attempts are recorded in `logs/m42-src-meta.txt`);
  a retry at 19:24:23Z succeeded (`npm ci` and `npm run build` rc=0, 275
  files, `index.html` sha256 `b65691dc...`; preserved
  `logs/m42-ui-build.log` is the retry) and
  `scripts/build-packages.sh --skip-build` built the packages:
  - `chv-controlplane_0.4.0_amd64.deb` `60252bf9...`
  - `chv-monitor-agent_0.4.0_amd64.deb` `d94829b7...`
  - `chv-node_0.4.0_amd64.deb` `2db21abe...`
  - `chvctl_0.4.0_amd64.deb` `979bdf3a...`
  - source `docs/examples/controlplane.toml` sha256 `d9d63017...` with **0**
    `client_ca_path` occurrences.
- M4.4/M4.5 qualification overlays were scratch bind mounts; committed
  scripts were unchanged. Overlay hashes are in
  `archive/qual-script-overlays/`.

## 2. M4.2 clean-install smoke — Leg A PASS, Leg B FAIL (product defect)

### 2.1 Method and clean-install attempts

The r2 direct run used an isolated network namespace
(`unshare --net --fork`, loopback only; host services unreachable) with a
private root `/var/lib/chv-qual-r2-m42` and host `/run/dbus`/`/run/systemd`
preserved for `systemd-nspawn`. The cached noble base tarball
`nspawn-base-noble.tar.gz` (sha256 `8f1b6f0e...`) was preseeded with the
declared `chv-node` dependencies (`dnsmasq-base`, `genisoimage`, `qemu-utils`).
No aborted M4.2 clean-install attempt was needed in r2 (the separate
package-build UI retry is disclosed in section 1 and the campaign README).
Executed command:

```bash
unshare --net --fork bash -c 'ip link set lo up;
  CHV_QUAL_ROOT=/var/lib/chv-qual-r2-m42 \
  /tmp/opencode/w10-1246-requal/scripts/integration/qual/clean-install.sh \
  --packages /var/lib/chv-qual-r2-m42/packages \
  --expect-version 59c4cd75 --keep-root'
```

Host guard before/after differed only in `captured_utc`. Failed container root
state, journal results, packages, and base metadata were preserved under
`archive/03-m42-legb-default-tls-blocker/` (with `root-state/` and its
`SHA256SUMS`) and `archive/03-m42-packages/`; the live private root was removed
after archival.

### 2.2 Result (`logs/03-m42-clean-install-direct.log`, `leg_rc=1`)

Totals: **49 PASS / 1 FAIL / 0 WARN**.

- **Leg A (static packaging contract): PASS**, `errors=0 warnings=0`.
  Packages installed cleanly via `dpkg -i`; users/groups/home/shell, state/log
  dirs including Core 0700 agent runtime, cache/storage dirs, units/hardening,
  tmpfiles, encryption key/env, all five binaries, conffiles, 116 SQL
  migrations, and expected `0.4.0 (commit 59c4cd75, build 2026-12-29, channel
  stable)` versions all passed.
- **Leg B (packaged-default boot): FAIL**, `errors=1 warnings=0`.
  `chv-controlplane` exited with:

  ```text
  Error: Internal("mTLS required: set client_ca_path for client certificate verification, or CHV_ALLOW_INSECURE=1 for dev")
  ```

  Systemd observed restarts at 19:59:01, 19:59:06, and 19:59:11 UTC
  (`NRestarts=2`, `Result=exit-code`, `ExecMainStatus=1`, `ActiveState=activating`).
  The direct log failure is:

  ```text
  [QUAL][FAIL] control plane failed without the expected typed CA-certificate validation (state=activating result=exit-code) — inspect results
  ```

  Positive Leg B checks that passed: units enabled, boot leg completed,
  `chv-agent` active with durable `/run` contract (`/run/chv/agent 0775
  chv:chv`, `/run/chv/core 0700 chv:chv`), `chv-stord` active, and `chv-nwd`
  active under systemd with packaged config.

### 2.3 Root cause and minimal proposed product fix (separate PR)

The contract in `scripts/integration/qual/clean-install.sh` expects a bare
install with the packaged config to fail closed via the typed
`failed to read CA certificate` validation (`clean-install.sh:409-410`).
Instead, `[tls]` in the packaged `docs/examples/controlplane.toml` lacks
`client_ca_path`, so startup short-circuits at an earlier untyped
`mTLS required` check. The packaged file (`/etc/chv/controlplane.toml`,
sha256 `cb3e5987...`) has `ca_cert_path`, `ca_key_path`,
`server_cert_path`, and `server_key_path` under `[tls]` but no
`client_ca_path`; source `docs/examples/controlplane.toml` has 0 occurrences.
The installer-generated paths already set it (`scripts/install.sh:3461`,
`scripts/quick-install.sh:1890`, `packaging/config/chv.yaml:45`).

Minimal proposed product fix, **separate PR, not this evidence branch**:

1. restore `client_ca_path = "/etc/chv/certs/ca.crt"` under `[tls]` in
   `docs/examples/controlplane.toml`;
2. add a packaging-test assertion in `tests/test_cellhv_core_packaging.py`
   (existing assertions at lines 353–357 only assert absence from
   `[http_tls]`) that `[tls]` contains `client_ca_path` while `[http_tls]`
   does not.

No `CHV_ALLOW_INSECURE`, tokens, packaged config weakening, or product patch
was applied during this campaign.

## 3. M4.4 network smoke — PASS (110 / 0 / 1) and #1355 proof

### 3.1 M4.4 scenario result

Executed via `launch.sh bash m44-inner.sh` inside private
mount+net+pid namespace (`19:41:08–19:44:09 UTC`, `leg_rc=0`). Scratch overlay
(committed `e6b2dffa...`, executed `a5c76717...`) added `--yes` for
current-main `chvctl` confirmation plus the disclosed `tap_of()` fallback to
nwd/agent `attached VM NIC ... tap=tap-...` lines; committed script unchanged.

Totals: **110 PASS / 0 FAIL / 1 WARN** (`scenario errors=0 warnings=1`, deploy
and teardown `errors=0 warnings=0`). The sole WARN was
`no ARP entry for 10.200.0.186 (check ip neigh evidence)`. The committed
script records known candidate defects N1/N2/N4/N5 as WARN-level findings; in
this run all corresponding operator-network, own-subnet, last-detach, and
network-delete checks passed and no `DEFECT` warning fired.

Key facts:

- Leg A: VM `qual-net-1` `f9053e0600b13ac3e9ec47f2b8bdd431` on `default`
  (`b2bd6665f1d51fdbbff54ea97346bc3f`, bridge `br-b2bd6665a21b`), IP
  `10.200.0.186`, MAC `02:1c:ab:5d:02:e2`, tap `tap-5c286f64`, enslaved to
  the bridge, dnsmasq/6-chain nft table materialized, guest configured NIC
  with reserved IP; empty-ruleset default-deny of ICMP observed.
- Leg B: BFF `firewall_rules` update accepted (HTTP 200), generation persisted,
  policy task journaled, nft table changed, operator ICMP allow materialized,
  host→guest connectivity passed, non-CHV nft tables unchanged.
- Leg C: nwd PID 718 SIGKILLed; data plane survived; agent supervisor
  restarted nwd (PID 718 → 1897); socket live; guest connectivity intact;
  node returned `TenantReady`; VM2 `f30b8911f8b4b8f7d44e55d62cc52d80` attached
  to the same network with tap `tap-8f6a5f9d`, IP `10.200.0.32`, policy
  materialized.
- Leg D: stop released VMM, tap `tap-5c286f64` persisted with carrier down,
  bridge/dnsmasq persisted, restart reused deterministic tap and IP
  `10.200.0.186`, connectivity restored.
- Leg F: operator network `m44x` (`f889cf5edd78d6e028244712e6e112a9`, bridge
  `br-f889cf5e6e31`, CIDR `10.99.0.0/24`) created; VM3
  `b04d5bb3ba241112355bb2fc73b7678e` attached with IP `10.99.0.109`; separate
  route/ICMP policy worked; guest-1 unaffected.
- Leg E: all three VMs stopped/deleted, no CH processes remained, all scenario
  taps removed by VM delete, last-detach teardown fired for
  `b2bd6665f1d51fdbbff54ea97346bc3f`, network delete succeeded (no
  orphaned-rows block) and cleaned all host state. Teardown passed all six
  checks and removed the test dir.

### 3.2 #1355 multiqueue TAP detach proof (separate leg 09)

Because the prior campaign failed M4.4 on multiqueue TAP detach, the fix
commit (`8f34d90f7177a13c5f133e2d8e26623c437e7ee4 fix(nwd): detach multiqueue
TAPs with matching ip tuntap flag`; `crates/chv-nwd-core/src/executor.rs`
sha256 `5a77ddaf...`) was re-verified directly in r2 inside a distinct
network namespace (`net:[4026532696]` vs init `net:[4026531840]`, only `lo`):

```bash
unshare --net --fork bash -c 'ip link set lo up;
  CARGO_TARGET_DIR=/tmp/opencode/qual-1246-l1b-r2/build/stack-target \
  cargo test --release --locked --offline -p chv-nwd-core --lib \
  executor::tests::tap_delete_detaches_real_multiqueue_and_plain_taps \
  -- --ignored --exact --nocapture'
```

Result (`logs/09-m44-multiqueue-1355.log`, `leg_rc=0`): `1 passed; 0 failed;
0 ignored; 207 filtered out; finished in 0.13s`. The root-gated ignored test
refuses to run in the initial netns and proves live multiqueue TAP creation,
`detach_vm_nic` deletion, absent-tap idempotence, plain TAP deletion with a
`multi_queue` alias not misclassified, and `compensate_attach` rollback. Host
guard before/after differed only in `captured_utc`; host TAP links remained
10 and netns entries stayed at the pre-existing 1.

## 4. M4.5 storage smoke — attempt 1 (preserved, harness/env only), rerun PASS

### 4.1 Attempt 1 (preserved, rc=1; not product/VMM)

`archive/08-m45-storage-attempt1-udev-run/` — **121 PASS / 12 FAIL / 2 WARN /
1 FATAL** (`scenario exited non-zero (1)`; teardown preserved test dir
`/var/lib/chv-qual/deployments/chv-qual-failed-chv-qual-NAAAJX`). Causes, all
harness/environment:

- **2 FAIL**: legacy BFF restore/delete-snapshot refusal-message drift after
  current main implemented Core-managed paths requiring a positive
  `expected_generation`; responses were HTTP 400 pre-journal with no operation
  row, no snapshot intent, and no side effect:
  `Core-managed volume restore requires a positive expected_generation` and
  `Core-managed snapshot deletion requires a positive expected_generation`.
- **7 FAIL**: root-gated real-LVM tests failed because the private `/run` hid
  `/run/udev`; `lvcreate` failed with `...: not found: device not cleared`.
- **1 FATAL + scenario/teardown FAILs**: Leg G lvm-class create reached
  `Failed|CREATE_REDRIVE_EXHAUSTED` with last failure `RUNTIME_UNAVAILABLE`
  from the same `lvcreate`/udev failure (`BackendUnavailable ... device not
  cleared`).
- **2 WARN**: known M2.5 residual volume row/backing retained after VM delete.

### 4.2 Rerun accommodations (scratch-only; committed scripts unchanged)

1. `launch.sh` bind-mounts host `/run/udev` read-only into an alias and then
   into the otherwise private `/run/udev` so real-LVM commands can reach
   `systemd-udevd` (launch overlay sha256 `7a4b77d5...`; committed/pre
   `a66ea60c...`; diff `archive/qual-script-overlays/launch.sh.udev-mount.diff`).
2. `m4.5-storage.sh` overlay adds `--yes` on destructive deletes and accepts
   both the legacy and current pre-journal refusal messages while retaining
   the HTTP 400/no-op/no-intent/no-side-effect checks (overlay sha256
   `5f4d512b...`; committed `ea3963bd...`; attempt-1 overlay was
   `26c54a62...`; rerun diff
   `archive/qual-script-overlays/m4.5-storage.sh.r2-overlay.diff`).

### 4.3 Rerun result (`logs/08-m45-storage.log`, `leg_rc=0`)

`19:51:57–19:58:48 UTC`; **166 PASS / 0 FAIL / 0 FATAL / 2 WARN**; deploy and
teardown `errors=0 warnings=0`. Warnings (same known M2.5 residual class):

```text
[QUAL][WARN] volume row retained after VM delete (1 row) — M2.5 residual class
[QUAL][WARN] volume backing RETAINED on VM delete (known M2.5 residual): /var/lib/chv-qual/deployments/chv-qual-Mp2uZC/agent/vms/45d045ff26f49790fcbe29e3a9f88b4e/294781d28799ebbe0d9da1d46b4ba6c9.img
```

Key facts:

- Legs A/B: VM `qual-stor-1` `45d045ff26f49790fcbe29e3a9f88b4e` seeded volume
  `294781d28799ebbe0d9da1d46b4ba6c9` (`10,737,418,240 B`) converted qcow2→raw,
  materialized on host, stord session open; guest wrote marker
  `m45-1415-persist`; after stop/start same backing size and stord session,
  guest read back the same marker and `runcmd` did not re-run.
- Leg C: stord PID 669 SIGKILLed while VM running; CH survived; supervisor
  restarted stord (PID 669 → 2088) with operator config, path/device
  confinement and runtime dir preserved; node returned `TenantReady`; fresh VM
  `qual-stor-2` `97481b01793402d228c5d8b65fee711b` provisioned/opened, then
  deleted with stord session closed.
- Leg D: core-managed snapshot (`294781...` → `m45snap`) and clone
  (`294781...` → `clone1415`) accepted/executed, CP/Core operations reached
  succeeded, intent cleared, artifacts materialized; BFF restore/delete-
  snapshot refused pre-journal HTTP 400 with no operation row, `snapshot_op`
  stayed NULL, snapshot artifact intact (no side effect).
- Leg E: VM delete reaped CH, closed stord session, no leaked qemu-img/stord
  sessions; two M2.5 WARNs above.
- Leg F: real-LVM contract on loopback VG `chvqual-m45`: **10/10 root-gated
  tests passed** (open/export roundtrip, wrong-class rejection, create-on-open,
  absent-LV refusal without size, seed-from rejection, CoW snapshot, clone,
  resize, read-only policy, health); VG/LV/loop/backing cleaned.
- Leg G: loopback VG `chvqual-m45g`, operator stord flipped to
  `backend_type=lvm`, restarted, inventory reported `["lvm"]`; lvm-class VM
  `qual-stor-lvm` `0bff78586bf1dc5a5fd4f2c56ce98e4e` boot LV
  `17a855dd8f2fb356989b5395ce6ea44e` provisioned via create-on-open, seeded
  out-of-band, guest wrote/read back `m45-1415-persist` across stop/start;
  delete closed session and retained LV by design; deployment restored to
  local backend; no VG/LV/loop/backing residue.
- Teardown passed all six checks and removed test dir.

Preserved under `archive/08-m45-storage-artifacts/` and
`archive/08-m45-storage-attempt1-udev-run/` (including failed-root state with
8 preserved sparse 10 GiB `.img` files recorded separately in
`archive/SHA256SUMS.sparse-images.txt`).

## 5. External host condition and non-claims

- Host `/var/lib/chv/nwd` was **missing** at campaign start and remained
  missing at final capture; it was not created/restored by this campaign (see
  README disclosure).
- No product code/config/scripts were patched in this leg; no seccomp or
  launch guard was weakened; no `CHV_ALLOW_INSECURE` or token policy change
  was made.
- No claim that the full six-smoke group or campaign passed: M4.2 Leg B failed
  on the genuine packaged-config `[tls].client_ca_path` defect. No advisory
  closure, L1c/TLS qualification, pin move, or #1246 closure is claimed.

## Artifacts

`logs/03-m42-clean-install-direct.log` (sha256 `ab1b04a7...`) and
`*-meta.txt`; `logs/07-m44-network.log` (sha256 `1bc0c459...`) and
`*-meta.txt`; `logs/08-m45-storage.log` (sha256 `ad3675bb...`) and
`*-meta.txt`; `logs/09-m44-multiqueue-1355.log` (sha256 `9d527a58...`) and
`*-meta.txt`; `archive/03-m42-legb-default-tls-blocker/` (root state,
`nspawn-results.txt`, `SHA256SUMS`), `archive/03-m42-packages/`,
`archive/07-m44-network-artifacts/`, `archive/08-m45-storage-artifacts/`,
`archive/08-m45-storage-attempt1-udev-run/`,
`archive/09-m44-multiqueue-1355-artifacts/`,
`archive/qual-script-overlays/`, and host guards.
