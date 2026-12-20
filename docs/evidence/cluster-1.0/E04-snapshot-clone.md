# E04 — snapshot and clone (core-managed), lab lane

Status: **partial**. The stopped-volume snapshot and clone paths executed through
the Core journal on the shipped default (`authority_mode = "core-managed"`), with
byte-identical artifacts. The original lane at `f6a36b07` found that the CP
operation row did not report the execution outcome (F1 / #938); the 2026-12-12
re-run at `1d9f56a5` (§7) re-checked that live and the CP now reports
`Failed/SNAPSHOT_IN_USE` for a refusal and `Succeeded` only for a terminal
success on this family (`SnapshotVolume`/`CloneVolume`; `SnapshotVm` is the
running-VM snapshot); the in-flight marker was polled through `RetryPending` on
a failing copy (successful copies were checked only post-completion), and the
ENOSPC → `RESOURCE_EXHAUSTED` mapping was observed live. Running-VM snapshot,
agent restart mid-copy, and the 5-node lane were not run; the 3-node lane
(snapshot+clone on node1 and on node3; node3 artifacts were absent on node1,
cross-node attach/denial not exercised) was run in §7. A copy that crossed the
fixed 30 s stord deadline failed (`RUNTIME_UNAVAILABLE`) and, in the one
observed case, left a full-size `.part` orphan (#955, #956).

Lab only: nested VMs under one lab hypervisor host, `192.168.122.0/24`
management network. This is not bare metal and not qualification.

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

### F3 (minor) — `ENOSPC` was reported as `RUNTIME_UNAVAILABLE` (#939)

At the time of this lane stord mapped the copy-time `ENOSPC` to
`BACKEND_UNAVAILABLE`, and the executor mapped that to `RUNTIME_UNAVAILABLE`
rather than the existing `RESOURCE_EXHAUSTED`. Fixed by #939: a
snapshot/restore copy-time `ENOSPC`/`EDQUOT` is now `RESOURCE_EXHAUSTED`, and
#946 makes a local-class clone copy failure the `CLONE_CAPACITY` contract
refusal. This paragraph is kept as the pre-fix observation.

### Also confirmed

- `SNAPSHOT_IN_USE` is enforced from the durable projection: a snapshot of a
  volume attached to a still-running VM is refused before any file is created.
- Volume create/delete remain legacy-only: `volume create` is refused on
  core-managed nodes, and the lane used a VM boot volume (same boundary as
  #933's lane). `volume delete` of the clone is refused by design, so the
  `e04clone3` rows and artifact are left in place and recorded here.

## 6. What the original lane (`f6a36b07`) proves / does not prove

Proves, on `f6a36b07`, one node, shipped default `core-managed`:

- CP → agent → Core journal → stord execution for a stopped-volume snapshot and
  a clone, with durable journal rows, typed refusals, artifact cleanup on
  failure, and byte-identical output.
- `restore`/`delete-snapshot` still refuse before journaling on core-managed
  nodes.
- The in-use gate refuses a snapshot during an unfinished stop.

Does **not** prove (scoped to that original lane):

- the CP operation status reflects execution (F1 / #938 — it did not at
  `f6a36b07`; re-checked at `1d9f56a5` in §7);
- running-VM snapshot with the pause window, or agent restart mid-copy
  (`InspectRequired` recovery);
- no second writer under a concurrent attach/migration;
- the 3-node lane (not run there; run in §7) or the 5-node concurrent lane;
- any guest I/O, export/backup (E11), or qualification.

The current not-run coverage for the re-run and 3-node lane is in §7.7.

Raw operator logs: `/tmp/opencode/e04-lane2/logs/` on the lab operator host:
`cp-reinstall.txt`, `cp-post-reinstall.txt`, `create-vm.txt`, `boot-volume.txt`,
`snapshot-ops.txt`, `finding-f1-false-success.txt`, `snapshot-fail2.txt`,
`create-vm3.txt`, `snapshot3.txt`, `clone3.txt`, `clone-assert.txt`,
`refusals.txt`, `final-assert.txt`, `lab-cleanup-space.txt`.

## 7. Re-run and 3-node lane at `1d9f56a5` (2026-12-12)

Lab-only. Three nodes under the lab hypervisor: CP on node2, agents on node1
and node3, all `core-managed`, all `0.4.0 (commit 1d9f56a5)`.

### 7.0 Artifact under test

| Item | Value |
|---|---|
| Commit | `1d9f56a5` (`main`) |
| Debian version | `0.4.0~snapshot.1d9f56a5` |
| `chv-controlplane` SHA-256 | `b12ebb49214a5dbda8fb339bf9486afe814d9976b88bf3732ddfe445ae9b5f98` |
| `chv-node` SHA-256 | `bc44b84562c4bcbf070fa7f37de315fec500d7e4cf7f960622190ea073239435` |

### 7.1 #938 live re-check: a refusal is no longer `Succeeded`

On node1, with `e04vm3` (`40bc…`) still running, the lane issued `vm stop` and
then a snapshot 0.5 s later, inside the unfinished-stop window (the same window
as F2):

```console
$ chvctl vm stop 40bc280d17b34ff1dacf7fbc9105140a
$ chvctl volume snapshot 2e73cf6b23ea3d3c3cc9be9b1d703c98 --name e04snap3b
```

| Row | Observed |
|---|---|
| CP `SnapshotVolume-5507c676…` | **`Failed`**, `error_code=SNAPSHOT_IN_USE`, `retry_count=0` |
| CP `error_message` | `core operation … is terminally Failed: core operation is terminal` |
| Agent Core | `snapshot_volume failed`, `{"code":"SNAPSHOT_IN_USE"}`, accepted `20:56:34.461Z`, completed `20:56:34.655Z` |
| `volume_desired_state` | `snapshot_op` NULL, `snapshot_name` NULL |

This is the F1 regression check: the CP row is **not** `Succeeded` for the
refused execution. The in-use gate refused it before any file was created.

The Core `stop_vm` op then terminalized `succeeded` at `20:57:32.979Z` (the
graceful stop waits out the panicking guest, 60.5 s). Only then were the
positive operations issued.

### 7.2 Positive snapshot and clone on node1

```console
$ chvctl volume snapshot 2e73cf6b23ea3d3c3cc9be9b1d703c98 --name e04snap3b
$ chvctl volume clone    2e73cf6b23ea3d3c3cc9be9b1d703c98 --name e04clone3b
```

| Row | Observed |
|---|---|
| CP `SnapshotVolume-5cf39af4…` | `Succeeded`, `retry_count=0` |
| CP `CloneVolume-f9a2371b…` | `Succeeded` (transient `RetryPending` while the Core copy ran) |
| Core `snapshot_volume` | `succeeded`, `20:58:00.141Z` |
| Core `clone_volume` | `succeeded`, `20:58:21.945Z` |
| `snapshot_op` after success | NULL |

Artifacts on node1 (all three byte-identical, 3,758,096,384 bytes):

| File | SHA-256 |
|---|---|
| source `/var/lib/chv/agent/vms/40bc…/2e73cf6b….img` | `bf85b5bc0dca49a013d10026c007b6441611a2a55fe886f36952f11231134a40` |
| snapshot `/var/lib/chv/storage/localdisk/2e73cf6b…-e04snap3b.img` | `bf85b5bc0dca49a013d10026c007b6441611a2a55fe886f36952f11231134a40` |
| clone `/var/lib/chv/storage/localdisk/e04clone3b.img` | `bf85b5bc0dca49a013d10026c007b6441611a2a55fe886f36952f11231134a40` |

The CP now reflects terminal success as `Succeeded` and terminal refusal as
`Failed` for the snapshot family at this commit; that is the #938 fix in the
live lane, not only in unit tests. The shared code path covers `SnapshotVolume`,
`CloneVolume`, and `SnapshotVm`; this lane exercised the two volume operations.
`SnapshotVm` is the running-VM snapshot, which is not run. The CP
`CloneVolume-f9a2371b…` row was observed `RetryPending` in the live poll while
the Core copy ran; the retained extract is terminal-only because the operations
table has no history.

### 7.3 Snapshot and clone on node3 (second node)

Node3 lacked the lab image, so `/var/lib/chv/images/noble-lab.raw` (3.5 GiB)
was copied to `/var/lib/chv/images/` on node3 as **lab setup** (operator-to-node
file copy, not a product path). Then:

```console
$ chvctl vm create e04vm4 --node node3 --image e01-target-only --disk-size-gb 1
$ chvctl vm list                      # e04vm4 Running (desired)
$ chvctl vm stop 76fcd68c383bc90fc5bff9fc4299bb5b
$ chvctl volume snapshot bd19865523ac6159c02cb8080c826938 --name e04snap4
$ chvctl volume clone    bd19865523ac6159c02cb8080c826938 --name e04clone4
```

The first Core `create_vm` attempt failed at `20:59:24.497Z` with
`RUNTIME_UNAVAILABLE` after a 30 s stord seed timeout:

```text
WARN chv_agent_runtime_ch::core_runtime: vm runtime effector failed; mapping to public-safe failure code
error=BackendUnavailable { backend: "stord", reason: "code: 'The operation was cancelled', message: \"Timeout expired\", ..." }
```

The agent/CP requeue then recovered: a `create_vm` row `succeeded` at
`20:59:46.327Z`, the CP created `RecreateVm-77febae6…` (Succeeded) and
`RecreateVm-20087d8d…` (transient `RetryPending/AGENT_REJECTED`, then
Succeeded with `retry_count=1`), and `vm_observed_state` was observed
`Running/Unknown` at `20:59:51Z` in the live poll (the retained row is later
`Stopped/Unknown`, because the lane then stopped the VM; the table is
current-state, not history). The transient `RetryPending` states above were
live observations; the retained extract shows terminal rows.
**Observation:** the CP `CreateVm` row was already `Succeeded` at
`20:58:54Z`, before the first Core attempt failed; the create family is
accept-level on this path (unlike the snapshot family fixed by #938), so its
CP status alone is not execution truth.

The stop, snapshot, and clone then terminalized:

| Core op | Status | Completed |
|---|---|---|
| `stop_vm` | `succeeded` | `21:00:01.144Z` |
| `snapshot_volume` (`SnapshotVolume-507d1c37…`) | `succeeded` | `21:00:16.159Z` |
| `clone_volume` (`CloneVolume-c4204d5e…`) | `succeeded` | `21:00:34.718Z` |

CP rows: `SnapshotVolume-507d1c378e16ff1eb3260b3ffda3fb8e` `Succeeded`;
`CloneVolume-c4204d5ecaa350c7f529faddd97f2d61` converged from `Running` to
`RetryPending` to `Succeeded`.

Artifacts on node3 (all three byte-identical, 3,758,096,384 bytes):

| File | SHA-256 |
|---|---|
| source `/var/lib/chv/agent/vms/76fc…/bd198655….img` | `9eb6d35e9d82a6298943159893bb87f56ea95001c1f93ad06ae6a2d7608e2475` |
| snapshot `/var/lib/chv/storage/localdisk/bd198655…-e04snap4.img` | `9eb6d35e9d82a6298943159893bb87f56ea95001c1f93ad06ae6a2d7608e2475` |
| clone `/var/lib/chv/storage/localdisk/e04clone4.img` | `9eb6d35e9d82a6298943159893bb87f56ea95001c1f93ad06ae6a2d7608e2475` |

**Local artifacts / one-direction absence check:** on node1,
`find /var/lib/chv -name e04clone4.img -o -name '*e04snap4*'` returns nothing
(command and exit status in the log extract), while the node3 files are local
to node3. The lane did not attempt to attach a node3 artifact to a node1 VM or
to have a node1 process open it, so this proves local execution on each node,
**not** a cross-node attach/denial path.

### 7.4 Capacity truth observation (#953)

`--disk-size-gb 1` materialized a 3,758,096,384-byte (3.5 GiB) file, because the
seed image is 3.5 GiB and the stord seed path copies it rather than shrinking
it; the CP still records `volumes.capacity_bytes = 1073741824` (1 GiB) for
`e04vm4-disk` and for `e04clone4` (`e04clone4` is the node3 clone; its source
is the same 1 GiB logical volume, and its artifact is 3.5 GiB). The node1 clone
`e04clone3b` inherits its source's logical 3 GiB
(`capacity_bytes = 3221225472`) while its artifact is also 3.5 GiB. Both clones
therefore report a logical size that does not match the bytes copied. Filed as
#953; this lane records the artifact size, not `capacity_bytes`, as the truth.

### 7.5 Marker retention and terminal clearing (#938)

On node3 the lane polled `volume_desired_state.snapshot_op` and the CP
`SnapshotVolume` row every 0.5 s during `volume snapshot bd198655… --name
e04snap4b` (raw extract `marker-retention.txt`):

| Time | `snapshot_op` | CP row |
|---|---|---|
| `21:12:08` | `create` | `Accepted` |
| `21:12:08`–`21:12:39` | `create` | `RetryPending` (CP observation loop) |
| `21:12:40` onward | NULL | `Failed` |

That is the #938 marker rule live: the in-flight marker is retained while the
execution is non-terminal (including `RetryPending`) and cleared only by the
terminal outcome. This transition was observed on the failing `e04snap4b` copy,
which hit the stord deadline (§7.6); successful copies were checked only after
completion (`snapshot_op` NULL, §7.2), not polled while running.

### 7.6 Disk-full and copy-deadline outcomes (#939, #955, #956)

Raw extract: `failure-classes.txt` (CP/Core rows, journal line, file and disk
checks). Two real outcomes were observed while probing the marker:

- **Node1 disk full (#939).** After `e04snap3b` and `e04clone3b` filled the
  30 GB virtual disk (96 %), a third 3.5 GiB snapshot `e04snap3c` failed:
  Core `snapshot_volume failed {"code":"RESOURCE_EXHAUSTED"}` at
  `21:11:05.776Z`; CP `SnapshotVolume-434c9522… Failed/RESOURCE_EXHAUSTED`;
  no `e04snap3c` file and no `.part` residue. That is the #939 mapping live
  (ENOSPC → `RESOURCE_EXHAUSTED`), with the documented cleanup.
- **Node3 copy deadline (#955).** A 3.5 GiB snapshot `e04snap4b` on node3 was
  accepted `21:12:08.466Z` and cancelled at `21:12:38.671Z` (30.2 s):
  Core `snapshot_volume failed {"code":"RUNTIME_UNAVAILABLE"}`, CP
  `SnapshotVolume-0907ee6c… Failed/RUNTIME_UNAVAILABLE`, agent journal
  `stord … "Timeout expired"`. There is no finalized snapshot file, but the
  cancelled copy **leaked a full-size orphan**:
  `.bd198655…-e04snap4b.img.55920.part` (3,758,096,384 bytes) remains in
  `/var/lib/chv/storage/localdisk/`. The same 3.5 GiB copy succeeded on node1
  at 19.7 s, so this is the fixed 30 s stord per-request deadline, not a data
  error; the deadline path cancels the RPC, reports failure, and does not
  clean the partial. Filed as #955; the orphan itself is #956.

Neither outcome is a data-integrity result; both are recorded because they
change what an operator can rely on for larger volumes / E11.

### 7.7 What §7 does and does not prove

| Statement | Status |
|---|---|
| A refused snapshot in the unfinished-stop window is `Failed/SNAPSHOT_IN_USE` at the CP, not `Succeeded` (#938; `SnapshotVolume`/`CloneVolume` path) | **lab-observed at `1d9f56a5`** |
| A terminal snapshot success is `Succeeded` at the CP and byte-identical to the source | **lab-observed** |
| The same stopped-volume snapshot+clone executes on a second node, with local artifacts; node3 artifacts are absent on node1 (cross-node attach/denial not exercised) | **lab-observed (3-node topology)** |
| The in-flight `snapshot_op` marker is retained through `RetryPending` and cleared on the terminal row — polled on the failing `e04snap4b` copy; successful copies checked only post-completion | **lab-observed** |
| ENOSPC on a snapshot copy maps to `RESOURCE_EXHAUSTED` and leaves no partial | **lab-observed (#939)** |
| ENOSPC mid-copy on a clone maps to `CLONE_CAPACITY` (not generic `RESOURCE_EXHAUSTED`) and leaves no partial | **unit/smoke-pinned (#946)** |
| A snapshot/clone whose copy exceeds 30 s completes | **no — #955** |
| A deadline-cancelled copy cleans up its temporaries | **no — the observed `e04snap4b` cancellation left a full-size `.part`, #956** |
| Running-VM snapshot with the pause window | **not run** |
| Agent restart mid-copy (`InspectRequired` recovery) | **not run** |
| Concurrent attach/migration second-writer protection, `ESTALE` | **not run** |
| Guest I/O, export/backup (E11), 5-node lane, qualification | **not run** |

Raw operator logs for §7 (lab operator host): `/tmp/opencode/e04-lane3/logs/`.

## 8. Wave-2 re-check at `f14cf974` (2026-12-13)

Status: **partial / lab only**. Packages were built from `f14cf974` (merge of
#966; includes #949, #953, #955, #956, #957) and installed on all three nodes;
`chv-controlplane`, `chv-agent`, `chv-stord`, and `chv-nwd` all reported
`commit f14cf974`. The topology is the same nested lab as §7 (CP on node2;
node1/node3 agents; node3 `core-managed`). No guest boot, guest I/O, export, or
qualification claim is made.

### 8.1 #949 idempotent detach on a dead guest

Volume `cad9014d…` (`recheck949`, `nfs` class) was attached to the stopped
`e04vm4` (`76fcd68c…`) and its guest was dead (VMM alive, `vm.info` not
answering). Observed CP operations:

| Time (UTC) | Operation | Result |
|---|---|---|
| 00:12:29 | `DetachVolume-7d03d41b…` | `Succeeded` |
| 00:13:00 | `DetachVolume-39aa2a59…` | `Failed / INTERNAL` |
| 00:13:28 | `AttachVolume-6b4628c9…` | `Failed / ATTACH_DISK_NOT_APPLIED` |
| 00:14:59 | `DetachVolume-cd366b5d…` | `Succeeded` (after VMM kill/re-spawn) |
| 00:15:53 | `DeleteVolume-3208d07f…` | `Succeeded` (after the legacy mode flip) |

The first detach reported success while the VMM's `device_tree` still carried
the in-flight ACPI-eject entry, and `config.disks` no longer listed the disk.
The retry did **not** treat that shape as absent: it failed closed with
`INTERNAL` (both layers are required; `config.disks` absent, `device_tree`
present), and re-attach refused `ATTACH_DISK_NOT_APPLIED`. Killing the VMM and
re-spawning the runtime cleared the tree; the next detach succeeded. This is the
fail-closed half of #949 live, including the stop/start remediation; the
successful fast path (both layers provably absent on the first call) was not
observed.

### 8.2 #953 seed larger than the recorded capacity

- A 1 GiB request against the 3.5 GiB `noble-lab.raw` seed was refused before
  any artifact with the exact `size_bytes` `InvalidArgument`:

  ```
  requested size_bytes 1073741824 is smaller than the materialized seed image
  3758096384 bytes (/var/lib/chv/images/noble-lab.raw); refusing to materialize
  more than the recorded capacity
  ```

- A 4 GiB request succeeded; the VM reached `Running`, and
  `volumes.capacity_bytes` == the artifact length == `4294967296` bytes.
- The seed copy took ~44 s (00:17:21 → 00:18:02), which is live coverage for the
  #955 `OpenVolume` no-deadline path (the copy crossed 30 s, the RPC completed,
  and the VM was created).
- The same 1 GiB refusal exposed a control-plane reaction defect: the create was
  re-driven as `CreateVm` + three `RecreateVm` operations (all `Succeeded`),
  ended `Failed / INVALID_REQUEST`, and left the boot-volume row `Available`
  after `vm delete`; `chvctl vm create` still printed "VM created successfully."
  Filed as #969.

### 8.3 #955 snapshot deadlines

- A snapshot of the running `e04vm4` disk was refused `SNAPSHOT_IN_USE`, as
  designed.
- A stopped-VM snapshot of the 3.5 GiB boot disk (`bd198655…`, name
  `recheck955`) was `Succeeded` in ~19.3 s with a 3.5 GiB artifact and no
  `.part`, i.e. below the old 30 s bound.
- The 8 GiB `nfs` volume snapshot (`c5397081…`) was attempted twice, and both
  attempts wrote the copy under the local `runtime_dir`
  (`/var/lib/chv/storage/localdisk`), not the NFS export. The first hit
  `RESOURCE_EXHAUSTED` at 5.4 GiB local free and removed its `.part`; the
  second produced an 8,589,934,592-byte artifact at
  `/var/lib/chv/storage/localdisk/c5397081…-recheck955long.img` and left no
  `.part`. That is #968 live. The second CP row was accepted at 00:34:19 and
  completed at 00:37:13, but execution was blocked behind the unresolved #947
  operation for ~2.5 min, so the copy window itself is not directly measurable
  from the CP timestamps (stord logged `prepared` at 00:37:12; the `.part` was
  at 6.0 GiB at ~00:37:00). The copy is at the 30 s boundary; no measured
  >30 s snapshot completion is claimed.

### 8.4 #956 cancellation cleanup

With the stopped `e04vm4` boot disk as the source, `volume snapshot bd198655…
--name recheck956d` was started and `chv-stord` was restarted (SIGTERM) once
the `.part` had reached 2,016,411,648 bytes:

```
.bd19865523ac6159c02cb8080c826938-recheck956d.img.64670.part  (2.0 GiB)
```

Within 2 s of the restart the `.part` was gone, no final-named artifact existed,
and the CP operation was `Failed / RUNTIME_UNAVAILABLE` (not `RetryPending` or
`InspectRequired`). This is the #956 guard live for a dropped request future on
graceful stord shutdown. A SIGKILL of the *agent* is a different path: it left
the Core operation `Running` after restart (the operation stayed
`RetryPending` at the CP and blocked the volume's later work), which is the
#947 class; no artifact or `.part` was left in that case either.

### 8.5 What §8 does and does not prove

| Statement | Status |
|---|---|
| Detach replay is fail-closed when `config.disks` and `device_tree` disagree | **lab-observed (#949)** |
| The detach fast path with both layers absent on the first call | **not observed** |
| A seed larger than the requested capacity is refused before any artifact | **lab-observed (#953)** |
| A seeded volume's artifact length equals the requested capacity | **lab-observed (#953)** |
| A >30 s byte copy (seed) completes after the #955 deadline split | **lab-observed (44 s `OpenVolume`)** |
| A >30 s snapshot copy completes | **not measured — the 8 GiB NFS copy is at the 30 s boundary and was blocked behind #947** |
| Cancelling a copy by dropping the request future removes the `.part` and publishes no artifact | **lab-observed (#956) for stord SIGTERM; unit test covers the generic drop** |
| Agent SIGKILL mid-copy resolves the Core operation automatically | **no — #947** |
| Detached standalone volume snapshot | **no — #967** |
| `vm delete` after an attach/detach | **no — #970 (STALE_GENERATION replay)** |
| Running-VM snapshot, guest I/O, E11 export/backup, 5-node lane, qualification | **not run** |

New findings filed from this re-check: #967 (detached standalone volume snapshot
needs a session), #968 (NFS snapshot destination lands on the local runtime
dir), #969 (deterministic create failure is re-driven), #970 (delete generation
and idempotency replay after attach/detach).

### 8.6 Lab resolution notes

The first 8 GiB attempt was killed with the agent (SIGKILL) mid-copy. After
restart the Core operation stayed `Running` (restart classification
`InspectRequired`) and kept the volume's later work blocked; the CP showed it as
`RetryPending`. That is #947. It was resolved **lab-only** by editing the agent's
Core DB (operation failed, recovery assessment/event removed, event sequence
renumbered); the operator resolve RPC was not reachable with the lab's tooling,
which is itself part of the #947 gap. The `vm delete` cleanup was completed with
`POST /v1/vms/mutate` (fresh generation) because `POST /v1/vms/delete` kept
replaying the stale operation; that workaround and the evidence are recorded in
#970. No product state was changed outside this lab.

## 9. Running-VM `SnapshotVm` hardening (unit/integration tests only, 2026-12-20)

Status: **unit/integration only; no new lab lane was run for this slice.**
The sections above remain the lab evidence for stopped-volume
`SnapshotVolume`/`CloneVolume` and the recorded gaps for running-VM snapshots,
restart mid-copy, cross-node, and 5-node lanes. This slice adds code fences and
focused tests; it does not change the qualification status and does not turn
any "not run" row above into lab evidence. Issue #866 remains open.

### 9.1 What was hardened and tested

- **Runtime pause → snapshot → resume ordering.**
  `crates/chv-agent-runtime-ch/src/core_runtime.rs` validates the journal kind
  and matching VM subject before side effects, preflights guest existence with
  a read-only `vm_info` before destination directories are created, then runs
  the snapshot through one adapter-owned per-VM lifecycle lock spanning the
  authoritative `vm.info`, pause, snapshot, `LeaseFenceOracle` resume check,
  and resume (default trait path for other adapters; process adapter holds
  `vm_op_lock` across the whole sequence, so a concurrent lifecycle caller
  cannot interleave between pause/snapshot or snapshot/resume). The protocol
  only pauses a running guest, snapshots the paused state, and resumes on both
  snapshot success and snapshot failure. Process adapter `vm.pause`,
  `vm.snapshot`, and `vm.resume` use the post-send-unknown transport:
  pre-connect failures stay deterministic `Io`, while write/read/timeout/
  malformed-response failures after delivery are `OutcomeUnknown` with the
  operation label. Deterministic pause refusal maps to its typed
  `RuntimeFailure` and skips snapshot/resume; a pause
  transport/timeout/`OutcomeUnknown` is `Ambiguous` and skips snapshot/resume;
  a resume failure after a snapshot attempt returns `Ambiguous` (the guest may
  remain paused); a snapshot transport/timeout/`OutcomeUnknown` after the
  pause window is `Ambiguous` after the resume attempt; a deterministic
  snapshot failure still resumes and keeps its typed refusal. The lease-fence
  oracle is consulted after the snapshot and re-checked immediately before
  sending the internal `vm.resume` under the per-VM lifecycle lock (the
  default trait path also re-checks twice), so a fence persisted after the
  first admission — including during the live-state read before resume — skips
  `vm.resume` and leaves the guest paused rather than letting a stale writer
  resume it. A completed/deterministic snapshot plus a fence refusal returns
  `Conflict`; when the snapshot request itself failed with post-send
  `OutcomeUnknown`/`Timeout`, the refusal preserves that snapshot failure and
  returns `Ambiguous` (the artifact may be partial or committed) while still
  skipping resume and leaving the guest paused. The final gate check and
  socket send are not an atomic transaction with the durable fence writer; the
  re-check closes the identified first-check-to-resume window. The oracle only
  reads the fence cache under the lifecycle lock, while enforcement records the
  fence after its pause ladder without holding the cache lock during a VM
  lifecycle-lock acquisition, so no lock-order cycle is introduced. Stopped
  guests skip the pause window; unknown guests fail closed without creating
  runtime/snapshot directories.
- **Artifact/path confinement and no-second-writer fences.**
  `restore_marker::resolve_new_snapshot_destination` validates the request
  shape and VM id before creating any directory, confines the destination to
  `{runtime_dir}/vms/{vm_id}/snapshots`, traverses/creates directories with
  no-follow `openat`/`mkdirat`, refuses symlink or non-directory components and
  an existing destination leaf (file, directory, or symlink) at check time,
  and maps structural refusals to `InvalidRequest` / environmental failures to
  `Internal`. The CP admission path, Core operations journal boundary, agent
  Core adapter, and legacy adapter similarly reject malformed destinations
  before journaling (`"lab-snap"` and valid absolute paths still accepted).
  Residual same-host TOCTOU is explicitly **not** closed atomically: the check
  refuses a pre-planted leaf/symlink, but Cloud Hypervisor later opens the
  returned pathname by name, so a same-host writer able to race the snapshot
  root between this check and the hypervisor's create is not excluded by an
  atomic no-replace reservation.
- **Restart / in-doubt recovery.**
  A claimed `SnapshotVm` interrupted by agent restart is classified
  `InspectRequired` with a recovery assessment, stays `Running`, is never
  scheduled back to the runtime, and leaves the restart set only after explicit
  operator `resolve_inspect_required`. An ambiguous `SnapshotVm` likewise stays
  `Running` and quarantines same-VM successors until resolved. No durable
  paused marker or automatic paused-guest resume effector is implemented: an
  interrupted or ambiguous running snapshot can leave the guest paused, and
  the guest remains paused until explicit operator inspection and an explicit
  `ResumeVm` operation (covered by the operator-flow test).
- **Authority-mode admission.**
  CP `SnapshotVm` admission was pinned for both `legacy` and `core-managed`
  nodes (core-managed agents journal the Core command; CP does not add an
  accept-time refusal that would strand it). Existing legacy direct-path
  coverage remains.

### 9.2 Tests added / run

- `chv-agent-runtime-ch`:
  `restore_marker::tests::resolve_new_snapshot_destination_accepts_relative_and_absolute_and_creates_root`,
  `resolve_new_snapshot_destination_refuses_invalid_without_creating_directories`,
  `resolve_new_snapshot_destination_refuses_existing_leaf_and_symlink_components`;
  `core_runtime_test` snapshot cases (traversal refusal, absolute destination
  acceptance, pause/snapshot/resume ordering, stopped guest, unknown guest
  leaving the runtime tree untouched, journal kind/subject mismatch, existing
  leaf, symlinked snapshot root, typed pause refusal, pause ambiguity, resume
  failure after snapshot, ambiguous snapshot failure still resuming,
  snapshot+resume failure, lease fence written between pause and resume
  refusing internal resume and leaving the guest paused, ambiguous
  `OutcomeUnknown`/`Timeout` snapshot plus fence refusal staying `Ambiguous`
  without resume and leaving the guest paused, a fence written between the
  first resume admission and the pre-resume re-check refusing with `Conflict`
  and leaving the guest paused, explicit operator `ResumeVm` resuming a
  crash-paused guest, and the existing failed-snapshot-resumes case); process
  adapter
  `snapshot_vm_lifecycle_waits_for_lifecycle_lock_before_vm_info`,
  `snapshot_vm_lifecycle_excludes_concurrent_caller_through_resume`,
  `snapshot_vm_lifecycle_resume_gate_refusal_leaves_guest_paused`,
  `snapshot_vm_lifecycle_rechecks_resume_gate_before_vm_resume`,
  `lifecycle_requests_lost_reply_are_outcome_unknown`,
  `lifecycle_requests_hung_reply_are_outcome_unknown`,
  `lifecycle_requests_pre_connect_failure_stays_io`,
  `process_snapshot_transport_loss_with_fence_refusal_is_ambiguous_without_resume`,
  and
  `process_snapshot_transport_loss_maps_to_ambiguous_with_safe_resume_or_skip`.
- `cellhv-core-operations`:
  `snapshot_vm_rejects_invalid_destination_before_journaling`,
  `snapshot_vm_restart_requires_inspection_then_operator_resolution` (plus
  existing stale/missing-VM test).
- `cellhv-core-executor`:
  `restart_mid_snapshot_vm_is_inspect_required_and_never_retried`,
  `ambiguous_snapshot_vm_is_inspect_required_and_quarantines_vm`,
  `snapshot_vm_serializes_same_vm_operations`.
- `chv-agent-core`:
  `legacy_core_adapter::tests::vm_snapshot_refuses_invalid_destination_pre_journal`,
  `agent_server::tests::core_managed_snapshot_vm_refuses_invalid_destination_before_journaling`,
  plus the existing core-routed and legacy `snapshot_vm` tests.
- `chv-controlplane-service`:
  `snapshot_vm_rejects_structurally_invalid_destination_before_journaling`,
  `snapshot_vm_accepts_legacy_and_core_managed_nodes`.

Validation for this slice used the affected package tests and clippy/fmt/diff
checks; no nested lab VM, guest boot, guest I/O, or cluster run was executed.

### 9.3 Explicitly not proven / not run in this slice

| Statement | Status |
|---|---|
| Running-VM `SnapshotVm` on the nested-KVM lab lane with guest boot, guest I/O, and artifact integrity across the pause window | **not run** |
| Agent SIGKILL/restart mid-artifact-copy of a VM snapshot, with live artifact/partial inspection | **not run** (unit/integration cover restart classification as `InspectRequired`; no live copy lane) |
| Durable paused marker + automatic paused-guest resume effector after crash (`ResumePausedVmSnapshotThenInspect`) | **not implemented / deferred** (restart collapses that arm to `InspectRequired`; no durable paused marker or auto-resume effector; an interrupted/ambiguous running snapshot can leave the guest paused until operator inspection and explicit `ResumeVm`; no auto-resume claim) |
| Cross-node attach/denial for VM snapshot artifacts, 3-node concurrent lane, and 5-node/no-second-writer lane | **not run** |
| E11 export/backup and E04/E11 qualification | **not run / unclaimed**; #866 remains open |
