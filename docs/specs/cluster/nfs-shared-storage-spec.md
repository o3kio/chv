# NFS Shared Storage Spec (interim `legacy-stord` class)

**Status:** Proposed — 2026-12-08
**Owner:** `chv-stord-backends` (`LocalFileBackend` directory mechanics) and `chv-stord-core` (mount validation, lease service, health)
**Authority:** [ADR-004](../adr/004-storage-datapath.md) (**amended**: replaces the blanket "NFS-backed tenant disks" non-goal with this constrained class), [ADR-028](../adr/028-volvisor-storage-orchestration.md) (**deviation** recorded, with sunset clause); new ADR-031 `docs/specs/adr/031-shared-storage-migration-substrate.md` (Proposed)

**Program:** [`docs/plans/2026-12-08-chv-cluster-program-brief.md`](../../plans/2026-12-08-chv-cluster-program-brief.md) §D4 (Wave 4).
**Contract:** [`chv-volume-backend-v1`](../contracts/chv-volume-backend-v1.md) §3 (owner/classes), §5 (capabilities), §9 (errors); proposed [`chv-cluster-storage-profile-v1`](../contracts/chv-cluster-storage-profile-v1.md).

## 1. Purpose

Qualify NFS as a first-class **interim** shared-storage substrate for
live-migration disks on a 3–5 host cluster, reusing `LocalFileBackend`
(`crates/chv-stord-backends/src/local.rs`). This spec defines the class, mount
validation, the single-writer lease that makes multi-host opens safe, the
raw-only constraint, capacity/health, and the offline local→NFS copy tool.

NFS exists because ADR-028's end state (Volvisor) has no shared-filesystem
provider and is not implemented in this tree. It is a time-boxed bridge with a
sunset (§13).

## 2. Scope

- New class `nfs` under `storage_owner = legacy-stord`.
- Operator-provided mount at an identical absolute path on every host.
- Mount/export identity validation; UID/GID and root-squash posture.
- Per-volume single-writer lease with epoch and fencing.
- Raw lifecycle (create/open/attach/detach/close/grow/destroy); qcow2 refusal.
- Sparse allocation, capacity accounting, overcommit policy.
- Mount-option guidance (`hard`, bounded `timeo`), O_DIRECT for migratable
  disks, locking posture, and NFS version.
- Export health/capacity; preflight refusal on degraded exports.
- Offline local→NFS copy with checksums and rollback.

## 3. Non-goals

- Provider-managed mounts, auto-mount, systemd units, or fstab edits; the
  operator owns the mount (brief §11 q2).
- Volvisor integration or moving `storage_owner` off `legacy-stord`.
- qcow2 on `nfs` for migratable volumes (hard refusal, §5.5).
- iSCSI/Ceph enablement; their `destroy()` gaps are not a shortcut.
- Online local→shared conversion of a running VM.
- pNFS, NFSv4.2 features, Kerberos (`sec=krb5*`), RDMA, multipath.
- Defining the backup target; the [backup spec](backup-restore-spec.md)
  consumes a mount, it does not define one.
- Distributed locking beyond §5.6.

## 4. Terminology

| Term | Meaning |
|---|---|
| Export | Server-side NFS export (`server:/path`). |
| Export identity | `(server, export_path, fsid)` observed on a host. |
| Mount path | Absolute local mountpoint; identical on all hosts. |
| Locator | `nfs:<export_id>/<relative-volume-path>`. |
| Lease | Per-volume record granting one host exclusive write authority. |
| Epoch | Monotonic integer in the lease; increments per acquisition. |
| Fencing | Refusing an open/attach whose epoch is older than the current lease epoch. |
| Migratable volume | Volume attached to a VM eligible for shared-storage live migration. |

## 5. Architecture

### 5.1 Class and owner

`nfs` is a new **legacy-stord** class; `storage_owner` remains `legacy-stord`.
The class table in [volume contract](../contracts/chv-volume-backend-v1.md) §3.3
gains `nfs` for that owner (the contract change ships with this spec, not
silently). No owner is inferred from class.

`LocalFileBackend` accepts `local`/`local-file`/`localdisk`
(`local.rs:257-265`). `nfs` routes through the same directory mechanics behind
an `NfsFileBackend` wrapper (or an `nfs` mode) adding mount validation, lease
acquisition, raw-only enforcement, and export-aware health. Path resolution,
sparse creation, copy, snapshot, and dirty tracking are reused, not
reimplemented.

### 5.2 Locator and path mapping

```text
BackendLocator { backend_class: "nfs",
                 locator: "volumes/<volume_id>.raw",   // relative to export root
                 options: { size_bytes, migratable, … } }
```

`storage_pool_ref` names the export (`export_id`); the locator is the path
**relative to the export root**, so the absolute path is
`mount_path(export_id) + "/" + locator` and is identical on every host by
construction. An absolute locator is accepted only under the validated mount
path, and `..`/unsafe components are rejected; a differing relative part is
`NFS_PATH_MISMATCH`, not a copy.

### 5.3 Mount validation (per host)

Runs at stord startup and on every `ValidateExport`/health cycle; fail-closed. A
failure marks the export `Degraded` and blocks attach of its volumes.

