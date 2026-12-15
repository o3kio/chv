# Snapshot.10 lab re-check — #1064 boot-liveness window and #1065 report drop

Status: **lab re-check after the #1064 and #1065 fixes; both behaviours observed
on the failure host (node3). No qualification claim.**

Environment: this repository's nested-virt lab, three L2 nodes on one host.
This is lab evidence only: no production, KVM-hardware, shared-storage or
performance qualification is claimed, and the tenant data plane remains
policy-gated (no reachability/DHCP/DNS/IP claim). "KVM" below means
`Hypervisor detected: KVM` inside the nested guest, not bare-metal KVM.

| Node | Address | Role |
|------|---------|------|
| node1 | 192.168.122.11 | agent (+ guests) |
| node2 | 192.168.122.12 | control plane / BFF |
| node3 | 192.168.122.13 | agent (+ guests) — the host that hit #1064 |

This re-check follows the 2026-12-15 refresh
([`2026-12-15-phase1-three-node-refresh.md`](2026-12-15-phase1-three-node-refresh.md)),
which recorded the snapshot.9 build and filed #1064/#1065.

## 1. Build under test

- `main` merge commit: `e3302e15` — `fix(agent): drop permanently
  undeliverable direct reports (#1065)`, on top of `ad0beccd` (#1067) and
  `56e53a0c` (`#1064`).
- Package version: `0.4.0~snapshot.10.20261215.ge3302e15` (all four packages on
  all three nodes).
- `chv-agent` and `chv-controlplane` report
  `0.4.0 (commit e3302e15, build 2026-12-15, channel nightly)`; `chvctl
  --version` prints `0.4.0` without the commit suffix.
- Package SHA256 (verified on every node before install):

  | Package | SHA256 |
  |---|---|
  | `chv-controlplane_0.4.0.snapshot.10.20261215.ge3302e15_amd64.deb` | `7ada4aebcaf7aae741595f34c7de71efc31284f1654226f2afdfb2ca8cbaeedb` |
  | `chv-node_0.4.0.snapshot.10.20261215.ge3302e15_amd64.deb` | `094d1fe8940f2855e9fdec278e23e82df85a4bd2b61d994ea6cbed0be99862f8` |
  | `chvctl_0.4.0.snapshot.10.20261215.ge3302e15_amd64.deb` | `5c4c264312cc7d1400e082b23a8cdf05656405fd2462e74e87e7cce6c3ac4dad` |
  | `chv-monitor-agent_0.4.0.snapshot.10.20261215.ge3302e15_amd64.deb` | `dc48d96115e13e3dbf0d30caa7584e6a1b0dc9ef80b34f2ac4ab039d2ff14234` |

- Boot-liveness window: agent default **60 s** (`boot_liveness_timeout_secs`
  absent; no override used in this lane).
- No tarball was built for this lane; it exercises the `.deb` path only.
- BFF health on node2: `GET http://127.0.0.1:8080/health` → `200` (4 s after
  start).

## 2. Upgrade procedure and preserved state

Pre-upgrade state captured per node at 06:40Z: all nodes on
`0.4.0~snapshot.9.20261215.gab3230e5`, `chv-monitor-agent` inactive everywhere,
no Cloud Hypervisor process, node1 `node_id = "node1"`, node3
`node_id = "node3"` (node2 hosts the control plane and has no `agent.toml`).
Node3's `/var/lib/chv/agent/vms` held four runtime directories:
`0ea348e9…`, `2f44be0b…` (the #1065 orphan), `7f99195b…` (the retained rc.19
artifact from the 2026-12-13 lane) and `a6ae5dc3…`. Node1 held `2c8f0313…`.

Per node:

```bash
sudo tar -czf /root/chv-pre-snapshot10-etc-2026-12-15.tar.gz /etc/chv
sudo chmod 600 /root/chv-pre-snapshot10-etc-2026-12-15.tar.gz
sudo systemctl stop chv-agent chv-stord chv-nwd chv-controlplane chv-monitor-agent
sudo dpkg --force-confold -i /tmp/chv-snapshot10/*.deb
```

The backups are 10,181 (node1), 24,033 (node2) and 10,181 (node3) bytes, mode
0600. Restart order: node2 `systemctl start chv-controlplane` (health `200`),
then node1/node3 `systemctl start chv-stord chv-nwd chv-agent`.

Result: both identities survived and enrolled — `chvctl node list` reports
`node1` and `node3` as `TenantReady` / `healthy` / `schedulable` with no VM
rows; node3 still has `node_id = "node3"`.

## 3. #1064 — a create on the failure host now succeeds

`lab-n3-p3` (`vm_id` `5dbabe4443fbc3758209596f35bf24f1`, image `e01-target-only`,
4 GiB disk) was created on node3 at 06:42:28Z. The core journal on node3 records
the execution, not just the control-plane submit ack:

| Event | Timestamp (Z) | Delta |
|---|---|---|
| agent accepted `create_vm` in the core journal | 06:42:29.131 | — |
| cloud-hypervisor spawned, `vm.boot` issued | 06:42:42.538 / .592 | 13.407 s after accept |
| `create_vm` completed `succeeded` | 06:42:56.231 | 27.100 s after accept |

The gate therefore observed the banner and the operation completed with no
`BOOT_DID_NOT_EXECUTE` and no liveness error in the agent journal. This is the
same host and image as the snapshot.9 false failure, which returned at 15.082 s
with `BOOT_DID_NOT_EXECUTE` while the guest had executed. The 27.100 s create
splits into 13.407 s from acceptance to VMM spawn (pre-boot materialisation)
and 13.693 s from spawn to completion; the 60 s window was not exhausted.

Console evidence for that boot (`console.log` was 19,062 bytes when read ~30 s
after the create; later truncated by the graceful stop, see §4):

- `[    0.000000] Linux version 6.8.0-147-generic … #147-Ubuntu` (line 4)
- `[    0.000000] Hypervisor detected: KVM` (line 28)
- cloud-init `ci-info` interface output at guest time `[   14.7 s]` and a
  cloud-init schema-validation warning at guest time 14.8 s — guest userspace
  executed, not just the VMM. The schema warning is pre-existing (the
  snapshot.9 node1 console has the same line), did not block this boot, and is
  tracked in #1071.

`chvctl vm get` reported `power_state Running`, `power_state_source desired`,
`health Unknown` (documented #1032/#1062 residual for core-observed health),
and the create task `Succeeded`.

## 4. #1064 — stop/start timing on the same VM

| Verb | Accepted (Z) | Completed (Z) | Duration |
|---|---|---|---|
| `stop_vm` | 06:43:45.127 | 06:43:52.890 | 7.763 s |
| `start_vm` (fresh boot, same VMM) | 06:44:07.128 | 06:44:12.720 | 5.592 s |
| `delete_vm` | 06:44:37.131 | 06:44:37.322 | 0.191 s |

The start logged `booting vm via ch api` and `respawning console broadcaster`,
then completed with no `BOOT_DID_NOT_EXECUTE`; the post-start `console.log` is
142,152 bytes / 761 lines and contains one fresh `Linux version` banner. The
start path has no image materialisation, which is why it is ~5.6 s versus the
27.1 s create.

After delete: `chvctl vm list` is empty, volume `lab-n3-p3-disk`
(`a18641e8…`) is `Detached`, and node3 has no `cloud-hypervisor` process. The
VM runtime directory is retained (the expected #974 artifact-retention
behaviour, not a lane failure); the separate stale runtime-map record and
per-tick warning are #1070 (§5). The console log survived because the last
power-state verb before the delete was a start, whereas a graceful stop
truncates it.

## 5. #1065 — the reconnect churn is gone

Baseline on node3 with snapshot.9, over 60 s before the upgrade:

- `dropping permanently undeliverable …` — 12
- `control plane contact lost` — 12
- the drop subject was `2f44be0b687a3cf02ea0d1fc889874c3`, an empty runtime
  directory with no control-plane VM row

After snapshot.10, over 60 s during which the create/stop/start lanes ran:

- `dropping permanently undeliverable …` — 12 (one per ~5 s report tick)
- `control plane contact lost` — 0
- `connectivity restored` — 0
- the only drop subject is still `2f44be0b…`

So the permanent `NOT_FOUND` no longer clears the telemetry client, records a
connectivity failure, or re-enqueues. The remaining once-per-tick warning is
the #1070 residual (the stale agent runtime record itself is not reclaimed),
not a reconnect loop.

## 6. Lab interventions (disclosed)

- node1/node3 keep the `#1066` workaround drop-in
  `/etc/systemd/system/chv-controlplane.service.d/agent-node.conf` with
  `ConditionPathExists=/etc/chv/controlplane.toml`, so the agent nodes do not
  run a control plane. The unit file itself is not masked.
  `NRestarts` on `chv-controlplane` is historical loop evidence (29,739 on
  node1, 8,872 on node3) and did not advance during the lane.
- The orphan runtime directories named in §2 were left untouched; deleting them
  is not part of this lane.

## 7. What this proves

- On the host that produced the false #1064 failure, a create with the default
  boot-liveness window completes `succeeded` and the guest prints the kernel
  banner and cloud-init output.
- A start of the same VM completes in 5.592 s with a fresh banner and no typed
  boot failure.
- The #1065 direct-report fix stops the ~5 s connectivity loss/restore pair for
  a permanently refused message; only the bounded drop warning remains.
- Package upgrade with `dpkg --force-confold` preserves node identity,
  enrollment and the runtime directories on all three nodes.

## 8. What this does not prove

- No production, bare-metal or KVM-hardware qualification. This is nested KVM
  on a lab host.
- Only node3 ran the create/start lane. Node1 was upgraded and enrolled but not
  exercised with a guest in this lane.
- The boot-liveness gate still proves only that the kernel banner appeared; it
  does not prove the full data plane, networking reachability, DHCP/DNS or
  login. The tenant data plane remains policy-gated.
- The `1..=120` config bounds, `0` rejection and the unrepresentable-duration
  `checked_add` error path are unit-tested only (normal `checked_add` runs on
  every boot).
- No true non-executing boot was injected. The fail-closed
  `BOOT_DID_NOT_EXECUTE` path, the 150 s start/reboot dispatch deadline, and
  the pending-generation-before-first-poll cancellation path are unit-tested
  only.
- No snapshot/clone, migration, NFS or multi-host lanes were run here; those
  remain E04/E07/E08/E09 work.
- The stale-runtime-record reclamation and the per-tick warning cadence are
  **not** fixed; they are tracked in #1070.

## 9. Commands used

```bash
# package build (repo root, after the #1069 merge)
CHV_GIT_SHA=$(git rev-parse --short HEAD) CHV_RELEASE_CHANNEL=nightly \
  cargo build --workspace --release
CHV_PKG_PRERELEASE="snapshot.10.20261215.ge3302e15" \
  ./scripts/build-packages.sh --skip-build

# per-node upgrade
sudo tar -czf /root/chv-pre-snapshot10-etc-2026-12-15.tar.gz /etc/chv
sudo chmod 600 /root/chv-pre-snapshot10-etc-2026-12-15.tar.gz
sudo systemctl stop chv-agent chv-stord chv-nwd chv-controlplane chv-monitor-agent
sudo dpkg --force-confold -i /tmp/chv-snapshot10/*.deb

# lane
chvctl vm create lab-n3-p3 --node node3 --image e01-target-only --disk-size-gb 4
chvctl vm stop 5dbabe4443fbc3758209596f35bf24f1
chvctl vm start 5dbabe4443fbc3758209596f35bf24f1
chvctl vm delete 5dbabe4443fbc3758209596f35bf24f1

# execution evidence (agent host)
sudo sqlite3 -header -column /var/lib/chv/agent/core.db \
  "select kind,status,accepted_at,completed_at,error_json from operations order by rowid desc limit 4;"
sudo wc -lc /var/lib/chv/agent/vms/<vm_id>/console.log
sudo journalctl -u chv-agent --since "-61s" --no-pager | grep -c \
  "dropping permanently undeliverable"
```
