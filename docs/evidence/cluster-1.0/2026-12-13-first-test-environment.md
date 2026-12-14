# First test-environment run — wave-3 (2026-12-13)

Status: **complete for the planned sections and the post-merge defect-fix delta
(§11); guest boot not demonstrated.**

Environment: this repository's nested-virt lab, three L2 nodes on one host. This
is lab evidence only: no production, KVM-hardware, shared-storage or
performance qualification is claimed, and the tenant data plane remains
policy-gated (no reachability/DHCP/DNS claim).

| Node | Address | Role |
|------|---------|------|
| node1 | 192.168.122.11 | agent (+ guests) |
| node2 | 192.168.122.12 | control plane / BFF |
| node3 | 192.168.122.13 | agent |

Networks: management `192.168.122.0/24`, storage `192.168.123.0/24`,
migration `10.77.0.0/24`, tenant `10.90.0.0/24` (never `10.1.199.0/24`).

## Build under test

- `main` merge SHA: `44b9a837` (`fix(cp): supervise legacy volume-copy dispatch off the tick (#959 part 3)`)
- Package version: `0.4.0~snapshot.44b9a837` (`CHV_PKG_PRERELEASE=snapshot.44b9a837 make package-deb`)
- `chv-controlplane`, `chv-agent`, `chv-stord`, `chv-nwd` all report
  `0.4.0 (commit 44b9a837, build 2026-12-13, channel stable)`
- Migrations through `0094`; both agents report `legacy_copy_replay_v1 = 1`
- `/v1/health` on node2: 200 with auth, 401 without

## Result summary