| Check | Method | Refusal |
|---|---|---|
| Is a mountpoint | `statx` device differs from parent, or `/proc/self/mountinfo` match | `NFS_NOT_A_MOUNTPOINT` |
| `fstype ∈ {nfs, nfs4}` | `mountinfo` field 9 | `NFS_WRONG_FSTYPE` |
| Read-write | `mountinfo` `rw` + create/delete probe in `.chv/probe` | `NFS_READ_ONLY` |
| Reachable | `statfs` within timeout; `ESTALE`/`EIO` fail | `NFS_EXPORT_UNREACHABLE` |
| Same export identity | `statfs` `f_fsid` + source + configured `(server, path)` match the CP record | `NFS_EXPORT_IDENTITY_MISMATCH` |
| Same mount path | CP record vs local, normalized | `NFS_PATH_MISMATCH` |
| Free space | `statfs` free > `export.min_free_bytes` | `NFS_LOW_SPACE` (degrades) |

The identity check prevents "same export" with one host on a different dataset.
An `fsid` change after a rebuild is a **new export** (§9.6), never silently
accepted.

### 5.4 UID/GID and root squash

- The `chv` user MUST have the same numeric UID/GID on every host; validated by
  comparing `st_uid`/`st_gid` of `.chv/probe`. Mismatch is `NFS_UID_MISMATCH`
  and blocks attach on that host.
- Preferred server posture: `root_squash` on; files `0600`, directories `0700`,
  owned by `chv`. `no_root_squash` only on a dedicated storage network with a
  recorded exception, and it is a security-review finding.
- If numeric UIDs cannot be aligned, the supported alternative is `all_squash`
  with a documented `anonuid`/`anongid` matching `chv` on every host. Mixed
  postures (some hosts squash, some do not) are refused.
- `chv` MUST NOT be UID 0.

### 5.4.1 Packaging: the daemons must be allowed to write the mount

Both daemons run under `ProtectSystem=strict`, so systemd mounts `/` read-only
for them and only the packaged `ReadWritePaths` set (`/run/chv`,
`/var/lib/chv` for the agent; `/run/chv/stord`, `/var/lib/chv/storage` for
stord) stays writable. An export mounted anywhere else is therefore refused by
§5.3's create/delete probe even though the mount itself is healthy.

