# rc.11 window-open evidence (2026-12-02)

Curated, sanitized evidence for the `v0.4.0-rc.11` Stage C window open on
`field-host-1`. The raw captures remain on the field host; copies here have
the bootstrap admin password, internal hostname, host-local account name,
management network, machine-id and MAC addresses replaced with `<redacted>`,
`<host>`, `<operator>`, `<management-ip>`, `<management-subnet>`,
`<management-gateway>` and `<mac>`.

| Path | What it proves |
|---|---|
| `01-rc11-preflight.log` | Published rc.11 artifact identity, signatures, and host/toolchain pins before install |
| `02-rc11-window-install.log` | Clean `install.sh --wipe`, node bring-up, rotation, `dev-vm-1` start, guest addressing |
| `deployment-identity-day1.txt` | Installed binary/hypervisor/firmware/image identity |
| `deployment-baseline-day1.txt` | Day-1 resource and topology baseline |
| `window-open-utc.txt` | Canonical window-open instant (`2026-12-02T17:32:33Z`) |
| `daily-2026-12-02.txt` | Day-1 daily health capture (manual service start) |
| `daily-2026-12-03.txt` | Day-2 daily health capture (durable timer; no day-2 drills ran) |
| `daily-timer/timer-install.txt` | Durable timer/service units, installed-script digest, and next scheduled run |
| `03-lifecycle-order/` | #798 live race: 10/10 overtaken stops `Stale`/`SUPERSEDED`, newer start `Succeeded`, guest survives |
| `04-drills/` | The canonical clean sequential §6.4 drills, plus the superseded first-run transcript kept for transparency |
| `05-agent-restart-focused/` | Follow-up quiescent agent restart: VMM and console preserved |
| `06-agent-restart-trigger/` | Agent restart 3 s after start terminal (1 s, VMM preserved) and at the start terminal edge (61 s drain, VMM preserved) |
| `07-workload/` | Bounded workload batch, plus a weak focused policy probe kept verbatim |
| `scripts/` | The exact scripts used for each capture |

## Notes for readers

- **Canonical drill run:** `04-drills/05-rc11-drills-clean.log` and the
  per-drill `01-…`–`06-…` files. The earlier
  `04-drills/04-rc11-drills-firstrun.log` is retained deliberately; its
  `DRILL1_DEV_VMM_PRESERVED=NO` line was a harness `sed` bug (it captured two
  fields from one log line), not a lost VMM. The clean run records
  `before_vmm` and `after_vmm` separately and they match.
- **Agent restart has three observed shapes** and all are recorded rather than
  collapsed: the canonical clean drill restarted with a start still in flight
  and the agent re-spawned the guest (VMM PID changed, console rotated, 59 s
  recovery); a follow-up quiescent restart adopted the running VMM in 1 s
  (`05-agent-restart-focused/`); a restart at the start terminal while an
  operation was still draining preserved the VMM but took 61 s
  (`06-agent-restart-trigger/`).
- **Policy connectivity** is proved by §6.4 drill 5
  (`04-drills/05-nwd-restart.txt`: guest ping `yes`→`no`→`yes`). The workload
  batch applied the same nft rule transitions (`4→4→0→4`) but its pre-change
  ping baseline was already negative, and the focused probe started with an
  empty `ip_a`; neither is presented as a connectivity proof.
- **Script provenance:** `scripts/` holds the exact drivers used. The
  quiescent-restart driver (`05-agent-restart-focused.sh`) wrote its host
  transcript under the host's `06-agent-restart-focused/` directory; that
  transcript is curated here as `05-agent-restart-focused/agent-restart.txt`.
  The tight-restart and focused-policy drivers are committed as
  `06-agent-restart-tight.sh` and `07-policy-focused.sh`.
- **Daily timer:** the timer and service units are durable files under
  `/etc/systemd/system/`, not transient units. Day 1 was a manual service
  start at 17:50:23Z; the prior scheduled run (07:19:45Z) predates the rc.11
  install, and the first scheduled rc.11 run is 2026-12-03T07:18:43Z.
- **Known residuals:** #792 delete retention/tombstone read surfaces, #794
  network observed state, #796 monitoring lock contention, #797 `--wipe`
  monitoring store (worked around), #799 `/overview` running count, #801
  residual in-flight overlap. None is a new rc.11 blocker; the #798 guard is
  the accepted mitigation for #801.
