# D6-(b) Leg 05 — M4.2 / M4.4 / M4.5 smoke re-qualification on patched Cloud Hypervisor v54.2

> Campaign: [#448](https://github.com/kubedoio/chv/issues/448) (D6, option (b)) · [Campaign index](README.md)
> Date: 2026-12-29 (M4.2 16:31–16:43 UTC; M4.4 attempts 16:56–17:09 UTC)
> Host: `dev`, kernel `6.8.0-155-generic`, Ubuntu 24.04.5, `/dev/kvm`
> Candidate: patched v54.2 `cloud-hypervisor` `987a2323...`; stack from clean `ffc0af7500458be21794724a5811161d3574c986`

## Verdict

**FAIL / STOP.** M4.2 Leg A (static packaging contract) passed; M4.2 Leg B
(packaged-default boot) **failed** on default mTLS/port configuration. M4.4
attempt 1 hit harness tap-discovery drift; M4.4 attempt 2 **failed on a genuine
current-main `chv-nwd` product defect** (multiqueue TAP not detached). M4.5
storage was **not run** after the STOP. The pin does not move.

## 1. Provenance and pin safety

- Candidate and stack digests are recorded in `/tmp/opencode/qual-1246-l1b/logs/*-meta.txt`
  and each leg log; candidate/stack binaries matched README digests before and
  after every run. Host pin stayed v53.0 `448af3d4...`; host guard before/after
  differed only by `captured_utc`, apart from the externally mutated/restored
  host `/var/lib/chv/nwd` disclosed below.
- M4.2 packages were built from clean `ffc0af75` in scratch `m42-src`:
  tarball `52ae5917...`, controlplane deb `c07bf4d3...`, monitor-agent deb
  `59b78927...`, node deb `9f996915...`, chvctl deb `b6a56ac2...`
  (`logs/m42-artifacts.sha256`; archived).
- M4.4 qualification scripts were scratch copies bind-mounted
  namespace-locally; committed scripts unchanged. Scratch M4.4 sha256
  `a5c76717ae0ee41934318ee1097216e4982ae6d3cce8efbea6ce4a0817a78c12`
  (committed `e6b2dffa...`) adds `--yes` for current-main `chvctl` confirmation
  plus the disclosed `tap_of()` fallback.

## 2. M4.2 clean-install smoke — Leg A PASS, Leg B FAIL

### 2.1 Attempts and harness/base accommodations (all preserved)

1. Attempt 1 (`archive/03-m42-attempt1-debootstrap-nonet/`): aborted at
   `debootstrap` because the isolated launch netns had only loopback and could
   not fetch noble/Release; no packages installed, no product result.
2. Attempt 2 (`archive/03-m42-attempt2-nspawn-run-hidden/`): aborted before
   `dpkg` because `systemd-nspawn` could not reach the host system bus when the
   isolated mount namespace hid `/run` (`/run/dbus/system_bus_socket`,
   `/run/systemd`).
3. Attempt 3 (`archive/03-m42-attempt3-missing-node-deps/`): direct run
   aborted at `dpkg -i` because the minimal noble base lacked `chv-node`'s
   declared runtime dependencies (`dnsmasq-base`, `genisoimage`, `qemu-utils`).
4. Final direct run: ran on host with private root
   `/var/lib/chv-qual-l1b-m42` and cached noble base tarball preseeded with
   those three declared dependencies (base sha256 `8f1b6f0e...`), host guards
   before/after, `CHV_QUAL_ROOT=/var/lib/chv-qual-l1b-m42`, command
   `clean-install.sh --packages ... --expect-version ffc0af75 --keep-root`.

### 2.2 Final M4.2 result

Direct log `logs/03-m42-clean-install-direct.log` (`leg_rc=1`; totals **46
PASS / 2 WARN / 2 FAIL**):

- **Leg A (static packaging contract): PASS**, `errors=0 warnings=0`.
  Packages installed cleanly via `dpkg -i`; users/groups/home/shell, state/log
  dirs including Core 0700 agent runtime, cache/storage dirs, units/hardening,
  tmpfiles, encryption key/env, all five binaries, conffiles, 116 migrations,
  and expected `0.4.0 (commit ffc0af75, build 2026-12-29, channel stable)`
  versions all passed.
- **Leg B (packaged-default boot): FAIL**, `errors=2 warnings=2`. Units failed
  to start:
  - `chv-controlplane`: `Error: Internal("mTLS required: set client_ca_path
    for client certificate verification, or CHV_ALLOW_INSECURE=1 for dev")`;
  - `chv-stord`: `failed to bind metrics listener on 127.0.0.1:9101: Address
    already in use (os error 98)`;
  - `chv-nwd`: `failed to bind metrics listener on 127.0.0.1:9102: Address
    already in use (os error 98)`;
  - `chv-agent`: `FATAL: console server cannot bind bind=127.0.0.1:8444
    error=io error on 127.0.0.1:8444: Address already in use (os error 98)`.
  Direct-log failures: `control plane failed without the expected typed
  CA-certificate validation` and `chv-agent leg unexpected: state=activating;
  run-dir checks: CHECK /run/chv/agent MISSING;...`; WARN findings `#323/#324`
  for stord/nwd inactive. No `CHV_ALLOW_INSECURE` or tokens were enabled and no
  packaged config was weakened. Failed root state, logs, packages, and
  `nspawn-results.txt` are preserved at
  `archive/03-m42-legb-default-tls-blocker/root-state/`; the private root
  `/var/lib/chv-qual-l1b-m42` was removed after preservation.

## 3. M4.4 network smoke — attempt 1 harness drift, attempt 2 product defect

### 3.1 Attempt 1 (preserved harness drift, not product failure)

`archive/06-m44-network-attempt1-tap-parsing/`: v54.2
`cloud-hypervisor.stderr.log` lacked the `Tap tap-...` line expected by
`tap_of()`, so tap names came back empty and produced false failures. Product
network path passed (observed taps `tap-df50deed`, `tap-c91fadbb`,
`tap-76dc46fd`). Attempt 1 counts 105 PASS / 4 FAIL / 1 FATAL / 2 WARN
(`errors=2 warnings=2` scenario). Scratch-only `tap_of()` fallback to nwd/agent
`attached VM NIC` log lines is archived at
`archive/06-m44-network-attempt1-tap-parsing/tap_of-accommodation.diff`.

### 3.2 Attempt 2 — genuine product defect, qualification FAILED

`archive/06-m44-network-attempt2-tap-detach-defect/` (see its `README.md`):
started `2026-12-29T17:05:59Z`, finished `17:09:51Z`, `leg_rc=1`, **108 PASS /
3 FAIL / 1 WARN / 1 FATAL** (scenario `errors=1 warnings=1`).

Deploy passed (`errors=0 warnings=0`); positive propagation legs passed for
VM1 `qual-net-1` (2 vCPU, IP 10.200.0.185, multiqueue tap `tap-3b7109fa`),
VM2/VM3 (1 vCPU, plain taps `tap-8507129f`/`tap-b42f8226`), nwd SIGKILL
recovery, stop/start tap reuse, network firewall policy update, second operator
network `m44x` (bridge `br-f8e474f5bf7e`), and VM/network deletion teardown.

Failing assertion:

```text
[QUAL][FAIL] FORBIDDEN: scenario taps remain 30s after vm deletes: tap-3b7109fa
```

Agent log (`artifacts/chv-qual-failed-chv-qual-pVRh3S/logs/agent.log:69`):

```text
WARN chv_agent_runtime_ch::core_runtime: delete cleanup: detach_nic failed, continuing
  vm_id="03eb5d38e70e76cbdf68f09b0a587274" ...
  error=network unavailable: nwd — detach_vm_nic failed: network unavailable: ip — ip tuntap del dev tap-3b7109fa mode tap failed: ioctl(TUNSETIFF): Invalid argument
```

Root cause confirmed in source and isolated netns:

- `m4.4-network.sh` creates VM1 with `--cpu 2`; `derive_boot_vcpu_queues()` /
  `net_queues_require_multi_queue()` (`crates/chv-agent-runtime-ch/src/process.rs:5943-6005`)
  derives `net.num_queues=4` → `queue_pairs=2` → multiqueue tap required;
  `tap_create_args()` (`crates/chv-nwd-core/src/executor.rs:1216-1229`) uses
  `ip tuntap add ... multi_queue`.
- `detach_vm_nic()` (`crates/chv-nwd-core/src/executor.rs:2626-2663`, delete
  at line 2639) calls `ip tuntap del dev <tap> mode tap` without `multi_queue`;
  Linux returns `EINVAL` for deleting an `IFF_MULTI_QUEUE` tap without that
  flag. Agent treats delete-time NIC detach as best-effort (`continuing`), so VM
  delete succeeds but the tap leaks until scenario last-detach/teardown removes
  it. VM2/VM3 plain taps detached normally (agent log lines 75/79).
- Isolated netns proof (`isolated-netns-multiqueue-tap-proof.txt`):
  `plain_delete_of_multiqueue_rc=1 multiqueue_delete_of_multiqueue_rc=0
  plain_tap_delete_rc=0`.
- Teardown later reported `teardown: deleting nwd link tap-3b7109fa` and
  `no new host links remain`; no CH processes or network namespaces remained.
  The failed scenario test dir was preserved for post-mortem and archived.

No product code was patched, no assertion was masked, and no seccomp or launch
guard was weakened.

## 4. M4.5 storage smoke — NOT RUN (STOP)

M4.5 storage smoke was not executed because the campaign stopped after the
M4.4 product defect. No M4.5 pass/fail result or claim exists.

## 5. External host mutation/restoration and host cleanliness

Other concurrent host sessions were active. Host `/var/lib/chv/nwd` was
removed externally during M4.4 attempt 1 (16:56:54Z) and again during attempt 2
(17:05:57Z, after restoration at 17:05:34Z), unrelated to this isolated
namespace run. It was restored both times from the verified pre-existing
backup `/tmp/opencode/qual-1253-snap-mig/system-backup-20261227T153928Z/var-lib-chv-nwd/`;
post-restore guards matched pre-attempt guards apart from `captured_utc`.
Host services/lab PIDs remained intact and host pin stayed v53.0. Final guard
(17:18:08Z) confirmed `/var/lib/chv/nwd` present, services/lab PIDs intact, no
qualification residue; it also shows unrelated loopback listeners from another
`chv_controlplan` PID 2104074, disclosed as concurrent host activity.

## Artifacts

`logs/03-m42-clean-install*.log`, `logs/06-m44-network*.log`,
`logs/m42-artifacts.sha256`, `logs/m42-*-build.log`,
`archive/03-m42-*`, `archive/06-m44-network-attempt1-tap-parsing/`,
`archive/06-m44-network-attempt2-tap-detach-defect/`, and host guards.