There is no default mount path — the operator chooses it (§3) — so the packaged
units cannot hard-code one. The operator adds a drop-in naming the export mount
path for **both** `chv-stord` and `chv-agent` (stord probes and opens the files,
the agent's lease-witness/attachment paths resolve under the same mount):

```ini
# /etc/systemd/system/chv-stord.service.d/nfs-mount.conf
#   (same content in chv-agent.service.d/nfs-mount.conf)
[Service]
ReadWritePaths=/mnt/chv-shared
```

Then `systemctl daemon-reload` and restart both units. Constraints:

- The path MUST be the same absolute mount path every host uses (§5.3); it is
  whitespace-separated, so it must not contain spaces.
- It MUST be the mountpoint itself, not a parent of `/var/lib/chv` (a broader
  grant than the export needs is a security-review finding).
- `RequiresMountsFor=/mnt/chv-shared` may be added in the same drop-in when the
  mount is in `fstab`; it is mount ordering only, never a CHV-managed mount.
- A missing entry surfaces as the §5.3 refusal (`NFS_READ_ONLY`, or
  `NFS_NOT_A_MOUNTPOINT` when the sandbox also hides the mount), never as a
  silent fallback to the default mount path.

### 5.5 Raw-only constraint (hard)

`build_vm_create_payload` sets `image_type` from the extension (`Qcow2` for
`.qcow2`, else `Raw`) and never sets `_disable_image_lock`
(`crates/chv-agent-runtime-ch/src/process.rs:1888-1903`). Cloud Hypervisor
therefore holds an exclusive image lock on qcow2; a destination host cannot open
the same qcow2 while the source holds it, so shared-storage migration fails at
`vm.create`/`receive-migration` with no safe recovery.

1. Migratable `nfs` volumes MUST be raw. `migratable = true` + qcow2 is refused
   **before** VM creation or journaling with `NFS_WRONG_IMAGE_TYPE`.
2. `migratable = false` NFS volumes MAY be qcow2 (brief §11 q11) but are never
   live-migratable; the migration preflight refuses them.
3. The class MUST NOT trust the extension alone: it records the format and
   checks the QCOW magic on open (`detect_kind`, `local.rs:86-97`); a
   magic/extension disagreement is refused.
4. **O_DIRECT is mandatory for migratable raw disks.** The persisted
   `vm.create` disk object MUST carry `direct=true`; preflight inspects the
   persisted configuration and refuses otherwise with
   `NFS_BUFFERED_IO_NOT_MIGRATABLE`. Buffered I/O on a shared export gives the
   two hosts incoherent page caches; there is no NFS mount option that fixes
   it. `cache=none` is a QEMU/CH disk concept, not an NFS mount option, and
   MUST NOT appear in mount guidance.

### 5.6 Single-writer lease

The authoritative states, permission matrix, and enforcement path are **D-CL1**;
this section is the storage implementation view.

**Authority.** The CP database (`volume_lease`, unique on `volume_id` among
non-terminal rows) serializes acquisition and allocates epochs. Agents never
invent an epoch. The export record is a **fence witness**, not the arbiter:
`<mount_path>/.chv/leases/<volume_id>.lease` with `volume_id`, `node_id`,
`epoch`, `operation_id`, `acquired_at`, `expires_at`, `state`
(`free|held|handoff_prepared|handoff_active|fenced|suspect`, where absence of a
record is `free`). Diagnostic
`boot_id`/`pid` MAY be recorded but are not authority.

**Acquire:** agent → CP grant transaction → witness write (temp + `fsync` +
`rename`, so readers never see a partial record) → epoch comparison. Absent
record → epoch 1. A live non-terminal holder → `NFS_LEASE_HELD`. A witness epoch
**higher** than the grant → `NFS_LEASE_FENCED` and the CP stops granting until
reconciled. **Atomic rename is not compare-and-swap** and `O_CREAT|O_EXCL` is
only first-creation detection; NFS locks (`flock`/POSIX) are corroboration,
never authority. The spec MUST NOT claim a filesystem CAS.

**Expiry and steal:** renewal every 10 s, TTL 30 s. **Expiry alone never
authorizes a second writer** — the old host may still be alive. Steal happens
only via an explicit operator command or ADR-034 after a *confirmed* fence,
with the operator/fence evidence recorded; an operator override is `suspect`.

**Renew/release:** release is best-effort at detach and mandatory before
`destroy`; a failed release leaves the volume leased (safe direction). Detach
releases **after** the VMM handle closes. The agent keeps two separate pieces of
local state per `(volume, epoch)`: the number of confirmed **live opens** and a
**pending-release** flag. Every open increments `live_opens`; only a release
whose open close was confirmed decrements it. A same-epoch re-entry (reconcile
re-attach/recovery onto stord's one session per volume+path) adds a live open
without creating new authority, so an older same-epoch close can never release
a grant a newer local open still uses. Because the agent's reconcile loop runs
on every `TenantReady` pass, it skips a `(vm, volume)` re-attach only while the
process holds a confirmed live open for that volume **and** that `(vm, volume)`
pair has a confirmed attachment; after a restart every composition rebuilds the
accounting from the durable hint before the renewal worker starts, for volumes
whose attached VMs it can see (the legacy composition passes the VMs its runtime
lists; a volume attached only to an absent VM is left to the reconcile path).
The reconcile re-attach for an un-restored volume therefore runs exactly once
instead of adding a phantom open (and an unreleasable grant) per pass. A live
open alone is not proof of attachment:
an open that succeeded, followed by an attach that failed and a close that
could not be confirmed, is repaired on the next pass through the cached handle
with no second open and no second grant. If the cached session is stale
(`NOT_FOUND`), the agent closes it and releases the authority through the
normal confirmed-close path, then falls through to a full open and attach on
the same pass. A confirmed detach clears the pair's attachment proof so the
next pass re-attaches. When the last live
open closes, the agent drops `live_opens` to zero and releases the CP row, then
the witness, then removes the hint epoch-conditionally; records are kept for
audit. A release the
CP refuses does **not** stay in `live_opens`: it sets `release_pending` and
retains the hint, so the next last close, a strictly newer grant, or the
renewal supervisor for an orphaned pending release retries the idempotent,
epoch-checked release. A same-epoch re-entry while `release_pending` is set
raises `live_opens` but does not clear `release_pending`; the next last close
must attempt the release again. A grant acquired for an open that fails before
the VM owns the volume (a later disk or NIC step, a vsock failure, or the
hypervisor create itself) is released only after that session is confirmed
closed; a failed close keeps both the lease and the cached hint so a later
cleanup or re-attach can retry. A standalone create whose provisioning-session
close failed is repaired by a retry of the same create: the retry closes the
cached handle and releases the lease instead of opening a second session. An
in-band `NOT_FOUND` close means the session is already gone and also releases.

**Destroy gate (contract §4 rule 10).** A volume destroy is refused while
`volume_lease` has a live (`released_unix_ms IS NULL`) unexpired `held` claim,
with `NFS_LEASE_HELD` naming the holder node, epoch, and state. `fenced`,
`suspect`, and `handoff_prepared`/`handoff_active` refuse regardless of expiry
(operator reconciliation, or finish/abort the handoff). An expired `held` row
clears and the reliance is logged. The BFF accept gate performs this read inside
its tombstone transaction; the control plane re-reads the row immediately before
the destroy dispatch and refuses the same cases as a retryable dispatch failure.
The agent is the last line: it closes its cached session, releases its own
claim, and calls `destroy_volume` only when that release is confirmed. An
unconfirmed release is a retryable `NFS_LEASE_*`/`UNAVAILABLE` refusal and the
backing store is never unlinked. A live session on another host is visible to
the CP only through the lease; the agent's close/release covers its own local
session.

**Cancellation-safe renewal and bounded CP calls:** each renewal tick
snapshots its per-volume failure state and writes it back only after that
volume's tick completes. A tick aborted at the supervisor's 5 s deadline
therefore leaves `first_failure_unix_ms` and `lost` exactly as they were, so
the 30 s `t_self_pause` is measured across aborted ticks and a hung tick cannot
reset the episode. Enforcement progress (which VMs are confirmed paused/stopped
or unfenced) lives in a separate per-volume book owned by a dedicated
supervised enforcement worker, so it is never torn down by an aborted tick. The
tick only dispatches a job; the 10 s pause + 10 s stop ladder runs in the
worker and never consumes the 5 s tick budget, and one volume's ladder does not
block another volume's job. A job re-checks the cached epoch and this process's
confirmed live-open epoch before acting on each VM, so a release + new grant
during the await invalidates the job instead of pausing a VM that is healthy
under the new epoch. A successful renewal clears the episode once no job is in
flight, so a later failure starts a fresh episode and can pause again. The
agent's control-plane connect is bounded (5 s) and every volume-lease
`acquire`/`renew`/`release`/`get` call is bounded to 4 s (including the lazy
reconnect for the lease surface). Elapse is a retryable
`ControlPlaneUnavailable` naming the operation and volume; the timed-out call
releases its client mutex so the next tick can retry. These bounds are not
applied wholesale to unrelated long-running RPCs.

**Lease-hint persistence:** a newly committed grant (`live_opens` 0→1) whose hint
cannot be persisted is rolled back and the open refused, so an agent restart
cannot lose the epoch. A same-epoch re-entry never creates authority: if its
refreshed hint cannot be persisted, the agent restores the previous hint and
fails only that re-open, leaving the live grant, hint and first open intact.

**Cancelled prepare:** a create/recover/re-attach future dropped before commit
schedules the recorded unwind on the current Tokio runtime using owned
reconnect data. It preserves the same order (detach, close, release only after
a confirmed close) and the same live-open/pending-release rule. With no runtime available
(shutdown) it logs at `warn` and leaves the durable hint (and any session) for
startup/reconcile; an unwind already in progress is not restarted by `Drop`.

**Fencing a running writer:** `stord` checks the epoch before returning a write
handle and before permitting a boot, but it is **not** synchronously interposed
on a running guest's writes. The enforceable runtime fence is the agent: after
`t_self_pause = 30 s` of failed renewal it MUST pause every VM holding the
volume, stop it if pause is not confirmed within 10 s, and report
`write_unfenced` if neither succeeds (D-CL1). The pause and stop use the local
Cloud Hypervisor API, not the user stop/delete path, and the enforcement path
never releases or transfers the lease. Each enforcement batch also writes a
durable per-VM fence into the agent cache: the volume, the epoch acted under,
and the action (`paused`, `stopped`, or `unfenced`). Every automatic path
consults that fence — legacy reconcile's desired-Running start branch, its
Failed-state re-create branch, and the CREATE pass for a desired VM absent from
the runtime — so a restart, a cache reload, or a desired-state replay cannot
start or create a fenced VM; the refusal logs the stable
`NFS_LEASE_FENCED_VM:` marker. Returning guest vCPUs to execution requires an
explicit `StartVm`/`RebootVm`, or (legacy-only; Core M1 does not model resume)
`ResumeVm`, which first verifies for every attached `nfs` volume that the live
CP `volume_lease` row is owned by this node at the cached epoch, is `held`, and
is unexpired; a CP error fails closed. Legacy `agent_server` and the Core
executor both gate the start: the Core executor reads the durable fence itself
and admits only the operation-scoped authorization the verified handler
persisted before submission, so an enforcement rewrite of the fence invalidates
a stale authorization. The fence is lifted only by a successful explicit
`StartVm`/`RebootVm` or by a delete (every delete path clears it); a gated
`ResumeVm` does not lift it. Reconcile, renewal, recovery, and attach never
clear it, and a failed explicit start keeps it. `O_DIRECT` is cache coherence,
not write authority.

**Fail-closed `write_unfenced` report (CP half):** the holder calls
`ReportVolumeLeaseViolation` with its node, volume, committed epoch, kind
(`write_unfenced`), and reason. Only the live row's owner at that epoch may
report; a wrong node/epoch is `NFS_LEASE_STALE` and an absent live row is
`NFS_LEASE_FENCED`, so another holder's row is never mutated. The report moves
the row to the existing `suspect` state and records
`violation_reason = "<kind>: <reason>"` without releasing it or changing its
owner, epoch, or expiry. From then on acquire, renew, release, and CP-internal
handoff activation all refuse `NFS_LEASE_SUSPECT`, and `GetVolumeLease` exposes
the state and reason. A replay of the same violation is idempotent (`recorded =
false`) and does not emit a second error-level event. v1 has **no operator
reconciliation tool** for the resulting `suspect` row; the volume stays closed
until one is added or the row is manually reconciled with recorded evidence.
The agent-side pause → stop → report ladder is implemented: an unconfirmed
pause is followed by a hard stop, and a failed stop (or a report delivery
failure) keeps the VM in the retry set while the next renewal tick retries the
idempotent report.

**Standby create (migration receiver):** under a CP-issued `handoff_prepared`
ticket at `E+1`, the destination MAY `vm.create` the volume **standby
(created, not booted)** and open it for `receive_migration` while the source
holds `E`; no guest vCPU runs. Cloud Hypervisor resumes the receiver when the
transfer completes, coincident with the source pausing; the destination then
activates `E+1`. A standby create without a ticket is refused, confers no
guest-execution authority, and MUST be revoked (destination VM destroyed) if
cutover fails. The lease governs write authority and guest execution, not open
exclusivity. The standby open carries **no epoch** and never touches the export
witness; the destination agent verifies the ticket and stord only checks that a
live `held` witness exists. [`live-migration-cluster-spec`](live-migration-cluster-spec.md)
§5.6 pins the mechanics.

**Crash recovery:** a holder crash leaves the lease non-terminal, not stealable
automatically; the operator/HA path above applies. An NFS server restart may
invalidate locks; the CP row and witness, not the lock, are truth. Split-brain
is bounded by the CP grant + epoch + confirmed steal. An unreadable lease file
is `NFS_LEASE_UNAVAILABLE` and blocks start; the class MUST NOT "assume
ownership".

**CP unavailability:** no new grant is issued while the CP is down. A running
holder keeps writing until its renewal path fails, then pauses/stops per the
enforcement rule. This is deliberately availability-negative and
safety-positive.

### 5.7 Offline local→NFS copy (`MigrateVolume`)

`chvctl volume migrate <volume_id> --to-class nfs --expected-generation N
[--wait]` (Proposed). **Offline**: the volume must be detached, not merely have
a stopped VM (a stop does not release the lease; detach does). The copy is
executed by stord, which serves both classes in one process, and orchestrated
and journaled by the CP.

1. **Preflight (read-only, before journaling).** Volume exists, is
   `local`/`local-file`/`localdisk`, `raw`, not tombstoned; it is
   `volume_desired_state.attached_vm_id IS NULL` and its VM is not Running; the
   volume's `node_id` is the copying node and that node advertises a healthy,
   writable `nfs` export; free bytes ≥ `capacity_bytes` **fully allocated** plus
   headroom (a sparse source is materialised, §5.7.1). Refusals are typed and
   terminal: `VOLUME_MIGRATION_SOURCE_BUSY`, `VOLUME_MIGRATION_UNSUPPORTED`,
   `NFS_CAPACITY_EXHAUSTED`, `NFS_EXPORT_IDENTITY_MISMATCH`.
2. **Journal.** One `MigrateVolume` operation and one `volume_migrations` row in
   `BEGIN IMMEDIATE`, idempotency key `migrate-volume-{volume_id}`, carrying the
   caller's `expected_generation`. A second non-terminal `MigrateVolume` for the
   volume is `VOLUME_MIGRATION_IN_PROGRESS`; a replay with a different
   generation is 409.
3. **Reserve.** The CP acquires a `held` write lease for the copying node at the
   next epoch (D-CL1: the CP row is the sole arbiter, the export record is a
   fence witness). There is **no** `handoff_prepared` ticket: nothing boots on
   the destination. The CP does **not** build the path: it has no mount and no
   datapath (ADR-004), so the wire request names the volume, operation, target
   class, export id, and lease, and the agent derives
   `{mount}/{volume_id}.migr-{op8}.img` from its own export configuration. The
   CP journals the temp/final locators the agent reports back, for the reaper
   and for evidence.
4. **Copy (stord).** `CopyVolume` re-proves the export identity (`fstype` +
   `fsid`) before writing anything through the mount, opens the source
   read-only **with create-on-missing disabled** (a vanished source must fail,
   never be reseeded as zeros), creates the temp with `O_EXCL`, sizes it to
   `capacity_bytes`, copies in bounded chunks, and **fsyncs the file and the
   parent directory before any digest is computed**. A missing `fsync` would
   let a digest be computed from page cache and a power loss truncate an
   apparently "verified" volume. The fence is re-run before the destination
   digest: CP preflight runs on another host at another time and cannot prove
   this mount is still the expected export.
5. **Verify.** SHA-256 (`"sha256:" || 32 bytes`) over the full logical range,
   computed by stord for the source and the temp and compared by the CP. Equal
   size is not evidence. A mismatch is `VOLUME_MIGRATION_CHECKSUM_MISMATCH`: the
   temp is quarantined, never renamed, the source stays authoritative. The trust
   model is node-attested — the same posture as live migration (§9.10 of the
   contract); the CP records both digests rather than claiming it verified bytes
   itself.
6. **Commit.** The CP compares the two digests, then calls stord's
   `CommitVolumeCopy`, which re-runs the export fence, renames the temp to
   `{mount}/{volume_id}.img` in the same parent with an **atomic no-replace**
   operation (`renameat2(RENAME_NOREPLACE)`, `link(2)` fallback) and fsyncs the
   directory; it records the renamed path before the fsync so a post-rename
   fsync failure is finished on retry rather than refused as an unrelated file.
   A `metadata`-then-`rename` check would let two commits both observe the final
   path absent and the second silently replace the first volume manifest. The CP
   never mounts the export (ADR-004). Only then does one CP transaction switch
   `storage_class`/`image_type = raw`/`migratable`/locator/`storage_pool_ref` and
   bump `volume_desired_state.desired_generation`. The `volume_id` does not
   change: VM specs, snapshots, and lease rows key on it. The destination lease
   stays `held` by the copying node; `direct=true` is set at the next attach, not
   here (there is no guest during the copy, so buffered I/O is correct and
   `O_DIRECT` would only slow it). The copy session stays live until the CP
   closes it after the locator switch, so an attach in that window fails closed.
7. **Rollback.** Before commit, cancel or error destroys the temp and releases
   the lease (`RolledBack`). After commit the source locator and bytes are
   retained, so rollback is a reverse locator swap performed by the operator
   while the volume is detached. `VOLUME_MIGRATION_ROLLBACK_INCOMPLETE` is
   terminal and surfaced for an operator, never retried.
8. **No attach during the operation.** Accept-time (BFF/CP) and dispatch-time
   guards reject attach/start while a `MigrateVolume` for the volume is
   non-terminal, and stord's live copy session refuses a second `OpenVolume`, so
   a racing attach fails closed even if a CP guard is bypassed. The copy session
   is closed only after the CP commit, so the window between rename and locator
   switch is covered.
9. **Reaper.** A dedicated `VolumeCopyReaper` (not the VM-shaped
   `MigrationReaper`) terminalises stale rows and destroys every temp named by a
   terminal or missing operation after a grace window, through stord's
   `DestroyVolumeCopy(copy_id, temp locator)`. stord validates the basename
   (`{volume_id}.migr-{8hex}.img`) and export identity before unlinking, so a
   stale or corrupt journal entry cannot delete an unrelated file; destroy is
   idempotent and refuses a live, un-cancelled copy. The absolute temp path is
   reported on `VolumeCopyStatus.temp_locator` and journaled by the CP (which
   still composes no path).

**5.7.1 Sparse sources.** The local backend has no `SEEK_HOLE`/`FIEMAP` fast path
and writes zeros for holes, so a copy materialises them. Capacity is therefore
budgeted on `capacity_bytes`, never on `st_blocks`, and the digest is over the
full logical range on both sides (comparing "allocated extents" would make the
digest copy-dependent). Hole-preserving copy is a follow-up that must keep the
digest over the logical volume.

The tool prints the measured duration and does not claim zero downtime, live
migration, or that the source may be deleted automatically.

## 6. State machines

### 6.1 Volume lease

```text
   Absent ──create(epoch 1)──► Held(node A, E) ──release──► Released(E+1)
                                 │   ▲ renew                  │
                     holder dead/expired │                     │ retain 7 d
                                 ▼       │                     ▼
                          Contended ──CAS win──► Held(node B, E+1)
                                 │ CAS loss
                                 ▼
                          NFS_LEASE_HELD/CONTENTION
```

`Fenced(E<n)` is not a stored state but a refusal outcome for a caller with a
stale epoch. `Unavailable` (unreadable record) blocks all transitions.

### 6.2 Export health

```text
 Unknown ─► Validating ─► Healthy ─► Degraded ─► Healthy
                             │           │
                             │           ├─► Full (ENOSPC)
                             │           └─► IdentityMismatch (terminal until
                             ▼                operator re-registers)
                          Unreachable
```

Only `Healthy` permits attach and placement. `Unknown` is the state after a CP
or stord restart until validation completes; it is never treated as healthy.

## 7. API and proto surface

stord `StorageService` additions (numbering in the storage-profile contract):

| RPC (Proposed) | Behavior |
|---|---|
| `ValidateExport(export_id)` | §5.3 + identity, options, capacity, findings. |
| `AcquireVolumeLease` / `RenewVolumeLease` / `ReleaseVolumeLease` | §5.6; returns/uses `lease_epoch`; release idempotent. |
| `GetExportHealth(export_id)` | capacity, latency probe, last error, degraded reason. |
| `CopyVolume` / `GetVolumeCopyStatus` / `CancelVolumeCopy` / `CommitVolumeCopy` / `DestroyVolumeCopy` | §5.7 offline class-to-class copy on one node: source class+locator, **temp** destination path, the destination lease grant, digest options, progress, cooperative cancel, and the commit rename to the final path. Additive: `TriggerDiskMigration` remains the #394 online path and MUST NOT be reused — its receiver creates a file at a runtime path with no locator on the wire and its phases assume a running guest. |
| `OpenVolume` response fields | `lease_epoch`, `format`, `absolute_path`, `export_id`. |

stord MUST refuse `OpenVolume` for class `nfs` without a matching held lease;
the agent records the epoch in observed state. CP side: admin `exports` CRUD
(`export_id, server, export_path, mount_path, nfs_version, options, uid, gid,
overcommit_ratio, enabled`); node inventory carries observed exports (identity
hash, free bytes, health) so placement can refuse a node that cannot see the
export. Migration preflight consumes `NFS_WRONG_IMAGE_TYPE`,
`NFS_LEASE_HELD`, `NFS_EXPORT_IDENTITY_MISMATCH`, `NFS_PATH_MISMATCH`, and
`NFS_LOW_SPACE` ([live-migration spec](live-migration-cluster-spec.md) §5.4).

## 8. Data model

- `exports(export_id PK, server, export_path, mount_path, nfs_version, options,
  uid, gid, overcommit_ratio, enabled, created_at)`.
- Volume row: `storage_class = 'nfs'`, `storage_owner = 'legacy-stord'`,
  `storage_pool_ref = export_id`, locator `nfs:<export_id>/<relative>`.
- `volume_lease_observed(volume_id, export_id, epoch, holder_node_id, state,
  expires_at, observed_at)` — the CP's projection; the lease file is
  authoritative.
- `node_export_observed(node_id, export_id, identity_hash, free_bytes, health,
  observed_at)`.
- Lease semantics: one row per volume, epoch monotonic and never reused,
  `state ∈ held|handoff_prepared|handoff_active|fenced|suspect` plus released
  history; absence is free, never `unknown`-as-free. A `suspect` row carries a
  durable `violation_reason` (for example `write_unfenced: …`) and refuses every
  grant/renew/release/activation until operator reconciliation.

## 9. Failure modes and recovery

### 9.1 Stale handle (`ESTALE`)

Server export re-created, file deleted underneath, or a restart with a new fsid.
I/O returns `EIO`/`ESTALE`; the VM sees an I/O error. Recovery: stop the VM,
re-validate, remount, re-acquire lease, restart. The class MUST NOT auto-remount
under a running VM. A stale handle during migration fails pre-cutover and rolls
back.

### 9.2 Server unreachable

A short outage (< `nfs.hang_timeout`, 30 s) may block I/O; the export goes
`Degraded`, new attaches are refused, and the CP MUST NOT mark volumes deleted
or migrate them. A long outage fails VM I/O; the operator decides stop/restart.

### 9.3 Lease contention

Exactly one acquire wins because the CP serializes grants in one transaction;
the loser gets `NFS_LEASE_HELD` and MUST NOT loop. The VM start/attach fails and
the operator retries after inspecting which host holds the lease. A volume
destroy is also refused while the lease is live: `NFS_LEASE_HELD` at accept and
again at dispatch, so the holder must release (or the lease must expire) first.
`fenced`/`suspect` rows refuse regardless of expiry and require operator
reconciliation. A filesystem race cannot produce two winners because the
filesystem is not the arbiter (D-CL1).

### 9.4 Split-brain (two writers)

Possible only if the lease is bypassed (manual open) or export identity differs.
The recorded `holder_node_id` refuses an attach by another live node. Resolution:
stop the losing VM and use an audited, operator-only `force-release` after
confirming the old holder dead — never automatic. A write canary/checksum is not
a substitute for the lease.

### 9.5 ENOSPC

Writes fail, the export goes `Full`, a critical alert fires, and new placement,
grow, and snapshot are refused. Overcommit >1.0 is the main cause; v1 does not
pretend reservation exists.

### 9.6 `fsid` change and option drift

A rebuilt export with the same `server:/path` but a new `fsid` is detected by
§5.3; all its volumes become `Unknown` (never silently reused), and the operator
must re-register the export (new `export_id`) or restore the old dataset. Mount
option drift (e.g., `nfsvers=3` after a remount) is a refusal unless the export
is registered as v3.

### 9.7 Failed create/open unwind

A VM create/recover/recreate opens and attaches every volume before the
hypervisor takes ownership. If any later step fails — a later disk's refused
grant or open, a NIC attach, an nwd connection, a vsock device, or the
hypervisor create — the agent detaches and closes exactly the resources that
path opened and then releases their leases, in that order.

The legacy `agent_server::create_vm` path, reconcile create/recover/recreate
(`prepare_vm_resources`) and the reconcile volume re-attach share one
`PreparedVolumes` record and `unwind` implementation. Those paths also
preflight **all** disks (safe id, class locator and export identity/options)
before the first open, so a bad later disk cannot strand an earlier session or
grant. `commit()` runs once the runtime owns the VM. The Core runtime keeps its
own `opened_volumes`/`attached_nic_ids` record and calls
`teardown_partial_create` for the same failures, including a vsock-device
preparation failure; its resource seam releases the lease only after the
volume close succeeds.

Authority is released only after a confirmed close; an unconfirmed close keeps
the lease and the cached hint, because the session may still hold the export. A
grant whose hint cannot be persisted is rolled back and the open refused, so a
restart cannot lose the epoch; a same-epoch re-entry instead restores the
previous hint and fails only that re-open. A failed reconcile re-attach follows
the same rule and leaves the pre-existing cached handle for the next tick.
Open accounting separates confirmed live opens from unresolved release
authority per `(volume, epoch)`: only the last confirmed close releases the CP
row and then the witness, so an older same-epoch close cannot release a grant
another local open still uses. When that release fails, `live_opens` is already
zero and a `release_pending` marker keeps the hint; the next last close, a
strictly newer grant, or the renewal supervisor retries it instead of renewing
a dead lease.

If a prepare future is cancelled (a dropped request future or client
disconnect) before commit, the guard schedules the same cleanup on the current
Tokio runtime, reconnecting stord/nwd from owned socket paths. Without a
runtime it logs and leaves the durable hint for startup/reconcile. These are
agent-local cleanup rules; the CP row remains the sole arbiter and expiry still
never transfers authority.

### 9.8 Known v1 limitations

- **Attaching an existing `nfs` volume is not wired end to end.** The CP attach
  carrier (`volume_attach_spec_json`, the #379 PR 2 shape) still sends only
  `{"backend_class": ...}`, so an `nfs` attach reaches the agent without the
  export identity and is refused by the locator contract (`invalid argument:
  nfs_mount_path`). The agent parses and honours an `nfs` block when a caller
  supplies one, and the lease gate sits in front of the same open either way,
  but no CP path supplies it yet. E09's standby-create handoff owns the
  attach/detach surface; until then `nfs` lifecycle in practice is create +
  open-at-boot + destroy, which is what the lab lane exercises.
- **A stopped VM keeps its volume lease.** `DetachVolume` and `DeleteVolume`
  release after a confirmed close, but a plain `StopVm` does not: the epoch
  stays owned until something detaches or deletes the volume. That is the
  conservative direction (the export may still hold the session) and it is
  deliberate for v1 — cross-node handoff of a live lease is owned by E09's
  planned-source-stop + CP `activate` cutover, not by `StopVm`.

## 10. Security

NFS is reachable only on the storage/management network; the class does not
manage firewall rules, and exports MUST NOT face tenant/public networks. v1 uses
NFSv4.1 with `AUTH_SYS`; `sec=krb5*` is **not supported** and must not be
claimed. Because AUTH_SYS trusts asserted UIDs, §5.4 is a security control, not
cosmetics. Default `root_squash`; file/dir modes as §5.4; the class refuses a
file owned by another UID. The lease file is owner-only; the CP records the last
epoch and flags a regression. No credentials or keys are stored on the export.
Memory migration is a separate plaintext stream requiring an isolated network
([live-migration spec](live-migration-cluster-spec.md) §10).

## 11. Observability

| Metric (Proposed) | Type | Labels |
|---|---|---|
| `chv_nfs_export_up` | gauge | `export_id`, `node_id` |
| `chv_nfs_free_bytes` | gauge | `export_id`, `node_id` |
| `chv_nfs_lease_acquire_seconds` | histogram | `export_id` |
| `chv_nfs_lease_conflicts_total` | counter | `export_id`, `reason` |
| `chv_nfs_estale_total` | counter | `export_id`, `volume_id` |
| `chv_nfs_io_errors_total` | counter | `export_id`, `errno_class` |
| `chv_nfs_validate_failures_total` | counter | `export_id`, `check` |

Logs: validation results at startup and on change; every lease
acquire/renew/release/fence with `volume_id`, `epoch`, `holder`; every refusal
with its typed code. Alerts: export down > 60 s; free space < floor; any
`ESTALE`; any lease fence; capacity reading stale > 5 min.

## 12. Performance and SLO

- Mount validation p99 < 2 s; lease acquire p99 < 200 ms (post-expiry < 1 s);
  attach p99 < 2 s; capacity freshness ≤ 60 s, degraded after 5 min.
- Migratable disks MUST be opened by Cloud Hypervisor with `direct=true`
  (O_DIRECT); buffered I/O makes two hosts' page caches incoherent. The NFS
  mount itself MUST be `hard` with a bounded `timeo`/`retrans`; `soft` is
  forbidden for volume exports because it can return `EIO` to a running guest.
  Guest `fsync`/`fdatasync` map to NFS `COMMIT`; success means the server
  acknowledged, not media durability unless the export is on stable storage.
- **NFSv4.1 minimum.** v3 is an opt-in documented fallback
  (`nfs.allow_v3 = false` by default) and a qualification finding. `nolock` is
  not supported for volume mounts: the lease provides exclusion and `nolock`
  breaks the advisory `flock` corroboration.
- Shared-mode migration copies no disk; NFS contributes only cutover metadata
  latency (lease check + `fsync`), budgeted ≤ 50 ms p99.

## 13. Rollback and sunset

Disabling `storage.nfs.enabled` stops new placement; existing volumes stay
readable/openable (still leased) so VMs can be shut down and copied off. Nothing
is unmounted or deleted. Volumes are never converted in place; rollback means an
offline copy back to `local`/`lvm` (§5.7) or restore from backup.

**Sunset:** when Volvisor advertises an equivalent shared-filesystem provider and
P7 flips ownership, `nfs` volumes migrate to it and this class retires. Until
then it is labeled **interim** in the support matrix and MUST NOT be presented
as the target storage architecture.

## 14. Qualification

1. 3-node lane: create a raw volume, attach on A, migrate to B and C, checksum
   before/after; qcow2+migratable refused.
2. Lease: kill -9 the holder; a successor acquires a new epoch; the old holder
   is fenced; concurrent acquisition yields one winner.
3. Mount validation: not-a-mountpoint, wrong fstype, read-only, wrong fsid,
   wrong path, UID mismatch — each refuses with its code.
4. Failure injection: NFS disconnect 60 s (I/O and migration), ENOSPC, `ESTALE`,
   server reboot.
5. Offline copy: local→NFS→boot, checksum, rollback before and after swap.
6. Evidence under `docs/evidence/cluster-1.0/`
   ([qualification spec](cluster-qualification-spec.md)).

## 15. Open questions

1. NFSv4.1 minimum vs v4.0 vs v3 fallback: this spec proposes v4.1 with opt-in
   v3; confirm against common NAS appliances.
2. Lease TTL/renew (30 s/10 s) vs a longer TTL on slow servers.
3. Lease in stord or a per-export sidecar so a stord restart cannot lose
   in-memory epochs? (Records are durable; only caches are in memory.)
4. ~~Is `O_EXCL` + rename sufficient on the target NAS?~~ **Resolved (D-CL1):**
   no. Rename is not CAS; the CP database serializes acquisition and the export
   record is a fence witness. The question is closed and MUST NOT be reopened
   as an implementation option.
5. `all_squash`/`anonuid` vs aligned numeric UIDs as the default.
6. Allow overcommit >1.0 with alerting, or refuse entirely?
7. Should the copy tool support resumable multi-TB copies?
8. Does `nfs` stay a class name after the sunset, or is it renamed to avoid a
   permanent interim artifact?
