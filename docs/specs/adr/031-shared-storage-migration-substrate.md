# ADR-031 — Shared-Storage Migration Substrate: the Interim `nfs` Class

## Status

Proposed — 2026-12-08. Drafted for the `cluster-1.0` program
([brief](../../plans/2026-12-08-chv-cluster-program-brief.md) D4) and its
timeline ([transition plan](../../plans/2026-11-02-multihost-and-volvisor-transition.md)).

Relationship to existing decisions:

- **Amends** [ADR-004](004-storage-datapath.md): "NFS-backed tenant disks" is
  removed from the blanket *Deferred* list and replaced by a constrained,
  qualified `nfs` class defined here. ADR-004's datapath decision (host-side
  fast path, no storage VM, no mandatory NBD) is unchanged.
- **Records an explicit, time-boxed deviation from the end-state of**
  [ADR-028](028-volvisor-storage-orchestration.md), with a sunset clause
  (§6). ADR-028 remains the accepted storage-authority direction.
- **Does not change** D-VS2's ownership vocabulary: `storage_owner ∈
  {legacy-stord, volvisor}`. `nfs` volumes are `legacy-stord`. There is no
  third owner and no new owner value.
- **Amends** [`../contracts/chv-volume-backend-v1.md`](../contracts/chv-volume-backend-v1.md)
  §3.3: the `legacy-stord` permitted-class set becomes
  `local`, `lvm`, `iscsi`, `ceph`, **`nfs`**. Owner values, refusal rules,
  capability tokens, error mapping, and idempotency rules are unchanged.
- **Extends** [ADR-012](012-disk-migration-precopy.md) by removing the need for
  block copy on this class; ADR-012's pre-copy path remains for local storage.
- **Consumed by** [ADR-033](033-live-migration-shared-storage.md) (live
  migration) and [ADR-036](036-backup-and-restore-architecture.md) (backup).
  Neither may widen this class.
- **Does not touch** [ADR-021](021-stretched-l2-vxlan-her-wireguard-fabric.md)
  (fabric) or [ADR-011](011-single-node-controlplane.md).
- **Consolidated by** [ADR-049](049-storage-class-roadmap.md), which keeps this
  ADR's class semantics and proposed §6 sunset condition, **extends that
  condition with proposed migration-path and successor-evidence
  requirements**, and adds the per-class lifetime table and a proposed
  calendar backstop. The migration-off
  path it defines is required/proposed, not shipped. This ADR remains the
  authority for the interim class itself.

Capability tier of this ADR: **design-only**. This record does not itself
qualify NFS; implementation and lab evidence are tracked in
[E07](../../evidence/cluster-1.0/E07-nfs-class.md) and the per-artifact support
matrix.

## Context

### 1. The program needs a shared substrate, and has no qualified one

`cluster-1.0` delivers live migration as memory-only movement while the disk
stays put (brief §2, §4 D3). That requires a filesystem both hosts can mount
at the same path. Today:

- `docs/DEPLOYMENT-ARCHITECTURE.md` §7 lists storage as "local file + LVM";
  "Ceph RBD / iSCSI are coded but unqualified"; [ADR-004](004-storage-datapath.md)
  lists NFS under *Deferred*.
- [ADR-028](028-volvisor-storage-orchestration.md) selects Volvisor as storage
  authority, but Volvisor has **zero references** in `crates/`, `cmd/`, or
  `proto/` (transition plan §2.2 S1) and advertises no shared filesystem
  provider — its classes are `native-local`, `nearline-replicated`, `ceph-rbd`.
- Cross-host live migration with local storage is #394 territory, not claimed.

The program must build a shared-filesystem class on existing stord file
mechanics, wait for an unimplemented Volvisor provider, or attempt block
migration. The last is the hard problem the brief removes from the critical
path; the second serializes the program behind a prototype with no code.

### 2. The existing file mechanics are almost sufficient

`crates/chv-stord-backends/src/local.rs` (`LocalFileBackend`, class
`local-file`) already implements the full file lifecycle on **any filesystem
path**, including an NFS mount: create-on-open with a requested size
(`local.rs:278-376`) and sparse raw via `File::create` + `set_len`
(`local.rs:356-366`); qcow2 detection by magic (`local.rs:86-97`) and seed
conversion (`local.rs:99-139`); open/attach/detach/destroy/health/resize/
snapshot/clone/restore (`local.rs:250-1211`) with idempotent `destroy`
(`local.rs:415-453`) and atomic rename on snapshot restore
(`local.rs:777-795`); block read/write, write canary, dirty tracking
(`local.rs:960-1101`).

What it does **not** have: an `nfs` class, mount validation, a single-writer
lease, capacity/health reporting for an export, or any notion that a second
host exists.

### 3. Hard constraints discovered in the tree

1. **qcow2 image locking forbids a two-host open.** The Cloud Hypervisor
   config builder sets `image_type` from the file extension but never sets
   `_disable_image_lock` (`crates/chv-agent-runtime-ch/src/process.rs:1888-1903`).
   Cloud Hypervisor locks qcow2 images, so the destination cannot open a disk
   the source holds. Migratable volumes MUST be `raw`.
2. **Sparse raw is how thin allocation survives.** `LocalFileBackend` creates
   volumes with `set_len`, not by writing zeros (`local.rs:356-366`); on a
   filesystem that supports holes, a 100 GiB volume with 8 GiB written consumes
   ~8 GiB. This property is what makes NFS-backed raw acceptable at SMB
   density. It MUST be verified per export, not assumed.
3. **`LocalFileBackend` refuses unknown classes.** `open` and `destroy` accept
   only `local`, `local-file`, `localdisk` (`local.rs:257-265`,
   `local.rs:416-424`). A new class cannot be added by configuration.
4. **Destroy is a real footgun elsewhere.** Snapshot/clone/restore are refused
   for Volvisor-owned volumes, and `destroy` for `ceph`/`iscsi` is unqualified;
   this is not a shortcut (contract §10; transition plan §2.2 S6).

SMB sites in the target profile already run an NFS NAS (brief §1, §6), so an
operator-provided mount is storage they own; provider-managed mounts would add
a privilege and lifecycle surface this program avoids.

## Decision

### 1. Substrate

The v1 live-migration substrate is **NFS**, mounted by the operator at the
**same absolute path on every host**.

- **Minimum: NFS v4.1.** The control plane MUST refuse to advertise `nfs` on a
  node whose export is mounted with a version below `4.1`, unless the operator
  explicitly enables the v3 fallback (§1.1).
- **v3 is a documented fallback only**, for exports whose server cannot do
  v4.1. It is constrained: no reliance on NFS byte-range locks (§5.1), no
  server-side copy, no delegation, and it MUST be recorded as a distinct
  qualification row. v3 is not "equally supported".
- No other shared filesystem (CIFS/SMB, GlusterFS, CephFS, OCFS2, GFS2) is
  qualified by this ADR. Each would need its own lease, locking, and
  semantics analysis.

### 1.1 Mount contract

The mount is **operator-provided**. CHV does not mount, unmount, or edit
`fstab`; it validates.

| Requirement | Rule |
|---|---|
| Path | Identical absolute path on every host (`storage.nfs.mount_path`, e.g. `/mnt/chv-shared`). A path that differs per host MUST fail preflight. |
| Mountpoint | The path MUST be a mountpoint (resolved from `/proc/self/mountinfo`), not merely a directory on the root filesystem. |
| `fstype` | MUST be `nfs` or `nfs4`. |
| Export identity | MUST resolve to the same `server:/export` on every host; the pair is recorded and compared across the fleet. Two hosts mounting different exports at the same path MUST fail validation. |
| Access | MUST be mounted read-write and be writable by the service user (`chv`). |
| Reachability | MUST respond to a bounded `statfs`/`stat` probe within the health timeout; a hung mount MUST surface as unhealthy, never as a hung agent. |
| UID/GID | Either a consistent `chv` UID/GID across hosts, or a documented `all_squash`/`anonuid`/`anongid` posture on the export. The chosen posture MUST be identical fleet-wide and recorded in the node inventory. |
| Squash | `root_squash` is expected. The agent does not need root on the export and MUST NOT require `no_root_squash`. |
| Mount options | `hard` is REQUIRED for volume exports; a `soft` mount can return `EIO` to the guest and corrupt it. Bound hangs with `timeo`/`retrans` and alert on them. `noac`/`actimeo=0` MAY be used as defense in depth. There is no NFS `cache=none` mount option; disk cache coherence is enforced by Cloud Hypervisor `direct=true` (O_DIRECT) on migratable raw disks (§3). |
| Sparse | The export MUST preserve holes. Validation writes a sparse probe file and compares apparent size to allocated blocks; an export that materializes holes MUST fail qualification (it would silently multiply capacity consumption). |

Validation runs at agent startup and on every inventory cycle, and is reported
as structured inventory facts (mount path, `server:/export`, fstype, version,
options, writable, sparse-capable, capacity, health). The control plane refuses
to place or migrate onto a node whose NFS facts are missing or stale.

### 2. Class and ownership

- New class: **`nfs`**, owner **`legacy-stord`**.
- `storage_owner` for `nfs` volumes is `legacy-stord`. D-VS2's rule stands:
  the owner is authoritative and is never inferred from the class, but here the
  class and owner are both fixed and the CP validates the pair.
- The contract's `legacy-stord` class list is amended to
  `local | lvm | iscsi | ceph | nfs`. A request naming `nfs` with
  `storage_owner = volvisor` is `INVALID_ARGUMENT`, never silently re-routed.
- `nfs` MUST NOT be treated as a synonym for `local` or `local-file`. The
  locators look similar (a path), but the validation, lease, and migration
  semantics differ, and conflating them is how an unmounted NFS path silently
  becomes a directory on the root filesystem. There is **no third owner**.

### 3. Image format

**Raw only for migratable volumes.**

- `migratable = true` (the default for cluster-created volumes) requires
  `raw`. qcow2 on the `nfs` class MUST be refused at create and at preflight,
  with a typed error, because Cloud Hypervisor's qcow2 image lock
  (`process.rs:1888-1903`) prevents the destination from opening the disk while
  the source holds it.
- `migratable = false` MAY use qcow2 on `nfs` (for volumes that must stay on a
  single host). Such a volume is explicitly ineligible for live migration, and
  the CP MUST refuse to migrate a VM that has one.
- **O_DIRECT is mandatory for migratable disks.** Every migratable raw disk
  MUST be created on both hosts with Cloud Hypervisor `direct=true`
  (`vm.create` disk field), i.e. `O_DIRECT`. Two hosts using buffered I/O on a
  shared export have incoherent page caches: the destination can serve stale
  blocks after cutover, and the source's dirty pages can flush late over the
  destination's writes. Mount options alone do not fix this. Preflight MUST
  inspect the persisted VM configuration and refuse a migratable VM whose disks
  are not `direct=true`.
- Sparse raw is the provisioning model (`set_len`-style): a 100 GiB volume
  consumes only its written extents where the export preserves holes. Thick
  provisioning is not offered in v1.
- A volume's format is recorded and MUST NOT change in place. Converting
  qcow2 → raw is an offline copy into a new volume (§7), never an in-place
  rewrite. `discard`/`fstrim` passthrough is not enabled in v1; capacity
  reclamation on the export is the operator's filesystem concern.

### 4. Volume model and required fields

Per-volume, in addition to the existing contract fields:

| Field | Purpose |
|---|---|
| `storage_class = nfs` | Dispatch and validation. |
| `storage_owner = legacy-stord` | Authority (D-VS2). |
| `locator` | `nfs:<export_id>/<relative-path>` (provider id + stable path), resolved as `mount_path(export_id) + "/" + relative`; an absolute path is accepted only if it resolves under the validated mount. |
| `format = raw` | Enforced for migratable volumes. |
| `migratable` | Volume-level eligibility flag; VM-level eligibility is the AND of its volumes. |
| `lease_epoch` | Monotonic owner epoch for the single-writer lease (§5). |

Volume identity is the CHV volume id (uuid-like, validated by
`chv_common::is_safe_id` as every stord path component already is, see
`local.rs:57-65,1138-1143`). The path mapping is stable: the same volume id
always resolves to the same file.

### 5. Single-writer lease

Two hosts must never write the same volume. The lease is CHV's own record; it
does **not** depend on NFS locking correctness. The authoritative rules,
states, permission matrix, and enforcement path are
[**D-CL1**](../../plans/2026-12-08-cluster-canonical-decisions.md); this section
records the storage-specific consequences.

**Authority.** The control plane's database is the single arbiter. A lease is a
`volume_lease` row with a unique constraint on `volume_id` among non-terminal
rows, and the CP commits the grant before returning the epoch. Agents never
invent an epoch. The file on the export is a **fence witness**, not the arbiter.

**Witness record (proposed:
`{mount_path}/.chv/leases/{volume_id}.lease`, JSON):** `volume_id`, `node_id`,
`epoch`, `operation_id`, `acquired_at`, `expires_at`, `state`. It is written
after the CP commit and compared on every acquisition.

**Rules:**

1. A host MUST hold the current write epoch before it may **boot or run a VM
   that writes** the volume, and MUST release the lease on detach. A migration
   destination MAY `vm.create` the volume **standby (created, not booted)** for
   `receive_migration` under a CP-issued `handoff_prepared` ticket while the
   source holds `E`; no guest vCPU runs. Cloud Hypervisor resumes the receiver
   when the transfer completes, which is coincident with the source pausing
   (D-CL2); the destination activates `E+1` at that cutover. The lease governs
   write authority and guest execution, not open exclusivity.
2. **Atomic rename is not compare-and-swap.** Two hosts can both observe a
   stale record and both rename onto the path. Acquisition is therefore
   serialized by the CP transaction, not by the filesystem. Writing the
   witness uses temp-file + `fsync` + `rename` only so readers never see a
   partial record; `O_CREAT|O_EXCL` is used only to detect first creation.
   `flock` is corroboration, never authority.
3. `epoch` increases monotonically per volume on every ownership change
   (acquisition, migration handoff, confirmed fence, operator override). A
   holder that observes a **higher** epoch in the witness than the CP granted
   MUST refuse the grant (`NFS_LEASE_FENCED`) and report the anomaly; the CP is
   then considered behind (restore or split brain) and stops issuing grants
   until reconciled.
4. A stale-epoch holder MUST refuse new I/O. Because `stord` is not
   synchronously interposed on a running guest's writes, the enforceable
   runtime fence is the agent: after `t_self_pause = 30 s` of failed renewal it
   MUST pause every VM holding the volume, then stop it if pause is not
   confirmed within 10 s, and report `write_unfenced` if neither succeeds
   (D-CL1 §"Expiry, renewal, and runtime enforcement"). `O_DIRECT` is a cache
   coherence property, not a write-authority mechanism.
5. Renewal: the holder renews every 10 s; TTL is 30 s (D-CL3). Expiry alone
   **never** authorizes a second writer — the previous host may still be alive
   and writing. A new grant requires a confirmed pause/stop, a confirmed hard
   power-off, or an explicit operator override recorded as `suspect`.
6. Release is best-effort at detach and mandatory before `destroy`. A refused
   or failed release leaves the volume leased and therefore unusable, which is
   the safe direction.
7. The CP row is the truth for "who may write". The witness record and
   `volume_observed_state` are evidence, never acquisition authority.

### 5.1 NFS locking posture

- CHV MUST NOT rely on NFS byte-range locks (POSIX or `flock`) for correctness.
  They are documented as unreliable across server restarts and reconnects, and
  NFSv3's lock recovery is worse.
- Exports MAY be mounted with `nolock`; exclusion is the CP-serialized lease
  (D-CL1), not an NFS lock. If an export is mounted without `nolock`, CHV
  still does not use the lock protocol for correctness.
- `fsync`/`fdatasync` on the file, followed by `fsync` on the containing
  directory for create/rename, is required for metadata durability of the lease
  and for the volume's own durability boundary. The agent MUST report when the
  export's write durability cannot be established.

### 5.2 Capacity and health

- Per-export capacity (`statfs`: total/free/available) and health are reported
  in inventory, freshness-bounded.
- Preflight refuses a volume on an unmounted, read-only, degraded, or
  below-watermark export. Thresholds are per storage class, not per volume.
- `ENOSPC` and `EDQUOT` are surfaced as `QuotaExceeded` (contract §9), never as
  a generic backend failure, and MUST fail the operation before the VM is
  paused where the check can run earlier.
- Health is `unknown` until proven; `unknown` MUST NOT render as healthy
  (contract §8.5).

### 6. Sunset clause (ADR-028 deviation)

This class is **interim**. It exists because the qualified alternative does not
exist in the tree.

- `nfs` volumes remain `legacy-stord`-owned for their lifetime. Ownership is
  immutable while attached (D-VS2).
- The class MUST be labeled **interim** in the support matrix, the CLI help, and
  the UI storage-class list. A release note MUST state the sunset condition.
- **Sunset condition:** Volvisor advertises an equivalent shared-filesystem
  provider through the capability handshake, that provider passes its own
  qualification, and transition-plan P7 flips the default ownership. At that
  point `nfs` volumes are migrated to the Volvisor-owned class through the
  documented offline copy procedure (§7), and the stord `nfs` class is retired
  with the rest of stord (P7.4). This condition belongs to a proposed,
  unratified ADR. ADR-049 retains it and proposes two additional
  requirements: a qualified checksum-verified offline migration path and a
  successor support-matrix tier that supports the claim. Those additions are
  proposals, not evidence that the migration path exists.
- Until then, no Volvisor code path may open an `nfs` volume, and no stord path
  may open a Volvisor-owned volume. The owner column and the router enforce
  this (contract §3.2, transition plan §5.6).

### 7. Migration of existing local volumes

- v1 offers **offline copy only**: stop the VM, copy the local volume to the
  export, verify, rewrite the volume's locator/class with an operator-visible
  operation, start the VM. Downtime equals the copy.
- No online local→NFS conversion. Online conversion would need a dirty-tracking
  and cutover protocol on a volume that is being written; that is #394's
  problem and is out of scope.
- The copy tool MUST: compute a digest of source and destination, refuse to
  switch on mismatch, keep the source until the operator confirms the VM boots
  from the target, and never delete the source automatically.
- The copy runs under the destination volume's lease so a concurrent attach
  cannot race it.

### 8. Non-goals

- qcow2 on `nfs` for migratable volumes; live/online conversion between classes.
- iSCSI or Ceph as the substrate; both are unqualified, and their incomplete
  `destroy()` MUST NOT be used as a shortcut (contract §10; transition plan §2.2).
- Provider-managed mounts, mount lifecycle, or fstab editing; multi-writer
  shared disks; NFS server-side snapshot dependencies.
- NFSv4.2 server-side copy as a requirement (ADR-036 may use it if probed).

## Consequences

### Positive

- Unblocks memory-only live migration without solving #394, and without a new
  storage owner or a new component.
- Reuses file mechanics that are already implemented and tested, including
  idempotent destroy and atomic snapshot restore.
- Operator keeps ownership of the NAS they already run; CHV adds validation,
  not a mount lifecycle.
- Thin allocation at SMB density is preserved by sparse raw.
- The deviation is explicit and time-boxed, so ADR-028's direction is not
  quietly eroded.

### Negative

- Two storage authorities coexist for longer (stord for `nfs`/legacy, Volvisor
  for `native-local`), which is exactly the interim state ADR-028 wanted to
  end. The owner column is the only thing keeping it safe.
- NFS adds a network dependency on the datapath; a NAS outage stops every VM
  on the export. Local disks do not have this failure mode.
- Raw-only for migratable volumes loses qcow2's snapshot/backing-file
  conveniences; CHV's own snapshot path is a full-file copy or reflink.
- Thick-provisioning and per-volume quota guarantees are not offered.
- v3 fallback is a second, weaker code path to qualify and support.

### Risks

| Risk | Likelihood | Impact | Mitigation |
|---|---|---|---|
| Two hosts write one volume after a partition | Medium | Critical (corruption) | Lease with epoch; steal only after confirmed fence; `NFS_LEASE_HELD` is terminal; negative two-host test in the gate |
| Operator mounts a different export at the same path on one host | Medium | High (silent split) | `server:/export` identity recorded per host and compared fleet-wide; mismatch refuses placement |
| Export materializes sparse holes | Medium | High (capacity exhaustion) | Sparse probe at validation; refuse the export when holes are not preserved |
| Stale/hung NFS mount wedges the agent | Medium | High | Bounded `statfs`/`stat` probes; `hard` mounts with bounded `timeo`/`retrans`, `soft` refused (see the mount-option rule above); health degrades, agent does not block |
| UID mismatch makes volumes unwritable after migration | Medium | High | Consistent UID/GID or documented `all_squash`; posture recorded in inventory and checked at preflight |
| Interim class becomes permanent by inertia | High | Medium | Sunset clause, support-matrix label, release-note requirement, P7 gate |
| Someone "fixes" qcow2 by disabling the image lock | Low | Critical | Explicit non-goal; preflight refusal; PR review rule for `process.rs` disk config |

## Alternatives considered

| Alternative | Why rejected |
|---|---|
| qcow2 on NFS with `_disable_image_lock` | Disabling Cloud Hypervisor's image lock on a shared file is a corruption path; two writers with no fence. Rejected outright. |
| Wait for a Volvisor shared-filesystem provider | No provider exists and Volvisor has no code in this tree; serializes the whole cluster program behind an unstarted upstream feature. |
| Ceph RBD | Out of program scope, unqualified in CHV, and needs a Ceph cluster the target SMB does not run. |
| iSCSI LUN per volume | Block semantics require cluster-aware filesystems or one-LUN-per-VM; `destroy()` is unqualified; no shared-filesystem benefit over NFS. |
| Storage VM + NBD | Rejected by ADR-004 for indirection and operational cost; reintroducing it for NFS would be worse. |
| Provider-managed mounts (CHV mounts the export) | New privileged lifecycle (mount/umount, fstab, systemd) in the node agent; more failure modes than validation; deferred. |
| Local disk + block migration (#394) | The hard problem the program deliberately excludes; needs dirty tracking that stord cannot observe (see live-migration spec "Claimed mode"). |
| GlusterFS / CephFS | Different lease, locking, and healing semantics; each needs its own ADR and qualification. |
| SMB/CIFS | Locking and POSIX-permission semantics are a poor fit for VM images; not qualified. |

## Implementation plan

Mapped to the program waves (brief §6).

**Wave 0 — Foundations**

- Config schema: `storage.nfs.enabled` (default `false`),
  `storage.nfs.mount_path`, allowed NFS versions, health/expiry timeouts.
  Fail closed: enabled without a validated mount is a startup error.
- Inventory facts (mount path, export identity, fstype, version, options,
  writable, sparse, capacity, health) in the node report (additive proto).
- Contract amendment PR for §3.3 class vocabulary (`nfs` under `legacy-stord`).

**Wave 3 — Snapshot/clone prerequisite (owned by E11, not this ADR)**

- Raw snapshot/clone on the class is required by ADR-036, but the implementation
  and its RPCs belong to the E11 backup engine (D-CL9). This ADR only requires
  that the class preserves the raw file layout and does not preclude it.
  `chv-volume-backend-v1` does not advertise these operations.

**Wave 4 — The class (main body of work)**

- Proposed: `crates/chv-stord-backends/src/nfs.rs` — `NfsFileBackend`
  delegating file operations to `LocalFileBackend` and adding mount
  validation, lease, capacity/health, and the `nfs` class gate. The `local`
  class gate (`local.rs:257-265`) MUST remain strict; `nfs` is not added to it.
- Lease module (proposed: `crates/chv-stord-backends/src/lease.rs`) with
  acquire/renew/release/steal, epoch checks, and crash-safe witness writes.
  The **CP** allocates epochs and serializes acquisition in one transaction
  (`volume_lease`, unique on `volume_id`); the module MUST NOT attempt to
  implement exclusion with rename or NFS locks.
- The agent-side lease keeper that pauses/stops VMs after a failed renewal
  (D-CL1 rule 4) is part of this wave; a lease without that enforcement is not
  a fence.
- `nfs` volume lifecycle end-to-end: create (sparse raw), attach with lease,
  detach with release, grow, destroy (idempotent, lease-gated). Snapshot/clone
  RPCs are E11's Wave 3 work, not this class interface (D-CL9).
- Preflight hooks consumed by ADR-033: class, format, mount identity, lease
  state, capacity.
- Offline copy tool (proposed: `cmd/chvctl` subcommand + agent RPC
  `CopyVolumeToNfs`) with digest verification and non-destructive switchover.

**Wave 5 — Consumed by live migration**

- Preflight and migration read NFS facts and lease state; no changes to this
  ADR's semantics. Any change here is a contract change.

**Wave 6 — Consumed by backup**

- ADR-036 reads volumes through a read-only lease; the class exposes
  snapshot+reflink where available.

**Wave 7 — (Historical) HA integration**

- The former ADR-034 automatic post-fence lease-steal path is superseded by
  ADR-051/E14 and is not implemented. Lease steal remains operator-initiated
  with recorded evidence (qualification gate 7); no automatic path exists.

**Wave 8 — Hardening**

- Failure matrix: export unmount, server reboot, server NIC flap, `ENOSPC`,
  stale lease, split-brain attach attempt, clock skew on `expires_at`
  (lease expiry MUST use the holder's monotonic clock plus a bounded skew
  allowance, not raw wall-clock agreement).

## Qualification gates

Evidence artifacts under `docs/evidence/cluster-1.0/031-nfs-substrate/`.

1. **Mount validation matrix**: mountpoint vs plain directory, `fstype`,
   read-only export, different `server:/export` on one host, non-`chv`-writable
   path — each produces the documented typed refusal and a recorded inventory
   fact.
2. **Sparse preservation**: create a 100 GiB volume, write 8 GiB, record
   `du`/`stat` — allocated blocks within an agreed factor of written data on
   the qualified export; the same probe on an export that materializes holes
   must fail validation.
3. **Two-host lease negative test**: host A holds the lease and writes; host B
   attempts attach — refused with `NFS_LEASE_HELD`, no second writer, byte-level
   digest of the file unchanged by B's attempt.
4. **Concurrent acquisition race**: N hosts (N ≥ 5) request the same volume
   simultaneously; exactly one grant is committed; every loser gets
   `NFS_LEASE_HELD`; the witness epoch matches the grant. Repeat across an NFS
   server reboot and a holder crash — no run may produce two winners.
5. **Active-I/O expiry**: with the guest writing continuously, stop renewal.
   Within `t_self_pause` the holder MUST pause the VM, and within a further
   10 s stop it if pause is unconfirmed; a second host MUST be refused until
   that confirmation exists. Guest-side write counter and `vm.info` evidence.
6. **Witness anomaly**: plant a witness record with a higher epoch than the CP
   grant; the agent MUST refuse (`NFS_LEASE_FENCED`) and the CP MUST stop
   granting until reconciled.
7. **Lease crash recovery**: kill the holder mid-write; lease expires; no
   automatic steal; operator steal with epoch bump succeeds; a resurrected
   holder with the old epoch is refused on write or paused/stopped.
8. **Capacity and health**: `ENOSPC` mid-copy fails with `QuotaExceeded`; an
   unmounted export degrades health and blocks placement within one inventory
   cycle; a hung mount does not hang the agent (bounded probe evidence).
9. **Durability**: `fsync`/directory-`fsync` behaviour documented per export;
   power-loss (or export-forced disconnect) drill shows no silently truncated
   volume beyond the documented boundary.
10. **Offline copy**: local→NFS copy with digest match, VM boots from target,
    source retained; digest mismatch refuses switchover.
11. **NFSv3 fallback row**: same functional tests on a v3 export, recorded
    separately, with the locking posture explicitly `nolock`.
12. **Throughput baseline**: sequential read/write and 4k random IOPS on the
    qualified export, recorded as a baseline (no scaling claim).
13. **Ownership refusal**: an `nfs` volume cannot be opened by a Volvisor-owned
    path and vice versa — negative tests both directions.

## Related documents

- [ADR-004 — Storage Datapath Model](004-storage-datapath.md) (amended here)
- [ADR-028 — Volvisor Storage Orchestration](028-volvisor-storage-orchestration.md)
  (deviation recorded, sunset defined)
- [ADR-012 — Block-Level Disk Migration](012-disk-migration-precopy.md)
- [ADR-033 — Live Migration on Shared Storage](033-live-migration-shared-storage.md)
- [ADR-036 — Backup and Restore Architecture](036-backup-and-restore-architecture.md)
- [ADR-034 — HA Fencing and Failure Recovery](034-ha-fencing-and-failure-recovery.md)
  (superseded by ADR-051; volume-lease/ownership invariants remain in force)
- [`../contracts/chv-volume-backend-v1.md`](../contracts/chv-volume-backend-v1.md)
  §3 (ownership), §5 (capabilities), §9 (errors), §10 (refusal matrix)
- [`../../plans/2026-12-08-chv-cluster-program-brief.md`](../../plans/2026-12-08-chv-cluster-program-brief.md) §4 D4, §6 Wave 4
- [`../../plans/2026-11-02-multihost-and-volvisor-transition.md`](../../plans/2026-11-02-multihost-and-volvisor-transition.md) §2.2, §5.6, P3, P7
- `crates/chv-stord-backends/src/local.rs` (`LocalFileBackend`)
- `crates/chv-agent-runtime-ch/src/process.rs:1888-1903` (disk `image_type`, no
  `_disable_image_lock`)
- `docs/specs/cluster/nfs-shared-storage-spec.md` (specification, same program);
  `docs/specs/contracts/chv-cluster-storage-profile-v1.md` (contract, same program)
