# D6-(b) Leg 05 — M4.2 / M4.4 / M4.5 smoke re-qualification on patched Cloud Hypervisor v54.2 (r4)

> Campaign: [#448](https://github.com/kubedoio/chv/issues/448) (D6, option (b)) · [Campaign index](README.md)
> Date: 2026-12-30 (M4.4 08:51:55–08:55:03 UTC; M4.5 attempt 1 08:55:03–09:02:16 UTC and rerun 09:03:05–09:09:44 UTC; M4.2 direct 09:10:50–09:11:21 UTC)
> Host: `dev`, kernel `6.8.0-155-generic`, Ubuntu 24.04.5, `/dev/kvm`
> Candidate: patched v54.2 `cloud-hypervisor` sha256 `987a2323...`; stack built from clean fixed baseline `a806cf8b085022e7529bc6cf26ab5ebf81b99ec8`

## Verdict

**PASS as a smoke group** on fixed baseline `a806cf8b`:

- **M4.2**: **PASS** (`leg_rc=0`, **50 PASS / 0 FAIL / 0 WARN**,
  `errors=0 warnings=0`, 116 migrations checked). Leg B now observes the
  contracted typed fail-closed validation:
  `failed to read CA certificate: No such file or directory (os error 2)`.
- **M4.4**: **PASS** (`leg_rc=0`, **110 PASS / 0 FAIL / 1 WARN**); sole WARN
  was `no ARP entry for 10.200.0.68 (check ip neigh evidence)`. All scenario
  taps were removed by VM delete and last-detach passed.
- **M4.5**: attempt 1 failed (`leg_rc=1`) on a harness/helper console-rotation
  race only (preserved). The rerun **PASSED** (`leg_rc=0`, **166 PASS / 0 FAIL
  / 2 WARN**, `0 FATAL`) using the same helper with no script change; both
  warnings are the known M2.5 residual volume row/backing retention after VM
  delete.

The host pin did not move, and no product code/config/script on the recording
baseline was changed.

## 1. Provenance and pin safety

- Candidate, stack, firmware, and image digests are recorded in
  `/tmp/opencode/qual-1246-wave11-r4/logs/*-meta.txt` and each leg log;
  candidate identities matched README digests before and after every run.
  Host pin stayed v53.0 `448af3d4...`; per-leg host guards had zero normalized
  diffs; namespace process/mount checks were zero and worktree status was 0.
- M4.2 packages were built from clean baseline `a806cf8b` in scratch
  `m42-src` (`git archive HEAD`) with a fresh UI build (275 files,
  `index.html` sha256 `4716748e...`; `logs/r4-ui-build.log` sha256
  `2b5af9e2...`, `logs/r4-packages.log` sha256 `ea54a840...`).
  - `chv-controlplane_0.4.0_amd64.deb` `a2226365...`
  - `chv-monitor-agent_0.4.0_amd64.deb` `57e4a88f...`
  - `chv-node_0.4.0_amd64.deb` `5204b343...`
  - `chvctl_0.4.0_amd64.deb` `fef14820...`
  - source `docs/examples/controlplane.toml` sha256 `7a6b8fe1...` with
    `[tls]` at line 205, `client_ca_path = "/etc/chv/certs/ca.crt"` at line
    215 (1 occurrence), and `[http_tls]` at line 234.
- M4.4/M4.5 qualification overlays were scratch bind mounts; committed
  scripts were unchanged. Executed overlay hashes:
  `m4.4-network.sh` `a5c76717...` (committed `e6b2dffa...`),
  `m4.5-storage.sh` `5f4d512b...` (committed `ea3963bd...`). The r4 archive
  preserves `archive/m4.5-storage-r4-overlay.diff` (sha256 `d8948fa6...`) but
  not a separate `archive/qual-script-overlays/` directory.

## 2. M4.2 clean-install smoke — PASS (50 PASS / 0 FAIL / 0 WARN)

### 2.1 Method and clean-install run

The r4 direct run used an isolated network namespace
(`unshare --net --fork`, loopback only; host services unreachable) with a
private root `/var/lib/chv-qual-r4-m42` and host `/run/dbus`/`/run/systemd`
preserved for `systemd-nspawn`. The cached noble base tarball
`nspawn-base-noble.tar.gz` (sha256 `8f1b6f0e...`) was preseeded with the
declared `chv-node` dependencies. Executed command:

```bash
unshare --net --fork bash -c 'ip link set lo up;
  CHV_QUAL_ROOT=/var/lib/chv-qual-r4-m42 \
  /tmp/opencode/w11-1246-r4/scripts/integration/qual/clean-install.sh \
  --packages /var/lib/chv-qual-r4-m42/packages \
  --expect-version a806cf8b --keep-root'
```

Host guard before/after normalized diff was zero. The clean container root was
preserved at `/var/lib/chv-qual-r4-m42/nspawn-root` (768 MiB). Preserved root
evidence:

- `/var/lib/chv-qual-r4-m42/nspawn-root/var/chv-qual-results.txt` (801 lines,
  50,523 B, sha256
  `2374b95bde42bca61f206730b46be2d2dd9bd6e56049b1295b935c5274fc1bb0`);
- installed `/etc/chv/controlplane.toml` sha256
  `44c6772f616bd4d654fcb93391ca41cee27f95cb4feee51aa73440c675a2e923`
  (`[tls]` line 205, `client_ca_path` line 215, `[http_tls]` line 234).

### 2.2 Result (`logs/03-m42-clean-install-direct.log`, `leg_rc=0`)

Totals: **50 PASS / 0 FAIL / 0 WARN**, `errors=0 warnings=0`.

- **Leg A (static packaging contract): PASS**, `errors=0 warnings=0`.
  Packages installed cleanly via `dpkg -i`; users/groups/home/shell,
  state/log dirs including Core 0700 agent runtime, cache/storage dirs,
  units/hardening, tmpfiles, encryption key/env, all five binaries,
  conffiles, 116 SQL migrations, and expected
  `0.4.0 (commit a806cf8b, build 2026-12-30, channel stable)` versions all
  passed.
- **Leg B (packaged-default boot): PASS**, `errors=0 warnings=0`.
  `chv-controlplane` failed closed with the contracted typed validation:

  ```text
  Error: Internal("failed to read CA certificate: No such file or directory (os error 2)")
  ```

  Systemd observed restarts at 09:11:01, 09:11:06, and 09:11:12 UTC
  (`NRestarts=2`, `Result=exit-code`, `ExecMainStatus=1`, `ActiveState=activating`).
  Positive Leg B checks passed: units enabled, boot leg completed,
  `chv-agent` active with durable `/run` contract (`/run/chv/agent 0775
  chv:chv`, `/run/chv/core 0700 chv:chv`), `chv-stord` active under systemd
  with packaged config, and `chv-nwd` active under systemd with packaged
  config (`Result=success`, `NRestarts=0`, `ExecMainStatus=0`,
  `ActiveState=active`). No `CHV_ALLOW_INSECURE`, tokens, packaged config
  weakening, or product patch was applied during this campaign.

## 3. M4.4 network smoke — PASS (110 / 0 / 1)

### 3.1 M4.4 scenario result

Executed via `launch.sh bash m44-inner.sh` inside private mount+net+pid
namespace (`08:51:55–08:55:03 UTC`, `leg_rc=0`). Scratch overlay (committed
`e6b2dffa...`, executed `a5c76717...`) added `--yes` for current-main
`chvctl` confirmation plus the documented `tap_of()` fallback to nwd/agent
`attached VM NIC ... tap=tap-...` lines; committed script unchanged.

Totals: **110 PASS / 0 FAIL / 1 WARN** (`scenario errors=0 warnings=1`, deploy
and teardown `errors=0 warnings=0`). The sole WARN was
`no ARP entry for 10.200.0.68 (check ip neigh evidence)`. The committed
script records known candidate defects N1/N2/N4/N5 as WARN-level findings; in
this run all corresponding operator-network, own-subnet, last-detach, and
network-delete checks passed and no `DEFECT` warning fired.

Key facts:

- Leg A: VM `qual-net-1` `890946b29f728e59220ac08f9c26d7a1` on `default`
  (`72fcf310c7872c8d0eba8c4cdaa96727`, bridge `br-72fcf3102244`, IP
  `10.200.0.68`, MAC `02:1b:69:8b:05:3d`, tap `tap-14fe6450`); tap enslaved
  to bridge, dnsmasq/6-chain nft table materialized, guest configured NIC
  with reserved IP; empty-ruleset default-deny of ICMP observed.
- Leg B: BFF `firewall_rules` update accepted (HTTP 200), generation persisted,
  policy task journaled, nft table changed, operator ICMP allow materialized,
  host→guest connectivity passed, non-CHV nft tables unchanged.
- Leg C: nwd PID 723 SIGKILLed; data plane survived; agent supervisor
  restarted nwd (PID 723 → 1903); socket live; guest connectivity intact;
  node returned `TenantReady`; VM2 `256af27f7743b6ad2600fcc27ed68125`
  attached to the same network with tap `tap-737ef093`.
- Leg D: stop released VMM, tap persisted with carrier down, bridge/dnsmasq
  persisted, restart reused deterministic tap and IP `10.200.0.68`,
  connectivity restored.
- Leg F: operator network `m44x` (`c0f624b66804d2e1a6c212cb10979493`, bridge
  `br-c0f624b69d14`, CIDR `10.99.0.0/24`) created; VM3
  `04d57a91886480f2e3decb8b6e155842` attached with IP `10.99.0.233`;
  separate route/ICMP policy worked; guest-1 unaffected.
- Leg E: all three VMs stopped/deleted, no CH processes remained, all scenario
  taps removed by VM delete, last-detach teardown fired for the default
  network, network delete succeeded and cleaned all host state. Teardown
  passed all six checks and removed the test dir.

## 4. M4.5 storage smoke — attempt 1 (preserved, harness-only), rerun PASS

### 4.1 Attempt 1 (preserved, rc=1; not product/VMM)

`08:55:03–09:02:16 UTC`, rc=1. Cause: harness race. The runner helper
`wait_vm_guest_stopped` polls process-gone while the agent rotates
`console.log` after the VMM process exits; the completed console rotation
landed just after the process-gone poll and the next Leg G boot failed with
`BootDidNotExecute` (no Linux kernel banner within 60 s). Preserved evidence:

- `archive/08-m45-attempt1-console-rotation-race-failed-root/` — failed root
  config snapshot and component logs (`logs/agent.log` sha256 `fb815d44...`,
  `logs/controlplane.log` `f0651771...`, `logs/nwd.log` `443faddd...`,
  `logs/stord.log` `94cf1435...`); agent log shows console rotations at
  08:56:25/08:57:09 and Leg G rotations at 09:00:22.416/09:01:18.505;
- `archive/08-m45-storage-artifacts/chv-qual-failed-chv-qual-g9ZHYE/` —
  failed deployment directory.

The attempt-1 top-level driver log was not separately preserved; the rerun
log occupies `logs/08-m45-storage.log`.

### 4.2 Rerun accommodations (scratch-only; committed scripts unchanged)

The rerun used the same helper and same scratch overlay as r2 (`--yes` on
destructive deletes and accepts both legacy and current pre-journal refusal
messages while retaining the HTTP 400/no-op/no-intent/no-side-effect checks;
overlay sha256 `5f4d512b...`; committed `ea3963bd...`; diff archived as
`archive/m4.5-storage-r4-overlay.diff`). `launch.sh` continued to bind-mount
host `/run/udev` read-only into the otherwise private `/run/udev` for real-LVM
commands.

### 4.3 Rerun result (`logs/08-m45-storage.log`, `leg_rc=0`)

`09:03:05–09:09:44 UTC`; **166 PASS / 0 FAIL / 0 FATAL / 2 WARN**; deploy and
teardown `errors=0 warnings=0`. Warnings (same known M2.5 residual class):

```text
[QUAL][WARN] volume row retained after VM delete (1 row) — M2.5 residual class
[QUAL][WARN] volume backing RETAINED on VM delete (known M2.5 residual): /var/lib/chv-qual/deployments/chv-qual-k1g0fp/agent/vms/6021a3895e228a9abc567f794d128ea4/3537572a02b1b16f433768519ecff73d.img
```

Key facts:

- Legs A/B: VM `qual-stor-1` `6021a3895e228a9abc567f794d128ea4` seeded volume
  `3537572a02b1b16f433768519ecff73d` (`10,737,418,240 B`) converted
  qcow2→raw, materialized on host, stord session open; guest wrote marker
  `m45-1415-persist`; after stop/start same backing size and stord session,
  guest read back the same marker and `runcmd` did not re-run.
- Leg C: stord PID 669 SIGKILLed while VM running; CH survived; supervisor
  restarted stord (PID 669 → 2070) with operator config, path/device
  confinement and runtime dir preserved; node returned `TenantReady`; fresh
  VM `qual-stor-2` `92a59121d498fb420f6da8990b98dffc` provisioned/opened, then
  deleted with stord session closed.
- Leg D: core-managed snapshot and clone accepted/executed, CP/Core operations
  reached succeeded, intent cleared, artifacts materialized; BFF
  restore/delete-snapshot refused pre-journal HTTP 400 with no operation row,
  `snapshot_op` stayed NULL, snapshot artifact intact (no side effect).
- Leg E: VM delete reaped CH, closed stord session, no leaked qemu-img/stord
  sessions; two M2.5 WARNs above.
- Leg F: real-LVM contract on loopback VG `chvqual-m45`: **10/10 root-gated
  tests passed** (open/export roundtrip, wrong-class rejection, create-on-open,
  absent-LV refusal without size, seed-from rejection, CoW snapshot, clone,
  resize, read-only policy, health); VG/LV/loop/backing cleaned.
- Leg G: loopback VG `chvqual-m45g`, operator stord flipped to
  `backend_type=lvm`, restarted, inventory reported `["lvm"]`; lvm-class VM
  `d6432ab2f360e85cbb2005bb30ba24ce` boot LV
  `/dev/chvqual-m45g/949b39ff5bb6db4d1e08389f1446a9e7` provisioned via
  create-on-open; guest wrote/read back `m45-1415-persist` across stop/start;
  delete closed session and retained LV by design; agent PIDs
  777 → 3232 → 4413; deployment restored to local backend; no VG/LV/loop/
  backing residue.
- Teardown passed all six checks and removed test dir.

Preserved under `archive/08-m45-storage-artifacts/` and
`archive/08-m45-attempt1-console-rotation-race-failed-root/`.

## 5. Non-claims

- No product code/config/scripts were patched in this leg; no seccomp or
  launch guard was weakened; no `CHV_ALLOW_INSECURE` or token policy change
  was made.
- No claim of full L1 qualification, pin move, full-stack TLS qualification,
  advisory closure, or #1246 closure.
- The clean M4.2 root is preserved live at
  `/var/lib/chv-qual-r4-m42/nspawn-root`; it is not inside the r4 archive.

## Artifacts

`logs/03-m42-clean-install-direct.log` (sha256 `14488ca0...`) and
`*-meta.txt` (`4a479be9...`); `logs/07-m44-network.log` (sha256
`60880123...`) and `*-meta.txt` (`27106b37...`); `logs/08-m45-storage.log`
(sha256 `52ff1fa0...`) and `*-meta.txt` (`6964924c...`);
`archive/07-m44-network-artifacts/`, `archive/08-m45-storage-artifacts/`,
`archive/08-m45-attempt1-console-rotation-race-failed-root/`,
`archive/m4.5-storage-r4-overlay.diff`, `archive/r4-packages-SHA256SUMS`, and
host guards.
