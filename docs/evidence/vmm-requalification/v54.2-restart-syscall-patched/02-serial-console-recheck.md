# D6-(b) Leg 02 — Serial-console defect re-check on patched Cloud Hypervisor v54.2

> Campaign: [#448](https://github.com/kubedoio/chv/issues/448) (D6, option (b)) · [Campaign index](README.md)
> Date: 2026-12-29 (16:24:41–16:29:54 UTC)
> Host: `dev`, kernel `6.8.0-155-generic`, Ubuntu 24.04.5, `/dev/kvm`
> Candidate: patched v54.2 `cloud-hypervisor` sha256 `987a2323621bdde5c13db1e53a5f69796d862eb0d44530713aca890e91af7f02`, `ch-remote` sha256 `474a08058bd1e2d41d5b15b6e96f4cda532c7dd0513e8246cb1a566007af8f64`; production-default seccomp (no `--seccomp` flag passed)

## Verdict

**PASS with one documented residual** (`leg_rc=0`, `errors=0`,
`leftover_processes=[]`, workdir removed). The e-series results are:

| Experiment | Result | Key observations |
|---|---|---|
| E1 pty output gate | PASS | `banner_count=1`, `bytes_read=28429`, first byte 1.0 s, kernel banner 2.722 s, `serial-manager` alive, seccomp log events 0 |
| E2 socket fd leak across 10 `vm.reboot` cycles | PASS | 10/10 `rpc=204`, `old_eof_count=10`, `banners_found=10`, fd `101→101` every cycle (`fd_growth=0`), reconnect ~0.049–0.077 ms, no SIGSYS |
| E3 file arm | PASS | 55,881 B, banner/login count 1/1 by 10 s, quiet at 20.262 s, `systemd_count=137` |
| E3 socket-late arm | **RESIDUAL** | 1,281 arrivals / 12,444 B, first byte 0.0 s, last byte 0.022 s, `banner_count=1`, `login_count=0` after 60 s late poll, `serial-manager` alive; improved vs v53's 278 B but not fully closed |
| E4 RST / silent serial-manager death | PASS | 15 s probe (55,264 B, no banner/EOF), serial-manager alive after probe and RST; only log line is `Failed to read serial socket input: Connection reset by peer (os error 104)`; power-button press exit 1.656 s; API polls 200 @0.151 s, 200 @0.652 s, 500 @1.156 s |
| E5 GuestExit / control-loop wedge | PASS | E5a first-boot power press 29.682 s rc=0; E5b reboot then power press 29.683 s rc=0; cascade marker `systemd-logind` at 0.651 s; E5c SIGTERM 0.02 s rc=0; no SIGSYS |
| E6 thread names and per-thread seccomp | PASS | 8 thread comms, seccomp mode 2, filters 1–2, serial-manager filters 2, no SIGSYS |

## 1. Environment and method

The serial leg ran inside a private mount+net+pid namespace
(`unshare --mount --propagation private --net --pid --fork --mount-proc`) with
private `/run`, `/var/lib/chv`, `/var/lib/chv-qual`, read-only images, and the
candidate bind-mounted namespace-locally. The private raw guest image was
prepared from `ubuntu-noble-direct.raw` (`6e558391...`): a private copy
`serial/quiet-base.raw` (`f5c4a822149a232683d8220094ca977930f7f726211075e2760b65618029de2a`)
removed `systemd-networkd-wait-online.service` and enabled
`serial-getty@ttyS0.service` so the no-NIC e-series could reach multi-user/login
and become idle (recorded in `archive/02-serial-artifacts/quiet-base-prep.txt`).
The candidate was invoked directly by path with production-default seccomp;
no `--seccomp false/log/errno` or other isolation-weakening flags were used.

## 2. Experiment details and evidence

Raw results JSON: `/tmp/opencode/qual-1246-l1b/archive/02-serial-artifacts/out/results.json`
(sha256 `dd7d2f21...`); captures under
`archive/02-serial-artifacts/out/e*/`:

- **E1 (`e1_pty`)**: PTY slave open and output gate; serial-manager and thread
  set captured after open; no seccomp denial events.
- **E2 (`e2_fd_leak`)**: 10 reboot cycles; each cycle asserted old socket EOF,
  new connection boot banner, stable fd count 101, serial-manager alive, and no
  SIGSYS in CH log.
- **E3 (`e3_file`, `e3_socket_late`)**: file backend produced complete boot
  output and login prompt, then quiet; socket-late backend was connected after
  boot output had accumulated and received banner plus 12,444 B (1,281
  arrivals) but no login prompt after a 60 s poll. The residual is recorded as
  an open serial limitation/residual, not claimed fixed.
- **E4 (`e4_thread_death`)**: 15 s probe plus RST; serial-manager thread
  remained alive; CH log only recorded `Failed to read serial socket input:
  Connection reset by peer (os error 104)`; guest exit via power-button after
  1.656 s and API transitioned 200 @0.151 s, 200 @0.652 s, 500 @1.156 s.
- **E5 (`e5a_firstboot_power`, `e5b_reboot_power`, `e5c_sigterm`)**:
  first-boot and reboot-then-power-button exits both ~29.68 s rc=0 with
  `systemd-logind` cascade marker; SIGTERM exit 0.02 s rc=0; no SIGSYS.
- **E6 (`e6_thread_seccomp`)**: fresh default-seccomp boot; thread comm names
  `cloud-hyperviso`, `http-server`, `kvm-nx-lpage-re`, `serial-manager`,
  `vcpu0`, `vcpu1`, `vmm`, `vmm_signal_hand`; seccomp mode 2 with filters 1–2;
  serial-manager filters 2; no SIGSYS.

Two earlier serial harness attempts are preserved under
`archive/02-serial-artifacts/02-serial-attempt1-harness-aborted/` (attempt 1
sent HTTP body `{}` to action endpoints that require an absent body, invalidating
E2/E4/E5 exit paths; operator-stopped) and
`archive/02-serial-artifacts/02-serial-attempt2-harness-error/` (attempt 2 hit a
Python `TypeError` from `Experiment.spawn(wait_api=True)` shadowing a helper).
Both were harness-only bugs; neither produced a product failure result and both
were superseded by the completed run above.

## 3. Pin safety and host cleanliness

- Candidate identities verified before and after (`987a2323...`,
  `474a0805...`); host pin `/usr/local/bin/cloud-hypervisor` remained v53.0
  sha256 `448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc`.
- Host guard before/after differed only in `captured_utc`; no isolated
  processes or mounts remained; worktree clean; `leg_rc=0`.
- The serial leg did not disturb host lab VMs or host CHV services.

## 4. Non-claims

The serial leg exercises raw candidate VMM serial behavior only; it does not
claim a full-stack console fix, does not claim the E3 socket-late residual is
closed, and does not make migration or security claims. Archival links:
`logs/02-serial.log`, `logs/02-serial-meta.txt`, and
`archive/02-serial-artifacts/`.
