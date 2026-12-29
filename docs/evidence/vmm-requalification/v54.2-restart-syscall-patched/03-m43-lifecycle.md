# D6-(b) Leg 03 — M4.3 lifecycle & recovery re-qualification on patched Cloud Hypervisor v54.2

> Campaign: [#448](https://github.com/kubedoio/chv/issues/448) (D6, option (b)) · [Campaign index](README.md)
> Date: 2026-12-29 (16:49:17–16:53:15 UTC)
> Host: `dev`, kernel `6.8.0-155-generic`, Ubuntu 24.04.5, `/dev/kvm`
> Candidate: patched v54.2 `cloud-hypervisor` sha256 `987a2323621bdde5c13db1e53a5f69796d862eb0d44530713aca890e91af7f02`; stack from clean `ffc0af7500458be21794724a5811161d3574c986`

## Verdict

**PASS** (`leg_rc=0`): **130 PASS / 0 FAIL / 2 WARN**, `errors=0`.
Both warnings are documented, expected non-failures:

1. Leg D: `[QUAL][WARN] Leg D: guest cputime did not advance (18 → 18) — idle guest?`
   (No cputime advance measured on the idle guest during the 60 s outage window;
   connectivity/API/state assertions all passed.)
2. Leg F: `[QUAL][WARN] BFF list still renders the VM after delete — documented
   M2.5 deferred-scope retention (authority-side delete only; vm dir + volume
   also retained)` (documented deferred scope, not introduced by this campaign).

Because the campaign stopped at M4.4, this leg remains valid evidence for
M4.3 only; it does not rescue the failed campaign.

## 1. Provenance and pin-safety proof

- Stack binaries built from clean `ffc0af75` (same digests as README; all
  report `0.4.0 (commit ffc0af75, build 2026-12-29, channel stable)`,
  `chvctl` reports `0.4.0`).
- Namespace pre-run identity showed candidate `cloud-hypervisor v54.2.0`
  (`987a2323...`), `ch-remote v54.2.0` (`474a0805...`), firmware
  `dc2fc8f0...`, and guest image `b1c9e511...`.
- Execution command (inside private mount+net+pid namespace):
  `unshare --mount --propagation private --net --pid --fork --mount-proc
  /tmp/opencode/qual-1246-l1b/launch.sh bash /tmp/opencode/qual-1246-l1b/m43-inner.sh`,
  which ran `./deploy.sh --binary-dir /var/lib/chv-qual/bin --exec ./m4.3-lifecycle.sh`
  with private `/run`, `/var/lib/chv`, `/var/lib/chv-qual`, read-only images,
  and candidate bind-mounted namespace-locally.
- Host pin remained v53.0 `448af3d4...` before/after; host guard before/after
  differed only in `captured_utc`; `namespace_processes_remaining=0`,
  `isolated_mounts_referenced=0`, worktree status 0.

## 2. Harness accommodation (`--yes` scratch overlay; committed script unchanged)

Current-main `chvctl` requires `--yes` for destructive verbs in noninteractive
use. The committed `scripts/integration/qual/m4.3-lifecycle.sh` calls
`qual_chvctl vm delete` without `--yes`.

- **Attempt 1** (`archive/04-m43-lifecycle-attempt1-cli-confirmation/`):
  failed at Leg F `vm delete` locally before any HTTP request (`refusing to
  delete VM '<id>': confirmation requires a TTY; pass --yes to confirm
  non-interactively`); all other assertions passed. The raw log has **128
  PASS / 3 FAIL / 2 WARN** (`31` deploy PASS + `91` scenario PASS + `6`
  teardown PASS; `122` PASS before teardown); the scenario reported
  `errors=1 warnings=2` (warnings: idle-cputime 17→17 and documented BFF-list
  retention, the latter observed because delete never ran), plus wrapper
  `[QUAL][FAIL] scenario exited non-zero (1)` and teardown
  `[QUAL][FAIL] teardown: test dir preserved for post-mortem` lines. The
  preserved derived summary `archive/04-m43-lifecycle-attempt1-cli-confirmation/README.txt`
  was corrected from its earlier stale `118 PASS / 1 error` count to these raw
  totals during review; the raw log was not modified. Harness drift, not a
  product/VMM failure; host pin unchanged.
- **Attempt 2** (`archive/04-m43-lifecycle-attempt2-migrations-path/`):
  aborted before daemon start because running the scratch script outside the
  repo resolved `REPO_ROOT` to `/tmp` (`migrations dir not found:
  /tmp/cmd/chv-controlplane/migrations`). No product side effects.
- **Attempt 3 (final, passing):** a scratch copy with only `--yes` added
  (sha256 `41e91627c97e78b97f4e6fdf9bbbaf22e12078e752e67a971d52c7b6430d6d15`;
  diff archived at `archive/04-m43-lifecycle-attempt1-cli-confirmation/qual-scripts--yes.diff`)
  was bind-mounted namespace-locally over the worktree script path so
  `SCRIPT_DIR`/`REPO_ROOT` remained the real worktree. The committed worktree
  script was unchanged (`b1a728df78a0ae17e82a6d20d7243148433ed2015bec3ab7ee169e6d8d84efb1`
  baseline; no repo edit during leg).

## 3. Matrix and results (130 PASS / 0 FAIL / 2 WARN; deploy errors=0)

Deploy verification (real mTLS, core-managed authority, dedicated encryption
key/signing secret, one-time bootstrap token, `CHV_ALLOW_INSECURE` not set,
admin login over BFF, network `default`, image `ubuntu-noble`, node
`TenantReady`/healthy) passed with `errors=0 warnings=0`.

| Leg | Scope | Result |
|---|---|---|
| A | create → start → boot evidence → reboot → stop → start | PASS: VM `qual-vm-1` `0f0ac230...` spec honored (2 vCPU, 1 GiB), kernel banner + `systemd-logind` gates, guest-level reboot same CH PID, explicit stop reaped PID, fresh CH PID on restart, state stable |
| B | agent SIGKILL while Running | PASS: CH survived (PID 2425) and stayed alive 5 s; agent socket up and re-adopted same CH; operation history unchanged |
| C | control-plane restart while Running | PASS: CH unaffected; BFF responsive; same CH PID; state/history unchanged |
| D | management-plane outage 60 s | PASS (WARN idle cputime 18→18): API refused connections full window; CH survived; BFF recovered; 56 queued reports → 0 in 4 s; state unchanged |
| E | full stack restart / cold reconcile | PASS: CH orphaned but alive; all four daemons restarted; cold reconcile re-adopted same CH PID; node healthy; history unchanged |
| F | stop → delete | PASS (WARN deferred BFF retention): explicit stop reaped adopted CH PID; VM delete accepted; no CH remains; authority-side delete only; documented M2.5 retention |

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

## Artifacts

`logs/04-m43-lifecycle.log`, `logs/04-m43-lifecycle-meta.txt`,
`archive/04-m43-lifecycle-artifacts/` (log, artifacts, host guards),
`archive/04-m43-lifecycle-attempt1-cli-confirmation/` and
`archive/04-m43-lifecycle-attempt2-migrations-path/`.
