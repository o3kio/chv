# D6-(b) Leg 03 — M4.3 lifecycle & recovery re-qualification on patched Cloud Hypervisor v54.2 (r2)

> Campaign: [#448](https://github.com/kubedoio/chv/issues/448) (D6, option (b)) · [Campaign index](README.md)
> Date: 2026-12-29 (19:35:18–19:38:47 UTC)
> Host: `dev`, kernel `6.8.0-155-generic`, Ubuntu 24.04.5, `/dev/kvm`
> Candidate: patched v54.2 `cloud-hypervisor` sha256 `987a2323621bdde5c13db1e53a5f69796d862eb0d44530713aca890e91af7f02`; stack built from clean baseline `59c4cd754003fd25b2c86e135587504847b32352`

## Verdict

**PASS** (`leg_rc=0`): **130 PASS / 0 FAIL / 2 WARN**, deploy
`errors=0 warnings=0`, scenario `errors=0 warnings=2`, teardown
`errors=0 warnings=0`. Both warnings are documented, expected non-failures:

1. Leg D: `Leg D: guest cputime did not advance (12 → 12) — idle guest?`
   (no cputime advance measured on the idle guest during the 60 s outage
   window; connectivity/API/state assertions all passed).
2. Leg F: `BFF list still renders the VM after delete — documented M2.5
   deferred-scope retention (authority-side delete only; vm dir + volume also
   retained)` (documented deferred scope, not introduced by this campaign).

This leg provides valid evidence for M4.3 only; it does not override the M4.2
Leg B campaign blocker and does not imply a full campaign pass.

## 1. Provenance and pin-safety proof

- Stack binaries built from clean baseline `59c4cd75` (README digests; all
  report `0.4.0 (commit 59c4cd75, build 2026-12-29, channel stable)`,
  `chvctl` reports `0.4.0`).
- Namespace pre-run identity showed candidate `cloud-hypervisor v54.2.0`
  (`987a2323...`), `ch-remote v54.2.0` (`474a0805...`), stack `chv-stord`
  `71080a96...`, `CANDIDATE_SHA` `55a4659c...`, firmware `dc2fc8f0...`, and
  guest image `b1c9e511...`.
- Execution command (private mount+net+pid namespace):

  ```bash
  unshare --mount --propagation private --net --pid --fork --mount-proc \
    /tmp/opencode/qual-1246-l1b-r2/launch.sh \
    bash /tmp/opencode/qual-1246-l1b-r2/m43-inner.sh
  ```

  Inner script sha256 `8dcb2faa...`; wrapper `92d6a092...`; launch
  `a66ea60c...`. It ran `./deploy.sh --binary-dir /var/lib/chv-qual/bin
  --exec ./m4.3-lifecycle.sh` with private `/run`, `/var/lib/chv`,
  `/var/lib/chv-qual`, read-only images, and candidate bind-mounted
  namespace-locally.
- Host pin remained v53.0 `448af3d4...` before/after; host guard before/after
  differed only in `captured_utc`; `namespace_processes_remaining=0`,
  `isolated_mounts_referenced=0`, worktree status 0.

## 2. Harness accommodation (`--yes` scratch overlay; committed script unchanged)

Current-main `chvctl` requires `--yes` for destructive verbs in noninteractive
use. The committed `scripts/integration/qual/m4.3-lifecycle.sh` calls
`qual_chvctl vm delete` without `--yes`. For r2, the same scratch-only
overlay as the earlier run was prepared at
`build/qual-scripts-l1b/m4.3-lifecycle.sh` (sha256
`41e91627c97e78b97f4e6fdf9bbbaf22e12078e752e67a971d52c7b6430d6d15`;
committed sha256
`b1a728df78a0ae17e82a6d20d7243148433ed2015bec3ab7ee169e6d8d84efb1`,
diff archived at `archive/qual-script-overlays/m4.3-lifecycle.sh.diff`) and
bind-mounted namespace-locally over the worktree script path so
`SCRIPT_DIR`/`REPO_ROOT` remained the real worktree. The committed script was
unchanged; no repo edit occurred during the leg. No failed attempt was
required in r2.

## 3. Matrix and results (130 PASS / 0 FAIL / 2 WARN)

Deploy verification (real mTLS, core-managed authority, dedicated encryption
key/signing secret, one-time bootstrap token, `CHV_ALLOW_INSECURE` not set,
admin login over BFF, network `default`, image `ubuntu-noble`, node
`TenantReady`/healthy) passed with `errors=0 warnings=0`.

| Leg | Scope | Result |
|---|---|---|
| A | create → start → boot evidence → reboot → stop → start | PASS: VM `qual-vm-1` `0f6d6fdac69d9435eab2d54b6d6a62bd` (2 vCPU, 1 GiB), kernel banner + `systemd-logind` gates; initial CH PID 1913 survived guest reboot; explicit stop reaped PID 1913; second start spawned fresh CH PID 2370; three boot gates passed; VM identity/pinning/state stable |
| B | agent SIGKILL while Running | PASS: CH PID 2370 survived and stayed alive 5 s; agent gRPC socket up after restart and agent re-adopted the same CH; operation history unchanged (`ops=5 events=15`) |
| C | control-plane restart while Running | PASS: same CH PID 2370 across CP restart; BFF responsive; state/history unchanged (`ops=5 events=15`) |
| D | management-plane outage 60 s | PASS (WARN idle cputime 12→12): API refused connections for the full 60 s window; same CH PID 2370; BFF recovered; 56 queued reports → 0 in 4 s; history unchanged (`ops=5 events=15`) |
| E | full stack restart / cold reconcile | PASS: CH PID 2370 orphaned but alive after full stack stop; controlplane/stord/nwd/agent all restarted; cold reconcile re-adopted PID 2370; node healthy; history unchanged (`ops=5 events=15`) |
| F | stop → delete | PASS (WARN M2.5 BFF retention): explicit stop reaped adopted CH PID 2370; VM delete accepted; no CH process remains; authority-side delete only; documented deferred retention of VM dir/volume and BFF row |

Teardown verified no cloud-hypervisor processes, no new nwd journal entries,
no new host links, no new CHV network namespaces, no new nft tables, no
nwd-spawned dnsmasq; test dir removed.

## 4. Known interactions, scope limits, and non-claims

- The Leg D idle-cputime warning and Leg F BFF-retention warning are recorded
  truthfully; neither is an error and neither is hidden or patched.
- M4.3 covers full-stack lifecycle/recovery on the patched candidate VMM with
  the clean-baseline stack; it does not cover M4.4 networking, M4.5 storage, or
  security regression.
- No production scripts/configs were changed; no default TLS or token policy
  was weakened.
- No claim of full campaign pass, pin move, L1c/TLS qualification, advisory
  closure, or #1246 closure.

## Artifacts

`logs/04-m43-lifecycle.log` (sha256 `8f57f57d...`),
`logs/04-m43-lifecycle-meta.txt` (sha256 `4bdbe56f...`),
`archive/04-m43-lifecycle-artifacts/` (log, meta, host guards,
`m4.3-artifacts/console-*.log`), and
`archive/qual-script-overlays/m4.3-lifecycle.sh.diff`.
