# rc.12 window-open evidence (2026-12-03)

Curated, sanitized evidence for the `v0.4.0-rc.12` Stage C window open on
`field-host-1`. The raw captures remain on the field host; copies here have
the bootstrap admin password, internal hostname, machine-id, host-local
account name (where present), management network and MAC addresses replaced
with `<redacted>`, `<host>`, `<operator>`, `<management-ip>`,
`<management-subnet>`, `<management-gateway>` and `<mac>`.

The canonical window-open instant is `2026-12-03T12:16:44Z`, recorded in
`window-open-utc.txt`. This is the day-1 evidence set only; no day 2 or later
result is claimed.

| Path | What it proves |
|---|---|
| `01-rc12-preflight.log` | Published rc.12 artifact identity, signatures, provenance subject, and host/toolchain pins before install |
| `02-rc12-window-install.log` | Clean `install.sh --wipe`, node bring-up, rotation, `dev-vm-1` start, guest addressing |
| `deployment-identity-day1.txt` | Installed binary/hypervisor/firmware/image identity |
| `deployment-baseline-day1.txt` | Day-1 resource and topology baseline |
| `window-open-utc.txt` | Canonical window-open instant (`2026-12-03T12:16:44Z`) |
| `daily-2026-12-03.txt` | Day-1 health captures: the 12:19:04Z install-time block and the 12:31:35Z post-drill block |
| `daily-timer/timer-install.txt` | Durable timer/service units, installed-script digest, and next scheduled run |
| `release-prerelease-correction.txt` | Written record of the rc.12 GitHub release prerelease-flag correction (tag/assets/signatures unchanged) |
| `03-lifecycle-order/` | #798 live race: 10/10 overtaken stops `Stale`/`SUPERSEDED`, newer start `Succeeded`, guest survives |
| `04-drills/` | The canonical clean sequential §6.4 drills |
| `05-agent-restart-focused/` | Follow-up quiescent agent restart: VMM and console preserved |
| `06-agent-restart-trigger/` | Agent restart immediately after a start terminal (1 s, VMM preserved) and after a 20 s settle (1 s, VMM preserved) |
| `07-workload/` | Bounded workload batch: create/start/stop/restart/policy/delete |
| `scripts/` | The exact prepared drivers; `01`, `02`, `03`, `05-rc12-drills-clean`, `05-agent-restart-focused`, `06-rc12-agent-restart-trigger`, `07-rc12-workload` and `08-rc12-daily-health` were used, the rest are the prepared set kept for provenance |

## Notes for readers

- **Canonical drill run:** `04-drills/05-rc12-drills-clean.log` and the
  per-drill `01-…`–`06-…` files. Each mutation reached a terminal operation
  state before the next was issued.
- **Agent restart has three observed shapes** and all are recorded rather than
  collapsed. In the clean drill the restart overlapped drill 2's still-draining
  graceful stop: the agent force-stopped the guest at the 60 s boundary
  because desired was still `Running`, then re-spawned it, so the VMM PID
  rotated (`1603278` → `1605682`) and the console rotated
  (`143463` → `50239`) with 59 s recovery. The standalone quiescent restart
  (`05-agent-restart-focused/`) and both trigger restarts
  (`06-agent-restart-trigger/`) adopted the running VMM in 1 s with the VMM PID
  and console capture preserved.
- **Policy connectivity** is proved by §6.4 drill 5
  (`04-drills/05-nwd-restart.txt`: guest ping `no`→`yes`→`no`→`yes`, nft ICMP
  count `0`→`4`→`0`→`4`). The workload batch applied the same nft rule
  transitions but started from an already-allowed policy
  (`before_nft_icmp=4`, `before_ping=no`), so its allow step is not presented
  as a connectivity proof.
- **Stop convergence lag (drills 2 and 4):** the stop operation reached
  `Succeeded` after 1–2 s while the BFF power projection was already `Stopped`
  but the observed row still read `Running`; the guest stopped later through
  the 60 s force-kill path. This is the disclosed residual in-flight overlap
  (#801), not a new finding.
- **Drill 2 SIGKILL annotation:** `systemctl kill -s SIGKILL` printed
  `Failed to send signal SIGKILL to auxiliary processes: Invalid argument`,
  but the control plane died (`pid_during=0`, health `down`) and recovered in
  6 s. The drill outcome holds; the message is recorded verbatim.
- **Daily timer:** the timer and service units are durable files under
  `/etc/systemd/system/`, not transient units. The rc.12 service executes
  `/usr/local/bin/chv-field-evidence-daily`, whose sha256
  (`f26f5a60…b12`) matches the committed `08-rc12-daily-health.sh`. Day 1 was
  captured by a manual service start at 12:19:04Z and re-captured after the
  drills at 12:31:35Z; the first scheduled rc.12 run is
  `2026-12-04T07:17:28Z`. The timer's `LAST` column still shows the rc.11 run
  at `2026-12-03T07:21:13Z`, which predates this install.
- **Known residuals:** #792 delete retention/tombstone read surfaces and
  disk/attachment residue, #794 network observed state (`Pending`, 0 observed
  rows), #796 monitoring lock contention, #797 `--wipe` monitoring store
  (worked around before this install), #799 `/overview` reports
  `vms_running=0`, #801 residual in-flight overlap. None is a new rc.12
  blocker; the #798 supersession guard is the accepted mitigation for #801.
  The drill-06 delete leaves the documented tombstone row and its 4 GiB disk
  (the same #792 shape reproduced on rc.10 and rc.11).
- **Tarball `chvctl`:** `/usr/bin/chvctl` is still absent on the tarball
  install path; `chvctl` ships in `bin/` and in the `.deb`/`.rpm`. This is the
  known packaging limitation recorded for rc.10 and rc.11.
