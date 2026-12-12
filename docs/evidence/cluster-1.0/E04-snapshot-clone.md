# E04 — snapshot and clone (core-managed), lab lane

Status: **partial**. The stopped-volume snapshot and clone paths executed through
the Core journal on the shipped default (`authority_mode = "core-managed"`), with
byte-identical artifacts. The CP operation row does **not** report the execution
outcome (finding F1 / #938), so this evidence does not authorize E11 backup.
Running-VM snapshot, agent restart mid-copy, and the 3-/5-node lanes were not run.

Lab only: three nested VMs on one host, `192.168.122.0/24` management network.
This is not bare metal, not qualification, and not a multi-host execution lane.

## 1. Artifact under test

| Item | Value |
|---|---|
| Commit | `f6a36b07` (merge of #934; includes #929) |
| Tarball | `dist/chv-0.4.0-linux-amd64.tar.gz` |
| SHA-256 | `1d5a0e5bf09512e3679866a147ed728df58ba8fa79fb99c6ecea4583445a6b98` |
| `install.sh` SHA-256 | `b2307fa7ae9844571e2cd8449fb612bfccacabc6266719dc220876a8a7f9ca2b` (unchanged from rc.18) |
| `chv-controlplane --version` | `0.4.0 (commit f6a36b07, build 2026-12-12, channel stable)` |
| `chv-agent --version` | `0.4.0 (commit f6a36b07, ...)` (built from the same tarball) |

Build host note: the lab build host had Node 18, while `ui/package.json` requires
`node >= 22.17` (CI pins 22). The tarball was built with the official Node 22.14
binary; the UI build fails on Node 18 with `does not provide an export named
'styleText'`. Host-side only, no product change.

## 2. Environment

| Role | Host | Version / mode |
|---|---|---|
| Control plane + BFF | node2 `192.168.122.12` | reinstalled from the tarball, role reinstall **without wipe** |
| Agent (data path) | node1 `192.168.122.11` | `authority_mode = "core-managed"` |
| Agent (idle) | node3 `192.168.122.13` | `authority_mode = "core-managed"` |

Reinstall verification (no wipe):

- `/health` → 200, journal line `starting gRPC server with TLS addr=0.0.0.0:8443`.
- Enrollment preserved: node1 `08966e27` / `2026-12-12T12:51:10Z`, node3 `f49c7669`
  / `2026-12-12T12:27:22Z`, both `membership_state=active`.
- All three CA fingerprints and both CP leaf fingerprints unchanged across the
  reinstall (`cp-client 88:8E:2E:…:29:85`, `cp-server D8:40:60:…:68:56`).
- `chvctl node list`: node1/node3 `TenantReady` / `healthy` / `schedulable`.

Lab capacity note: node1 has a 30 GB root disk and a 5 GiB free-space health
threshold. The first attempt used a 10 GiB boot disk and ran the disk out of
space during the snapshot copy (see §4). The run was repeated with a 3 GiB boot
disk. A pre-existing 7.7 GB `/root/old-state-*` lab backup and the soft-deleted
first VM's directory were removed **as lab cleanup**; no product state was moved
and no control-plane rows were inserted.

## 3. Step A — first attempt (10 GiB boot disk)

Commands:

```
chvctl vm create e04vm2 --node node1 --image e01-target-only   # vm f2dc674d0f7cc727dd9373474d660f3c
chvctl vm start  f2dc674d0f7cc727dd9373474d660f3c              # Running
chvctl vm stop   f2dc674d0f7cc727dd9373474d660f3c              # issued, guest panics
chvctl volume snapshot 852f71b0b12f3417ab583537c981d94b --name e04snap2
```

Result: the agent refused the copy and the CP reported success. See §5.

### What the refusals prove

| Attempt | Core journal | Meaning |
|---|---|---|
| `SnapshotVolume-dec0e1fc2…` | `failed` `{"code":"SNAPSHOT_IN_USE"}` at `15:42:17.549Z` | The in-use gate works: the stop op had not terminalized, and the source was still attached to a running VM. This is the contracted refusal (409/Conflict class in the plan's §8). |
| `SnapshotVolume-6acb480b…` | `failed` `{"code":"RUNTIME_UNAVAILABLE"}` at `15:44:10.465Z` | The `.part` copy hit `No space left on device`; stord reported `BACKEND_UNAVAILABLE`, mapped to `RUNTIME_UNAVAILABLE` (#939). No partial file was left behind. |

The Core `stop_vm` op for that VM was `accepted 15:42:07.482Z` → `succeeded
15:43:11.911Z` (64 s), because the lab guest panics and the graceful stop waits
for the timeout. `chvctl vm list` showed `POWER_STATE=Stopped` from the *desired*
state before that; the lane's second attempt waited for the Core stop op to
terminalize first. Operator note: `POWER_STATE` in `vm list` is the desired
state, not the executor's completion.

## 4. Step B — successful snapshot and clone (3 GiB boot disk)

```
chvctl vm create e04vm3 --node node1 --image e01-target-only --disk-size-gb 3
chvctl vm start  40bc280d17b34ff1dacf7fbc9105140a
chvctl vm stop   40bc280d17b34ff1dacf7fbc9105140a     # waited for Core stop_vm = succeeded
chvctl volume snapshot 2e73cf6b23ea3d3c3cc9be9b1d703c98 --name e04snap3
chvctl volume clone    2e73cf6b23ea3d3c3cc9be9b1d703c98 --name e04clone3
```

### Operation records

CP (`/var/lib/chv/controlplane.db`, node2):

| operation_type | operation_id | status | `correlation_id` | retry |
|---|---|---|---|---|
| `SnapshotVolume` | `SnapshotVolume-cca408a1ac76497e569639d09b4643c7` | `Succeeded` | `e04snap3` | 0 |
| `CloneVolume` | `CloneVolume-32d3b74175cdb3766a46a963607ee5a4` | `Succeeded` | `source=2e73cf6b23ea3d3c3cc9be9b1d703c98` | 0 |

Agent Core journal (`/var/lib/chv/agent/core.db`, node1):

| kind | status | completed | request payload |
|---|---|---|---|
| `snapshot_volume` | `succeeded` | `15:46:38.625Z` | `{"snapshot_name":"e04snap3","volume_id":"2e73cf6b…"}` |
| `clone_volume` | `succeeded` | `15:47:01.205Z` | `{"snapshot_name":"e04clone3","source_volume_id":"2e73cf6b…","target_volume_id":"e04clone3"}` |

The non-empty `snapshot_name` and `source_volume_id` in the Core requests are the
#933/#934 fix: before it, both were empty and the agent refused every accepted
operation with `must not be empty` after three retries.

### Artifacts and data integrity

| File | Bytes | SHA-256 |
|---|---|---|
| source `/var/lib/chv/agent/vms/40bc280d…/2e73cf6b….img` | 3,758,096,384 | `bf85b5bc0dca49a013d10026c007b6441611a2a55fe886f36952f11231134a40` |
| snapshot `/var/lib/chv/storage/localdisk/2e73cf6b…-e04snap3.img` | 3,758,096,384 | `bf85b5bc0dca49a013d10026c007b6441611a2a55fe886f36952f11231134a40` |
| clone `/var/lib/chv/storage/localdisk/e04clone3.img` | 3,758,096,384 | `bf85b5bc0dca49a013d10026c007b6441611a2a55fe886f36952f11231134a40` |

All three are byte-identical. `volume_desired_state.snapshot_op` is `NULL` after
the terminal success (the m11 intent clear), and `volumes` /
`volume_desired_state` rows exist for `e04clone3` (3 GiB raw, node1).

The requested 3 GiB capacity produced a 3.5 GiB backing file (the agent's disk
size rounding, same as the boot volume). Recorded as observed, not asserted.

### Refusals stay pre-journal

| Route | HTTP | Body |
|---|---|---|
| `POST /v1/volumes/restore-snapshot` | 400 | `{"code":"BAD_REQUEST","message":"volume restore is not supported on core-managed nodes"}` |
| `POST /v1/volumes/delete-snapshot` | 400 | `{"code":"BAD_REQUEST","message":"volume snapshot deletion is not supported on core-managed nodes"}` |

No `RestoreVolume` / `DeleteVolumeSnapshot` operation row was created, the
snapshot artifact still exists, and `snapshot_op` stayed `NULL`.

Control-plane journal scan for the success window: 0 matches for
`must not be empty`, `DISPATCH_FAILED`, or `SNAPSHOT_IN_USE`. Both nodes ended
`TenantReady` / `healthy` / `schedulable`.

## 5. Findings

### F1 (major, blocks E11) — CP reports `Succeeded` for a refused execution (#938)

Both refused copies in §3 produced **CP `Succeeded` with `retry_count = 0`** while
the Core journal recorded a terminal failure:

| CP row | CP | Core | Core error |
|---|---|---|---|
| `SnapshotVolume-dec0e1fc2…` | `Succeeded` | `failed` | `SNAPSHOT_IN_USE` |
| `SnapshotVolume-6acb480b…` | `Succeeded` | `failed` | `RUNTIME_UNAVAILABLE` |

Cause: the core-managed handler returns `core_accept_ack_result(...)` immediately
after `authority.submit(...)`; a non-terminal Core row maps to `"ok"`, and the
orchestrator maps `"ok"` to `Succeeded`. The `B1` comment in `orchestrator.rs`
claims the agent acks `ok` only after terminal success — it does not on this
path. Tracked in #938; this evidence therefore asserts the **Core journal**
outcome, not the CP row, and E11 must not treat CP `Succeeded` as execution
success until #938 is fixed.

### F2 (observation) — `vm list` power state is desired, not observed

`POWER_STATE=Stopped` appeared as soon as the stop was accepted; the Core
`stop_vm` op terminalized 64 s later. A snapshot issued in that window is
correctly refused with `SNAPSHOT_IN_USE`. The runbook now waits for the Core
`stop_vm` row to reach `succeeded` before snapshotting.

### F3 (minor) — `ENOSPC` is reported as `RUNTIME_UNAVAILABLE` (#939)

stord maps the copy-time `ENOSPC` to `BACKEND_UNAVAILABLE`, and the executor
maps that to `RUNTIME_UNAVAILABLE` rather than the existing
`RESOURCE_EXHAUSTED`. Tracked in #939.

### Also confirmed

- `SNAPSHOT_IN_USE` is enforced from the durable projection: a snapshot of a
  volume attached to a still-running VM is refused before any file is created.
- Volume create/delete remain legacy-only: `volume create` is refused on
  core-managed nodes, and the lane used a VM boot volume (same boundary as
  #933's lane). `volume delete` of the clone is refused by design, so the
  `e04clone3` rows and artifact are left in place and recorded here.

## 6. What this proves / does not prove

Proves, on `f6a36b07`, one node, shipped default `core-managed`:

- CP → agent → Core journal → stord execution for a stopped-volume snapshot and
  a clone, with durable journal rows, typed refusals, artifact cleanup on
  failure, and byte-identical output.
- `restore`/`delete-snapshot` still refuse before journaling on core-managed
  nodes.
- The in-use gate refuses a snapshot during an unfinished stop.

Does **not** prove:

- the CP operation status reflects execution (F1 / #938 — it does not);
- running-VM snapshot with the pause window, or agent restart mid-copy
  (`InspectRequired` recovery);
- no second writer under a concurrent attach/migration;
- the 3-node lane ("snapshot on each node, no cross-node access") or the 5-node
  concurrent lane;
- any guest I/O, export/backup (E11), or qualification.

Raw operator logs: `/tmp/opencode/e04-lane2/logs/` on the lab operator host:
`cp-reinstall.txt`, `cp-post-reinstall.txt`, `create-vm.txt`, `boot-volume.txt`,
`snapshot-ops.txt`, `finding-f1-false-success.txt`, `snapshot-fail2.txt`,
`create-vm3.txt`, `snapshot3.txt`, `clone3.txt`, `clone-assert.txt`,
`refusals.txt`, `final-assert.txt`, `lab-cleanup-space.txt`.