| Section | Result | Notes |
|---------|--------|-------|
| 0. Build / install / version | pass | same commit on all nodes, health 200/401 |
| 1. Pre-run cleanup | pass | old VMs/volumes reclaimed, stale agent dirs pruned |
| 2. §A–§D rechecks (#970/#969/#968/#967) | pass for the asserted behaviours; two findings | #974 leak reproduced; detached nfs snapshot returns `NOT_FOUND` (#1003) |
| 3. #978 legacy refusal acks | pass | `Failed/SNAPSHOT_UNSUPPORTED_BACKEND`, marker cleared, no artifact |
| 4. #979 refused clone disposition | partially pass | single-dispatch refusal discards and reuses the target; re-dispatched refusal retains with no repair path (#990) |
| 5. #974 failed-create boot-volume reclaim | partially pass | leak reproduced; materialized delete retains the boot volume; replay/retryable cases not runnable |
| 6. #972 generation reservation | mostly pass | unique/monotonic generations, durable-floor term, stale CAS; `STALE_GENERATION`-specific case not reachable |
| 7. Core acceptance | pass except guest boot | lifecycle/volume/NFS/BFF restore verified; guest boot not demonstrated (#1002) |

## 1. Pre-run cleanup

Removed through the API where possible and by DB row after confirming no
artifact: old VM `e01-dispatch`, `e04vm3`, detached disks `e04vm-disk`,
`e04vm2-disk`, `a0f68a8d…`, `bd198655…`, `d68d9319…`, and unknown clone rows
`e04clone`, `e04clone3`, `e04clone3b`, `e04clone4`. Stale agent VM directories
and pending volume-state reports were pruned; both agents were restarted and
re-reported inventory. After cleanup the API listed no VMs and no volumes.

Operational note: the CP held deleted `controlplane.db-wal`/`-shm` inodes after
a backup copy replaced the database inode; inventory writes were invisible until
`systemctl restart chv-controlplane`. The CP was restarted once during the run to
recover; no data loss was observed.

## 2. §A–§D rechecks

### §B / #969 — undersized boot disk (core-managed)

VM `e2e-small` (`7ca011ea121b975332cefccda5bcbee5`) with a 1 GiB disk:
`CreateVm Failed / INVALID_REQUEST`, no `RecreateVm` rows,
`vm_observed_state.last_error = INVALID_REQUEST`. Delete `Succeeded`.

The boot volume `12fa08afe5fbf344caeb08369e4161bb` was **leaked**: `Pending` →
`Available/Detached`, no `DeleteVolume` operation, no artifacts. This is the
#974 leak, reproduced. (Both the boot volume and the VM row had to be removed by
hand to finish the lab cleanup; nothing was filed again for #974.)

### §A / #970 — delete after attach

VM `e2e-vm-a` (`011b1225abf44aca3667839cf1e4f8c7`): `CreateVm Succeeded`;
`AttachVolume-b83be8c16be6ec8509ea49dfa253378e` and
`DetachVolume-1fd66876fa2c7ffeae537804dceb22f4` succeeded after retries; delete
`d8523935945f7ae13dee0eedd72e8ff2` → `DeleteVm Succeeded` with generation
`1797191975065` > detach `1797191875187`. The data volume stayed
`Available`/detached — deletion did not reclaim a detached volume.

### §C / #968 — nfs snapshot refusal

- Detached nfs volume: `SnapshotVolume Failed / NOT_FOUND` (no live session);
  the local-only `detached_local_volume_handle` shortcut does not apply. Filed
  as #1003.
- nfs volume attached to a stopped VM (Core path): `SnapshotVolume Failed /
  UNSUPPORTED`; the agent log carries `SnapshotUnsupportedBackend` and a reason
  naming E11. No `.part` and no artifact on `/var/lib/chv/storage/localdisk` or
  `/mnt/chv-shared`; free space unchanged.

### §D / #967 — detached local snapshot

Detached local `e2e-snap` → `SnapshotVolume Succeeded` after 4 dispatch
attempts; artifact `b77791836039e0230a1d69a40bd67f77-e2e-local-snap.img`
(1 GiB), no `.part`.

## 3. #978 legacy refusal acks

node3 flipped to `authority_mode = "legacy"`. A 1 GiB local volume
(`dde575f66956266601c665df87948257`, `e978qcow`) had its carrier replaced with a
qcow2 file to make stord refuse deterministically (lab fixture; the product's
own create path writes raw, the point under test is the refusal path).

```text
SnapshotVolume-17bfcab9b897ea7a9801b5a57bf82ab9
  status=Failed  error_code=SNAPSHOT_UNSUPPORTED_BACKEND  dispatch_attempts=1
volume_desired_state: snapshot_op / snapshot_name empty (marker cleared)
node: only <id>.img on disk, no snapshot artifact, no *.part
```

Legacy clone with the same fixture:

```text
CloneVolume-dc7309728ba8d51a47b576bd9b49b533
  status=Failed  error_code=SNAPSHOT_UNSUPPORTED_BACKEND  dispatch_attempts=1
volumes/volume_desired_state for target q978tgt: no rows; no artifact
```

So a legacy refusal is a **failed** operation with the typed code, not a false
`Succeeded`, and it leaves no marker.

## 4. #979 refused clone target disposition

1. Refused clone (qcow2 source, single dispatch): target `q978tgt` discarded —
   no `volumes`/`volume_desired_state` rows, no artifact.
2. Retry after removing the refusal cause (raw carrier): `CloneVolume
   Succeeded`; the same target id materialized (`q978tgt.img`, 1 GiB). The
   discard freed the id for reuse.
3. In-use refusal (source attached to a Running VM, core path): `CloneVolume
   Failed / SNAPSHOT_IN_USE` with `dispatch_attempts=2`. The CP retained the
   target:

   ```text
   WARN target retained: the operation was dispatched more than once, so an
   earlier attempt may have published its artifact (#959)
   target_volume_id=e4tgt status_applied=true target_discarded=false
   retention=Some(Redispatched)
   ```

   No `e4tgt.img` and no `.part` existed, but both target rows remained
   (`volumes`, `volume_desired_state`, `desired_status` empty). Retrying the
   same target after stopping the VM failed closed with
   `400 target volume id already exists: e4tgt`; there is no repair path.
   After deleting the two rows by hand, the clone succeeded
   (`dispatch_attempts=3`, 1 GiB artifact). Reproduced and commented on #990.
4. Dependent fence (retain `T` when a child intent exists) — **not run**: no
   operator surface creates the required pending child intent; covered by unit
   tests.
5. Same-key replay ownership — **not run**: the BFF mints a fresh idempotency
   key per clone request, so a same-key replay is not reachable from the
   operator surface; covered by unit tests.

## 5. #974 failed-create boot-volume reclaim

1. Failed create (core-managed, 1 GiB disk): boot volume leaked (§2-B above).
2. Materialized VM delete: `e2e-vm-c` (`099adb1f174b42425631f6cf298ca794`)
   created and Running under legacy; delete `Succeeded`; boot volume
   `726ad1b141bda3d845bbbab0114b8c21` retained `Available/Detached` with no
   `DeleteVolume` operation (#792 retention intact).
3. Retryable-create retention and the replay-of-a-terminal-failure tick
   (exactly one `DeleteVolume reclaim-boot-volume:<vm>:<volume>`) — **not run**:
   no fault-injection surface to make create retryable or to replay a terminal
   failure tick in this lab; covered by unit tests.

## 6. #972 generation reservation

1. Concurrent BFF `vm delete` + `vm create` on node3: `DeleteVm` generation
   `1797193502773`; `CreateVm` is generation `1` by design (initial resource
   creation, `vm_desired_state` starts `Pending`). No `STALE_GENERATION`
   refusal.
2. Two concurrent VM deletes: generations `1797193613595` and
   `1797193613597` — unique, strictly increasing, both `Succeeded`.
3. Repeated `vm resize --cpu 3 --memory 3G` then `--cpu 4 --memory 4G`, then
   `vm delete`: generations `1797193574320` → `1797193586331` →
   `1797193601572`, strictly increasing. The resize operations themselves
   `Failed / UNSUPPORTED_BY_AGENT` (`desired-state VM updates (generations >= 2,
   e.g. resize) are unsupported in core-managed mode until the executor
   implements UpdateVm`) — expected boundary, recorded, not a regression.
4. Durable-floor term (`allocate_generation`): wrote a future floor
   `1797197397462` directly into a volume's `volume_desired_state`, then
   deleted the volume; the delete reserved `1797197397463` (= floor + 1),
   proving the `MAX(durable floor)` lower bound.
5. Stale generation fence at an operator surface: injected generation
   `3600001`, then `POST /v1/volumes/delete` with `expected_generation=1` →
   `409 NFS_DESTROY_GENERATION_MISMATCH`, row unchanged; the real delete then
   `Succeeded`.
6. `STALE_GENERATION`-specific check (placement CAS / agent #801 refusal of an
   older intent) — **not run**: the only `PlacementRefusal::StaleGeneration`
   producer is the migration placement commit (E09, blocked on the node2 CP
   `[migration].signing_secret_file` and #871), and no operator surface journals
   an older intent. The substitute above exercises the generation fence at the
   volume-destroy CAS; it returns its own typed code, not `STALE_GENERATION`.

`chvctl vm resize` with only one of `--cpu`/`--memory` is always rejected
(`400 memory must be between 1 byte and 1 TiB` / `cpu_count must be > 0`) —
filed as #1001.

## 7. Core acceptance

### 7.1 VM lifecycle and guest boot

`e2e-core1` (`d773b50d04ea01515aaacf2be7377a44`) and `e2e-boot`
(`9bc3d3923fc4b98e5c69fe6f88d18e66`) on node3: `CreateVm Succeeded`,
`power_state Running`; `StopVm Succeeded` → `Stopped`; `StartVm Succeeded` →
`Running`; `DeleteVm Succeeded` with the boot volume retained
`Available/Detached`. Repeat lifecycle on `e4vm`/`e6new` behaved the same.

**Guest boot was not demonstrated.** The VM ran but the guest never executed:

- `vm-config.json` uses `payload.firmware = /var/lib/chv/hypervisor-fw`;
  `console.log` and `cloud-hypervisor.stderr.log` are 0 bytes.
- A serial capture started before a fresh create and connected to the per-VM
  serial socket produced 0 bytes over 75 s.
- The tap was `NO-CARRIER`; `chvbr0` was `DOWN` (tenant data plane is separately
  gated by nwd default-drop, so no IP claim is possible either way).
- After ~5 minutes Running, the copied boot disk's mtime was still the copy
  time; mounting p1 read-only showed `/var/log` unchanged since 2026-12-11 and
  no `/var/lib/cloud/instances` — the guest never wrote anything.
- Direct kernel boot of the same retained disk under Cloud Hypervisor printed
  Linux 6.8 boot messages (`console=ttyS0 root=/dev/vda1 ro`,
  `Hypervisor detected: KVM`), so the image, disk layout and VMM can boot on
  this host.

Filed as #1002 (firmware-boot path). Contrast: the earlier E12 lab run recorded
a managed tenant VM booting through the legacy `create_vm`/`start_vm` path; the
VMs in this run were BFF/core-created with `payload.firmware`, and the boot
payload difference is the likely factor. No boot claim is made here.

### 7.2 Volume lifecycle (core-managed)

Standalone create, attach (with retries), detach, snapshot, clone, delete all
reached their terminal success states. Clone `e2e-clonesrc` → `e2e-clone2`:
`CloneVolume Succeeded` after 4 dispatch attempts, target
`volume_desired_state.clone_source_volume_id` set, 1 GiB artifact, no `.part`.

### 7.3 nfs class

Create on the shared export succeeded (`storage_classes ["local","nfs"]` after
an agent restart following the mount). Attached-to-stopped snapshot refusal and
detached-snapshot `NOT_FOUND` are recorded in §2-C (#1003). No local `.part` was
left behind.

### 7.4 BFF restore / delete-snapshot

- Detached local volume restore: `RestoreVolume Failed / NOT_FOUND` (stord
  still requires a live session); filed in #1003.
- Volume attached to a stopped VM: `RestoreVolume Succeeded` (dispatching once)
  and `DeleteVolumeSnapshot Succeeded`; `snapshot_op`/`snapshot_name` were
  cleared in both cases and no `.part` remained.
- Core-managed nodes refuse `POST /v1/volumes/restore-snapshot` at accept
  (`400 volume restore is not supported on core-managed nodes`); the successful
  restore/delete above were therefore run with node3 in `legacy` authority.

### 7.5 Multi-node inventory / authority

`legacy` ↔ `core-managed` flips on node1/node3 propagated to
`node_inventory.authority_mode` within ~30 s; at the end both nodes were
`TenantReady healthy schedulable` and `/v1/health` returned 200/401 as above.
A migration preflight was **not run** (E09 blocked: #871 and the node2 CP
`[migration].signing_secret_file`).

Operational note: node3 dropped to `Degraded`/not-schedulable when free space
fell below the 5 GiB health threshold; reclaiming lab artifacts restored
`TenantReady`. That is the intended disk-pressure behaviour observed from the
outside.

### 7.6 Legacy-path findings from this run

- Legacy VM create with a disk smaller than the seed (2 GiB vs 3.5 GiB) reported
  `CreateVm Succeeded` and `Running`, while the agent never materialized the VM
  (`reconcile_create_vm` failed on `size_bytes` every ~30 s) and `DeleteVm`
  retried on `not found: vm`. Filed as #1005.
- Legacy attach of an `nfs`-class volume omitted `nfs_mount_path`, retried, then
  `Failed/DISPATCH_FAILED`, leaving the volume list showing an attachment; the
  lease release also failed on a relative locator. Filed as #1004.
- Standalone legacy `volume create` left `desired_status = Pending` in the API
  even after `CreateVolume Succeeded` (and no observed row), while the file was
  materialized and attach/clone worked. Recorded as an observation; not filed
  because it did not block any operation in this run.

## 8. What this proves

- The rebuilt control plane, agents, stord and BFF at `44b9a837` operate the
  planned lifecycle, volume, snapshot/clone-triggered refusal, generation and
  BFF restore paths on this three-node nested lab.
- Typed legacy refusals are reported as failures (not false successes) and
  clear their markers; single-dispatch clone refusals discard their targets and
  free the target id.
- Generation reservation is unique and monotonic under concurrent deletes and
  honours the durable floor; the volume-destroy CAS refuses a stale
  `expected_generation`.
- Known open defects #974, #990 (retained target), #969 are reproduced.
  New defects #1001–#1005 are filed with reproductions.

## 9. What this does not prove

- No guest boot through the create path; no tenant data-plane reachability,
  DHCP, DNS or IP claim (#1002, nwd default-drop).
- No production, KVM-hardware, shared-storage, migration or performance
  qualification.
- No `STALE_GENERATION` enforcement run through the placement/migration or
  agent-intent surfaces (no reachable operator surface in this lab).
- No dependent-fence or same-key clone replay through the operator surface
  (unit-test-only).
- No E04 running-VM snapshot, restart-mid-copy, or 5-node lane, and no
  E08/E09/E12 lanes (blocked as recorded in their epics).

## 10. Lab interventions (disclosed)

- A qcow2 carrier was swapped in for a raw one to force a deterministic stord
  refusal for #978/#979; the product never creates that state.
- Rows for leaked/retained artifacts were deleted by hand **after** confirming
  no artifact existed, to finish cleanup: #974 boot volumes, the #990 retained
  target, the #1005 stuck VM + Pending boot volume, and the #1004 nfs volume.
  One stuck `DeleteVm` (retrying on `not found`) was terminalised by hand.
- `node1`/`node3` authority was flipped between `legacy` and `core-managed`
  during the run and restored to `core-managed`; both agents ended active and
  re-reported inventory.

## 11. Defect-fix delta — post-merge re-verification (2026-12-14, `fc478869` → `dacc2484`)

Status: **complete; one new defect (#1015), one repair-path defect found and fixed
(#1014), one audit-subject follow-up (#1017), and the repair path re-verified
after the fix.**

This section re-runs, on the same three-node nested-virt lab, the behaviours
whose unit/integration evidence landed in the seven defect-fix PRs
(`4622ed0f`, `82293f3e`, `c0a980d1`, `0b6385f9`, `a7a0d401`, `a736a417`,
`fc478869`). It is lab evidence only: no production, KVM-hardware,
shared-storage or performance qualification is claimed.

### Build under test

- First build: `main` merge SHA `fc478869` (PR 7, audited reclaim of a retained
  re-dispatched clone target), packages `0.4.0~snapshot.fc478869`.
- Re-verification build: `main` merge SHA `dacc2484` (PR #1016, the #1014 fix),
  packages `0.4.0~snapshot.dacc2484`.
- `chv-controlplane`, `chv-agent`, `chv-stord`, `chv-monitor-agent`, `chvctl`
  installed with `dpkg -i --force-confold` on node1/node2/node3. All four
  binaries report `0.4.0 (commit dacc2484, build 2026-12-14, channel stable)`;
  migrations applied through `0095`; `/v1/health` 200 with auth, 401 without.
- `chv-controlplane` runs only on node2; the node1/node3 units are disabled (the
  agents connect to node2). The initial batch install left the old `chvctl` on
  node1/node3 (`dpkg` called the new build a "downgrade" because `fc478869`
  sorts above `dacc2484`); all three nodes were explicitly brought to
  `0.4.0~snapshot.dacc2484` before the re-verification.

### Result summary

| Section | Result | Notes |
|---------|--------|-------|
| D1 #1005 legacy undersized create | pass | typed refusal, boot volume released, delete + duplicate delete `Succeeded`, normal create runs |
| D2 #1005 absent-runtime delete | pass | `RetryPending` ×6 then `Succeeded`, attachments cleared, no `Failed` |
| D3 #1005 core-managed failed create | **fail (new #1015)** | task/operation `Succeeded`, VM `Failed`, boot volume stays `Pending` attached until the VM is deleted |
| D4 #981 unmapped stord code | not run | no synthetic-code hook on the lab; covered by `unmapped_stord_code_ack_terminalises_as_invalid_argument` |
| D5 #1004 nfs attach | pass (happy path) | absolute locator, mount/image_type/migratable, lease witness, detach + delete clean; stale-spec sub-case not run |
| D6 #993/#996/#994 marker identity | not run | no direct gRPC accept tooling on the lab; covered by the cited service/store tests |
| D7 #990 retained clone target | pass after #1014 | pre-fix `500`; post-fix clean probe, row deletion, audit row, publish-file and class negatives, unconfirmed refusal, id-reuse re-clone |
| D8 regression sweep | pass | both nodes healthy/schedulable after cleanup; only the D3 finding; one transient capacity `Degraded` explained below |

### D1. #1005 — legacy create undersized boot disk

`node3` was set to `authority_mode = "legacy"`, then:

```
chvctl vm create d1small2 --node node3 --image e01-target-only --disk-size-gb 2
```

- accepted synchronously (vm `4be2769647eb50d5861c5675d7a7193e`, task
  `7936df28af05291bf8b90b28fc6df0a6`);
- task terminalised `Failed` / `INVALID_ARGUMENT`:
  `requested size_bytes 2147483648 is smaller than the materialized seed image
  3758096384 bytes (/var/lib/chv/images/noble-lab.raw); refusing to materialize
  more than the recorded capacity`;
- the VM never materialised: no `/var/lib/chv/agent/vms/<id>`, no fragment,
  `power_state` remained desired-only;
- the optimistic boot volume `4417138ed99d9a19e972e7f6f5e8bc02` was released in
  the same transaction: `volume_desired_state.attached_vm_id = NULL`,
  `desired_status = Detached`, `desired_generation = 1797221150328`; the CP
  logged `VM create failed; never-materialised boot volumes released …
  detached_volumes=1`;
- `chvctl vm delete` → `DeleteVm Succeeded` (task
  `3841b66515d76d904a83dc54eb172497`); a duplicate delete returned
  `recorded_status: Succeeded`; `live_vms` count 0 for the id;
- a subsequent create with `--disk-size-gb 4` (`d1ok`,
  `578ecdccfce4fe581d22f2dcc9458119`) reached `Succeeded` and a materialised
  runtime (VMM started) — the normal path is unaffected.

The first D1 attempt (`d1small`, `356a1159…`, task `8b5cbdf5…`) produced the
same typed refusal; the create transaction left no `vms`, `vm_desired_state`,
`volumes` or `operations` row, so it is recorded here only as a second
observation of the refusal, not of the release.

`node3` was restored to `core-managed` afterwards.

### D2. #1005 — absent-runtime delete converges

With `node1` temporarily `legacy`, VM `d2vm`
(`0cbcd9777ce4f059bafd26699a535481`) was created and reached a running VMM.
It was stopped, then `/var/lib/chv/agent/vms/<id>` was removed by hand before
the delete (the stop had not finished draining), then:

```
chvctl vm delete 0cbcd9777ce4f059bafd26699a535481
```

- task `e461b2bed16bffee4ec8be0405bb21c1`: `RetryPending` ×6, then
  `Succeeded`; no `Failed` operation;
- boot volume `488c60ef9425464c2899de3b034904b0` `Detached`;
- `live_vms` count 0 for the id.

`node1` was restored to `core-managed` afterwards.

### D3. #1005 — core-managed failed create (finding: #1015)

With `node3` back in `core-managed`, the same undersized request was issued:

```
chvctl vm create d3small --node node3 --image e01-target-only --disk-size-gb 2
```

- task `b0ca357a894c4fbe701d59eea9182d58` → **`Succeeded`**;
  `operations` row `CreateVm Succeeded`, `error_code NULL`;
- `vm list` → `d3small` (`b17f62aac9dc7e5a8c2be7c106bf5b96`) `power_state
  Failed`; `vm_observed_state.runtime_status = Failed`,
  `last_error = INVALID_REQUEST`;
- the agent's core ledger has `create_vm failed`
  (`error_json {"code":"INVALID_REQUEST"}`, `retry_count 1/3`) and the agent
  logged the typed cause (`InvalidArgument { field: "open_volume", reason: …
  size_bytes … }`), but no VMM, runtime dir or fragment exists;
- the boot volume `d7e67d4becd35a059da175204e35f9a2` stays attached to the VM
  with `desired_status = Pending` and no `volume_observed_state` row.

So the failure is visible only as VM observed state; the operation/task surface
reports success and #1005's release never runs on this path. Filed as **#1015**
with the full reproduction.

A control create with `--disk-size-gb 4` on the same node (`d3ok`,
`e76783ca5b39ecea635166a3da04fe17`) completed normally (core op `succeeded`,
VMM running), so this is specific to the failed-execution path.

Sweep cleanup added one data point: deleting `d3small` (`DeleteVm Succeeded`,
task `bb2e4c8f02f5dfcd22c8dc3292b190a2`) released the stuck boot volume to
`Detached`. The leak is therefore recoverable by deleting the VM, but the create
still reports a false success.

### D4. #981 — unmapped stord code

Not run on the lab: no synthetic hook or alternate stord build emits an
unmapped in-band code. Covered by
`orchestrator::tests::unmapped_stord_code_ack_terminalises_as_invalid_argument`
(`crates/chv-controlplane-service/src/orchestrator.rs`): one dispatch,
terminal `Failed/INVALID_ARGUMENT` carrying the code, never `RetryPending`.

### D5. #1004 — nfs attach

With `node1` temporarily `legacy`:

```
chvctl volume create d5nfs --node node1 --size 1G --storage-class nfs
```

- `CreateVolume Succeeded` (`73f1b5baa8236eebff470f3785c8630e`), volume
  `70db69fb28647e48717b979b6c3dc01a` (`data`, class `nfs`, 1 GiB, node1);
- `POST /v1/volumes/mutate {"action":"attach"}` on running VM `d5vm`
  (`e6e937a3f8a1d955892c52c2e4d36e45`) → `AttachVolume Succeeded`
  (`AttachVolume-f55f19bd32466b944893a3e933f0691f`);
- stord opened the export with the absolute locator:
  `opening nfs volume on the fenced export … path=/mnt/chv-shared/<id>.img
  mount=/mnt/chv-shared image_type=Raw migratable=true`, then
  `attaching local volume … path=/mnt/chv-shared/<id>.img`; no
  `nfs_mount_path` error, no failed lease release;
- `volume_lease` epoch 2 `held` for the attach operation; the witness line was
  written with `export_fsid=0000000000000000` (this lab export's fsid — see
  the E07 note in the first run);
- `chvctl volume list` showed the volume `Attached` to `d5vm`;
- detach (`DetachVolume-9c4f9d855c50dd3db6782030d867a0d1`) → `Succeeded`; stord
  detached and closed the same absolute path; the witness was marked released
  (`reason="vm_stop"`);
- `chvctl volume delete` → `DeleteVolume Succeeded`
  (`6bc9b9eb54a10a2da390e2e929fc4bba`); stord
  `destroyed local volume file … path=/mnt/chv-shared/<id>.img`; the file is
  gone from the export.

The stale/partial nfs-spec sub-case was not run: the attach spec's `nfs` block
is built server-side from fresh node facts, and there is no operator surface to
submit a partial block; the agent-side parse refusal is covered by unit tests.

`node1` was restored to `core-managed` afterwards.

### D6. #993/#996/#994 — marker identity and attribution

Not run on the lab: no direct gRPC accept client (or grpcurl with the node
service descriptors) is available on the nodes, and the BFF always mints a
fresh `meta.operation_id`, so the same-generation / cross-RPC replay shapes are
unreachable through the operator surface. Covered by
`snapshot_family_null_correlation_replay_race_loser_writes_no_marker`,
`terminal_snapshot_accept_replay_writes_no_marker_and_spares_the_new_owner` and
the store's snapshot-marker tests.

### D7. #990 — retained re-dispatched clone target

Reproduced on `fc478869` (core-managed `node3`): VM `d7vm`
(`22384ae8182b3b8c7670eb72641e1cba`) running with boot volume
`fb70dbe95fcd80b7131ea9bc37722eb3`; the agent was stopped so the clone's first
dispatches failed transport, then restarted:

```
chvctl volume clone fb70dbe95fcd80b7131ea9bc37722eb3 --name d7tgt3
```

- final attempt refused `SNAPSHOT_IN_USE`; operation
  `CloneVolume-2a39545159b246c4e2c05a9473aee863` `Failed`, `dispatch_attempts 9`,
  `desired_generation 1797221282905`;
- the target was retained: `volumes` + `volume_desired_state` rows for
  `d7tgt3` (source and clone-operation columns set, `desired_status` empty), no
  `d7tgt3.img`, no `.part`; no `ReclaimCloneTarget` operation row; CP logged
  `target retained: … retention=Some(Redispatched)`.

First `force-reclaim-clone-target` attempt (pre-#1014):

- `chvctl volume force-reclaim-clone-target d7tgt3 --confirm` →
  `HTTP 500 INTERNAL_ERROR`; rows unchanged, no `ReclaimCloneTarget` operation
  row (the BFF wrote a failed-500 audit row); the volume row survived;
- CP log: agent probe failed with `stord stat_volume failed (code
  INVALID_ARGUMENT): … read-only artifact stat is not supported for class
  'local' by the local backend`;
- root cause: the `chv-stord` boxed-backend wrapper dropped
  `stat_artifact`/`supports_artifact_stat`; filed as **#1014**, fixed in §11.7.

Post-fix results are recorded in §11.7 (same retained target, new build).

### D8. Regression sweep

Final state after cleanup (all components `dacc2484`):

- `chvctl health check`: database reachable, monitoring ok, status ok.
- `chvctl health cluster`: control plane `Healthy`; nodes `Healthy` 2/2 (node2
  is the CP and not an enrolled node), `healthy: 2`, `degraded: 0`; storage,
  network and migrations remain `Unknown` (no observer until E07/E03/E09). The
  top-level alert field reports `Unknown` while the aggregated status is
  `healthy`; that is the existing no-cluster-SLI shape, not a failure.
- `chvctl node list`: node1 and node3 `TenantReady healthy schedulable`; `vm
  list` empty.
- Failed operations since the delta began are exactly the expected test
  refusals: `CloneVolume`/`SNAPSHOT_IN_USE` for `d7tgt2` (single-dispatch
  discard), `d7tgt3` (retained, then reclaimed), `d7pub` (publish-file
  negative), plus `CreateVm`/`INVALID_ARGUMENT` (D1) and
  `CreateVm`/`INVALID_REQUEST` (D3, #1015). No other `Failed` operation.
- Transient capacity degradation: after several 4 GiB carriers the node3 agent
  reported `disk pressure detected: available space below threshold
  disk_available_bytes=4644773888 threshold_bytes=5368709120`, moved to
  `Degraded`/`schedulable=false`, and recovered within the same tick; the CP
  surfaced `degraded` until the carriers were reclaimed. Free space returned to
  13 GiB and both nodes to `TenantReady healthy`. This is the health model
  behaving as designed, not a service regression.

Only defect reproduced by the sweep: the D3 operation/task surface (#1015).

### 11.7 The #1014 fix and the repair-path re-verification

**Fix.** #1014 (the boxed stord backend dropped `stat_artifact`/
`supports_artifact_stat`, so every local-class probe was refused and the #990
reclaim returned 500) is fixed by PR #1016 on branch `fix/boxed-stat-forwarding`:

- head `8d10d5a0`, merge commit `dacc2484`; first parent `fc478869`; merge tree
  `dc8212d1…` equals the pre-merge `git merge-tree`; merge commit signature
  verified; merged through the temporary bypass-actor cycle and the ruleset
  restored by the merge script.
- `impl StorageBackend for Box<dyn StorageBackend>` now forwards both methods;
  all 26 trait methods were checked against the forwarding impl. Review
  fold-in: the empty class (`""`) is a local alias the concrete backend accepts,
  but the handler's path-allowlist gate omitted it, so forwarding would have
  made an absolute-locator `""` probe skip containment. `""` now takes the same
  gate.
- Tests: `stat_volume_reports_absent_through_a_boxed_backend` (the production
  `Arc<Box<dyn StorageBackend>>` shape: typed `OK`, `exists=false`,
  `part_in_flight=false`, no carrier created) and
  `stat_volume_empty_class_absolute_locator_hits_the_path_allowlist`
  (`ACCESS_DENIED`, no carrier). Negative controls: stashing only the
  `trait.rs` forwarding fails the first; removing the `""` arm fails the second.
- Targeted checks green: `cargo build --workspace`, `cargo nextest run -p
  chv-stord-backends -p chv-stord-core` (381 passed / 14 skipped), clippy
  `-D warnings`, fmt, doctests; PR CI green (0 non-pass, KVM smoke skipped).

**Build.** `0.4.0~snapshot.dacc2484` installed on all three nodes; all
components report commit `dacc2484`; both agents healthy; the retained
`d7tgt3` rows and the failed `CloneVolume-2a395451…` row survived the upgrade
unchanged.

**Post-fix reclaim of the same retained target.** Pre-probe confirmed no
`d7tgt3.img` and no `.part` anywhere under `/var/lib/chv`. Then:

```
chvctl volume force-reclaim-clone-target d7tgt3 --confirm
```

- `HTTP 200`; response probe `exists=false`, `part_in_flight=false`,
  `size_bytes=0`, `backend_class="local"`, locator `d7tgt3.img`, node `node3`;
  `removed_rows: ["d7tgt3"]`;
- reclaim operation `op-reclaim-8ce3af64-64ca-4bfc-ad0e-75a837fd7345`
  (`ReclaimCloneTarget`) `Succeeded`, `resource_id=d7tgt3`;
- `volumes` and `volume_desired_state` counts for `d7tgt3` both 0;
- `audit_log` row `volume.reclaim_clone_target`, `outcome=success`,
  `status_code=200`, actor `admin`; the generic BFF row records
  `resource_id=reclaim-clone-target` and an empty `operation_id` (follow-up
  **#1017**; the operation row names the volume).

**Unconfirmed invocation (post-fix).** Against the still-existing boot volume
`fb70…`:

```
chvctl volume force-reclaim-clone-target fb70dbe95fcd80b7131ea9bc37722eb3
```

exits `1` with the usage refusal (`refusing to reclaim a retained clone target
without --confirm; the server first runs a read-only artifact probe …`); the
audit-row count is unchanged and the volume row survives, proving no request is
sent.

**Publish-file negative.** A second retained target `d7pub` was produced the
same way (agent stopped, clone accepted, restarted): operation
`CloneVolume-dabdee2fbd3d87254d8c08408673ec91` `Failed/SNAPSHOT_IN_USE`,
`dispatch_attempts 2`, rows retained. A 4096-byte `d7pub.img` was created at
the carrier locator, then:

```
chvctl volume force-reclaim-clone-target d7pub --confirm
```

→ `HTTP 409 CONFLICT`: `artifact probe reported exists=true
part_in_flight=false size_bytes=4096 at d7pub.img on node node3`; rows retained,
no deletion, failed-409 audit row. The file was removed and the same command
then returned `HTTP 200` with a clean probe and `removed_rows: ["d7pub"]`
(operation `op-reclaim-827ceb06-ae0e-48d0-a52d-46c557f7c09c` `Succeeded`,
rows 0).

**Non-local-class negative.** With `d7pub` retained (before the successful
reclaim), its `volumes.storage_class` was set to `nfs` in the CP database (a
disclosed fixture) and the confirmed command returned `HTTP 409 CONFLICT`:
`refusing to reclaim clone target d7pub: class 'nfs' keeps its carrier outside
the local runtime dir, and its export locator is not recorded on the target row
without a session; this repair supports local-carrier clone targets only`.
No stord probe was issued; rows were retained; the audit row is a failed 409.
The fixture was cleared (`storage_class=NULL`) before the successful reclaim.

**Re-clone and target-id reuse.** With `d7vm` stopped (`StopVm Succeeded`,
`vm_observed_state.runtime_status = Stopped`), the freed id was cloned again:

```
chvctl volume clone fb70dbe95fcd80b7131ea9bc37722eb3 --name d7tgt3
```

- `CloneVolume-3df4f63a1f27bb2ec191af502c7eac7a` `Succeeded` after 6 dispatch
  attempts; `d7tgt3.img` materialised at 4294967296 bytes on node3; volume row
  4 GiB with `clone_source_volume_id` and `clone_operation_id` recorded, not
  attached.
- The reclaim therefore freed the target id and left the normal clone path
  intact. (The `--no-shutdown` VMM process remained resident after the graceful
  stop while the observed state was `Stopped`; the clone succeeded, so the
  volume session was released. Not treated as a finding.)

### 11.8 Cleanup and interventions (delta)

- **VM deletes.** `d3ok`, `d7vm` and `d3small` were deleted at the end:
  tasks `af366e0e941f9c59342ab7421b7f5344`,
  `28f4d2bc80742f1b8c9493b52f607ee1`, `bb2e4c8f02f5dfcd22c8dc3292b190a2`,
  all `DeleteVm Succeeded`; `d3small`'s stuck `Pending` boot volume was released
  to `Detached` by the delete (see D3).
- **Retained boot disks.** VM delete is implemented as “detach and retain”
  (`orchestrator.rs`: `VM delete succeeded; volumes detached and retained`),
  and the design document for the volume-delete gate explicitly discloses that
  “boot disks … today they do NOT die with their VM” and that no reclassify
  surface exists. The boot-volume rows and the runtime dirs
  `agent/vms/{22384ae8…,e76783ca…,578ecdcc…}` (~3.6 GiB each; the `578ecdcc…`
  `d1ok` VM row was already absent) were therefore left in place.
- **Capacity recovery.** The two D7 clone carriers (`d7tgt.img`,
  `d7tgt3.img`, 8.2 GB) were the delta's own artifacts and were deleted; free
  space went from 4.4 GiB to 13 GiB and node3 returned to `TenantReady
  healthy`. The temporary `Degraded` state was disk pressure, not a service
  fault.
- **Clone-delete fixture.** `d7tgt`/`d7tgt3` are NULL-kind embedded clones,
  which the DP6 kind gate deliberately refuses to delete. Their
  `volumes.volume_kind` was set to `data` in the CP database (direct write,
  disclosed) so the existing audited `DeleteVolume` path could remove them:
  operations `0b5eccc20a80200c435196bc87632038` and
  `6218c980ec9a9c66244a429bfcb1f0c9` both `Succeeded`, carriers destroyed,
  rows left as `Deleting` tombstones and hidden from the list. No new delete
  capability was exercised; only the documented standalone-data contract on
  reclassified lab rows.
- **Other fixtures / reads.** `d7pub.storage_class` was set to `nfs` and then
  cleared for the class negative; some CP reads used copies of the live WAL
  descriptors (`/proc/<pid>/fd/…`) because the on-disk WAL inode is unlinked;
  no writes went through that path.
- **`d7tgt2`.** An earlier failed clone (`CloneVolume-4b0c916f…`,
  `SNAPSHOT_IN_USE`, one dispatch) left no retained rows and no carrier — the
  single-dispatch discard path, nothing to clean.
- **Orphan `2f44be0b…`.** Its runtime dir was removed and, after the
  `dacc2484` agent restart, the pending `VmStateReport` for it is gone (0
  mentions; no `vms` row).
- **Authority modes.** node1 was flipped to `legacy` for D2/D5 and node3 for
  D1/D5/cleanup; both were restored to `core-managed` and their agents
  restarted. Final check: `authority_mode = "core-managed"` on both.
- **Issues.** #1014 is closed by #1016; #1015 (false create success / boot
  volume leak) remains open; #1017 (reclaim audit row names the route, not the
  volume) is filed from this run as a low-severity audit-subject follow-up.

### 11.9 What this proves / does not prove (delta)

Proves, on this nested-virt lab only:

- The #1014 forwarding fix restores the operator reclaim in the shipped boxed
  backend shape: clean probe, row removal, `ReclaimCloneTarget` operation, audit
  row; an existing carrier or in-flight publish is refused before mutation; a
  non-local class is refused before probing; an unconfirmed invocation never
  reaches the server.
- The reclaimed target id is reusable, and the normal clone path completes once
  the source VM is stopped.
- #1005's release/delete convergence works on the legacy path; the core-managed
  failed-create path still reports success while the VM is `Failed` (#1015),
  and the boot volume is only released by deleting the VM.
- No new lifecycle regression appeared in the D1/D2/D5/D8 paths; the only
  transient health change was disk capacity, and it recovered.

Does not prove:

- No production, KVM-hardware, shared-storage, migration or performance
  qualification; this is a nested-virt lab.
- D4 and D6 were not run on the lab (no synthetic-code hook / direct gRPC
  accept tooling); only the cited unit and service tests cover them.
- The D5 stale/partial nfs-spec sub-case was not run.
- Reclaim of a shared/remote-class target is refused by design and was not
  otherwise exercised; the nfs negative used a row fixture, not a real nfs
  clone target.
- #1015 and #1017 remain open; no fix is claimed here.
- Guest boot and the tenant data plane remain unproven; no reachability, DHCP,
  DNS or IP claim is made.

## 12. Remaining-defect fixes re-verification (2026-12-14, `c301b30f`/`29bca429`)

Status: **complete; both remaining actionable defects re-verified fixed on the
lab, the #1005 legacy release regression re-checked, and the D8 sweep clean. One
authority-flip observation filed as an ops-note follow-up (#1023).**

This section re-runs the two behaviours fixed after §11 on the same three-node
nested-virt lab: #1015 (a core-managed `CreateVm` whose execution fails after
the submit ack now releases its never-materialised boot volume) and #1017 (the
reclaim audit row names the reclaimed volume and the minted operation). It also
re-checks #1005's legacy release path and the D8 sweep. Lab evidence only: no
production, KVM-hardware, shared-storage, migration or performance
qualification is claimed.

### Build under test

- `main` merge SHA `29bca429` (PR #1022, the #1015 fix; first parent
  `c301b30f`, the PR #1021 / #1017 fix — itself first parent `4074b2fe`).
- Packages `0.4.0~snapshot.29bca429`, built with `make package-deb` and
  installed with `dpkg -i --force-confold --force-downgrade` on node1, node2
  and node3.
- `chv-controlplane`, `chv-agent`, `chv-stord`, `chv-nwd` report
  `0.4.0 (commit 29bca429, build 2026-12-14, channel stable)`; `chvctl`
  package version `0.4.0~snapshot.29bca429`. Migrations apply through `0095`.
- `chv-controlplane` runs only on node2; the node1/node3 units are inactive and
  disabled. `/v1/health` returns 200 with auth and 401 without.
- The lexical snapshot suffix makes `29bca429` sort below `dacc2484`, so
  `dpkg` treats the install as a downgrade; the packages were installed with
  `--force-downgrade`. The package version comparison, not the lexical suffix,
  is the authoritative record, and all three nodes report
  `0.4.0~snapshot.29bca429`.

### Result summary

| Check | Result | Notes |
|-------|--------|-------|
| #1015 core-managed failed create | pass | task/operation `Failed/INVALID_REQUEST` in ~5 s; boot volume released to `Detached` at a fresh generation, no observed row, no artifact; delete converges; 4 GiB control create runs |
| #1005 legacy release regression | pass | typed `INVALID_ARGUMENT`, boot volume released in the same transaction, no observed row |
| #1017 reclaim audit subject | pass | successful reclaim audits `volume`/`a1017reclaim` + the minted `op-reclaim-…`; a 404 refusal audits the same subject with no operation id; no new literal route-segment id |
| D8 regression sweep | pass | health 200/401; both nodes `TenantReady healthy schedulable`; authority `core-managed`; `legacy_copy_replay_v1 = 1`; no VMs; 0 in-flight operations; versions match |
| Authority-flip delete (new) | observation | a VM created under `legacy` cannot be deleted after a raw flip to `core-managed` (Core store has no journal entry): retries then `DISPATCH_FAILED`; delete succeeds after restoring `legacy`. Filed #1023 as an ops note; not a shipped-migration claim |

### 12.1 #1015 — core-managed failed create releases its boot volume

`node3` was `authority_mode = "core-managed"`; seed
`/var/lib/chv/images/noble-lab.raw` is 3 758 096 384 bytes (3.5 GiB).

```
chvctl vm create a1015fail --node node3 --image e01-target-only --disk-size-gb 2
```

- vm `bd3511210270ee7e47ad76374f969aca`, task
  `b4bd2959f84c4554daec3ea8124672a7`;
- `CreateVm` row: `Failed` / `INVALID_REQUEST`, `desired_generation 1`,
  `requested_at 08:37:13Z`, `updated_at = completed_at 08:37:18Z` — corrected
  within one tick, as §11's DB re-check predicted;
- `vm get`: `power_state Failed`, `observed_power_state Failed`,
  `last_error INVALID_REQUEST`; the task list shows the same code and message
  (`create effect terminally failed: INVALID_REQUEST; deterministic failures
  are not re-driven`);
- CP log at `08:37:18.948`:

  ```text
  INFO chv_controlplane_service::orchestrator: failed create corrected;
  never-materialised boot volumes released vm_id="bd3511210270ee7e47ad76374f969aca"
  operation_id="b4bd2959f84c4554daec3ea8124672a7" detached_volumes=1
  error_code="INVALID_REQUEST"
  ```

- the optimistic boot volume `48b6e37f735b2aae7e679843df4eb0ac`
  (`a1015fail-disk`, 2 GiB) is `Detached`, `attached_vm_id = NULL`,
  `desired_generation 1797237438947`, with **no** `volume_observed_state` row;
- no runtime exists on node3: neither
  `/var/lib/chv/agent/vms/bd3511210270ee7e47ad76374f969aca` nor
  `/var/lib/chv/agent/volumes/48b6e37f735b2aae7e679843df4eb0ac.img`;
- `chvctl vm delete` → task `494122bd2beacc08522cdd56feaea397`,
  `DeleteVm Succeeded`; the volume row is unchanged (same generation, still
  `Detached`, still no observed row), proving the release happened at create
  correction and the delete did not have to rescue it. This is the #1005
  contract restored on the core-managed path.

Control on the same node:

```
chvctl vm create a1015ok --node node3 --image e01-target-only --disk-size-gb 4
```

- vm `1ef9eb57933678e3f6e7d3c23d1e479f`, task
  `f9acc7e8caad44684bde53b2cb2fd9ae` → `CreateVm Succeeded`;
- a `cloud-hypervisor` process for the VM was resident on node3 (`pid 86016`);
  the boot volume `ae412c9ad1a6988f4ddc64ad0cbc110b` reached an observed
  `Attached` row, so the never-materialised predicate cannot release it;
- `StopVm-02a84098b567f4698d91b0b0aeef3609` and delete task
  `113ab9e38acc7a1080099ca620acf951` both `Succeeded`; the retained volume is
  `Detached` at desired generation `1797237527001`, and its observed row still
  records the earlier `Attached` state.

### 12.2 #1005 — legacy release regression

`node3` was set to `authority_mode = "legacy"` and the agent restarted:

```
chvctl vm create a1005leg --node node3 --image e01-target-only --disk-size-gb 2
```

- vm `9f43094ea85a8b9091e8249a4c757116`, task
  `27df4e924ac0c1dda69d5c08f25b923e` → `CreateVm Failed / INVALID_ARGUMENT`
  with the typed cause (`requested size_bytes 2147483648 is smaller than the
  materialized seed image 3758096384 bytes … refusing to materialize more than
  the recorded capacity`);
- CP log: `VM create failed; never-materialised boot volumes released …
  detached_volumes=1 error_code="INVALID_ARGUMENT"`;
- boot volume `99b201a12969001d58134dceb3915837` (`a1005leg-disk`) is
  `Detached`, unattached, `desired_generation 1797237559048`, no observed row.

The normal-path release is unchanged by the #1015 store-method split.

### 12.3 #1017 — the reclaim audit row names the reclaimed volume

A successful reclaim needs a terminally failed re-dispatched clone target with
no carrier. The lab had no natural candidate left after §11 (the D7 target was
reclaimed and `d7pub`/`d7tgt2` rows were already gone), so the precondition was
**synthesised in the control-plane database** (direct write, disclosed):

- volume `a1017reclaim` on node3, class `local`, 1 GiB, `desired_status NULL`,
  no attachment, no observed row, no lease, no artifact;
- `volume_desired_state.clone_source_volume_id = fb70dbe9…`,
  `clone_operation_id = CloneVolume-10171017101710171017101710171017`,
  `desired_generation = 1797237600000`;
- a `CloneVolume` operation `Failed` / `SNAPSHOT_IN_USE`,
  `dispatch_attempts = 2`, correlation `source=fb70dbe9…`, same generation.

The route, artifact probe, store guard, row deletion, operation mint and audit
row all ran for real:

```
POST /v1/volumes/reclaim-clone-target
{"volume_id":"a1017reclaim","confirm":true}
```

- HTTP 200, probe `exists=false part_in_flight=false`, reclaim operation
  `op-reclaim-33beb06e-5535-4055-a6b5-98470222936a`; the `volumes` and
  `volume_desired_state` rows are gone and the `ReclaimCloneTarget` operation
  is `Succeeded` with `correlation_id
  reclaim_of=CloneVolume-10171017101710171017101710171017`;
- the audit row (`occurred_at_ms 1797237629131`, actor `admin`) is:

  | action | resource_kind | resource_id | operation_id | outcome | status |
  |---|---|---|---|---|---|
  | `volume.reclaim_clone_target` | `volume` | `a1017reclaim` | `op-reclaim-33beb06e-5535-4055-a6b5-98470222936a` | `success` | 200 |

- a second invocation for the now-absent volume returned 404 and wrote a second
  row (`1797237638529`) with the same `volume`/`a1017reclaim` subject, a NULL
  operation id and `failed`/404 — the subject is recorded on refusals too;
- the five historical pre-fix rows from §11.7 (`resource_id =
  "reclaim-clone-target"`, empty operation id) are left untouched as evidence;
  no new row uses the route segment as an id.

### 12.4 D8 regression sweep

- `/v1/health`: 200 with the operator token, 401 without.
- `chvctl node list`: node1 and node3 both `TenantReady`, `healthy`,
  `schedulable=true`.
- `node_inventory`: both nodes `authority_mode = "core-managed"`,
  `legacy_copy_replay_v1 = 1`.
- `chvctl vm list`: no VMs. `operations` in `Pending`/`Accepted`/`Running`/
  `RetryPending`: 0.
- Package versions on node1/node2/node3 all
  `0.4.0~snapshot.29bca429`; component `--version` output all names commit
  `29bca429`.
- No transient `Degraded` state appeared in this rerun; free space on node3
  stayed above the disk-pressure threshold after the failed creates released
  their never-materialised volumes (they wrote no carrier).

### 12.5 Observation — raw authority flip with legacy-only state (filed #1023)

The #1005 delete in §12.2 was deliberately deferred until after node3 was
restored to `core-managed`. That exposed an expected-but-undocumented operator
trap:

- `chvctl vm delete 9f43094ea85a8b9091e8249a4c757116` →
  `DeleteVm 82880c6438724018d4eacc4d57ca3799` `RetryPending` / `AGENT_REJECTED`
  at attempts 2 and 3, then terminal
  `Failed / DISPATCH_FAILED` at `08:40:56Z`:
  `permanently failed after 3 retries: … resource vm 9f43094ea85a8b9091e8249a4c757116
  was not found`;
- the cause is that the VM was created under `legacy`, so the Core store has no
  journal entry for it; the core-managed delete asks the Core authority and gets
  `StoreError::NotFound`, which the dispatcher treats as a retryable refusal;
- after restoring `legacy` and restarting the agent, `chvctl vm delete` created
  `DeleteVm 2add20e01b21d937594d9692f48613db` with `retried_after
  82880c64…` → `Succeeded`; `chvctl vm list` is empty again, and node3 was
  restored to `core-managed`.

Assessment: the retry budget is bounded and terminal, no row is corrupted, and
the supported legacy→core transition is the checksum-bound import/cutover path
(`docs/specs/cellhv-core-startup-authority.md`), not a raw `authority_mode`
edit. The matrix and ops docs do not currently say that legacy-only VMs must be
removed before a raw flip; filed as **#1023** (ops note, low). This is a
lab-device consequence, not a claim that the shipped cutover is broken.

### 12.6 Cleanup and interventions (this rerun)

- **#1017 fixture.** The retained clone-target precondition in §12.3 was
  inserted directly into the control-plane database (volume, desired state,
  failed `CloneVolume` operation) because no natural candidate remained. The
  reclaim itself deleted those rows through the normal store guard; no other
  CP rows were written by hand.
- **Authority modes.** node3 was flipped to `legacy` for §12.2, restored to
  `core-managed`, flipped to `legacy` again only to delete the legacy-created
  VM (§12.5), and restored to `core-managed` with an agent restart. Final
  inventory reads `core-managed` for both nodes.
- **Stray control plane on node1/node3.** The shipped `chv-agent.service`
  `Wants=` the control plane, so restarting the agent after the package install
  re-triggered the disabled `chv-controlplane` unit on both nodes; it fails to
  start there (`Error: Io(… "No such file or directory")`) and enters an
  auto-restart loop (counters 27 347 on node1 and 8 760 on node3 at the time of
  the check). The units were stopped again; they are `inactive`/`disabled`, and
  only node2 runs the CP. Node3's loop had also been stopped before the rerun
  (counter above 8 670); this rerun's agent restarts re-triggered it.
- **Retained boot disks.** The three volumes created here —
  `48b6e37f…` (`a1015fail-disk`), `ae412c9a…` (`a1015ok-disk`) and
  `99b201a1…` (`a1005leg-disk`) — are `Detached` and retained, consistent with
  the deliberate detach-and-retain delete contract and the #522 DP6 disclosure.
  Volume delete is refused on `core-managed` nodes; removing them would require
  another authority flip and is left to #974's reclamation decision.

### 12.7 What this proves / does not prove

Proves, on this nested-virt lab only:

- A core-managed create whose Core effect fails after the submit ack is
  terminalised `Failed` in one tick **and** the never-materialised boot volume
  is released in the same guarded transaction; a materialised volume is not
  released, and the delete that follows converges without rescuing the volume.
- The #1005 legacy release path is unchanged.
- The reclaim audit row is joinable to the reclaimed volume and the minted
  `ReclaimCloneTarget` operation on success, and records the volume subject on
  refusal.
- The D8 sweep is clean at `29bca429`.

Does not prove:

- No production, KVM-hardware, shared-storage, migration or performance
  qualification; this is a nested-virt lab.
- Guest boot and the tenant data plane remain unproven; no reachability, DHCP,
  DNS or IP claim is made (#1002).
- The #1017 success path used a synthesised retained-target precondition; the
  natural D7 shape was exercised in §11.7 on the same store/route guard.
- The raw authority flip in §12.5 is a lab device; the shipped legacy→core
  import/cutover path was not exercised in this rerun.
- E04 running-VM snapshot, restart-mid-copy and the 5-node lane remain unrun;
  E08 remains blocked by #893; the zero-`fsid` witness limitation is unchanged.

## 13. #1002 UEFI firmware pin + rc.19 delta re-check (2026-12-14)

Environment and build:

- same three-node nested-KVM lab (node1/node3 agents, node2 control plane;
  `192.168.122.11/12/13`), nested virtualization available;
- `main` at `8e5efaef` (PR #1030 merge: Cloud Hypervisor edk2 UEFI firmware
  pin, upgrade-safe firmware install, qual-harness hardening);
- packages `0.4.0~snapshot.8e5efaef` installed on all three nodes; every
  daemon reports `0.4.0 (commit 8e5efaef, build 2026-12-14, channel stable)`
  and `chvctl` is the same snapshot. Database migrations remain at `0095`.
- `/var/lib/chv/hypervisor-fw` on all three nodes is
  `4194304` bytes, `chv:chv 0644`, sha256
  `dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624`
  (Cloud Hypervisor edk2 `CLOUDHV.fd`, release `ch-97eeb7b09`). node2/node3
  still carried the legacy 134536-byte `rust-hypervisor-firmware` artifact at
  the start of this run and were upgraded to the pin for the boot lane.

### 13.1 #1002 — firmware boot through the product path

`fw2` was created on **node3**, the node that had the legacy artifact before
this run, so the lane exercises the upgraded firmware rather than a
pre-existing file:

```
chvctl vm create fw2 --node node3 --image e01-target-only --disk-size-gb 4
→ vm 7f99195bcf063e757e1f5e99b0c42f0b, CreateVm task
  f046f67d18b31382da29a9edc84ba53c, Succeeded
chvctl vm start 7f99195bcf063e757e1f5e99b0c42f0b
→ accepted; cloud-hypervisor --no-shutdown --api-socket .../vm.sock running
```

After ~90 s the agent serial capture
`/var/lib/chv/agent/vms/7f99195bcf063e757e1f5e99b0c42f0b/console.log`
was 68,450 bytes and contained:

- `BdsDxe: loading Boot0002 "UEFI Misc Device" from PciRoot(0x0)/Pci(0x1,0x0)`
- `BdsDxe: starting Boot0002 ...`
- `[ 0.000000] Linux version 6.8.0-147-generic ... Ubuntu 6.8.0-147.147-generic`
- `[ 13.012861] systemd[1]: Detected virtualization kvm.`
- `Cloud-init v. 26.1-0ubuntu1~24.04.1 running 'init-local' ... Up 19.44 seconds`
  followed by the network stage.

`vm-config.json` carries `"payload":{"firmware":"/var/lib/chv/hypervisor-fw"}`
and a Raw boot disk. The boot disk mtime moved to `2026-12-14 14:46:13`
(size 4,294,967,296 bytes). A read-only mount of partition 1 showed:

- `/var/lib/cloud/instances/7f99195bcf063e757e1f5e99b0c42f0b/` with
  `boot-finished`, `cloud-config.txt`, `network-config.json`, `obj.pkl`,
  `scripts/`, `sem/`, `user-data.txt` all written at 14:45;
- `/var/log/auth.log` at `2026-12-14 14:45:32` (5,475 bytes).

Stop + delete converged (`vm list` empty) and `fw2-disk` volume
`85246163a3eed8b920b92ee7a52bfb31` remained `Detached`, with its 3.5 GiB
runtime artifact retained under `vms/7f99195bcf063e757e1f5e99b0c42f0b/`
(the #792 detach-and-retain contract, unchanged).

Assessment: the pinned Cloud Hypervisor edk2 UEFI firmware boots the stock
Ubuntu cloud image through `CreateVm` + explicit `StartVm`; the guest reaches
userspace, runs cloud-init and writes to its boot disk. This is the lab
firmware-boot lane only. It is **not** a production, bare-metal, KVM-hardware
or guest-data-plane qualification, and it does not implement or prove the
boot-liveness / false-`Running` guard tracked by **#1032**.

### 13.2 #974 — rc.19 freezes without row reclamation

The never-materialised boot-volume shape was re-run on node3 with the
technically invalid request that produced it before:

```
chvctl vm create fw974fail --node node3 --image e01-target-only --disk-size-gb 2
→ vm 21ed4bf49631ed238ba9d5f1cd9f3c05, CreateVm task
  9667425110443878360720d52e1b671f
```

The task terminalised `Failed / INVALID_REQUEST` (the 2 GiB disk is below the
3.5 GiB seed image), `observed_power_state` became `Failed`, and no VM runtime
directory was materialised (`vms/21ed4bf4…` absent). The boot volume
`9ef0940e3a14e89d81d2c7b5b78eac55` (`fw974fail-disk`, 2 GiB) was released:

- `volume_desired_state`: `Detached`, generation `1797259611539`, no
  `attached_vm_id`;
- `volume_observed_state`: no row.

Deleting the failed VM converged (`vm list` empty) and left the volume row
`Detached`. This is the intended **#1015** release without **#974** row
reclamation: rc.19 keeps the ownership row and discloses the orphan exactly as
decided on 2026-12-14. `#974` remains open post-rc.19; the row is not silently
hard-deleted, because a `Pending` volume with no observation is not proof that
the Core/stord side never materialised storage.

### 13.3 Regression sweep

After the lanes, at `8e5efaef`:

- node1/node3 `TenantReady`, `healthy`, `schedulable`, `authority_mode =
  core-managed`; node2 runs the only control plane and node1/node3 CP units
  are `inactive`/`disabled`;
- `/health` returns 200 with and without a bearer token; the read endpoints
  `/api/v1/vms` and `/api/v1/nodes` also return 200 without a token on this
  lab configuration. This is recorded as observed lab behaviour, not a
  qualification of the authorization tier.
- zero in-flight operations, zero `Failed` VMs after cleanup, migrations `0095`;
- retained volumes are all `Detached` (`fw2-disk`, `fw974fail-disk` and the
  earlier lane volumes); node3 has 20 GiB free.

### 13.4 What this proves / does not prove

Proves, on this nested-virt lab only:

- The #1030 firmware pin installs as the 4 MiB `CLOUDHV.fd` artifact with the
  expected digest on the nodes used for the lane, and the product
  CreateVm/StartVm path boots the stock Ubuntu cloud image through it.
- The #1015 failed-create release still detaches a never-materialised boot
  volume at a fresh generation, and rc.19 deliberately does not reclaim the
  row (#974).

Does not prove:

- Any production, bare-metal, KVM-hardware, 5-node, performance, migration or
  storage qualification; this is a three-node nested-virt lab.
- The boot-liveness / typed-boot-failure contract (#1032): a VMM process that
  never executes a guest can still be reported `Running`.
- Installer execution on a clean host: the fresh-host lane and the exact-tag
  real-KVM lane are not run here because no self-hosted GitHub runner is
  registered; package installation on already-provisioned lab nodes is not a
  substitute. The installer firmware path is covered offline by
  `tests/scripts/install-firmware-pin.sh` and
  `tests/scripts/quick-install-firmware-pin.sh`.
- The qualification-tree trust boundary filed as **#1033** (root stages and
  executes candidate daemons under the `chv`-writable `CHV_QUAL_ROOT`); #1030
  hardened only the firmware and cloud-hypervisor sources.
