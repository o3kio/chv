# First test-environment run — wave-3 (2026-12-13)

Status: **complete for the planned sections; guest boot not demonstrated.**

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
