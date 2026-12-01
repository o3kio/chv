# 02 — Operations log (Stage C window)

**Window:** opened 2026-12-01T11:08:50Z on `field-host-1`; planned close between
2026-12-22 and 2026-12-31. Artifact: `v0.4.0-rc.10`.
**Owner:** `@senolcolak` (operator), `@zoorpha` (maintainer).

One section per day. Each day records the §6.7 checks that actually ran, the
result, and anything the operator could not answer from supported tools. Raw
snapshots are appended by `scripts/daily-health-check.sh` to
`artifacts/stage-c/logs/daily-<date>.txt` on the host; the curated copy is
committed here as `artifacts/09-stage-c-window-open/daily-<date>.txt`.

## Cadence

| Frequency | Check | Where |
|---|---|---|
| Daily | Unit health/restarts, node state + version, VM states, failed operations (24 h), `/overview` via API, disk/inode growth, `/var/lib/chv` size, orphan scan (bridges/taps/netns/nft/processes), CHV unit `ERROR`/`panic` count | `daily-health-check.sh` → committed daily log |
| Weekly | Create/delete batch (3–5 VMs), start/stop/reboot cycle, console check, policy change with before/after connectivity, LVM attach/use/detach with a delete that closes the session, log review | `02-operations-log.md` + `03-drills.md`/`06-resource-leaks.md` as they are produced |
| Drill days | §6.4 destructive drills, early in the week so recovery and steady state are observed before the weekend | `03-drills.md` |
| End of window | Final leak scan, rollback-boundary check, support decision | `06-resource-leaks.md`, `07-support-decision.md` |

The host runs a read-only `chv-field-evidence-daily.timer` (07:17 UTC,
persistent) that executes `daily-health-check.sh` and appends the raw block. It
is operator tooling outside the CHV units and never mutates deployment state.

## Day 1 — 2026-12-01 (window open, clean install, baseline)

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

## Day 2 — 2026-12-02

_Not run yet._
