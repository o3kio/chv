# Phase 1 three-node lab refresh — 2026-12-15

Status: **package upgrade and a two-agent lifecycle smoke complete; guest boot
demonstrated on the reference image. Three defects filed (#1064, #1065,
#1066). No qualification claim.**

Environment: this repository's nested-virt lab, three L2 nodes on one host.
This is lab evidence only: no production, KVM-hardware, shared-storage or
performance qualification is claimed, and the tenant data plane remains
policy-gated (no reachability/DHCP/DNS/IP claim).

| Node | Address | Role |
|------|---------|------|
| node1 | 192.168.122.11 | agent (+ guests) |
| node2 | 192.168.122.12 | control plane / BFF |
| node3 | 192.168.122.13 | agent (+ guests) |

Networks: management `192.168.122.0/24`, storage `192.168.123.0/24`,
migration `10.77.0.0/24`, tenant `10.90.0.0/24`.

## 1. Build under test

- Base commit: `ab3230e5` (PR #1062, the boot-liveness gate). `main` at
  `91db2531` is the docs-only Phase 1 closure (#1063); the lab binaries are one
  docs commit behind and functionally identical.
- Package version: `0.4.0~snapshot.9.20261215.gab3230e5` (all four packages on
  all three nodes: `chv-controlplane`, `chv-node`, `chvctl`,
  `chv-monitor-agent`).
- `chv-agent`, `chv-controlplane` and `chvctl` report
  `0.4.0 (commit ab3230e5, build 2026-12-15, channel nightly)` on every node.
- The tarball built from the same commit is
  `chv-0.4.0~nightly.20261215.gab3230e5-linux-amd64.tar.gz`
  (SHA256 `496ef7d577c598843d56bd357f76b58bc55e11616c63e98c8cb3287067be8186`).
  The package `SHA256SUMS` was verified on all nodes before install.
- Control-plane schema: `_sqlx_migrations` has 95 successful migrations, latest
  `95 volume snapshot operation identity`; `94 node legacy copy replay` is
  present.
- BFF health on node2: `GET http://127.0.0.1:8080/health` → `200`.
  (`/healthz` is not a route and returns 404.)
- Agents node1/node3: `authority_mode = "core-managed"`,
  `node_id = "node1"/"node3"`.

## 2. Upgrade procedure

The lab used the documented package path (`docs/install/upgrade.md`). Pre-run
state was captured per node (packages, unit states, addresses, `/etc/chv` node
id, runtime VM dirs) at 04:36Z; all nodes were on
`0.4.0~snapshot.8e5efaef` and no Cloud Hypervisor process was running.

Per node:

```bash
sudo tar -czf /root/chv-pre-upgrade-2026-12-15.tar.gz /var/lib/chv /etc/chv
sudo chmod 600 /root/chv-pre-upgrade-2026-12-15.tar.gz
sudo systemctl stop chv-agent chv-stord chv-nwd chv-controlplane chv-monitor-agent
sudo dpkg --force-confold -i \
  chv-controlplane_0.4.0.snapshot.9.20261215.gab3230e5_amd64.deb \
  chv-node_0.4.0.snapshot.9.20261215.gab3230e5_amd64.deb \
  chvctl_0.4.0.snapshot.9.20261215.gab3230e5_amd64.deb \
  chv-monitor-agent_0.4.0.snapshot.9.20261215.gab3230e5_amd64.deb
```

Restart order: node2 `systemctl start chv-controlplane`, wait for `/health`
200, then node1/node3 `systemctl start chv-stord`, `chv-nwd`, `chv-agent`.
`chv-monitor-agent` stayed disabled (not part of the node runtime).

Result: node identity and enrollment were preserved —
`chvctl node list` reports `node1` and `node3` as `TenantReady` / `healthy`,
and the API listed no VMs before the smoke.

## 3. Smoke — node1

Command (run on node2, through the BFF):

```bash
chvctl vm create lab-n1-p1 --node node1 --image e01-target-only --disk-size-gb 4
```

VM `2c8f031391a6145aa662dae1d1c62248`, boot volume
`a4c177504bf08e3404e0ff94428b0c04` (`lab-n1-p1-disk`), core-managed node1.

| Operation | Core accepted → completed (UTC) | Result |
|---|---|---|
| create | 04:48:28.815 → 04:49:07.131 | `Succeeded`; VMM boot call 04:48:53.076 |
| stop | 04:50:32.806 → 04:50:36.523 | `Succeeded` (3.7 s) |
| start | 04:50:46.814 → 04:50:52.439 | `Succeeded` (5.6 s) |
| delete | 04:51:18.807 → 04:51:19.211 | `Succeeded` (0.4 s) |

The retained `console.log` (141,346 bytes) is a complete guest boot:

```text
Linux version 6.8.0-147-generic
Hypervisor detected: KVM
Ubuntu 24.04.5 LTS 2c8f031391a6145aa662dae1d1c62248 ttyS0
2c8f031391a6145aa662dae1d1c62248 login:
```

The image reached `cloud-init.target` and a serial login prompt; the create
succeeded at 14.1 s after the boot call, inside the then-current 15 s boot
liveness window. After delete: `chvctl vm list` is empty, volume
`a4c177504bf08e3404e0ff94428b0c04` is `Detached` on node1, and no
`cloud-hypervisor` process remains.

Note on operation status: the control-plane `CreateVm` row is `Succeeded` at
04:48:28, ~25 s before the VMM boot. That is the documented #945 submit-ack
semantics for lifecycle verbs: an agent ack means the operation was journalled,
and a terminal execution failure is corrected later by the create-effect path
(#1036/#1062). The CLI prints "acceptance is not proof it materialized"; the
console capture and the Core journal — not the early `Succeeded` — are the
evidence here. This is not a new defect.

## 4. Smoke — node3 (including the #1064 false failure)

### 4.1 First create: false `BOOT_DID_NOT_EXECUTE`

```bash
chvctl vm create lab-n3-p1 --node node3 --image e01-target-only --disk-size-gb 4
```

VM `a6ae5dc38592dc456e51438b6bf9f2cf`, boot volume
`10d94ee26aae32ab5d9df58551000db7`.

```text
04:51:28.759 core create_vm accepted
04:51:45.489 booting vm via ch api
04:52:00.571 guest execution was not observed on the serial console within
            the boot liveness window; the VMM is left running
            watermark=0 timeout_secs=15.0
04:52:00.571 VM create materialised the VMM and storage but the boot did not
            execute; retaining the side-effect handles for delete and
            reporting BOOT_DID_NOT_EXECUTE
04:52:02     control plane corrected the operation to Failed / BOOT_DID_NOT_EXECUTE
```

The guest **did** execute: the serial capture (42,972 bytes at the time;
later truncated by the graceful stop) contains
`Linux version 6.8.0-147-generic` and early systemd mounts. It was still
booting when the smoke stopped it, so the banner proves execution, not a
completed boot. The same image on node1 reached login in §3, and a second
node3 create reached cloud-init in §4.2.

This is the #1064 false negative: the fixed 15 s window is marginal on this
nested host (14.1 s on node1, 15.08 s here, 11.0 s in §4.2). The gate itself
behaved as designed, and #1036 retention worked — the VMM and attached volume
were retained, and the later delete converged. No true non-executing boot was
injected, so this run does **not** verify the #1036 negative path.

### 4.2 Lifecycle and the second create

The first VM was then stopped, started and deleted while the guest was still
booting; the three operations were submitted 8 s and 26 s apart and the agent
serialized them under the per-VM lifecycle lock (CLI acceptance is not
completion):

| Operation | Core accepted → completed (UTC) | Result |
|---|---|---|
| stop | 04:52:18.769 → 04:53:21.215 | `Succeeded` (62.4 s; guest was booting) |
| start | 04:52:26.774 → 04:53:35.884 | `Succeeded` (queued behind stop) |
| delete | 04:52:52.780 → 04:53:36.066 | `Succeeded`; deleted last |

Volume `10d94ee26aae32ab5d9df58551000db7` returned to `Detached` on node3.

A second create (`lab-n3-p2`, `0ea348e985e9fc8871ae9f415ebf4a65`, volume
`dc73de5792d26e3e30287ed33f53d0bd`) booted 04:53:26.765 and the core create
completed 04:53:37.761 (11.0 s). The live capture (67,034 bytes during that
boot) showed `Linux version 6.8.0-147-generic` and cloud-init
(`DataSourceNoCloud [seed=/dev/vdb]`, network stage); the graceful stop later
truncated the file to 914 bytes. Stop 04:53:56.798 → 04:54:57.323 (60.5 s),
start 04:54:04.799 → 04:55:02.991 (queued), delete 04:55:02.812 → 04:55:03.180,
all `Succeeded`; volume `Detached`.

Final state: `chvctl vm list` empty on the BFF, all `lab-n*` volumes
`Detached` on their own node, no Cloud Hypervisor processes on node1/node3, and
both agents `TenantReady healthy` after an agent restart.

## 5. Cross-node residency

Each boot volume is a node-local row and artifact: `lab-n1-p1-disk` is
`node1`, `lab-n3-p1-disk` and `lab-n3-p2-disk` are `node3`; the guest images are
under `/var/lib/chv/agent/vms/<vm_id>/` on the owning node only. No shared
storage was configured in this lane, no cross-node volume access was attempted,
and no tenant-network reachability test was run.

## 6. Retention and the deferred #974 leak (measured)

Delete retains the boot volume by design (#792): the row returns to `Detached`
and the backing image stays on the node. On a core-managed node there is no
product `DeleteVolume` (the API refuses it), so the artifact cannot be reclaimed
through the product. The #974 remaining-scope decision is deferred past stable;
this run measured the consequence:

- node1: `/var/lib/chv/agent/vms` = 3.5 GiB after one deleted 4 GiB sparse VM.
- node3: 11 GiB after the two deleted smoke VMs, the materialised rc.19
  directory `7f99195b…` (3.5 GiB), and the empty pre-existing orphan
  `2f44be0b…` (4 KiB).

The Core store keeps `vms` tombstones (`deleted_at` set; 20 rows on node3, none
live), which is distinct from the API's empty `vm list`. Do not reuse these
nodes indefinitely without reclaiming capacity; #974 owns the product fix.

## 7. Defects filed during the lane

| Issue | Priority | Finding |
|---|---|---|
| #1064 | p1 | The 15 s boot-liveness bound false-fails a legitimate nested-KVM UEFI boot (15.08 s here, 14.1 s on node1); create is reported `Failed/BOOT_DID_NOT_EXECUTE` while the guest executes. Fixed in a follow-up PR (60 s default + operator knob). |
| #1065 | p2 | The agent's direct VM-state report path retries a permanent control-plane `NotFound` forever (~5 s), counts it as connectivity loss and re-enqueues it; observed for the empty pre-existing orphan `2f44be0b…` on node3, which has no control-plane VM row. |
| #1066 | p2 | Starting `chv-agent` on an agent-only node pulls up the unconfigured `chv-controlplane` (`Wants=`), which restart-loops; the single-host upgrade guide installs/starts the CP on every host. |
| #974 | deferred | Detached boot-volume rows/artifacts have no reclamation path on core-managed nodes; §6 measures the retained capacity. |

No new issue was filed for the early `Succeeded` on create/start/stop/delete:
#945 records that lifecycle verbs are acknowledge-on-submit, and the
create-effect correction (#1036) is the failure path.

## 8. Lab interventions (disclosed)

- All four packages were installed on all three nodes because the lab used the
  single-host package guide on a multi-host topology; there is no multi-host
  install/upgrade guide (#1066).
- On node1/node3 the `chv-controlplane` unit was inactive before the upgrade
  but was started by `chv-agent`'s `Wants=` after `systemctl start chv-agent`;
  it has no `/etc/chv/controlplane.toml` there and restart-looped (counter
  29,630 on node1, 8,869 on node3). It was stopped and a drop-in
  `/etc/systemd/system/chv-controlplane.service.d/agent-node.conf` with
  `ConditionPathExists=/etc/chv/controlplane.toml` was added. After an agent
  restart the CP stays `inactive` and both agents stay healthy.
- Pre-upgrade `/etc/chv` + `/var/lib/chv` tarballs remain at
  `/root/chv-pre-upgrade-2026-12-15.tar.gz` on each node (0600); nothing was
  restored.
- The two pre-existing runtime directories on node3 were left in place and not
  deleted during this lane. `7f99195b…` is the retained rc.19 artifact
  (3.5 GiB, #1002/#974). `2f44be0b…` is the empty orphan (4 KiB, no
  control-plane VM row) first seen in the 2026-12-13 lane; that lane's §11.8
  recorded its runtime directory removed, but it was present again in the
  04:36 pre-run capture and this lane did not establish why. It is the #1065
  reproducer.
- The graceful-stop console truncation (documented in
  `chv-agent-runtime-ch::process`) means only node1's post-start console log
  remains complete; the node3 live captures quoted above were taken before the
  stops.

## 9. What this proves

- The package upgrade path preserves node identity and enrollment: one control
  plane plus two agents on the same build, both agents `TenantReady healthy`.
- Create, stop, start and delete converge through the BFF on two agents; the
  boot volume is retained `Detached` after delete and the API lists no VMs.
- A guest boots from the reference `e01-target-only` image under nested KVM
  through the managed create path (node1: kernel banner, `Hypervisor detected:
  KVM`, cloud-init target, serial login; node3: banner and cloud-init). This
  supersedes the earlier "no guest boot" observation (#1002, closed) for this
  image/firmware and is consistent with the #1062 gate.
- #1036 retention is observed under a boot-gate failure: the VMM and attached
  volume were retained and delete converged. The only failure was the #1064
  false negative, so the true "boot did not execute" path is not exercised.

## 10. What this does not prove

- No production, KVM-hardware, shared-storage, HA, performance or migration
  qualification. The host is nested KVM and the disk is local.
- No tenant data-plane reachability, DHCP, DNS or IP claim; nwd's default-drop
  policy is unchanged.
- No real boot failure / `BOOT_DID_NOT_EXECUTE` negative path (the only create
  failure here was #1064's false negative).
- No E01 transport failure matrix beyond this happy-path upgrade, no E03 VLAN,
  no E04 snapshot/clone, no E07 NFS, no E08/#893, and no E09 live migration.
- No five-node lane, no rolling upgrade, no rollback, and no mixed-version
  control-plane/agent support (explicitly unsupported; both sides must be the
  same build).
- No promotion of `observed_power_state` or health: on these core-managed nodes
  the API still shows `observed_power_state: null` and `health: Unknown`
  (`power_state_source: desired`), which is the documented #1062 residual; this
  lane did not change it.

## 11. Next lanes

Re-check host/lab state before each lane. Upgrade the lab to the #1064 fix
before lanes that rely on create/start success, then continue in order:
E01 three-node, E07 three-node NFS, E04 snapshot/clone, E03 three-node VLAN,
E08/#893, E09 three-node migration, #480 matrix.
