# 02 — Operations log (Stage C windows)

**Current window:** none. The rc.12 window opened 2026-12-03T12:16:44Z on
`v0.4.0-rc.12` (published 2026-12-03), after a clean install from the
published tarball (`install_rc=0`), completed day 1, and **closed on
2026-12-04** when #815/#816 landed on `main`. rc.12 is not qualified and
`v0.4.0` remains untagged; a new rc.13 window is required.
**Previous windows:** the rc.12 window's day-1 entries below are retained as
rc.12 evidence and are not transferred. The rc.11 window opened 2026-12-02T17:32:33Z on
`field-host-1` and was **superseded on 2026-12-03 before completion** because
`pin-project-lite 0.2.18` was yanked and `v0.4.0` cannot pass its release
preflight on rc.11's lockfile
([#803](https://github.com/o3kio/chv/issues/803)); its day-1 entries and one
automated day-2 health snapshot (no day-2 drills ran) below are retained as
rc.11 evidence and are not transferred to rc.12. rc.11 stays published and is
not rewritten. The rc.10 window opened 2026-12-01T11:08:50Z
and was **terminated 2026-12-02 by #798** (state divergence that does not
self-heal, §6.9/§6.10); its day-1/day-2 entries below are disqualification
evidence.
**Owner:** `@senolcolak` (operator), `@zoorpha` (maintainer).

One section per day. Each day records the §6.7 checks that actually ran, the
result, and anything the operator could not answer from supported tools. Raw
snapshots are appended by `scripts/08-rc12-daily-health.sh` to
`artifacts/rc12-window/daily-<date>.txt` on the host; the curated copy is
committed here as `artifacts/11-rc12-window-open/daily-<date>.txt`.

## Cadence

| Frequency | Check | Where |
|---|---|---|
| Daily | Unit health/restarts, node state + version, VM states, failed operations (24 h), `/overview` via API, disk/inode growth, `/var/lib/chv` size, orphan scan (bridges/taps/netns/nft/processes), CHV unit `ERROR`/`panic` count | `08-rc12-daily-health.sh` → committed daily log |
| Weekly | Create/delete batch (3–5 VMs), start/stop/reboot cycle, console check, policy change with before/after connectivity, LVM attach/use/detach with a delete that closes the session, log review | `02-operations-log.md` + `03-drills.md`/`06-resource-leaks.md` as they are produced |
| Weekly | Release-preflight re-check against the candidate tag (`cargo audit`, `cargo deny check advisories`, `cargo deny check bans licenses sources`) | This log |
| Drill days | §6.4 destructive drills, early in the week so recovery and steady state are observed before the weekend | `03-drills.md` |
| End of window | Final leak scan, rollback-boundary check, support decision | `06-resource-leaks.md`, `07-support-decision.md` |

The host runs a read-only `chv-field-evidence-daily.timer` (07:17 UTC,
persistent) that executes `08-rc12-daily-health.sh` and appends the raw block.
The timer and service units are installed under `/etc/systemd/system/`
(`chv-field-evidence-daily.{timer,service}`), not as transient units; the
service now runs `/usr/local/bin/chv-field-evidence-daily`, whose sha256
matches the committed rc.12 script. Unit state and the next scheduled run
(2026-12-04T07:17:28Z) are captured in
[`daily-timer/timer-install.txt`](artifacts/11-rc12-window-open/daily-timer/timer-install.txt).
It is operator tooling outside the CHV units and never mutates deployment
state.

## Day 1 — 2026-12-01 (rc.10 window open, clean install, baseline)

**Actions**

1. Pre-flight captured at 11:08:17Z: host identity, CPU/flags, `/dev/kvm`,
   memory, disk layout, kernel, firmware and base-image digests, published
   artifact digests and signatures, pre-window nftables/network state
   ([`01-stage-c-preflight.log`](artifacts/09-stage-c-window-open/01-stage-c-preflight.log)).
2. Captured the pre-wipe residue from the drill deployment, including the
   orphan nft table described in
   [`01b-pre-window-residue.txt`](artifacts/09-stage-c-window-open/01b-pre-window-residue.txt).
3. Clean install from the published rc.10 tarball with seeding enabled
   (`install.sh --wipe`, `install_rc=0`), bring-up verification, first-login
   password rotation, documented explicit VM start, guest addressing check
   ([`02-stage-c-window-install.log`](artifacts/09-stage-c-window-open/02-stage-c-window-install.log),
   [`01-deployment.md`](01-deployment.md)).
4. Captured the day-1 resource/topology baseline
   ([`deployment-baseline-day1.txt`](artifacts/09-stage-c-window-open/deployment-baseline-day1.txt)).
5. Ran the first daily check and enabled the daily snapshot timer.

**Checks — all pass except the recorded observability gap**

| Check | Result |
|---|---|
| Four CHV units active/running | pass, `NRestarts=0` each |
| Node state / reported version | `TenantReady` / `0.4.0` |
| VM `dev-vm-1` | `Running` (desired `Running`, observed `Running`), VMM PID 998584 |
| Failed operations, last 24 h | 0 |
| API login + `/overview` + `/vms` | 200; `active_tasks: 0`, `alerts: 0`; one VM `Running` |
| Disk / inodes | 27% used / 8% inodes; `/var/lib/chv` 12,645,052,514 B |
| DB + WAL | 1,060,864 B + 910,552 B |
| Orphans | 1 bridge, 1 tap, 1 netns, 9 nft tables — all accounted for (7 base + `chvtest` + `chv-<net>`); 5 processes (4 daemons + 1 VMM) |
| CHV unit `ERROR`/`panic` lines, 24 h | 0 |
| Network health in `/overview` | **`networks_healthy: 0` of 1** while the network works — finding O-1 |

**Finding O-1 — network observed state is never reported.** The seeded
`default` network has no `network_observed_state` row, `desired_status` stays
`Pending`, and the API reports `health: "unknown"` / `networks_healthy: 0`.
The data plane is healthy: guest `10.200.0.168` with `dhcp4: false`, persisted
`MAC,IP` reservation, `br-3826f7967302`, `chv-3826f796…` nft table. The agent
tick does send `NetworkStateReport` and the control plane does persist it, but
only from the cached `network_fragments`, and nothing on the create path ever
populates that cache (the BFF only writes rows and
`NodeApiClient::apply_network_desired_state` has no production caller). Filed as
[#794](https://github.com/o3kio/chv/issues/794). Workaround: verify from the
reservation file, guest console and nft/bridge state. Non-blocking, no
data-plane effect.

**Log noise:** `chv-agent` logs `WARN ... failed to fetch fabric identity from
nwd ... fabric provider is disabled` every ~25–30 s. Expected with the overlay
off; recorded for the observability matrix rather than treated as an error.

**Deviations/disclosures at open:** locally staged base image (digest-pinned)
and the installer-supported `/root/CLOUDHV.fd` override; read-only `nbd0` mounts
from earlier operator image work left untouched; `chvctl` absent from
`/usr/bin` on the tarball path (known packaging limitation). All are recorded
in [`01-deployment.md`](01-deployment.md).

**Planned next (day 2):** first weekly-style workload batch on the window
deployment — create two additional VMs, run start/stop/reboot, console check,
one live policy change with before/after connectivity, and an LVM
attach/use/detach that ends with a delete closing its session. Results go to
`02-operations-log.md` (day 2) and, for the lifecycle/policy parts, `03-drills.md`.

## Day 2 — 2026-12-02 (rc.10 window; terminated)

**Outcome: window terminated by finding #798.** The first weekly-style workload
batch ran once and was aborted at its designed stop (standalone volume create
is rejected on core-managed nodes). While preparing the LVM flip, the operator
found `field-week1-a` **stopped in the agent while the control plane reported
it Running**. The diagnosis reproduced the v0.3.0 `m2.5` RC2 class live on the
field artifact: a retried lifecycle operation replayed a superseded intent.

### Actions

1. Captured the day-2 daily snapshot (`logs/daily-2026-12-02.txt`). The daily
   timer's day label was corrected to calendar-day-relative (day 1 =
   2026-12-01) and the raw snapshot was relabelled with an operator note.
2. Ran the weekly-style batch once
   ([`03-stage-c-day2-workload.log`](artifacts/09-stage-c-window-open/03-stage-c-day2-workload.log),
   JSON state under `day2/`):
   - created `field-week1-a`
     (`de577a291e1d3735fabfb7f2b02b60a9`) and `field-week1-b`
     (`51cf452559a63f50352798335e2cdd62`);
   - both booted to a guest `login:` prompt and held static reservations
     (A `10.200.0.231` / `02:f2:25:ed:3b:75`, B `10.200.0.76` /
     `02:c7:15:35:39:c1`);
   - policy change proven end-to-end: default-deny blocked ICMP, an allow rule
     installed the nft rule and restored ping, clearing returned to baseline
     deny, restoring the allow rule restored ping (3–6 s per apply);
   - `reboot` on B returned `400 invalid action: reboot`; the supported action
     is `restart` (`RebootVm`). Recorded, not a product defect.
3. Batch aborted at `POST /v1/volumes/create` → `400 volume create is not
   supported on core-managed nodes` (#522 DP7). Volumes exist only as VM boot
   volumes in this profile; the plan's literal standalone LVM
   attach/use/detach is covered by the boot-volume/session shape instead.
4. Preserved the termination state under `termination/` (control-plane and
   monitoring DB snapshots, full window journal, the 10:05:15–10:06:30
   control-plane/agent logs, operations/VM-state TSVs, network/process
   snapshots, unit state and binary versions).

### Finding O-2 — monitoring ingest/maintenance lock contention

`chv-controlplane` logged 540 `monitoring ingest failed … (code: 5) database
is locked` WARNs and 58 `monitoring maintenance pass failed … (code: 517)`
WARNs between window open and 2026-12-02T15:15Z. Both writers tick on the same
60 s cadence and use deferred SQLite transactions, so a read-then-write
upgrade can lose to the other committer. Bursty (0–6/hour typical, peaks
48–58), no missing minute buckets for the window node (1475/1475), agent
retries on `OUTCOME_INGESTION_UNAVAILABLE` (`retry_after 5`). Telemetry delay
and log noise only; no lifecycle effect. Filed as
[#796](https://github.com/o3kio/chv/issues/796). Workaround: ignore the WARNs;
monitoring health may flap.

### Finding O-3 — `--wipe` retains the monitoring database

`install.sh --wipe` removes `controlplane.db*`, VM data, storage and the node
identity, but not `/var/lib/chv/monitoring/`. `monitoring.db` was born
2026-12-01 09:30:31Z (before the 11:08:50Z wipe) and still holds 33,956
samples for the retired drill node `299d50b5-…` alongside the window node
`1f59a58e-…`. Telemetry only, but it means the day-1 "clean install" must be
qualified: the control-plane database was clean, the monitoring store was not.
Filed as [#797](https://github.com/o3kio/chv/issues/797). Workaround:
`rm -rf /var/lib/chv/monitoring` around the wipe.

### Finding O-4 — `/overview` cannot report running VMs

`/overview` returned `vms_total: 3`, `vms_running: 0` while all three VMs were
running. The query requires `health_status != 'Unknown'`, but core-managed
agents report `Unknown`, so the predicate is unsatisfiable in this profile;
`vms_stopped` is null. Combined with `power_state` being the desired
projection, the API cannot answer "is this VM running?". Filed as
[#799](https://github.com/o3kio/chv/issues/799) (observability; no lifecycle
effect). Answer it from the guest console/ping or `vm_observed_state`.

### Finding #798 — a retried stop executed after a newer start

**Timeline (UTC):**

| Time | Event |
|---|---|
| 10:05:21.935 | `StopVm-9855…` accepted (desired `Stopped`) |
| 10:05:21.966 | `StartVm-66c4…` accepted (desired `Running`), 31 ms later |
| 10:05:23.083 | start dispatch succeeds; agent logs `vm already booted, skipping … state=Running` (Core version 2→3) |
| 10:05:23.083 | stop dispatch fails `stale resource version for vm de577…: expected 2, actual 3`; retry scheduled +10 s |
| 10:05:33.081 | stop **retry succeeds**, stopping the guest; console truncated at 10:05:39 |
| 10:05:33→15:12 | both ops `Succeeded`; desired `Running`; observed `Stopped`; API `power_state: Running`, `health: Unknown`; guest unreachable; no re-drive |
| 15:12:57 | explicit `start` boots the guest in 5 s; console and ping recover |

The batch's `power=Stopped/Running after 1s` checks read the BFF's desired-first
`COALESCE`, and its console check at 10:05:2x matched the pre-stop buffer before
the retry truncated it, so the batch reported success while the guest was
already doomed. Controlled 2 s and 0.2 s accept-gap repros did **not**
reproduce (the stop's dispatch won those runs), which pins the trigger to
overlapping dispatches plus replay of the superseded stop, not the accept gap
alone.

This is the v0.3.0 `m2.5` RC2 follow-up ("version-guard failures must fail
deterministically … or the retry must refresh the expected version for
desired-state-transition ops") reproduced on the field artifact; it is not the
rc.7 B2 failed-boot shape. Under §6.9 it is a **state divergence that does not
self-heal**, which may not be documented away as a workaround. Filed as
[#798](https://github.com/o3kio/chv/issues/798) (p1), with the exact timeline
and the raw evidence files (`day2/04-superseded-op-race.log`,
`day2/05-subdispatch-race.log`, `termination/lifecycle-race-*.log`).

**Disposition:** §6.10 termination. The rc.10 window closed on 2026-12-02;
rc.10 stays published/unrewritten. The fix marks an overtaken lifecycle
operation `Stale`/`SUPERSEDED` before dispatch so it is never replayed, and is
the basis for `v0.4.0-rc.11` (see the 2026-12-02 plan amendment). The 21-day
clock restarts on the clean rc.11 install; the LVM leg moves there.

**State at termination:** three VMs running (`termination/vm-states.tsv` at
15:18:30Z shows desired == observed for all three; the operator's live guest
pings were OK), 0 failed operations, 0 `ERROR`/`panic` lines attributable to
the defect, rc.10 binaries (`0.4.0 (commit 2ed17803)`, CH v53.0). No new
mutation was issued after the 15:15 recovery.

**Files:** [`04-superseded-op-race.log`](artifacts/09-stage-c-window-open/day2/04-superseded-op-race.log)
and [`05-subdispatch-race.log`](artifacts/09-stage-c-window-open/day2/05-subdispatch-race.log)
are the controlled diagnosis; the termination snapshot is
`artifacts/09-stage-c-window-open/termination/` (DB snapshots and the full
window journal are kept on the host, not committed).

**Evidence qualification:** the 04 diagnosis script's per-snapshot
desired/observed query referenced a non-existent `generation` column and
errored on every iteration (the script now reads `desired_generation`). The
observed-state divergence itself is therefore evidenced by the host-retained
`controlplane.db` snapshot in `termination/`, not by the committed 04 log. The
committed `termination/vm-states.tsv` records the 15:18:30Z post-recovery
state, not the divergence window.

**Evidence qualification:** the day-1 and day-2 results are rc.10
artifact-qualification evidence and the record of the disqualifying defect.
They are not Stage C window days for rc.11 and are not transferred to it.

---

# rc.12 window — opened 2026-12-03 (day 1)

**Artifact:** `v0.4.0-rc.12`, tag object
`91956df50a72ee4349a4aa418592986fb43b4cd2` → merge commit `c4e588e4`
(PR #805). Published 2026-12-03T11:17:04Z.
**Window opened:** 2026-12-03T12:16:44Z after a clean `install.sh --wipe`.
**Planned close:** earliest 2026-12-24T12:16:44Z, latest
2027-01-02T12:16:44Z.

The deployment identity, install transcript and baseline are in
[`01-deployment.md`](01-deployment.md#rc12-clean-install-2026-12-03--live-window)
and [`artifacts/11-rc12-window-open/`](artifacts/11-rc12-window-open/). This
section records only day 1.

## #798 live verification — 10/10 superseded stops

Script: [`03-rc12-lifecycle-order.sh`](artifacts/11-rc12-window-open/scripts/03-rc12-lifecycle-order.sh).
A fresh probe VM (`field-rc12-race`) was booted to a guest `login:` prompt,
then stopped and started 10 times with the start issued **31 ms after** the
stop was accepted — the rc.10 disqualifying shape.

| Result | Value |
|---|---|
| Iterations | 10 |
| `stop` HTTP / `start` HTTP | 200 / 200 in every iteration |
| Overtaken stop | `Stale` / `SUPERSEDED` in **10/10** |
| Newer start | `Succeeded` in **10/10** (11 `StartVm` successes including the initial start) |
| Final power / observed / desired | `Running` / `Running` / `Running` in **10/10** |
| Guest console | survived; 72,523 bytes and one `login:` prompt at the end |
| `dev-vm-1` | untouched, `Running` / `Running` |
| Failed operations (24 h) | 0 |
| Superseded operations during the race | 10 (all ten overtaken stops) |

The superseded rows carry the expected shape, e.g.:

```
StopVm-5ec5dec5…  StopVm  Stale  SUPERSEDED
error_message="superseded by newer lifecycle operation StartVm-60843855…"
```

Details:
[`03-lifecycle-order/iterations.tsv`](artifacts/11-rc12-window-open/03-lifecycle-order/iterations.tsv),
[`op-status.tsv`](artifacts/11-rc12-window-open/03-lifecycle-order/op-status.tsv),
[`superseded-rows.txt`](artifacts/11-rc12-window-open/03-lifecycle-order/superseded-rows.txt).

## §6.4 drills on rc.12

The canonical run is the clean sequential set
([`05-rc12-drills-clean.sh`](artifacts/11-rc12-window-open/scripts/05-rc12-drills-clean.sh),
outputs under [`04-drills/`](artifacts/11-rc12-window-open/04-drills/)): each
mutation was allowed to reach a terminal operation state before the next one
was issued. Probe VM `field-rc12-drill-2` (`7bca4808…`).

| Drill | Result |
|---|---|
| **1. Control-plane restart** | Pass. Health back in 2 s (recovery 1 s); node `TenantReady`; VMM PID `1603278` and console bytes `72,290` preserved; stop `Succeeded` (converged 28 s), then start `Succeeded` (5 s). |
| **2. Control-plane outage (SIGKILL)** | Pass on recovery: health `down` during the kill, auto-restart in 6 s, PID `1603648` → `1604733`, exactly one control-plane process and one node row, VMM preserved. The accepted stop reached `Succeeded` in 1 s; the projection read `power=Stopped`, `desired=Stopped`, `observed=Running` (the stop drained later). `systemctl` printed `Failed to send signal SIGKILL to auxiliary processes: Invalid argument` although the control plane died. Start `Succeeded` in 1 s. |
| **3. Agent restart** | Pass on return to `Running` (59 s), with a disclosed caveat: drill 2's graceful stop was still draining, so the agent force-stopped the guest at the 60 s boundary and re-spawned it because desired was `Running`; VMM rotated `1603278` → `1605682`, console rotated `143,463` → `50,239`. No detached open sessions; stop `Succeeded` (63 s), start `Succeeded` (5 s). |
| **4. Stord restart during a stop** | Pass. Stord PID `1597263` → `1607471`, recovery 0 s; stop terminal `Succeeded` in 2 s with `power=Stopped`, `desired=Stopped`, `observed=Running` (same drain lag); start `Succeeded` in 1 s. |
| **5. NWD restart + policy** | Pass. NWD PID `1597261` → `1607642`, recovery 0 s; objects stable at 1 bridge / 3 taps / 1 netns / 9 nft tables; guest `10.200.0.142`; ICMP nft count `0` → `4` (allow, 2 s) → `0` (deny, 3 s) → `4` (restore, 2 s); ping `no` → `yes` → `no` → `yes`. |
| **6. Delete after agent restart** | Pass per script, with the documented #792 tombstone: stop `Succeeded` (63 s), `DeleteVm` `Succeeded`, VMM gone in 1 s, taps `3` → `2`; the VM row remains (`vm_rows=1`, `desired_status=Deleting`) and agent attachments remain 2. |

Notes: the mid-boot stops that take 59–64 s are the documented graceful-stop
timeout followed by a force-kill (`console.log` → `console.log.last`), observed
for `7bca…` four times plus `d99c…` and `7355…`. No `ERROR` or panic lines were
recorded in the window or in the 24 h count.

## Agent-restart probes

- **Quiescent** ([`05-agent-restart-focused/agent-restart.txt`](artifacts/11-rc12-window-open/05-agent-restart-focused/agent-restart.txt),
  `dev-vm-1`): 0 pending operations before and after; agent PID `1608726` →
  `1611313`; recovery 0 s; VMM `1597926` preserved; console `75,077` →
  `75,181` (no rotation); desired/observed `Running`; node `TenantReady`.
- **Trigger** ([`06-agent-restart-trigger/agent-restart-trigger.txt`](artifacts/11-rc12-window-open/06-agent-restart-trigger/agent-restart-trigger.txt),
  `vm_a`): stop converged in 64 s (force-kill; `console.log.last` 178,713
  bytes), start in 4 s. A restart issued immediately after the start terminal
  recovered in 1 s with VMM `1616718` preserved (console `11,140` →
  `57,424`); a second restart after a 20 s quiescent settle recovered in 1 s
  with the same VMM (console `57,424` → `59,093`). No failed operations.

## Bounded workload batch

Script: [`07-rc12-workload.sh`](artifacts/11-rc12-window-open/scripts/07-rc12-workload.sh);
full log in
[`07-workload/07-rc12-workload.log`](artifacts/11-rc12-window-open/07-workload/07-rc12-workload.log).
Run order note: `06-rc12-agent-restart-trigger.sh` consumes `$STATE/vm_a`,
which only the workload script creates, so the workload ran before the trigger
probe (the rc.11 window used the same effective order). Nothing was
pre-seeded.

- Created and started `A` (`7355cb18…`, `field-rc12-a-122708`) and `B`
  (`d99cd81d…`, `field-rc12-b-122708`); both `CreateVm`/`StartVm` `Succeeded`;
  guest IPs `10.200.0.107` / `10.200.0.202`, both reservations persisted.
- `A` stop `Succeeded` (converged 26 s), `A` start `Succeeded` (4 s). `B`
  `restart` (`RebootVm`) `Succeeded` with VMM PID `1611836` preserved and a
  guest `login:` after 1 s.
- Live policy change: nft ICMP count `4` → `4` → `0` → `4` for
  allow → deny → restore; pings `before=no`, `after_allow=no`,
  `after_deny=no`, `after_restore=yes`. The allow step is **not** demonstrated
  by this run because the policy was already allowing ICMP when the batch
  started; drill 5 above is the connectivity proof.
- `B` delete: stop `Succeeded` (61 s), `DeleteVm` `Succeeded` (2 s), stord
  sessions `4` → `3` (session for `B` `0`), VMM gone; `A` final
  `Running`/`Running`/`Running`.
- `failed_ops_24h=0`, `superseded_ops_24h=10`.

## Daily capture

The durable `chv-field-evidence-daily.timer` (07:17 UTC, persistent) runs
[`08-rc12-daily-health.sh`](artifacts/11-rc12-window-open/scripts/08-rc12-daily-health.sh)
and appends to `artifacts/rc12-window/daily-<date>.txt` on the host. Unit
state, script digest and the next scheduled run are captured in
[`daily-timer/timer-install.txt`](artifacts/11-rc12-window-open/daily-timer/timer-install.txt);
the installed script sha256
(`f26f5a60f832d1fbec2dfd2f7afc4482829d404ffc703ce44ff0692e05988b12`) matches
the committed script. The first scheduled rc.12 capture is
2026-12-04T07:17:28Z; the timer's `LAST` column still shows the rc.11 run at
2026-12-03T07:21:13Z, which predates this install.

[`daily-2026-12-03.txt`](artifacts/11-rc12-window-open/daily-2026-12-03.txt)
holds the install-time block (12:19:04Z) and the post-drill block (12:31:35Z):
units active/running, node `TenantReady` / `0.4.0`, `failed_ops_24h=0`,
`error_lines_24h=0`. After the drills: 3 VMs `Running` (`dev-vm-1`,
`field-rc12-race`, `field-rc12-a-122708`) and 2 tombstones `Stopped`
(`field-rc12-drill-2`, `field-rc12-b-122708`); 1 bridge / 3 taps / 1 netns /
9 nft tables; stord sessions 3, volumes 5, agent attachments 10;
`/var/lib/chv` 29.8 GB; root disk 49%.

## Release-preflight risk control

The rc.12 release run's `Security preflight (cargo deny)` and `Security
preflight (cargo audit)` jobs passed on the literal tag at
2026-12-03T10:41Z (release run 47088412332), so the published candidate
started the window with a passing preflight. Per the plan's 2026-12-03
amendment, this check must be repeated at least weekly against the candidate
tag while rc.12 is the stable base; the next re-check is due by 2026-12-10 and
each result is recorded here.

## rc.12 day-1 disposition

- The #798 fix is confirmed live on rc.12: 10/10 overtaken stops are `Stale`
  and the guest stays Running; 0 failed operations.
- All six §6.4 drills completed; the quiescent and both trigger agent restarts
  preserved the VMM; the workload completed create/start/stop/restart/policy/
  delete with 0 failed operations.
- Known residuals remain as disclosed, not new blockers: #792 (delete
  retention/tombstone read surfaces, disk and attachment residue), #799
  (`/overview` reports `vms_running=0` with 3 VMs Running and
  `nodes_healthy=null`), #794 (network `desired_status=Pending` with 0 observed
  rows and `networks_healthy=0`), #796 (monitoring lock contention), #797
  (`--wipe` monitoring store; worked around before this install), and #801
  (residual in-flight overlap; the drill 2/4 stop-projection lag and the 59–64 s
  force-kill drains are the observed shape, and the supersession guard is the
  accepted mitigation).
- Anomalies recorded rather than smoothed: the drill 2 `SIGKILL` annotation,
  the drill 3 VMM re-spawn caused by the overlapping drain, the drill 2/4
  `observed=Running` lag after a `Succeeded` stop, and the workload allow step
  starting from an already-allowed policy.
- Day 1 only is claimed. The real host-reboot drill was not run (the agent runs
  on the field host inside SSH login scopes), and no day 2 or later result is
  implied. The window stays open; `v0.4.0` remains untagged.
- Release metadata correction (not a product or field change): the rc.12
  GitHub release was initially created with the pre-release flag unset. It was
  corrected to `prerelease=true` at 2026-12-03T13:14Z, matching rc.5–rc.11 and
  the workflow's `is_prerelease` output; the tag object, 15 assets, signatures,
  provenance and `published_at` were unchanged, and `releases/latest` returned
  `v0.3.0` again. Record:
  [`release-prerelease-correction.txt`](artifacts/11-rc12-window-open/release-prerelease-correction.txt).

# rc.11 window — reopened 2026-12-02 (day 1) — SUPERSEDED before completion (2026-12-03, #803)

**Artifact:** `v0.4.0-rc.11`, tag object
`2b2f8d976f2ec6cd63665223cc9e3dbf30e68834` → commit `60ec14b3` (the #798
supersession fix, PR #800). Published 2026-12-02T16:45:59Z.
**Window opened:** 2026-12-02T17:32:33Z after a clean `install.sh --wipe`.
**Planned close:** earliest 2026-12-23T17:32:33Z, latest
2027-01-01T17:32:33Z.

The deployment identity, install transcript and baseline are in
[`01-deployment.md`](01-deployment.md) and
[`artifacts/10-rc11-window-open/`](artifacts/10-rc11-window-open/). This
section records what was run on that deployment on day 1.

## #798 live verification — 10/10 superseded stops

Script: [`03-rc11-lifecycle-order.sh`](artifacts/10-rc11-window-open/scripts/03-rc11-lifecycle-order.sh).
A fresh probe VM (`field-rc11-race`) was booted to a guest `login:` prompt,
then stopped and started 10 times with the start issued **31 ms after** the
stop was accepted — the rc.10 disqualifying shape.

| Result | Value |
|---|---|
| Iterations | 10 |
| `stop` HTTP / `start` HTTP | 200 / 200 in every iteration |
| Overtaken stop | `Stale` / `SUPERSEDED` in **10/10** |
| Newer start | `Succeeded` in **10/10** |
| Final power / observed / desired | `Running` / `Running` / `Running` in **10/10** |
| Guest console | survived; `login:` still present at the end |
| Failed operations (24 h) | 0 |
| Superseded operations during the race | 10 (all ten overtaken stops; 14 by end of day including drill-induced rows) |

The superseded row carries the expected shape, e.g.:

```
StopVm-578ce447…  StopVm  Stale  SUPERSEDED  desired_generation=1796232885116
error_message="superseded by newer lifecycle operation StartVm-7debcc24…"
```

This is the direct live confirmation of the rc.11 fix: the overtaken stop no
longer dispatches or retries, so it cannot stop the guest after the newer
start. Details:
[`03-lifecycle-order/iterations.tsv`](artifacts/10-rc11-window-open/03-lifecycle-order/iterations.tsv),
[`op-status.tsv`](artifacts/10-rc11-window-open/03-lifecycle-order/op-status.tsv),
[`superseded-rows.txt`](artifacts/10-rc11-window-open/03-lifecycle-order/superseded-rows.txt).

## §6.4 drills on rc.11

The canonical run is the clean sequential set
([`05-rc11-drills-clean.sh`](artifacts/10-rc11-window-open/scripts/05-rc11-drills-clean.sh),
outputs under [`04-drills/`](artifacts/10-rc11-window-open/04-drills/)): each
mutation was allowed to reach a terminal operation state before the next one
was issued, so the drill proves daemon behavior rather than the
last-writer-wins path already covered by the 10/10 race check.

| Drill | Result |
|---|---|
| **1. Control-plane restart** | Health back in 1–2 s; node `TenantReady`; the drill VM's VMM PID and console bytes were unchanged; `stop` and `start` then `Succeeded`. |
| **2. Control-plane outage (SIGKILL)** | Health `down` during the kill; auto-restart in 6 s; exactly one control-plane process and one node row; the accepted stop completed `Succeeded` in 1 s after restart; the probe returned to `Running`. |
| **3. Agent restart** | In the canonical clean run the restart overlapped an in-flight start, so the agent force-stopped and re-spawned the guest (VMM PID `3558375` → `3569923`, console rotated); recovery took 59 s and the probe returned to `Running`. A follow-up quiescent restart outside the drill run recovered in 1 s with the VMM PID and console preserved ([`05-agent-restart-focused/`](artifacts/10-rc11-window-open/05-agent-restart-focused/)). A tight restart at the start terminal (guest past early boot) preserved the VMM but took 61 s to shut down while the in-flight start drained ([`06-agent-restart-trigger/`](artifacts/10-rc11-window-open/06-agent-restart-trigger/)). No wedge, no failed operation. |
| **4. stord restart during a stop** | Stop `Succeeded` in 2 s; `chv-stord` restarted cleanly; the probe returned to `Running`; no storage residue. |
| **5. nwd restart + live policy** | 1 bridge / 2 taps / 1 netns / 9 nft tables unchanged across the restart; allow → deny → restore applied in 1–3 s; guest ping `yes` → `no` → `yes`; nft ICMP rule count `4` → `0` → `4`. |
| **6. Delete after agent restart** | Agent restarted, then stop + `DeleteVm`: `DeleteVm` `Succeeded` in 0 s, VMM gone in 1 s. The control-plane/agent tombstone rows and the deleted VM's attachments/volume rows persist (known M2.5 delete-retention residual [#792](https://github.com/o3kio/chv/issues/792)); host teardown and the stord session close are correct (verified in the workload below). |

The superseded first-run transcript
([`04-rc11-drills-firstrun.log`](artifacts/10-rc11-window-open/04-drills/04-rc11-drills-firstrun.log))
is kept for transparency: its drill-1 `DRILL1_DEV_VMM_PRESERVED=NO` line was a
harness bug (the check's `sed` captured two fields from one log line), not a
lost VMM — the clean run records `before_vmm`/`after_vmm` separately and they
match. In that first run the control-plane outage's queued stop also became
`Stale`/`SUPERSEDED` when the recovery start raced it, which is the #798 guard
working during a crash.

## Bounded workload batch

Script: [`07-rc11-workload.sh`](artifacts/10-rc11-window-open/scripts/07-rc11-workload.sh),
output [`07-workload/07-rc11-workload.log`](artifacts/10-rc11-window-open/07-workload/07-rc11-workload.log).

- Created and started `field-rc11-a` and `field-rc11-b` (1 vCPU / 512 MiB /
  4 GiB local boot volume); both reached a guest `login:` prompt and held
  static reservations (`10.200.0.95` and `10.200.0.96`; MACs redacted in the
  committed copies).
- A: `stop` `Succeeded` in 2 s, `start` `Succeeded` in 3 s, converged
  `Stopped` → `Running`.
- B: `restart` (`RebootVm`) `Succeeded` in 2 s; the VMM PID was unchanged
  and the guest `login:` prompt reappeared in 1 s. (`reboot` is not a valid
  action; `restart` is the supported API verb, as recorded on rc.10.)
- Live policy change: updates applied in 1–4 s and the nft ICMP accept count
  moved `4 → 4 → 0 → 4` (baseline / allow / deny / restore). The batch's ICMP
  probe was `no` at baseline and stayed `no` through allow and deny, turning
  `yes` only after restore; because the pre-change baseline was already
  negative, this batch is **not** an independent connectivity proof. The
  authoritative allow→deny→restore connectivity result is drill 5 above
  (`yes → no → yes`). The focused re-run is kept verbatim in
  [`policy-focused.txt`](artifacts/10-rc11-window-open/07-workload/policy-focused.txt);
  its `ip_a` was empty when it started (so those ping probes are not usable)
  and a second restore probe at the end returned `yes`.
- Deleted B: `DeleteVm` `Succeeded`; VMM gone; stord sessions `3 → 2` and `0`
  for B, proving the delete closes the storage session. The VM row remains as
  a `desired_status='Deleting'` tombstone and the read surfaces still return
  it (the known #792 retention; the BFF renders the tombstone as `Stopped`,
  not `Deleted`).
- Post-batch: 0 failed operations; 14 superseded operations by end of day
  (10 during the #798 race, the rest from drill recovery races); 1 bridge,
  2 taps, 1 netns, 9 nft tables; both running guests alive.
- `/overview` still reports `vms_running: 0` with `vms_total: 5` while two
  guests are running (#799); the daily capture records the same shape.

## Daily capture

The durable `chv-field-evidence-daily.timer` (07:17 UTC, persistent) runs
[`08-rc11-daily-health.sh`](artifacts/10-rc11-window-open/scripts/08-rc11-daily-health.sh)
and appends to `artifacts/rc11-window/daily-<date>.txt` on the host. Unit
state, script digest and the next scheduled run are captured in
[`daily-timer/timer-install.txt`](artifacts/10-rc11-window-open/daily-timer/timer-install.txt).
Day 1 was captured by a manual service start at 2026-12-02T17:50:23Z
([`daily-2026-12-02.txt`](artifacts/10-rc11-window-open/daily-2026-12-02.txt)):
units active, node `TenantReady`, 0 failed operations, 0 `ERROR`/`panic`
lines, 1 bridge / 2 taps / 1 netns / 9 nft tables. The timer's previous
scheduled run (2026-12-02T07:19:45Z) predates the rc.11 install; the first
scheduled rc.11 capture is 2026-12-03T07:18:43Z.

## rc.11 day-1 disposition

- The #798 fix is confirmed live: 10/10 overtaken stops are `Stale` and the
  guest stays Running; 0 failed operations.
- All six §6.4 drills completed with recovery and no residual host state.
- The bounded workload completed create/start/stop/restart/policy/delete with
  observed-state convergence; the delete closes the stord session.
- Known residuals remain as disclosed, not new blockers: #792 (delete
  retention/tombstone read surfaces), #799 (`/overview` running count),
  #794 (network observed state), #796 (monitoring lock contention), #797
  (`--wipe` monitoring store; worked around before this install), and #801
  (residual in-flight overlap; not observed in the 10/10 race, and the
  supersession guard is the accepted rc.11 mitigation).
- The window stayed open until it was superseded before completion on
  2026-12-03 ([#803](https://github.com/o3kio/chv/issues/803)); no completion
  result is claimed and `v0.4.0` remains untagged pending a completed rc.12
  window and the second custodian's key recovery.

## rc.11 day 2 — 2026-12-03 (automated capture; window superseded)

The durable daily timer captured one health block at 2026-12-03T07:21:13Z
([`daily-2026-12-03.txt`](artifacts/10-rc11-window-open/daily-2026-12-03.txt)):
units active, node `TenantReady` / `0.4.0`, 0 failed operations in 24 h,
0 `ERROR`/`panic` lines, and 1 bridge / 2 taps / 1 netns / 9 nft tables. No
day-2 drills ran. The window was superseded before completion on 2026-12-03
([#803](https://github.com/o3kio/chv/issues/803)), so this automated snapshot
is the only day-2 record and no completion result is claimed.
