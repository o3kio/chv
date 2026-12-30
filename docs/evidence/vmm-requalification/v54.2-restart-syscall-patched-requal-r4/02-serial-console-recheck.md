# D6-(b) Leg 02 — Serial-console defect re-check on patched Cloud Hypervisor v54.2 (r4)

> Campaign: [#448](https://github.com/kubedoio/chv/issues/448) (D6, option (b)) · [Campaign index](README.md)
> Date: 2026-12-30 (08:39:51–08:45:47 UTC inside namespace; wrapper 08:39:35–08:45:54 UTC)
> Host: `dev`, kernel `6.8.0-155-generic`, Ubuntu 24.04.5, `/dev/kvm`
> Candidate: patched v54.2 `cloud-hypervisor` sha256 `987a2323621bdde5c13db1e53a5f69796d862eb0d44530713aca890e91af7f02`, `ch-remote` sha256 `474a08058bd1e2d41d5b15b6e96f4cda532c7dd0513e8246cb1a566007af8f64`; production-default seccomp (no `--seccomp` flag passed)
> Stack: clean fixed baseline `a806cf8b085022e7529bc6cf26ab5ebf81b99ec8`

## Verdict

**PASS with one documented residual** (`leg_rc=0`, `errors=0`,
`leftover=0`, `workdir_nonempty=False`). The e-series results for this fresh
r4 run are:

| Experiment | Result | Key observations |
|---|---|---|
| E1 pty output gate | PASS | `banner_count=1`, `bytes_read=24365`, first byte 1.163 s, kernel banner 7.613 s (offset 373), `serial-manager` alive, seccomp log events 0 |
| E2 socket fd leak across 10 `vm.reboot` cycles | PASS | 10/10 `rpc=204`, `old_eof_count=10`, `banners_found=10`, fd `101→101` every cycle (`fd_growth=0`), reconnect 0.049–0.075 ms, no SIGSYS |
| E3 file arm | PASS | 55,828 B, banner/login count 1/1, quiet at 30.267 s |
| E3 socket-late arm | **RESIDUAL** | 1,616 arrivals / 18,691 B, first byte 0.0 s, `banner_count=1`, `login_count=0` after 60 s late poll, `serial-manager` alive, no SIGSYS; not fixed |
| E4 RST / silent serial-manager death | PASS | 15 s probe (55,412 B, no banner/EOF), serial-manager alive after probe and RST; only log line is `Failed to read serial socket input: Connection reset by peer (os error 104)`; power-button press exit 1.656 s; API polls 200/200/500 |
| E5 GuestExit / control-loop wedge | PASS | E5a first-boot power press 29.682 s rc=0; E5b reboot then power press 29.685 s rc=0; cascade marker `systemd-logind` at 0.651 s; E5c SIGTERM 0.04 s rc=0; no SIGSYS |
| E6 thread names and per-thread seccomp | PASS | 8 thread comm names, seccomp mode 2, filters 1–2, `serial-manager` filters 2, `vmm`/`vmm_signal_hand` present, no SIGSYS |

Harness note: the raw top-level `E2.reboots_rpc_ok` field in `results.json` is
`0` because the scratch script counted `reboot_rpc.status == 200`, while
`vm.reboot` returns HTTP `204`. All ten per-cycle `cycles[].reboot_rpc.status`
records are `204`, which establishes the 10/10 result; `results.json` is
unchanged (sha256 `1df9e70e...` below) and this is a scratch-summary bug, not a
candidate failure.

The E3 socket-late limitation persists from the earlier patched-v54.2 runs
(r2 received 25,791 B/1,280 arrivals; r4 received 18,691 B/1,616 arrivals).
This run again received the boot banner and partial serial bytes, but no login
prompt; the residual is recorded openly and **not claimed fixed**.

## 1. Environment and method

The serial leg ran inside a private mount+net+pid namespace
(`unshare --mount --propagation private --net --pid --fork --mount-proc` via
the campaign `launch.sh`) with private `/run`, `/var/lib/chv`,
`/var/lib/chv-qual`, read-only images, and the candidate bind-mounted
namespace-locally over `/usr/bin/cloud-hypervisor` and
`/usr/local/bin/cloud-hypervisor`; `/usr/local/bin/ch-remote` was also the
candidate. Pre-run and post-run namespace identity logs record the candidate
digests and versions above, plus byte-identical private `quiet-base.raw`
sha256 `f5c4a822149a232683d8220094ca977930f7f726211075e2760b65618029de2a`.
The private image preparation (removing
`systemd-networkd-wait-online.service` and enabling
`serial-getty@ttyS0.service` so the no-NIC e-series can reach multi-user/login
and become idle) has no separately archived preparation note in r4; only the
image digest is recorded. The image file remains live at
`/tmp/opencode/qual-1246-wave11-r4/serial/quiet-base.raw`.

The candidate was invoked by path with production-default seccomp; no
`--seccomp false/log/errno` or other isolation-weakening flags were used. The
executed command was:

```bash
unshare --mount --propagation private --net --pid --fork --mount-proc \
  /tmp/opencode/qual-1246-wave11-r4/launch.sh \
  bash /tmp/opencode/qual-1246-wave11-r4/serial/serial-inner.sh
```

Inner script sha256 `d14de886...`; `serial_qual.py` sha256 `c714d4f5...`;
wrapper `run-leg.sh` sha256 `c8a4e9ba...`; launch `launch.sh` sha256
`b24e40a4...`. No harness retry was needed in r4.

## 2. Experiment details and evidence

Raw results JSON:
`/tmp/opencode/qual-1246-wave11-r4/serial/out/results.json` (sha256
`1df9e70eb5198227ca3c881755ea85c34114f179e05a220001e961a096b1b249`); per-arm
captures are preserved in the live campaign tree under
`/tmp/opencode/qual-1246-wave11-r4/serial/out/` as `e1_pty/`,
`e2_fd_leak/`, `e3_file/`, `e3_socket_late/`, `e4_thread_death/`,
`e5a_firstboot_power/`, `e5b_reboot_power/`, `e5c_sigterm/`,
`e6_thread_seccomp/`. **Archive note:** `archive/02-serial-artifacts/` contains
only `02-serial.log`, `02-serial-meta.txt`, `02-serial-host-before.txt`, and
`02-serial-host-after.txt`; `results.json` and the per-arm captures are not
copied into the archive and remain in the live campaign root.

- **E1 (`e1_pty`)**: PTY slave open and output gate; serial-manager and thread
  set captured after open; no seccomp denial events. `bytes_read=24365`,
  `banner_count=1`, first byte 1.163 s after slave open, kernel banner at
  7.613 s (offset 373).
- **E2 (`e2_fd_leak`)**: 10 reboot cycles; every cycle recorded `rpc=204`,
  old socket EOF before and after reattach, new-connection boot banner
  (`banners_found=10`), stable fd count `101→101` (`fd_growth=0`),
  `serial-manager` alive, reconnect latency 0.049–0.075 ms, and no SIGSYS in
  the CH log.
- **E3 (`e3_file`, `e3_socket_late`)**: the file backend produced complete
  boot output (55,828 B, banner and login prompt once each) and went quiet at
  30.267 s. The socket-late arm was connected after boot output had accumulated
  and received the banner plus 18,691 B over 1,616 arrivals (first byte 0.0 s),
  but no login prompt after a 60 s late poll (`login_count=0`);
  `serial-manager` remained alive and no SIGSYS appeared. This is the same
  open serial limitation, not claimed fixed.
- **E4 (`e4_thread_death`)**: 15 s probe (55,412 B, no banner, no EOF) plus
  RST; serial-manager thread remained alive before RST, after the probe, and
  after RST; CH log only recorded
  `Failed to read serial socket input: Connection reset by peer (os error 104)`;
  guest exit via power-button took 1.656 s and API polls showed
  200/200/500.
- **E5 (`e5a_firstboot_power`, `e5b_reboot_power`, `e5c_sigterm`)**:
  first-boot and reboot-then-power-button exits took 29.682 s and 29.685 s
  (rc=0) with `systemd-logind` cascade marker at 0.651 s; E5b reboot RPC
  returned 204 and displayed a fresh post-reboot banner; SIGTERM exit took
  0.04 s (rc=0); no SIGSYS.
- **E6 (`e6_thread_seccomp`)**: fresh default-seccomp boot with 8 thread comm
  names `cloud-hyperviso`, `http-server`, `kvm-nx-lpage-re`, `serial-manager`,
  `vcpu0`, `vcpu1`, `vmm`, `vmm_signal_hand`; seccomp mode 2 with filters 1–2;
  `serial-manager` filters 2; no SIGSYS; command line carried no `--seccomp`
  argument.

## 3. Pin safety and host cleanliness

- Candidate identities verified before and after (`987a2323...`,
  `474a0805...`); host pin `/usr/local/bin/cloud-hypervisor` remained v53.0
  sha256 `448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc`.
- Host guard before/after normalized diff was nonzero only for two transient
  `cargo`/`cargo check` processes belonging to another worktree
  (`/tmp/opencode/w11-1348-console-relay`, PIDs 1091504/1092193), not
  qualification residue; `namespace_processes_remaining=0`,
  `isolated_mounts_referenced=0`, worktree status 0, `leg_rc=0`.
- The serial leg did not disturb host lab VMs or host CHV services.

## 4. Non-claims

The serial leg exercises raw candidate VMM serial behavior only; it does not
claim a full-stack console fix, does not claim the E3 socket-late residual is
closed, and does not make migration or security claims. Archival links:
`logs/02-serial.log` (sha256 `d719f216...`), `logs/02-serial-meta.txt` (sha256
`7cbbda08...`), and `archive/02-serial-artifacts/` (log/meta/host guards only;
raw results and captures remain live under `serial/out/`).
