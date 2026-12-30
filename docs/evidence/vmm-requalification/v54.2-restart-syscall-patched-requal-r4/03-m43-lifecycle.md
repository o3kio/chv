# D6-(b) Leg 03 — M4.3 lifecycle & recovery re-qualification on patched Cloud Hypervisor v54.2 (r4)

> Campaign: [#448](https://github.com/kubedoio/chv/issues/448) (D6, option (b)) · [Campaign index](README.md)
> Date: 2026-12-30 (08:45:54–08:49:44 UTC)
> Host: `dev`, kernel `6.8.0-155-generic`, Ubuntu 24.04.5, `/dev/kvm`
> Candidate: patched v54.2 `cloud-hypervisor` sha256 `987a2323621bdde5c13db1e53a5f69796d862eb0d44530713aca890e91af7f02`; stack built from clean fixed baseline `a806cf8b085022e7529bc6cf26ab5ebf81b99ec8`

## Verdict

**PASS** (`leg_rc=0`): **131 PASS / 0 FAIL / 1 WARN**, deploy
`errors=0 warnings=0`, scenario `errors=0 warnings=1`, teardown
`errors=0 warnings=0`. The sole warning is a documented, expected
non-failure:

- Leg F: `BFF list still renders the VM after delete — documented M2.5
  deferred-scope retention (authority-side delete only; vm dir + volume also
  retained)` (documented deferred scope, not introduced by this campaign).

Unlike r2, Leg D measured guest `cputime` advancing from 15 s to 16 s during
the management-plane outage, so no idle-cputime warning occurred in r4.

## 1. Provenance and pin-safety proof

- Stack binaries built from clean fixed baseline `a806cf8b` (README digests;
  all report `0.4.0 (commit a806cf8b, build 2026-12-30, channel stable)`,
  `chvctl` reports `0.4.0`).
- Namespace pre-run identity showed candidate `cloud-hypervisor v54.2.0`
  (`987a2323...`), `ch-remote v54.2.0` (`474a0805...`), stack `chv-stord`
  `323b1e89...`, `CANDIDATE_SHA` `2e72296c...`, firmware `dc2fc8f0...`, and
  guest image `b1c9e511...`.
- Execution command (private mount+net+pid namespace):

  ```bash
  unshare --mount --propagation private --net --pid --fork --mount-proc \
    /tmp/opencode/qual-1246-wave11-r4/launch.sh \
    bash /tmp/opencode/qual-1246-wave11-r4/m43-inner.sh
  ```

  Inner script sha256 `69353ae8...`; wrapper `run-leg.sh` `c8a4e9ba...`;
  launch `launch.sh` `b24e40a4...`. It ran
  `./deploy.sh --binary-dir /var/lib/chv-qual/bin --exec
  ./m4.3-lifecycle.sh` with private `/run`, `/var/lib/chv`,
  `/var/lib/chv-qual`, read-only images, and candidate bind-mounted
  namespace-locally.
- Host pin remained v53.0 `448af3d4...` before/after; host guard before/after
  normalized diff showed only transient concurrent `cargo`/`cargo check`
  processes from `/tmp/opencode/w11-1348-console-relay` (present before,
  absent after), not qualification residue; `namespace_processes_remaining=0`,
  `isolated_mounts_referenced=0`, worktree status 0.

## 2. Harness accommodation (`--yes` scratch overlay; committed script unchanged)

Current-main `chvctl` requires `--yes` for destructive verbs in noninteractive
use. The committed `scripts/integration/qual/m4.3-lifecycle.sh` calls
`qual_chvctl vm delete` without `--yes`. For r4, the same scratch-only overlay
as r2 was used at `build/qual-scripts-l1b/m4.3-lifecycle.sh` (sha256
`41e91627c97e78b97f4e6fdf9bbbaf22e12078e752e67a971d52c7b6430d6d15`;
committed sha256
`b1a728df78a0ae17e82a6d20d7243148433ed2015bec3ab7ee169e6d8d84efb1`) and
bind-mounted namespace-locally over the worktree script path so
`SCRIPT_DIR`/`REPO_ROOT` remained the real worktree. The committed script was
unchanged; no repo edit occurred during the leg. No failed attempt was
required in r4.

## 3. Matrix and results (131 PASS / 0 FAIL / 1 WARN)

Deploy verification (real mTLS, core-managed authority, dedicated encryption
key/signing secret, one-time bootstrap token, `CHV_ALLOW_INSECURE` not set,
admin login over BFF, network `default`, image `ubuntu-noble`, node
`TenantReady`/healthy) passed with `errors=0 warnings=0`.

| Leg | Scope | Result |
|---|---|---|
| A | create → start → boot evidence → reboot → stop → start | PASS: VM `qual-vm-1` `4b416b63253a1c23abb25654d27ac9c5` (2 vCPU, 1 GiB), kernel banner + `systemd-logind` gates; initial CH PID 1923 survived guest reboot; explicit stop reaped PID 1923; second start spawned fresh CH PID 2404; three boot gates passed; VM identity/pinning/state stable |
| B | agent SIGKILL while Running | PASS: CH PID 2404 survived and stayed alive; agent gRPC socket up after restart and agent re-adopted the same CH; operation history unchanged (`ops=5 events=15 tasks_sha=669249bd5ae94339`) |
| C | control-plane restart while Running | PASS: same CH PID 2404 across CP restart; BFF responsive; state/history unchanged (`ops=5 events=15`) |
| D | management-plane outage 60 s | PASS: API refused connections for the full 60 s window; same CH PID 2404; BFF recovered; 56 queued reports → 0 in 4 s; guest cputime advanced 15 s → 16 s; history unchanged |
| E | full stack restart / cold reconcile | PASS: CH PID 2404 orphaned but alive after full stack stop; controlplane/stord/nwd/agent all restarted; cold reconcile re-adopted PID 2404; node healthy; history unchanged (`ops=5 events=15`) |
| F | stop → delete | PASS (WARN M2.5 BFF retention): explicit stop reaped adopted CH PID 2404; VM delete accepted; no CH process remains; authority-side delete only; documented deferred retention of VM dir/volume and BFF row (`ops=6 events=18 tasks_sha=6262fda3b3981e26`) |

Teardown verified no cloud-hypervisor processes, no new nwd journal entries,
no new host links, no new CHV network namespaces, no new nft tables, no
nwd-spawned dnsmasq; test dir removed. Teardown PID overrides in r4 were
CP=4274, STORD=4383, NWD=4420, AGENT=4499.

## 4. Known interactions, scope limits, and non-claims

- The Leg F BFF-retention warning is recorded truthfully; it is not an error
  and is not hidden or patched.
- M4.3 covers full-stack lifecycle/recovery on the patched candidate VMM with
  the fixed-baseline stack; it does not cover M4.4 networking, M4.5 storage,
  migration TLS, or security regression.
- No production scripts/configs were changed; no default TLS or token policy
  was weakened.
- No claim of full L1 qualification, pin move, full-stack TLS qualification,
  advisory closure, or #1246 closure.

## Artifacts

`logs/04-m43-lifecycle.log` (sha256 `8d12ee94...`),
`logs/04-m43-lifecycle-meta.txt` (sha256 `e7f76a8c...`),
`archive/04-m43-lifecycle-artifacts/` (log, meta, host guards,
`m4.3-artifacts/console-*.log`), and host guards under `archive/`. The r4
archive does not contain a separate `archive/qual-script-overlays/` directory;
the executed overlay hash is recorded here.
