# #480 partial smoke lane — three-node lab, snapshot.11

Status: **partial #480 entry smoke lane executed on the three-node nested-KVM
lab. Seven rows pass cleanly (1, 2, 4, 6, 7, 8, 9); row 3 is partial because
its stop leg needs the #1079 workaround; row 5 is a partial pass with two
recorded defects (#1080, #1081); row 10 is refusal-only by design and passes
its stated expectation; row 11 is a gap; row 12 passes only after a disclosed
cleanup intervention. Four defects were filed (#1078, #1079, #1080, #1081).
#1066 and #1071 were verified on the installed packages; #1070's synthetic
tombstone retirement/quarantine path was exercised, while the plan's existing
`2f44be0b…` orphan leg is explicitly **not** demonstrated (§5). No
qualification claim.**

This is **lab evidence only**. It is not the full #480 scenario set
([#480](https://github.com/o3kio/chv/issues/480) stays open; §9 lists what is
not covered), not a fresh-host CI lane, not production or bare-metal KVM
qualification, not a shared-storage or migration lane, and not a data-plane
claim. "KVM" below means `Hypervisor detected: KVM` inside the nested guest.

Environment: the repository's nested-virt lab, three L2 nodes on one host,
provisioned 2026-12-12 from the tarball installer and upgraded in place.

| Node | Address | Role |
|------|---------|------|
| node1 | 192.168.122.11 | agent-only (+ guests) |
| node2 | 192.168.122.12 | control plane / BFF |
| node3 | 192.168.122.13 | agent-only (+ guests) |

This lane follows the Phase 2 plan
([`docs/plans/2026-12-15-phase-2-issue-closure-and-first-environment.md`](../../plans/2026-12-15-phase-2-issue-closure-and-first-environment.md))
and the snapshot.10 re-check
([`2026-12-15-snapshot10-1064-1065-verification.md`](2026-12-15-snapshot10-1064-1065-verification.md)).

## 1. Build under test

- `main` merge commit: `6f7c0d36` — `fix(agent): retire authority-unknown VM
  fragments and quarantine orphan runtime dirs (#1070)`, on top of `3956a8e1`
  (#1066), `f4301393` (Phase 2 plan) and `21c813bf` (#1071).
- Package version: `0.4.0~snapshot.11.20261215.g6f7c0d36`, built from the
  merged tree with `make package-local`.
- Installed on all three nodes: `chv-controlplane`, `chv-node`, `chvctl`
  snapshot.11. **`chv-monitor-agent` was built at snapshot.11 but not
  installed; it remains snapshot.10 on every node.** It is not part of any
  surface exercised here, and the skew is disclosed rather than hidden.
- Package SHA256 values and installed package versions are recorded in
  `final-packages.txt`:

  ```
  87ac51e4db446cade963503cb5a61c59eb9e6b1868a953b705fe17531c0ec329  chv-controlplane_0.4.0.snapshot.11.20261215.g6f7c0d36_amd64.deb
  bbd64fe5de33ba98691155dbf03be6210bed2c7f863b8d7fa15942e13d8bac40  chv-node_0.4.0.snapshot.11.20261215.g6f7c0d36_amd64.deb
  290827a2ec71185be080b025033c75ea6a8da62fe9e13a400242c8b50a9316d7  chvctl_0.4.0.snapshot.11.20261215.g6f7c0d36_amd64.deb
  47c195cb6e1f3b419b8701e06c6f500d764b3470c7c955f08b34e727317034bf  chv-monitor-agent_0.4.0.snapshot.11.20261215.g6f7c0d36_amd64.deb
  ```

  ```
  chv-controlplane 0.4.0~snapshot.11.20261215.g6f7c0d36
  chv-monitor-agent 0.4.0~snapshot.10.20261215.ge3302e15
  chv-node 0.4.0~snapshot.11.20261215.g6f7c0d36
  chvctl 0.4.0~snapshot.11.20261215.g6f7c0d36
  ```

  The same four versions are reported by `dpkg -l` on node1, node2 and node3.

## 2. Pre-state and the installer unit-shadowing defect (#1078)

Before the upgrade every node ran snapshot.10 (`prestate-11.txt`,
`prestate-12.txt`, `prestate-13.txt`). `systemctl cat` resolved the units to
`/etc/systemd/system/`, the copies `scripts/install.sh` writes
(`scripts/install.sh:3333-3336`), not to the packaged `/usr/lib/systemd/system/`
units:

```
# /etc/systemd/system/chv-controlplane.service
[Unit]
Description=CHV Control Plane
After=network.target

[Service]
ExecStart=/usr/bin/chv-controlplane /etc/chv/controlplane.toml
...
---
# /etc/systemd/system/chv-agent.service
[Unit]
After=network.target chv-controlplane.service chv-stord.service chv-nwd.service
Wants=chv-controlplane.service chv-stord.service chv-nwd.service
```

The `/etc` control-plane unit carries no `ConditionPathExists`. A leftover
drop-in from the Phase 1 lane,
`/etc/systemd/system/chv-controlplane.service.d/agent-node.conf`, supplied
`ConditionPathExists=/etc/chv/controlplane.toml`, which is why the journal
shows repeated skips:

```
Dec 15 07:00:34 node3 systemd[1]: chv-controlplane.service - CHV Control Plane was skipped because of an unmet condition check (ConditionPathExists=/etc/chv/controlplane.toml).
```

node3 also carried the historical loop evidence `Result=exit-code`,
`NRestarts=8872`; node1 was `Result=success`, `NRestarts=0`; node2 ran the
control plane normally (`active`/`enabled`).

**Intervention.** The `/etc` units were removed on node1 and node3 (the
`agent-node.conf` drop-in on both), and systemd reloaded:

```
rm -f /etc/systemd/system/chv-controlplane.service.d/agent-node.conf
rm -f /etc/systemd/system/chv-controlplane.service /etc/systemd/system/chv-agent.service \
      /etc/systemd/system/chv-stord.service /etc/systemd/system/chv-nwd.service
systemctl daemon-reload && systemctl reset-failed chv-controlplane
```

That exposed the snapshot.10 packaged units. With no control-plane config on
the host, `systemctl cat` then reported no `ConditionPathExists` and
`Wants=chv-controlplane.service chv-stord.service chv-nwd.service`, and
restarting `chv-agent` pulled the control plane in, which failed
(`1066-node1-bugdemo.txt`; the same shape was captured on node3):

```
+ systemctl show -p NRestarts,Result,ActiveState,SubState chv-controlplane
Result=exit-code
NRestarts=1
ActiveState=activating
SubState=auto-restart
...
Dec 15 10:52:12 node1 chv-controlplane[3396]: Error: Io(Os { code: 2, kind: NotFound, message: "No such file or directory" })
Dec 15 10:52:12 node1 systemd[1]: chv-controlplane.service: Failed with result 'exit-code'.
```

node2's `/etc` copies are also gone; `final-units.txt` shows every unit on every
node resolving to `/usr/lib/systemd/system` with the snapshot.11 contents
(`ConditionPathExists` present, agent `Wants=` without the control plane). The packages install units under `/usr/lib/systemd/system` and
do not replace the `/etc` copies, and the copies were removed while snapshot.10
was still installed, so the snapshot.11 unit changes were only ever observed on
the packaged units. The shadowing is filed as
[#1078](https://github.com/o3kio/chv/issues/1078); the removal is a disclosed
lab intervention and every #1066 observation in §3 is on the packaged units
after it.

## 3. #1066 — agent-only nodes no longer loop an unconfigured control plane

Verified on the packaged units. There are three role shapes.

**Shape A — agent-only, no control-plane config (node1, node3).** After
installing the snapshot.11 `chv-controlplane` package
(`1066-post2-11.txt`; node3 identical in `1066-post2-13.txt`):

```
$ systemctl cat chv-controlplane | grep -n ConditionPathExists
10:ConditionPathExists=/etc/chv/controlplane.toml
$ grep -n '^Wants=' /lib/systemd/system/chv-agent.service
4:Wants=chv-stord.service chv-nwd.service
$ ls -l /etc/chv/controlplane.toml
ls: cannot access '/etc/chv/controlplane.toml': No such file or directory
$ systemctl start chv-controlplane          # explicit operator start
Result=success
NRestarts=0
ActiveState=inactive
SubState=dead
$ journalctl -u chv-controlplane -n 1
Dec 15 10:53:26 node1 systemd[1]: chv-controlplane.service - CHV Control Plane was skipped because of an unmet condition check (ConditionPathExists=/etc/chv/controlplane.toml).
$ systemctl restart chv-agent
$ systemctl is-active chv-controlplane
inactive
$ systemctl show -p NRestarts chv-controlplane
NRestarts=0
```

node3's capture is the same with its own timestamps (skip at `10:53:33`,
`inactive`, `NRestarts=0`).

**Shape B — agent-only host that *has* the packaged config but no role
(`1066-shape-c.txt`).** The packaged
`/etc/chv/controlplane.toml.dpkg-dist` was copied to `/etc/chv/controlplane.toml`
on node1 (the "installed every package" shape) and `chv-agent` restarted:

```
$ systemctl is-active chv-controlplane chv-agent
inactive
active
$ systemctl show -p NRestarts chv-controlplane
NRestarts=0
```

The copy was then removed. The control plane stays inert because the unit is
no longer pulled in by the agent at all; the condition is defence in depth
rather than the primary guard here.

**Shape C — control-plane host (node2).** `chv-controlplane` stays
`active`/`enabled`, `/health` returns `{"status":"ok"}` after the restart in
§6 row 8, and `chvctl node list` shows both agents `TenantReady`/`healthy`.

Final state on all three nodes: `systemctl cat chv-controlplane` resolves to
the packaged unit with `ConditionPathExists` present and `NRestarts=0`; the
agent `Wants=` is `chv-stord.service chv-nwd.service`; node1/node3 run
`agent`/`stord`/`nwd` only and node2 runs the control plane only.

## 4. #1071 — the generated NoCloud user-data no longer trips cloud-init's schema check

`ssh_authorized_keys: []` is omitted from the default `user-data`. One guest
was created through the normal path specifically for this check
(`stage2-1071`, `d9fd2ad65067de001ba40973b963bfe2`, node1,
`1071-boot.txt`):

```
# console reads at 11:47:32, 11:47:34 and 11:48:06 (excerpts, 1071-boot.txt)
$ wc -c console.log
66691
$ grep -c 'Linux version' console.log
1
$ grep -c 'schema.py' console.log
0
$ grep -ci 'schema validation' console.log
0
$ grep -ci ssh_authorized_keys console.log
0
$ grep -c 'Cloud-init v.* finished' console.log
1
$ grep -c 'login:' console.log
1
$ grep -m1 'Hypervisor detected' console.log
[    0.000000] Hypervisor detected: KVM
$ grep -m1 'Cloud-init v.* finished' console.log
[   31.155313] cloud-init[980]: Cloud-init v. 26.1-0ubuntu1~24.04.1 finished at Tue, 15 Dec 2026 11:47:39 +0000. Datasource DataSourceNoCloud [seed=/dev/vdb].  Up 31.14 s
```

So the guest boots (one kernel banner, `Hypervisor detected: KVM`), reaches
cloud-init and a login prompt, and the console has no `schema.py`, no schema
validation failure and no `ssh_authorized_keys` mention. The guests in §6 row 3
booted the same way (one banner each, no `BOOT_DID_NOT_EXECUTE`).

## 5. #1070 — authority-unknown fragments retire once and are quarantined

Verified on node3 with a deliberately created stale projection.

**Setup.** VM `2b2ec94904d2f79d49c1fd70f6962701` was created on node3, booted,
its VMM was killed, and its control-plane `vms` row was deleted with SQL
(backup `/tmp/controlplane.db.pre-1070.bak`), so the CP no longer listed it.
The first attempt removed the agent's Core row outright; that left dangling
references and the agent refused to start
(`activating`, `Operations(Store(Integrity("foreign_key_check reported an
invalid reference")))`, `cleanup-integrity.txt`), which is the correct
fail-closed answer to a corrupted store. The supported shape is a tombstone, so
the Core row was restored from a backup and soft-deleted instead:

```
before [('2b2ec949…', None)]
after  [('2b2ec949…', '2026-12-15T11:03:11.776Z')]
fk_check []
authority_listed 0
```

The live NodeCache still carried the `vm_fragments` projection, which is the
#1070 shape.

**Observed on the next agent start** (exactly one retirement and one
quarantine, no batch refusal; excerpts, ids shortened):

```
WARN cellhv_core_startup: live NodeCache references VMs the Core authority does not know — a stale projection or a restored legacy cache was NOT imported; the Core database is authoritative and the on-disk cache will not be overwritten by the startup rebuild unadopted=["2b2ec94904d2f79d49c1fd70f6962701"]
WARN chv_agent_core::startup_retirement: quarantined orphaned VM runtime directory vm_id=2b2ec949… from=/var/lib/chv/agent/vms/2b2ec949… to=/var/lib/chv/agent/orphaned-vms/2b2ec949…-1797332591905
WARN chv_agent_core::startup_retirement: retiring authority-unknown VM fragment from the NodeCache projection vm_id=2b2ec949… generation=1 reason=authority_unknown
```

Cache and filesystem afterwards (`1070-step8-node3-verify.txt`,
`1070-step9-node3-retiredshape.txt`):

```
fragments []
gens {}
retired_count 1

{
 "2b2ec94904d2f79d49c1fd70f6962701": {
  "generation": "1",
  "retired_unix_ms": 1797332591905,
  "reason": "authority_unknown"
 }
}

700 chv:chv /var/lib/chv/agent/orphaned-vms
775 chv:chv /var/lib/chv/agent/orphaned-vms/2b2ec949…-1797332591905
640 chv:chv /var/lib/chv/agent/orphaned-vms/2b2ec949…-1797332591905/ebaa4c91….img
```

The live `vms/` directory no longer contains the id. A **later** agent restart
(restart at `12:04:04`; 60 s journal window `12:03:30`–`12:04:30`)
logged zero `retir|quarantin|orphan` matches and left `fragments 0` /
`retired 1` (`1070-step12-node3-restart-window.txt`).

**Limits of this verification.** The plan's second verification leg — the
pre-existing `2f44be0b…` orphan — is **not** demonstrated. The node3 capture
has 5,034 `dropping permanently undeliverable` warnings for `2f44be0b…` in the
pre-10:52 sample (last at `06:59:53`, quoting `vm with id
2f44be0b687a3cf02ea0d1fc889874c3 not found`); the post-07:00 sample has zero
such warnings and 8 `skipping vm runtime dir without a parseable ch.pid` lines
for the same id (first at `07:00:13`) (`2f44be0b-journal.txt`). The drop
warnings had stopped after 07:00 while the runtime directory remained. At the
#1070 post-setup check, the projection contained only the synthetic
`2b2ec949…` fragment, so the startup retirement had nothing to retire for
`2f44be0b…` and did not quarantine its directory (it remained in `vms/` until
the row-12 cleanup). The authority-known guard was not separately exercised in
the lab; it is covered by the unit tests in #1070. The synthetic tombstone
fixture exercises the code path; it does not replace the plan's
existing-orphan leg.

**Disclosure.** This is an intervention: the CP row was deleted with SQL
(backup `/tmp/controlplane.db.pre-1070.bak`), the Core row was restored from
`/tmp/core.db.pre-1070.bak` and then soft-deleted, and the runtime directory
was later removed with the row-12 cleanup. No product code was patched to make
the shape appear.

## 6. Stage 2.2 matrix

Commands ran from node2 against `http://127.0.0.1:8080` unless noted; guest
image `/var/lib/chv/images/noble-lab.raw` (3.5 GiB, copied to node1 for this
lane). Every create used `--disk-size-gb 4` (≥ the seed image). Names in
parentheses are the raw capture files from the lane run; the quoted output in
the table and in §2–§5 is taken from them.

| # | Scenario | Result | Evidence |
|---|---|---|---|
| 1 | 3-node package deploy and enrollment | **pass** | snapshot.11 installed on all three nodes (§1); `chvctl node list` `TenantReady`/`healthy`/`schedulable=true` and `6` vCPU / `7.8 GiB` on node1/node3 (`row1-nodes.json`); both agents `enrolled True` with distinct identity generations (`g1797317274083-16d816e8e4ae` on node1, `g1797318096823-e817ba7fd316` on node3, `row8-restart2.txt`); no control-plane restart loop on either agent-only node (§3). node2 is the control plane, not an enrolled node in this topology, so "three nodes enrolled" from the plan is two enrolled agents here |
| 2 | CPU/memory inventory and placement | **pass** | inventory reported 6 vCPU / 7.8 GiB per node; an explicit 64-vCPU request on node1 was refused `409 PLACEMENT_UNSATISFIABLE` ("node node1 has 0 vCPU committed of 6; 64 requested"); `--placement least-allocated` created `stage2-auto` on node1 (`row2-placement.txt`) |
| 3 | Guest lifecycle on each agent node | **partial — defect #1079; stop/start completed only after manually killing the VMM** | both nodes: create → 1 kernel banner, `BOOT_DID_NOT_EXECUTE` absent → stop → **the stop reports `Stopped` while the `cloud-hypervisor --no-shutdown` process is still alive** → `sudo kill <pid>` → `chvctl vm start` (fresh banner, login prompt) → reboot (banner count `1→2`, login prompt) → delete. Console captures: `row3-console.txt`, `row3-lifecycle2-node1.txt`, `row3-lifecycle2-node3.txt`, `row3-stop2-node1.txt`, `row3-stop2-node3.txt`, `row3-delete2-node{1,3}.txt`. Volumes stay detached by design (§8, #1080) |
| 4 | Second concurrent guest on the other node | **pass** | `stage2-auto` (1 vCPU/1 GiB) on node1 and `stage2-l3` (2 vCPU/2 GiB) on node3 ran simultaneously (`row4-accounting.txt`); per-node accounting `cpu_committed=1`/`memory_committed=1073741824` on node1 and `cpu_committed=2`/`memory_committed=2147483648` on node3; both consoles independent (no cross-node interference observed) |
| 5 | Volume lifecycle, local class | **partial — #1080 (create/delete refused) and #1081 (cross-node attach accepted then rejected)** | `chvctl volume create stage2-refusal-probe --node node1 --size 4G` is **refused** `400 BAD_REQUEST "volume create is not supported on core-managed nodes"` (`row5-create-refusal.txt`) and `chvctl volume delete` is refused `400 BAD_REQUEST "volume delete is not supported on core-managed nodes"` (`row12-volume-deletes.txt`). Same-node attach/detach through `POST /v1/volumes/mutate` **works**: `200` + `AttachVolume-4e1e2d1…` → agent `hot-adding disk via ch api`, `vm-config.json` gains the disk, operation `Succeeded`; detach → `DetachVolume-d764234…`, `hot-removing device`, config back, `Succeeded` (`row5-attach3.txt`, `row5-detach3.txt`). A **cross-node** attach (volume on node3, VM on node1) is accepted `200` (`row5-attach2.txt`); the operation is `RetryPending`/`AGENT_REJECTED` (`row5-crossnode-detach.txt`) and later terminal `Failed`/`DISPATCH_FAILED` with `resource vm … was not found` (`row5-crossnode-op.txt`); the following detach clears the volume's attachment (`row5-crossnode-detach.txt`), leaving the volume present. The same-node attach target `e1a41c54…` is the `stage2-host-disk` volume row (`row5-attach3.txt`, `row5-detach3.txt`); it was not created with `chvctl volume create`, which is refused (#1080). The cited captures do not include its originating VM create/delete, so no parent VM ID is asserted. No `chvctl` attach/detach verb exists (`chvctl volume --help` lists list/create/snapshot/clone/force-reclaim-clone-target/delete/force-release-lease, `rows12-nodes.txt`) |
| 6 | Network attach and guest network stage | **pass** | `stage2-auto` NIC `10.200.0.167/24`, MAC `02:81:6f:e4:31:ee`, `network-default`, `internal`; tap device `UP` and `chvbr0 UP 10.200.0.1/24` on node1; guest `ens3` renamed from `eth0` and cloud-init printed `ens3 … 10.200.0.167 … 02:81:6f:e4:31:ee`; cloud-init finished on `DataSourceNoCloud` (`row6-network.txt`, `row3-console.txt`). No external reachability, DHCP, DNS or fabric claim |
| 7 | Failure: one agent node offline | **pass** | `systemctl stop chv-agent` on node1: at 20 s `TenantReady degraded sched=False derived=suspect`, at 30 s `… unreachable sched=False`, at 60 s `Unreachable unreachable sched=False` (`row7-offline2.txt`); explicit create refused `409 NODE_NOT_SCHEDULABLE` ("lifecycle state is Unreachable"); auto placement created `stage2-offline-auto2` on node3 (`row7-create2.txt`); after `systemctl start chv-agent` the node reported `TenantReady healthy sched=True derived=healthy` from the first 10 s sample onwards (`row7-recovery2.txt`). During an earlier pass of this lane node1 crossed the #1080 disk-pressure threshold: `disk pressure detected … disk_available_bytes=5044428800 threshold_bytes=5368709120` and `state transition from=TenantReady to=Degraded`, followed on the next reconcile tick by `recovered from Degraded, transitioning to TenantReady` (`row7-diskpressure.txt`); #1080 records the operator-observed `Degraded`/`schedulable=false` placement refusals |
| 8 | Failure: control-plane restart mid-session | **pass** | `systemctl restart chv-controlplane` on node2; `/health` `{"status":"ok"}`; both agents logged `control plane contact lost, attempting reconnection` at `11:44:46` and `connected to control plane` at `11:44:51`; no re-enrollment (`enrolled True`, same per-node certificate path before and after), `observed_generation` unchanged (`0`), nodes stayed `TenantReady`/`healthy` (`row8-restart2.txt`) |
| 9 | Failure: agent restart mid-guest | **pass** | with `stage2-auto` running, `systemctl restart chv-agent`: the same VMM PID `9979` was still `cloud-hyperviso` with `etime 01:30` ten seconds after the restart, the new agent logged `adopted running vm after agent restart; console capture resumed … pid=9979` and `recovered adopted vm runtime record … state=Running`, and the console file kept growing (`after=65639` bytes, up from `65535` in `row3-console.txt`) (`row9-agent-restart2.txt`). No power-state change was observed; the guest was not rebooted |
| 10 | Live-migration preflight refusals | **refusal-only, pass** | without `--pause-first` the CLI refuses locally with exit `1`: `Error: Usage error: live/concurrent-write migration is not supported until #394 is proven; pass --pause-first to run a stop-the-world migration`; with `--pause-first` it prints `VM … migrating to node node1.` and exits `0`, then the task is `MigrateVm Failed MIGRATION_FAILED` / `unauthorized: disk migration requires a dedicated migration signing secret, but none is configured on the control plane; set [migration].signing_secret_file (or CHV_MIGRATION_SIGNING_SECRET). Refusing to dispatch an unauthorized migration` (`row10-migration2.txt`). **No migration executed**; the signing secret and shared-storage prerequisites are E09 gaps |
| 11 | Fabric/network extension | **gap** | nwd's packaged `/etc/chv/nwd.toml` has four lines and no `[fabric]` section; the agent logs `failed to fetch fabric identity from nwd … fabric overlay requested but the fabric provider is disabled in nwd configuration (INVALID_ARGUMENT)` — 7 occurrences in the final 5-minute window (`row11-fabric.txt`). Nothing fabric-related is tested |
| 12 | Evidence hygiene | **pass with intervention** | final state: `chvctl vm list` empty; `chvctl volume list` shows 22 volumes, all boot-disk rows, with no `stage2…` name, and the `volumes` table has 39 rows (22 boot disks + 17 standalone `data` volumes) with none named `stage2…` (`row12-volumes-table.txt`); `volume_lease` has 22 rows over 6 volumes, all in state `held` (grouped capture `d5nfs` 2, `e07nfs` 4, `e2e-nfs` 6, `e978nfs` 5, `recheck949` 3, `recheck955nfs` 2), none in this lane's `stage2…` namespace (`row12-leases.txt`), and no lane volume row remains (`stage2_volumes 0`, `row12-final.txt`); `vms/` and `orphaned-vms/` empty on node1/node3; `/` free 19 GB (node1) / 21 GB (node3); agents `active`, `NRestarts=0`; nodes `TenantReady healthy sched=True` (`row12-final.txt`). Cleanup needed SQL for the CP volume rows and `rm -rf` for retained artifacts because volume delete is refused on core-managed nodes (#1080) |

## 7. Defects filed from this lane

| Issue | Title | Evidence |
|---|---|---|
| [#1078](https://github.com/o3kio/chv/issues/1078) | install: `/etc/systemd/system` unit copies shadow package upgrades on mixed tarball+package hosts | §2: `systemctl cat` resolved to the `/etc` copies before the upgrade; the copies were removed while snapshot.10 was installed (pre-state captures), so the snapshot.11 units were only ever observed from `/usr/lib/systemd/system` (`final-units.txt`) and the packages did not displace the `/etc` copies |
| [#1079](https://github.com/o3kio/chv/issues/1079) | agent: graceful VM stop has no timeout and reports `Stopped` while the VMM keeps running | §6 row 3: `StopVm Succeeded` and `desired Stopped observed None power Stopped` (`row3-stop2-node1.txt`, `row3-stop2-node3.txt`), while `cloud-hypervisor --no-shutdown` PID `111436` (node3) / `9979` (node1) was still alive; the console is truncated and `start` re-spawns a fresh VMM |
| [#1080](https://github.com/o3kio/chv/issues/1080) | core-managed: volume delete is refused, so VM-delete-retained disks have no reclaim path and nodes degrade on disk pressure | §6 rows 5/7/12: `volume create` returned `400 BAD_REQUEST "volume create is not supported on core-managed nodes"` (`row5-create-refusal.txt`) and `volume delete` returned the same code with `"volume delete …"` (`row12-volume-deletes.txt`); retained 4 GiB disks took node1 to `disk_available_bytes=5044428800` (below the `5368709120` threshold) with `disk pressure detected` and a `TenantReady to Degraded` transition. The issue records the operator-observed `Degraded`/`schedulable=false` state and the manual artifact removal that cleared it |
| [#1081](https://github.com/o3kio/chv/issues/1081) | bff: cross-node volume attach is accepted, dispatched to the volume's node, rejected there, and retried until terminal `DISPATCH_FAILED` | §6 row 5: HTTP 200 + `AttachVolume-3d882951…`, CP shows the volume attached to a VM on another node, the volume's node answers `AGENT_REJECTED`/`RetryPending` and the operation ends `Failed`/`DISPATCH_FAILED` with `resource vm … was not found`; same-node attach on the same build succeeds |

`#1079` is a lifecycle-authority inconsistency and a resource leak (the disk is
intact; nothing was lost). The workaround used to continue the lifecycle rows
was to kill the VMM by PID and then `chvctl vm start`. `#1081` is not a
data-loss path: the local artifact was never opened by the other node.

## 8. Cleanup and final state (row 12)

All lane VMs except the #1070 fixture were deleted with `chvctl vm delete`;
the fixture's CP row was deleted and its Core row tombstoned with SQL (§5).
Because #1080 leaves no product path to reclaim the retained artifacts, the
following disclosed interventions were needed after the evidence above was
captured:

- **Control-plane volume rows.** Thirteen volume rows were deleted with
  SQL from `volumes`, `volume_observed_state` and `volume_desired_state` (eight
  in the first cleanup, four after the matrix re-run, and the `stage2-1071`
  disk). The eight are lane volume rows from the earlier lane creates
  (`row12-volume-deletes.txt` lists their ids; `row5-attach.txt` /
  `row5-detach.txt` show two of them attached to a lane VM; `ebaa4c91…` is the
  #1070 fixture's disk, `1070-step9-node3-retiredshape.txt`); the four
  post-re-run rows are
  `b6ce95e8…` (`stage2-auto-disk`), `d2da36e2…` (`stage2-l3-disk`),
  `f922e731…` (`stage2-offline-auto2-disk`) and `e1a41c54…`
  (`stage2-host-disk`, the row-5 same-node attach target)
  (`row12-preliminary.txt`). `chvctl volume delete` was attempted for the first
  eight and was refused for each; the refusal is node-wide (#1080), so the
  remaining rows were removed the same way. Neither attach target was created
  with `chvctl volume create`, which is refused (#1080).
- **Runtime directories.** `rm -rf` removed every lane VM runtime directory,
  the #1070 quarantine directory
  `orphaned-vms/2b2ec949…-1797332591905`, and the pre-existing node3
  directories `2f44be0b…` (#1065 orphan) and `7f99195b…` (retained rc.19
  artifact). The latter two predate this lane and are not lane output; they are
  disclosed because their removal is what makes the final `vms/` empty.
- **Core attachment rows.** An over-delete of Core attachment rows during the
  first cleanup made the agent refuse to start with
  `Operations(Store(Integrity("VM 44846bb5d94c53d3df10ca05c3981715 attachment rows disagree with definition_json")))`
  (`cleanup-integrity.txt`). The rows were re-inserted from the VM
  `definition_json` with the store's columns (`attachment_id`, `vm_id`, `kind`,
  `provider_ref`, `requested_state='attached'`, `observed_state='unknown'`,
  `resource_version=1`); the repaired rows and a clean `PRAGMA
  foreign_key_check` are captured in `final-core-attachments.txt` (the insert
  statement itself was not retained).

Final observations (`row12-final.txt`, `final-units.txt`):

```
node1  TenantReady healthy sched=True  cp=inactive/disabled  agent/stord/nwd=active             restarts=0
node2  (control plane)                 cp=active/enabled     agent/stord/nwd=inactive/disabled  restarts=0
node3  TenantReady healthy sched=True  cp=inactive/disabled  agent/stord/nwd=active             restarts=0
all nodes: FragmentPath=/usr/lib/systemd/system/chv-*.service, cp_condition=1,
           agent_wants=Wants=chv-stord.service chv-nwd.service

chvctl vm list                   → No items found.
chvctl volume list               → 22 volumes, all `*-disk` boot-disk rows, 0 named stage2…
volumes table                    → 39 rows = 22 boot-disk rows (`volume_kind` null)
                                   + 17 standalone `data` volumes; 0 named stage2…
volume_lease                     → 22 rows over 6 standalone volumes, all `held`
/var/lib/chv/agent/vms/          → 0 entries (node1, node3)
/var/lib/chv/agent/orphaned-vms/ → 0 entries (node1, node3)
/ free                           → 19 GB (node1), 21 GB (node3)
```

The 22 lease rows reference 6 of the 17 standalone `data` volumes
(`row12-leases.txt`, `row12-volumes-table.txt`), all in state `held`: `d5nfs` (2 rows),
`e07nfs` (4), `e2e-nfs` (6), `e978nfs` (5), `recheck949` (3),
`recheck955nfs` (2) (grouped by volume and state); none is in this lane's
`stage2…` namespace. No lane volume row remains in either class
(`stage2_volumes 0`, `row12-final.txt`, `row12-volumes-table.txt`). They were left untouched: the packaged
`chvctl volume force-release-lease` help states that it clears only `suspect`
or `fenced` leases and that "a healthy `held` lease is refused"
(`row12-force-release-help.txt`), so force-release is not a product path for
these held leases and no lane operation required one. The repaired Core
attachment rows belong to the tombstoned VM `44846bb5…` (`deleted_at` set) and
are captured with an empty `PRAGMA foreign_key_check` in
`final-core-attachments.txt`; `final-core-vm44846.txt` shows `vms_count 17` and
`attach_count 35`. node2's `/health` returned `{"status":"ok"}` after the
restart in row 8.

## 9. What this lane does not prove (#480 stays open)

- **Not the full #480 set.** Fabric/network extension (row 11) is a gap;
  volume lifecycle (row 5) covers the local class only through the mutate API,
  with standalone create/delete unsupported on core-managed nodes (#1080) and
  cross-node attach defective (#1081).
- **Not E07 storage qualification.** No NFS class lifecycle, no snapshot/clone,
  no E07 mount, no shared-storage cell. The E07 agent-side `[storage.nfs]`
  surface still has nothing mounted on either agent.
- **Not E08 volume migration.** Blocked by #893; there is no `chvctl`/BFF
  offline-volume migration verb or preflight, so row 10 cannot include it.
- **Not E09 live migration.** Row 10 is refusal-only; no migration ran, and
  the signing secret / shared-storage prerequisites are absent from this lab.
- **Not network continuity across migration** and not **fabric extension
  across distant nodes**; there is no product path to exercise either (E03
  owns VLAN; the fabric provider is disabled in the packaged config).
- **Not the remaining #480 failure legs.** Storage disconnect during a copy,
  cancel-mid-operation, a second writer, 5 nodes, host reboot/power cut
  (#1059), and long-run soak were not run. The three events here (one node
  offline, one control-plane restart, one agent restart) are single events, not
  blackout-SLO, rolling-upgrade or HA tests.
- **Not density or performance.** Two concurrent guests is not a density test
  and no CPU/memory/IO measurement is claimed.
- **Not a data-plane proof.** Guest boot proves the firmware/kernel/console and
  cloud-init network stage only; tenant reachability, DHCP/DNS, workload
  traffic and isolation remain policy-gated.
- **Not production or hardware KVM.** Everything above ran on nested KVM in
  the lab, from a locally built snapshot package; the stable `v0.4.0` blockers
  (rc.20 line, exact-tag real-KVM lane, CI fresh-host lane, support matrix,
  Stage C window completion) are unchanged.
