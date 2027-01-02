# rc.23 Stage C day-2 status check — v0.4.0-rc.23

- **Record type:** **NON-QUALIFYING read-only host observation.** This is not
  day-2 pass evidence, not a completed Stage C day, and not a Stage C
  completion. It does not qualify, approve, enable, or close anything.
- **Observed (UTC):** `2027-01-02T10:19:51Z` (fresh snapshot; earlier same-day
  snapshot at `2027-01-02T10:19:12Z` matched).
- **Host:** qualification/test instance `dev`
  (`dev.cos1.cluster.local`, `10.1.199.188`), Ubuntu 24.04.5 LTS, kernel
  `6.8.0-155-generic`, nested KVM (`systemd-detect-virt` = `kvm`;
  `/dev/kvm` character device `10:232`).
- **Candidate baseline:** `v0.4.0-rc.23`, tag commit
  `e057da25953f80c39783d9d1cd93594e56cc7300` (`e057da25`), Stage C window
  opened at `2026-12-18T15:00:19Z` as recorded in
  [clean-install-day1.md](clean-install-day1.md).
- **Scope:** read-only, local, unauthenticated inspection only. Commands used:
  `date -u`, `hostname -f`, `uname -r`, `systemd-detect-virt`, `stat`/`ls -l`
  on `/dev/kvm` and binaries, `--version` on the five CHV binaries,
  `chvctl version`, `dpkg-query`, `systemctl show`, `curl` to
  `http(s)://127.0.0.1:{8080,443}/health`, `cloud-hypervisor --version`,
  `journalctl -n`, and `sqlite3` with URI `mode=ro` against
  `/var/lib/chv/controlplane.db`. No service restart/stop, no database writes,
  no authenticated CHV API calls, no VM operations, no package/install changes,
  and no lab/KVM runs were performed.

## Day-1 recorded baseline vs current observation

| Check | Day-1 recorded rc.23 baseline | Current observation (`2027-01-02T10:19:51Z`) |
|---|---|---|
| `chv-controlplane` | `0.4.0 (commit e057da25, build 2026-12-17, channel stable)` | `0.4.0 (commit 16edcdb4, build 2026-12-22, channel stable)`; mtime `2026-12-22 13:15:25 UTC` |
| `chv-agent` | `0.4.0 (commit e057da25, build 2026-12-17, channel stable)` | `0.4.0 (commit 16edcdb4, build 2026-12-22, channel stable)`; mtime `2026-12-22 13:15:30 UTC` |
| `chv-stord` | `0.4.0 (commit e057da25, build 2026-12-17, channel stable)` | `0.4.0 (commit e057da25, build 2026-12-17, channel stable)`; mtime `2026-12-18 15:00:33 UTC` (unchanged) |
| `chv-nwd` | `0.4.0 (commit e057da25, build 2026-12-17, channel stable)` | `0.4.0 (commit e057da25, build 2026-12-17, channel stable)`; mtime `2026-12-18 15:00:33 UTC` (unchanged) |
| `chvctl` | `chvctl 0.4.0 (commit e057da25, build 2026-12-17, channel stable)` | binary `chvctl 0.4.0` (`chvctl version`: client `commit e057da25, build 2026-12-17, channel stable`); server reports `commit 16edcdb4, build 2026-12-22, api schema v1`; mtime `2026-12-18 15:00:33 UTC` |
| `chvctl` package metadata | Installed from rc.23 tarball; reported rc.23 commit | `dpkg-query` still lists stale package entry `chvctl 0.4.0~rc.18`; the on-disk binary reports `e057da25`, not rc.18 |
| Database migrations | `_sqlx_migrations` count `100`, max version `100` (latest `node agent credentials`) | count `104`, min `1`, max `104` (latest `vm observed power state`); versions `101`–`104` applied `2026-12-22` |
| Services | `chv-controlplane`, `chv-agent`, `chv-stord`, `chv-nwd`, `nginx` all `active`/`running`, `NRestarts=0` | All five `active`/`running`, `NRestarts=0`; CHV `ExecMainStartTimestamp` `2026-12-27 16:12:56/57 UTC`, `nginx` `2026-12-25 06:28:57 UTC` (later than day-1 start) |
| BFF health | `GET /health` HTTP `200` on `:8080` and `:443` | HTTP `200` on `:8080` and `:443` |
| Cloud Hypervisor | `v53.0` | `v53.0` |
| Database facts | Not part of day-1 artifact table (day 1 used authenticated CLI/API) | Read-only `controlplane.db`: `vms=3`, `operations=15`, `live_vms=1`, `nodes=1` |

The drifted controlplane/agent binaries identify commit
`16edcdb46a83ceca8d5d24160b983c2b0d7ee723`, the `main` merge of PR `#1189`
(`feat/p7-4-core-agent-migration-parity`, committed `2026-12-22`), not the
immutable rc.23 tag `e057da25`. `16edcdb4` contains control-plane migrations
only through `0103`; migration `0104` (`0104_vm_observed_power_state.sql`,
description `vm observed power state`) was introduced later by `eeb4c6d6`
(`fix(vm): report and qualify explicit observed power state (#1191)`,
committed `2026-12-22T17:14:39+01:00` / `16:14:39Z`), after `16edcdb4` and
after the observed binary mtime `2026-12-22 13:15Z`. The observed host
therefore shows a forward-only database at migration `104` alongside binaries
reporting `16edcdb4`: a mixed host artifact+schema state, not a consistent
artifact set. These are observed facts; this record does not infer the exact
cause or claim that the reporting binaries contain migration `0104`.

## Conclusion

The host is no longer running the exact clean-installed rc.23 artifact set
recorded on day 1: two of the five binaries report later `main` commit
`16edcdb4`, `chv-stord`/`chv-nwd`/`chvctl` remain at `e057da25`, and the
control-plane database is at a forward-only migration `104` that is not part
of `16edcdb4` and was introduced later by `eeb4c6d6` (#1191). This mixed
host artifact+schema state cannot supply exact rc.23 Stage C evidence.
Therefore an observation on this host **cannot be counted as rc.23 day-2+
Stage C evidence**.

The recorded rc.23 Stage C day evidence remains at day 1 only; rc.23 remains
unqualified and the Stage C window is not complete.

## Disposition and boundaries

- **Maintainer decision required:** choose whether to perform a fresh clean
  reinstall of the exact published rc.23 artifact to restart the window, or
  move to a successor RC. This record does not choose between them.
- This record does **not** modify
  [`docs/release/status.yaml`](../../../release/status.yaml) or any generated
  status consumer, support matrix, capability tier, or issue closure ledger.
- It does **not** restart, close, or invalidate the Stage C window, and it does
  **not** qualify, approve, enable, or close any capability, issue, or release.
  Window/branch policy is in
  [`docs/release/release-process.md`](../../../release/release-process.md); the
  open decision context is in the
  [`#1246` approval decision request](../../../plans/2027-01-01-1246-d1-approval-decision-request.md).
- It does not alter the immutable rc.23 tag, published assets, or any earlier
  evidence file. The day-1 baseline is
  [clean-install-day1.md](clean-install-day1.md).
