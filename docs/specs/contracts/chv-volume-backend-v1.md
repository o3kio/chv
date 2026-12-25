# CHV volume backend contract v1

**Status:** Accepted — implementation not started (ratified 2026-11-03);
requires ADR-028 runtime integration. Design baseline only; no Volvisor code
exists in CHV.
**Authority:** [ADR-028](../adr/028-volvisor-storage-orchestration.md) (storage
authority and ownership split), [ADR-002](../adr/002-control-plane-boundary.md)
(control-plane → agent boundary), [ADR-029](../adr/029-multi-host-dispatch.md)
(dispatch transport; independent of this contract)
**Purpose:** define the normative, backend-neutral volume contract that
`chv-agent` exposes internally, the ownership rules that select a backend, and
the exact Volvisor v2 binding used by the native-local implementation

## Ratification

- **Date:** 2026-11-03
- **Ratified by:** project maintainers
- **Scope:** the 15 Gate P0 decisions — D-MH1–D-MH8 (ADR-029) and
  D-VS1–D-VS7 (this contract) — plus P0.6 (`project_id` = VM tenant id;
  `seed_from` refused for Volvisor-owned volumes).
- **Status:** accepted as the design baseline. **Implementation is pending**:
  no `VolumeBackend` seam, Volvisor client, migration, or CHV code reference
  exists. Capability claims remain gated by the P3/P4 evidence gates.

## Amendment 2026-12-08 — interim `nfs` class

[ADR-031](../adr/031-shared-storage-migration-substrate.md) adds `nfs` to the
`legacy-stord` class vocabulary for the shared-storage live-migration
substrate. This is additive: every existing class keeps its meaning,
`storage_owner` stays `legacy-stord | volvisor`, and no third owner is
introduced. The amendment is time-boxed and has a sunset clause (ADR-031 §6):
`nfs` is retired when Volvisor advertises an equivalent shared-filesystem
provider and the P7 ownership flip lands.

A consumer that does not know `nfs` MUST refuse it with `INVALID_ARGUMENT`,
never fall back to `local` or `local-file`. The class is `legacy-stord`-owned;
`storage_owner = volvisor` with `class = nfs` is `INVALID_ARGUMENT`.

The normative content below is ratified as written; the "pin pending P3"
references describe work not yet done, not a gap in the decision.

## Amendment 2026-12-23 — online attach and grow (ADR-053; O2a online volume resize and O2b online disk attach default-off/unqualified)

[ADR-053](../adr/053-online-volume-and-network-attachment.md) defines the
contract for growing an attached volume and attaching a new volume to a
**running** VM without shutdown or restart. O2a implements the online
volume-grow provider path and O2b implements the online disk-attach provider
path, each behind a default-false internal gate; the agent does not advertise
`online-volume-resize` or `online-volume-attach`, while CP/BFF admission
requires exact `core-managed` authority and an exact durable owning-node
`ServiceVersions.feature_capabilities` report (reusing CP migration
`0107_node_feature_capabilities.sql`; absent/empty/stale/malformed reports and
legacy/NULL/unknown/`core-native` authority fail closed) and no live-KVM
qualification is claimed. Neither token is advertised today, and the target
requirements below remain the full qualification contract.

- **Explicit online intent.** Online `attach`/`grow` carries an explicit
  online flag/binding. Absent/false preserves the existing stopped/offline
  behavior byte-for-byte. A consumer that ignores the online intent MUST fail
  closed on its existing safety check (for example an active-session refusal),
  never silently downgrade to stopped staging or the legacy session-first
  resize path.
- **Online grow requires the matching active attachment.** The provider MUST
  accept an active session only when it is exactly bound to the requested
  volume, attachment/device id (`attachment_id`/session handle), and owning VM,
  with matching export path/class/kind, under the provider's per-volume
  mutation serialization and durable operation claim. Missing, extra, unbound,
  wrong-owner, mismatched, or copy sessions MUST be refused. The provider MUST
  grow the backing artifact to exactly the requested size and durably sync it
  while keeping the matching session open; it MUST NOT close, detach, or
  re-open the live attachment, and pending-claim recovery MUST commit only on
  exact new-size evidence. Growing storage does not present the new capacity
  to the guest; the caller owns the separate device-resize presentation step
  and its failure/ambiguity handling.
- **Online attach is not stopped staging.** When online attach targets a
  running VM, the provider opens the attachment bound to the exact attachment
  identity and the caller presents it to the live VMM. A missing/unreachable
  VMM or a proven/ambiguous device failure MUST NOT be converted into a
  stopped/next-boot stage under online intent. Only a proven not-applied
  failure may unwind/close the attachment; an ambiguous outcome MUST preserve
  the live attachment/session and surface inspection-required or typed failure
  rather than revoking storage under a guest-visible device.
- **Capabilities and observation.** Providers/callers MUST gate online attach
  and online grow behind the corresponding compatibility-matrix node feature
  tokens `online-volume-attach` and `online-volume-resize` (both default false
  and unadvertised until qualified). This amendment adds no separate backend
  capability token: backend advertisement of `attach`/`grow` remains necessary
  but does not imply online behavior. Success requires observed backing-size/
  attachment state; the guest must still rescan/enable the device and grow its
  filesystem. No truncate/shrink rollback or implicit VM stop/restart is
  allowed.

## 1. Scope

This contract defines:

- the single storage-owner rule and how an owner is selected;
- the operation set a volume backend MUST implement, with preconditions and
  postconditions;
- capability advertisement and the refusal behaviour for unsupported
  operations;
- identity, idempotency, and generation rules;
- the attachment-state honesty rules;
- the error taxonomy CHV uses and how backend errors map onto it;
- the Volvisor Volume API v2 binding for `native-local`;
- the legacy `chv-stord` binding, preserved unchanged.

It does not define:

- tenant-facing HTTP/gRPC APIs (those remain CHV's own surface);
- VM lifecycle, VMM device configuration, or Cloud Hypervisor invocation;
- cross-host migration policy (see ADR-012; ADR-021 covers only the network
  dependency);
- `ceph-rbd`, `nearline-replicated`, or PCI passthrough enablement;
- Volvisor's witness, DRBD, or Rook-cell operation.

## 2. Normative terms

The key words **MUST**, **MUST NOT**, **SHOULD**, and **MAY** are normative.

| Term | Meaning |
|---|---|
| Volume backend | The component that performs storage lifecycle side effects on one node: `legacy-stord` or `volvisor`. |
| Storage owner | The single backend authorized to mutate a volume: `legacy-stord` or `volvisor`. |
| Backend class | The provider class string within an owner's vocabulary. |
| Attachment | A host-scoped record binding an open volume to one VM device. |
| Attachment generation | The backend's detach-fencing counter for one attachment instance; it never advances on an evidence report. |
| Volume generation | The backend's monotonic counter for a volume's state transitions. |
| Attachment state revision | The backend's monotonic counter for an attachment's evidence state; it advances only on an applied report. |
| Observed attachment state | The strongest attachment fact CHV can prove, never stronger than the backend can report. |

Do not use "storage class" to mean owner. A class is a backend vocabulary
value; an owner is an authority decision.

## 3. Ownership

### 3.1 Owner values

The durable owner value is one of:

| Value | Meaning |
|---|---|
| `legacy-stord` | `chv-stord` is the only authorized backend. |
| `volvisor` | Volvisor is the only authorized backend. |

There is no `both`, no `auto`, and no empty value.

### 3.2 Rules

1. Every volume row MUST have exactly one `storage_owner`.
2. `storage_owner` MUST NOT be inferred from `storage_class`, the node's
   configured backend, the presence of a Volvisor record, or the outcome of a
   probe.
3. `storage_owner` MUST NOT change while the volume is attached to a VM or
   has a non-terminal operation.
4. The agent MUST refuse to open, attach, detach, grow, or delete a volume
   through a backend whose `owner()` does not equal the volume's
   `storage_owner`.
5. The control plane MUST refuse to schedule a volume onto a node that cannot
   serve its owner.
6. A backend MUST NOT adopt, import, reformat, or "take over" a resource it
   did not create, unless a separate, explicit, operator-authorized procedure
   exists and is documented. Discovery is read-only.
7. Two backends MUST NOT mutate the same volume, even for read-only
   operations that change observable state.

### 3.3 Class vocabulary

| Owner | Permitted classes |
|---|---|
| `legacy-stord` | `local`, `lvm`, `iscsi`, `ceph` (existing meaning, unchanged), `nfs` (amendment 2026-12-08, ADR-031; interim) |
| `volvisor` | `native-local` (v1) |

`native-local` MUST NOT be treated as a synonym for `lvm`, `local`, or
`local-direct`. The reverse mapping is equally prohibited. A request naming a
class outside the selected owner's set is `INVALID_ARGUMENT`, never a silent
fallback.

The legacy empty-string class normalisation (`""` → `local`) MUST NOT apply to
Volvisor-owned volumes. An absent class on a Volvisor-owned request is a
validation error.

## 4. Operations

A conforming backend MUST implement the operations below. Each operation
carries a CHV `operation_id` (except read-only inspection) and an expected
generation where stated.

### 4.1 `ensure_volume`

Creates the volume if absent; otherwise verifies that the existing volume
matches the requested identity and size.

- **Input:** `volume_id`, `project_id`, `backend_class`, `size_bytes`,
  `provisioning`, optional placement preferences, `operation_id`.
- **Precondition:** owner matches; class is in the backend's class set; the
  capability handshake admits `create` (or the volume already exists).
- **Postcondition:** the backend has a durable record for `volume_id` with
  `size_bytes >= requested`; the operation is idempotent on `operation_id`.
- **On replay:** returns the recorded outcome; a different payload with the
  same `operation_id` is `IDEMPOTENCY_CONFLICT`.
- **Size mismatch:** if the existing volume is smaller than requested,
  `ensure` MUST NOT grow it implicitly and MUST NOT delete/recreate it. It
  reports the observed size so the caller issues `grow` (or fails).
- **MUST NOT:** delete and recreate an existing volume to satisfy a size
  change. Growth is `grow`.

### 4.2 `attach`

Binds an existing volume to one VM device and returns a frontend descriptor.

- **Input:** `volume_id`, `attachment_id`, `vm_id`, `host_id`, access mode,
  `expected_volume_generation`, optional `vmm_disk_id`, `operation_id`, and,
  for online attach (ADR-053; O2b implements the local raw path behind a
  default-off internal gate without advertising the token), explicit online
  intent with the exact attachment identity gated by the compatibility-matrix
  `online-volume-attach` token when enabled/qualified.
- **Precondition:** volume exists and is owned by this backend; no conflicting
  writer; expected generation matches.
- **Postcondition:** the backend records the attachment with a fresh
  attachment generation and returns a host-scoped device path or an explicit
  unsupported-frontend refusal.
- **MUST NOT:** return a path that is not backed by a live attachment record.
- **Online attach:** when explicit online intent targets a running VM, the
  attachment identity MUST bind the exact volume/VM/attachment id, the backend
  `attach` capability must be advertised, and online admission is gated by
  the compatibility-matrix `online-volume-attach` token; there is no
  stopped/next-boot staging fallback. A proven not-applied device
  presentation may unwind/close the attachment; an ambiguous outcome MUST
  preserve it for inspection. See the 2026-12-23 ADR-053 amendment.
- **`nfs` attach:** the input also carries the validated export block
  (`mount_path`, `fsid`, `image_type`, `migratable`). The backend opens/attaches
  the absolute `{mount_path}/{volume_id}.img` locator with those four locator
  options, and the lease acquire/release witness records the same absolute
  locator. A missing or malformed block, an empty or relative `mount_path`, or
  an export block on a non-`nfs` class is a refusal. Refusals MUST be terminal
  and are acked in-band as `Failed`/`INVALID_ARGUMENT`; they MUST NOT be
  returned as a retryable transport status.

#### 4.2.1 Image-format declaration (`image_type`)

A locator MAY carry `image_type` (`raw` or `qcow2`). The declaration is read
for **every** class, not only `nfs`; an absent declaration keeps the
historical path-extension/autodetect behaviour byte-for-byte, so an older
caller and an older agent are unaffected.

- `raw`: a missing path is created as a sparse raw file, and a qcow2
  `seed_from` is converted to raw. The conversion output **is** raw, so the
  declaration is satisfied.
- `qcow2`: the file at the locator MUST already contain a qcow2 image. A
  missing file is refused with `INVALID_ARGUMENT` (`field: image_type`) —
  the backend has no qcow2 writer and MUST NOT create a sparse raw file under
  a qcow2 declaration. Provision the real qcow2 image at the locator first.
  An existing file whose content is not qcow2 is refused the same way, moving
  the refusal from the Cloud Hypervisor open to stord so the operation
  carries a typed code.
- Any other value is `INVALID_ARGUMENT`; the backend never guesses.
- The legacy `nfs` block keeps its own `NFS_WRONG_IMAGE_TYPE` rule: a
  `migratable=true` volume with `qcow2` is refused at create.

A declared `qcow2` never implies migration: `migratable=true` still requires
`raw`. The control plane emits the generic top-level `image_type` only for a
non-`nfs` volume whose `volumes.image_type` is `qcow2`; a `raw` row emits no
key at all.

#### 4.2.2 Guest virtio-blk identity (`serial`) (#1251)

Every CHV data disk presented to Cloud Hypervisor carries a deterministic
virtio-blk `serial` derived from the durable CHV volume id:
`DiskSpec.volume_id` on the legacy path and
`StorageAttachmentRef.storage_ref` on the Core-managed path — never the
ephemeral `attachment_id`, attachment handle, or device id. The generated
cloud-init seed ISO is outside this scheme and keeps no `serial` field; pre-serial
definitions remain valid and omit the key.

- **Scheme:** exactly 20 ASCII bytes, `chv` followed by the first 17 lowercase
  hex characters of `SHA-256("chv-virtio-blk-serial-v1:" + volume_id)` (68 bits
  of hash, with a recognizable CHV prefix). The mapping is deterministic and
  practically one-to-one. The durable volume id MUST pass the canonical safe-id
  contract (non-empty, at most 128 ASCII `[A-Za-z0-9._-]` characters); empty,
  path-like, non-ASCII, control-byte, or otherwise unsafe ids are refused with
  `INVALID_ARGUMENT` rather than ambiguously truncated.
- **Guest visibility:** a guest Linux system exposes the device as
  `/dev/disk/by-id/virtio-<serial>`. The serial is read-only in the control
  plane and WebUI (VM Hardware → Disks, the VM summary attachments, and the
  technical-details volume list show the serial plus the by-id hint). Backfilling
  or changing a serial on an existing definition never mutates a live device in
  place: a disk created or hot-added with a serial carries it in the
  Cloud Hypervisor payload, and the guest observes the persisted serial on the
  next cold boot/respawn. A pre-serial persisted `vm-config.json` is not
  backfilled by stop/start or respawn; serial-aware operations refuse it, and the
  VM must be recreated/rebuilt through the create path (or its config otherwise
  regenerated with derived serials) before the guest or migration sees a serial.
- **Create and hot-add:** both `vm.create` and live `/vm.add-disk` payloads carry
  the same serial for the same durable volume id, and a hot-added disk persists
  the serial into `vm-config.json` so respawn replays the same guest identity.
  Live hot-add replay compares the requested serial against the live `vm.info`
  serial: a missing/malformed or divergent live serial fails closed without
  persisting the requested serial. Legacy callers that omit `serial` keep
  pre-serial behavior; an already persisted serial is not erased.
- **Legacy `AddDisk` fallback:** the legacy `AddDiskRequest` contract has no
  separate volume-id field. Its `disk_id` is treated as the durable CHV volume
  id fallback (the same identity legacy create emits as the disk `id`); empty or
  unsafe `disk_id` values are refused.
- **Restore/migration:** snapshot restore comparison validates every present
  serial (non-empty, at most 20 bytes, printable ASCII without control bytes;
  malformed/non-string values fail closed) and requires snapshot and persisted
  configs to match; absent/null serials remain compatible for pre-serial
  configs. Shared-storage migration preflight on the source requires each
  applied data disk's persisted serial to equal the deterministic serial of its
  declared `storage_ref` and derives destination disks from the same durable id;
  missing or mismatched serials fail closed as `MIGRATION_DISK_SPEC_UNRESOLVED`.
  Stop/start or respawn does not backfill a pre-serial source config; recreate or
  rebuild the VM through the create path (or regenerate `vm-config.json` with the
  derived serials) before retrying migration.

### 4.3 `detach`

Releases the attachment after the consumer proves I/O cannot be in flight.

- **Input:** `volume_id`, `attachment_id`, `expected_attachment_generation`,
  drain proof, `operation_id`.
- **Precondition:** the attachment exists; expected generation matches; the
  drain proof is truthful.
- **Postcondition:** the attachment is released; the volume remains.
- **MUST NOT:** accept a detach with an unknown or stale attachment
  generation by "forcing" it. A stale detach is a refusal that requires
  inspection, not a best-effort release.

### 4.4 `close`

Releases host-side resources for an attachment that ended without a VM detach
(e.g. a create unwind).

- **Input:** `volume_id`, `attachment_id` (when known), `operation_id`.
- **Postcondition:** idempotent; closing an already-closed or never-attached
  handle succeeds without side effects.
- **MUST NOT:** delete the volume. `close` has no drain proof of its own: it is
  a no-op once the attachment record is gone, and on a create unwind (the VM
  never started) the Volvisor binding uses the detach path with the truthful
  `vm_stopped` proof (§11.2). It never fabricates `io_drained`.
- **Generation on the detach path:** when close routes through detach, the
  agent sends its last recorded attachment generation (re-inspecting first if
  it has none). On `STALE_GENERATION` or `NOT_FOUND`, it re-inspects once and
  treats a missing attachment record as success; close is idempotent and MUST
  NOT leak a live backend attachment because local state was stale. If the
  record is still present, the agent re-issues the detach as a **new**
  operation derived under the `det` verb with the fresh generation; it does
  not reuse the `clo` id (§6.3.2 forbids changing a non-canonical field under
  the same id).

### 4.5 `grow`

Increases logical size.

- **Input:** `volume_id`, `new_size_bytes`, `expected_generation`,
  `operation_id`, and, for online grow (ADR-053; O2a implements the local raw
  provider path behind a default-off internal gate where the agent does not
  advertise the token and CP/BFF require an exact durable owning-node capability
  report), explicit online intent with the exact `attachment_id`/owning VM
  identity gated by the compatibility-matrix `online-volume-resize` token when
  enabled/qualified.
- **Precondition:** `new_size_bytes` is strictly greater and aligned to the
  backend's required granularity (512 bytes, and the volume's logical block
  size — 4096 bytes in v1, §11.3).
- **Postcondition:** provisioned size is the new size; generation advances.
- **MUST NOT:** shrink through this operation. The legacy `resize` RPC keeps
  its existing (backend-dependent) behaviour and is not redefined here.
- **Online grow:** requires explicit online intent, the backend `grow`
  capability, and compatibility-matrix `online-volume-resize` admission. The
  provider MUST allow only the exactly matching active session bound to the
  volume, attachment id, and VM (matching export path/class/kind), grow the
  backing artifact to exact size with durable sync, keep that session open,
  and bind online/attachment identity into the operation claim/digest. Missing/extra/
  unbound/mismatched/copy sessions fail closed. For online attach, the provider
  uses the explicit safe attachment identity as the protocol handle while
  keeping the backend-derived device handle distinct; existing offline/empty
  identifiers retain legacy behavior. Storage growth is not guest
  device resize; the caller must separately present/observe the live device,
  record partial/ambiguous outcomes for inspection, and never truncate as
  rollback. See the 2026-12-23 ADR-053 amendment and
  [`row-16-volume-resize.md`](../../design/row-16-volume-resize.md).

Volvisor's grow response carries `effective_size_bytes` but **not** a
generation; the agent MUST inspect after a grow to record the new volume
generation before issuing the next mutation.

### 4.6 `destroy`

Deletes the volume and its data.

- **Input:** `volume_id`, `expected_generation`, erasure policy,
  `operation_id`.
- **Precondition:** the volume is detached; owner matches.
- **Postcondition:** the backend record is gone; the operation is idempotent.
- **MUST NOT:** delete a volume with a live attachment or an in-doubt
  operation.

### 4.7 `inspect`

Read-only observation.

- **Input:** `volume_id`.
- **Postcondition:** returns at least: existence, class, size, volume
  generation, lifecycle state, attachment ids, current writer, health,
  evidence status. When the backend advertises `attachment_state_report`, it
  also returns the full per-attachment projection (`attachments[]`: state,
  `state_revision`, evidence, reporter, `recorded_at_ms`, the detach-fencing
  `attachment_generation` and the frontend) — CHV consumes that projection and
  never infers a phase it cannot see there. `attachments[]` order is not
  significant; CHV reconciles by `attachment_id`, never by position.
- **MUST NOT:** mutate state, claim `Healthy` without evidence, or advance a
  generation. A report never advances `attachment_generation`; only an
  applied report advances `state_revision`.

### 4.7.1 `stat_artifact` (read-only existence probe)

A strictly read-only probe of a clone/snapshot carrier, used by the control
plane to decide whether a retained clone target's artifact can be reclaimed.

- **Input:** `volume_id`, `backend_class`, `locator`.
- **Supported classes:** the local file backend answers `""`, `local`,
  `local-file`, and `localdisk`. Relative locators resolve under its runtime
  dir; absolute locators are used verbatim. `nfs` is **not** supported: its
  carrier lives on an export path that a retained clone-target row does not
  record without a session, so a relative `{id}.img` probe would inspect the
  wrong filesystem. Every other class is a device/object locator. An
  unsupported class MUST be refused with a typed capability error naming it,
  never `NOT_FOUND`.
- **Path policy:** the local classes use the same allowlist and regular-file
  rules as the open path. A directory or symlink resolving to a non-file reads
  as absent; a symlink resolving to a regular file reads as present (the
  conservative direction — it blocks reclaim).
- **Postcondition:** returns whether the published carrier exists, whether an
  in-flight temporary sibling exists (`.{dest}.{pid}.part`, a regular file in
  the same directory), and the carrier size. An absent carrier or directory is
  a successful `exists = false`; any other stat/scan failure is a typed
  backend error so unreachable is never mistaken for absent.
- **MUST NOT:** create, truncate, rename, or delete anything; acquire a lease
  or session; write a cache entry or advance a volume generation.

### 4.8 `report_attachment_state`

Optional consumer attestation, available only when the backend advertises
`attachment_state_report`.

- **Input:** `volume_id`, `attachment_id`, `expected_attachment_generation`,
  `state = advertised|active`, `evidence = vmm_configured|guest_confirmed`,
  optional `reporter`, optional bounded `detail`, `operation_id`.
- **Precondition:** the attachment instance exists and its generation matches;
  `advertised` requires `vmm_configured` or `guest_confirmed`; `active`
  requires `guest_confirmed`. A fresh attachment instance has
  `state_revision = 1` (the provider-recorded `prepared` state at attach); the
  first applied report sets it to `2`, and each subsequent applied advance
  increments it by one. It is scoped to the attachment instance. State
  ordering is by rank (`prepared < advertised < active`), not by revision.
- **Postcondition:** an evidence advance yields `applied = true` with a bumped
  `state_revision`; an equal/lower report yields `applied = false` with the
  current projection, untouched (`evidence`, `reporter`, `recorded_at_ms`
  included). `attachment_generation` is unchanged in both cases. `detail` is
  journal-only diagnostic context, never part of the projection.
- **MUST NOT:** downgrade state, advance the detach-fencing generation, treat
  the untrusted `reporter` as authentication, or claim `active` from a host
  configuration/path check. The `reporter` label is non-empty when present,
  bounded to 1024 bytes, and must not contain control characters.

A post-detach or unknown attachment is `NOT_FOUND` for a new `operation_id`;
replaying a recorded `operation_id` returns its recorded outcome (including a
recorded no-op). Envelope refusals (invalid api version, `prepared` target,
unsupported evidence/state pairing, malformed or reserved `operation_id`,
over-long or control-bearing `reporter`/`detail`) are decided before the
backend journal write, so the `operation_id` remains reusable. A
stale-generation or not-found refusal is journaled as a terminal outcome; its
`operation_id` is consumed and the refusal replays verbatim.

An attachment id is unique for a volume's lifetime, including across detach and
re-attach. CHV MUST mint a fresh `attachment_id` per attach. A backend that
advertises `attachment_state_report` MUST refuse a consumed id with
`IDEMPOTENCY_CONFLICT`, so a delayed report from an old instance can never be
attributed to a new one.

### 4.9 Unsupported operations

`snapshot`, `clone`, `restore`, `delete_snapshot`, and
`same-host-backing-move` are **not advertised by the `nfs` class in this
contract**. The capability vocabulary in §5 includes tokens for them so a
future backend can advertise them truthfully, but v1 MUST refuse the operations
via capabilities (§5), not by returning an empty success. Shared-storage
snapshot/clone/restore for `nfs` are implemented by **E11** as explicit stord
RPCs with a snapshot lease; they do not travel through this contract's
capability set and MUST NOT be inferred from it (D-CL9). E04 remains local-only.

## 5. Capabilities

### 5.1 CHV capability tokens

A backend MUST advertise a set of CHV capability tokens:

`ensure`, `attach`, `detach`, `close`, `grow`, `destroy`, `inspect`,
`snapshot`, `clone`, `restore`, `delete-snapshot`, `live-migrate`,
`offline-copy`, `same-host-backing-move`, `report-attachment-state`.

Online attach and online grow are modes of `attach` and `grow` gated by the
compatibility-matrix node feature tokens `online-volume-attach` and
`online-volume-resize` (ADR-053; both default false and unadvertised until
qualified; O2a online volume resize and O2b online disk attach are implemented
behind default-off internal gates where the agent does not advertise either
token and CP/BFF require an exact durable owning-node capability report);
this contract adds no separate backend capability token for them. Absence of
either node feature token refuses online intent with `FEATURE_UNAVAILABLE`
before journaling once token admission exists.

`inspect` is mandatory for every backend and MUST NOT be treated as optional;
the other tokens may be absent. Absence of a backend token is authoritative:
the operation MUST be refused with `UNIMPLEMENTED` before any journal write or
backend call. `close` is gated on `attach` (it releases the same host-side
attachment): a backend that advertises `attach` MUST also advertise `close`.
`delete-snapshot` is gated on `snapshot` and is not advertised by any v1
backend.

### 5.2 Negotiation

1. At startup, the agent queries the backend's capability set.
2. The set MUST be intersected with the classes the backend serves and with
   the operator enablement defined in transition plan §6.2: the
   `[storage.ownership] mode` switch selects which owners are active, and a
   backend disabled there (`legacy-stord`) or by its per-backend `enabled` key
   (`[storage.volvisor] enabled`) advertises no classes. There is no
   per-class enablement key in v1.
3. The agent reports only the intersection in node inventory.
4. The control plane MUST refuse to place an operation on a node whose
   advertised set lacks the required token.
5. A backend capability change (restart, provider change, upgrade) MUST be
   re-queried and reflected in inventory; stale capability claims are a bug.

### 5.3 Volvisor binding

Volvisor advertises its own tokens. CHV maps them one-to-one for v1:

| Volvisor capability | CHV token |
|---|---|
| `create` | `ensure` |
| `attach` | `attach`, `detach` |
| `resize` | `grow` |
| `snapshot` | `snapshot` |
| `clone` | `clone` |
| `live_migrate` | `live-migrate` |
| `offline_copy` | `offline-copy` |
| `same_host_live_backing_move` | `same-host-backing-move` |
| `attachment_state_report` | `report-attachment-state` |

The table is a vocabulary mapping, not a v1 enablement: the reference
`native-local` provider (pin pending P3) advertises only
`create`/`attach`/`resize` (plus the unused
`same_vg_extent_move`), so the snapshot, clone, live-migrate, offline-copy,
backing-move and attachment-state-report rows are dormant and the operations
stay refused. The corrected `attachment_state_report` implementation is merged
in Volvisor `main` (`a6d1508`); it is not part of the CHV pin until the pin is
consciously moved to a build carrying it and the capability is verified (§8).

`destroy` and `inspect` have no separate Volvisor capability: the reference v2
route set (pin pending P3) always provides both for `native-local`, so a class
that passes the `create` handshake advertises `destroy` and `inspect` as
baseline. `close` is
gated on `attach` and is an agent-local no-op when no attachment record exists;
`delete-snapshot` is dormant because no v1 backend advertises `snapshot`.
`inspect` remains mandatory for every backend.

The v1 Volvisor binding requires `create`, `attach`, and `resize` present for
the `native-local` class. A missing token MUST disable the class, not degrade
silently.

Volvisor's LVM provider additionally advertises `same_vg_extent_move`
(the pvmove path). CHV v1 does **not** consume it: there is no CHV token for
it and no CHV operation invokes it. Advertising it upstream is not permission
for CHV to call it.

## 6. Identity and idempotency

### 6.1 Identifier conformance

Volvisor validates identifiers as non-empty strings of at most **128 bytes**
from the alphabet `[A-Za-z0-9_.:-]`. `/` is forbidden.

CHV identifiers used at the boundary MUST conform:

| CHV value | Boundary field | Rule |
|---|---|---|
| CHV `volume_id` | `volume_id` | MUST match `^[A-Za-z0-9_.:-]{1,128}$` |
| CHV `attachment_id` | `attachment_id` | MUST match the same pattern |
| VM id | `vm_id` | MUST match the same pattern |
| Node id | `host_id` | MUST match the same pattern |
| Tenant | `project_id` | MUST match the same pattern |

A value that does not conform MUST be rejected at the agent boundary with
`INVALID_ARGUMENT`. It MUST NOT be slugified, truncated, hashed, or rewritten
silently. If an existing CHV identifier cannot conform, the migration requires
an explicit mapping table and operator approval — not an implicit transform.

### 6.2 Operation identifier derivation

CHV MUST supply a stable `operation_id` for every mutation.

- If the control plane supplied an operation id, the agent MUST use it
  verbatim. The control plane MUST keep that id stable across retries of the
  same logical operation and MUST NOT mint a new id for a retry. CHV MUST NOT
  mint ids carrying the reserved `derived:` prefix.
- Otherwise the agent MUST derive one deterministically:

```text
operation_id = "chv:" + verb + ":" + lowercase_hex(sha256(canonical_payload))
verb ∈ { ens, att, det, clo, grw, des, rpt }
canonical_payload = UTF-8 JSON, no insignificant whitespace, keys in exactly
  this order:
  {"v":1,"verb":<verb>,"volume_id":<string>,"vm_id":<string|null>,
   "attachment_id":<string|null>,"generation":<u64>,"size_bytes":<u64|null>,
   "state":<string|null>,"evidence":<string|null>}
```

- `generation` is the expected volume generation for `ens`/`att`/`grw`/`des`,
  the expected attachment generation for `det`/`rpt`, and `0` for `clo`
  (close carries no generation input; the attachment id, when known, is the
  discriminator).
- `state` and `evidence` are non-null only for `rpt`. Including them keeps two
  different reports on the same attachment instance and generation from
  collapsing onto one recorded outcome.
- The derived id MUST fit 128 bytes (the fixed `chv:` prefix, a three-letter
  verb, and 64 hex characters is 72 bytes).
- The derived id MUST NOT use the reserved `derived:` prefix, which Volvisor
  reserves for its own engine-derived ids and refuses from consumers.
- A random UUID MUST NOT be used for a retried mutation. A random id makes a
  crash-replay create a second attachment.

### 6.3 Idempotency semantics

1. Replaying the same `operation_id` with the same canonical payload MUST
   return the recorded outcome without a new side effect.
2. Reusing `operation_id` with a different payload MUST fail closed with
   `IDEMPOTENCY_CONFLICT` → CHV `CONFLICT`. Request fields not included in the
   canonical payload MUST be identical across retries of one logical
   operation. If one changes (for example the VMM reconfigures `vmm_disk_id`
   after a crash), that is a new operation with a new control-plane
   `operation_id`, not a retry; the agent MUST NOT reuse the old id.
3. The agent MUST persist enough state to reconstruct the same
   `operation_id` after a restart. Deriving from desired state (not from a
   transient counter) is what makes this possible.
4. A derived id MUST be recomputed from the same durable inputs on replay. If
   an input legitimately changed (new desired generation), the operation is a
   new operation and gets a new id.

## 7. Generations and conflicts

1. The backend's volume and attachment generations are authoritative for
   storage mutations.
2. CHV MUST record the generation returned by the last successful mutation
   and MUST send it as the expected generation on the next mutation.
3. A mismatch is `STALE_GENERATION`, mapped to CHV `STALE_GENERATION`. It is
   **not** retried automatically; the control plane MUST re-inspect and
   re-issue intent from fresh state.
4. CHV's desired-state generation and the backend's storage generation are
   distinct values. They MUST NOT be compared to each other or used
   interchangeably.
5. `OPERATION_IN_DOUBT` (outcome unknown after a backend or process failure)
   MUST be surfaced as a non-retryable conflict requiring inspection. It MUST
   NOT be mapped to `BackendUnavailable` (which retries) or to success.
6. A backend MUST NOT advance a generation on a refused operation.

## 8. Attachment state and observability truthfulness

Volvisor's corrected attachment-state design ([o3kio/volvisor#34](https://github.com/o3kio/volvisor/issues/34))
separates three honest facts per attachment instance:

- `prepared` — the backend prepared a host-scoped handle (provider-recorded);
- `advertised` — a consumer attested that it installed the frontend in a VMM
  (`vmm_configured`) or observed it guest-side;
- `active` — a consumer attested a positive guest-side observation
  (`guest_confirmed`).

The states are strictly ordered by rank
(`prepared < advertised < active`); `state_revision` advances monotonically
with each applied report and MUST NOT be used to compare separate attachment
instances. `attachment_generation` is the detach fence and is **never**
advanced by a report. An equal or lower report is an
idempotent no-op, and the backend never downgrades state. The inspect surface
carries the full per-attachment projection (`attachments[]` with state,
revision, evidence, reporter and the frontend). The capability token is
`attachment_state_report` (not the earlier `attachment_phase_report` name).

Implementation status: the design is merged in Volvisor `main` (`a6d1508`,
PR [o3kio/volvisor#35](https://github.com/o3kio/volvisor/pull/35)), but no
release, tag, or consumer pin carries it yet. This contract does **not**
assume a released upstream surface.
Until the CHV pin's Volvisor build advertises `attachment_state_report` and its
conformance evidence is reviewed:

1. CHV MUST record the attachment as `state = prepared`, `observed = false`.
2. CHV MUST NOT report `advertised` or `active` for a Volvisor-owned
   attachment.
3. CHV MAY corroborate the returned `host_device_path` with a host-side
   existence check and record the result through `attachment_observed`, leaving
   the evidence field unset. That is evidence
   of a path, not of a live VMM attachment, and MUST NOT be labelled `active`.
4. A UI or API MUST render `prepared` distinctly from `active`.
5. Health and evidence MUST default to `unknown` unless the backend reports a
   proven value. `unknown` MUST NOT be rendered as healthy.
6. Once the pin advertises `attachment_state_report` and the capability is
   re-reviewed and re-pinned (transition plan §10.1.1; §13 below), CHV MAY
   report `advertised` from a
   truthful `vmm_configured` attestation — after CHV has actually installed the
   returned frontend into the VMM. CHV MUST NOT report `active` in v1: the
   default CHV install has no guest agent/confirmation path
   ([ADR-026](../adr/026-optional-monitor-agent-and-guest-identity.md)), and a
   host-side configuration or path check is not a guest confirmation. `active`
   becomes honest only with a separately designed, pinned guest-confirmation
   path.
7. CHV MUST surface the backend's `state_revision` and never derive its own
   ordering from wall-clock timestamps.

This posture is deliberate: an honest `prepared` (and, later, a
`vmm_configured`-backed `advertised`) is correct; a fabricated `active`
violates ADR-028 and Volvisor's own evidence rule.

## 9. Errors

CHV maps backend errors by their machine-readable code, not by HTTP status.

| Backend condition | CHV error | Retryable |
|---|---|---|
| `UNSUPPORTED_CLASS_OR_POLICY`, `MOVE_UNSUPPORTED_SCOPE`, `VMM_HANDOFF_UNSUPPORTED`, `MIGRATION_UNSUPPORTED_LOCAL_STORAGE` | `Unimplemented` | No |
| `INVALID_REQUEST` | `InvalidArgument` | No |
| `NOT_FOUND` | `NotFound` | No |
| `STALE_GENERATION`, `STALE_EPOCH` | `StaleGeneration` | No (re-inspect) |
| `IDEMPOTENCY_CONFLICT`, `INVALID_STATE`, `WRITER_ALREADY_ACTIVE`, `LEASE_HELD` | `Conflict` | No |
| `FORBIDDEN` | `AccessDenied` | No |
| `NO_SAFE_CAPACITY`, `THIN_METADATA_EXHAUSTED` | `QuotaExceeded` | No |
| `FOREIGN_DEVICE_STATE`, `UNSAFE_DATA_LOSS` | `Conflict` | No |
| `OPERATION_IN_DOUBT` | `Conflict` (in-doubt) | No until inspected |
| `INTERNAL`, `CEPH_CLUSTER_UNHEALTHY`, `REPLICA_NOT_DURABLE`, `UNKNOWN_FENCING_AUTHORITY` | `BackendUnavailable` | Yes, bounded |
| Transport timeout / connection refused | `BackendUnavailable` | Yes, bounded |
| `401` / `403` from Volvisor | `AccessDenied` + loud log | No |

Rules:

1. An error MUST NOT be converted to success, and an unknown error MUST
   become `BackendUnavailable` or `Internal`, never `Ok`.
2. `401`/`403` indicates a misconfigured or rotated token. It MUST be logged
   without the token and MUST NOT be retried in a tight loop.
3. The backend's `message` MAY be included in logs. It MUST be treated as
   untrusted text (no format-string interpolation, no log injection).

## 10. Refusal matrix (v1)

| Operation | `legacy-stord` (existing classes) | `legacy-stord` (`nfs`, ADR-031) | `volvisor` (`native-local`) |
|---|---|---|---|
| ensure / open | yes (existing) | yes (raw for migratable) | yes |
| attach / detach | yes (existing) | yes (lease epoch) | yes |
| close | yes | yes | yes |
| grow | yes (existing) | yes (grow-only) | yes (grow-only) |
| destroy | yes (existing) | yes (detached, lease released) | yes (detached only) |
| snapshot | yes (existing) | **not advertised** — E11 stord RPC (D-CL9) | **refused** (`UNIMPLEMENTED`) |
| clone | yes (existing) | **not advertised** — E11 stord RPC (D-CL9) | **refused** |
| restore | yes (existing) | **not advertised** — E11 stord RPC (D-CL9) | **refused** |
| shrink | not specified by this contract (legacy behaviour unchanged) | **refused** | **refused** |
| live cross-host migration | stord pre-copy (existing, single backend) | yes — shared-storage memory-only (ADR-033) | **refused**; the Volvisor mobility surface is not enabled for LVM (404), and CHV refuses before calling it |
| same-host backing move | absent | **refused** (not in v1) | **refused** (capability not enabled in v1) |
| offline copy | not applicable | yes (E08, offline) | **refused** (not enabled in v1) |
| disk seeding (`seed_from`) | yes (existing) | yes (file copy; seed must be on the export for migratable VMs) | **refused** in v1 (no Volvisor field; see §12) |

Refusals MUST be terminal. They MUST NOT be journaled as retryable
operations, and they MUST NOT be re-attempted by a reaper.

A sessionless (detached) `snapshot`/`restore`/`delete-snapshot` on a class
whose backend does not serve the detached local carrier is the typed
`SNAPSHOT_UNSUPPORTED_BACKEND` refusal naming the backend, not a missing
internal session; §12.6 defines the attachment rules.

## 11. Volvisor binding (Volume API v2)

### 11.1 Placement and transport

- `volvisord` runs on the storage node and binds **loopback**.
- Only `chv-agent` talks to it. The control plane, BFF, UI, and `chvctl` MUST
  NOT call it.
- Transport is HTTP/JSON. The agent MUST use a bounded connect timeout, a
  bounded request timeout, and MUST NOT follow redirects.
- Every mutating request and the whole `/v2/admin` surface require the admin
  bearer token. The token MUST be read from a file at startup, mode `0400`,
  owned by the agent user, never logged, never placed in a URL or error
  message.
- **Residual risk (reference revision):** Volvisor's read routes — including
  `GET /v2/volumes/{id}` — are unauthenticated to any local process and expose
  volume ids, sizes, and `host_device_path`. v1 accepts this only for the
  single-tenant lab/qualification posture, where the local process set is
  operator-trusted. Production multi-tenant enablement or a non-loopback bind
  REQUIRES read authentication upstream and a conscious re-pin (P4 gate).

### 11.2 Endpoints used

| Operation | Request |
|---|---|
| capabilities | `GET /v2/capabilities` |
| ensure (inspect) | `GET /v2/volumes/{volume_id}` |
| ensure (create) | `POST /v2/volumes` |
| attach | `POST /v2/volumes/{volume_id}/attach` |
| detach | `POST /v2/volumes/{volume_id}/detach` |
| close (only when an attachment record exists) | `POST /v2/volumes/{volume_id}/detach` with the truthful `vm_stopped` proof; otherwise agent-local no-op |
| report attachment state (optional, capability-gated) | `POST /v2/volumes/{volume_id}/attachment-state` |
| grow | `POST /v2/volumes/{volume_id}/grow` |
| destroy | `DELETE /v2/volumes/{volume_id}` |
| health | `GET /healthz` |

CHV v1 MUST NOT call the admin device surface, the nearline adopt surface, or
the mobility routes. They are outside this contract.

### 11.3 Request fields

All mutating requests carry `"api_version": "volvisor.volume.v2"` and an
`operation_id`. GETs carry no body; compatibility for them is established by
the `/v2` route set (§11.5).

Create (`ensure` on `404`):

| Field | Source |
|---|---|
| `project_id` | VM tenant (`StorageAttachmentRef.project_id`, to be added — transition plan §5.7) — required |
| `volume_id` | CHV volume id |
| `class` | `native-local` |
| `size_bytes` | requested size; MUST be a multiple of 512 and of the fixed 4096-byte logical block size |
| `logical_block_size` | `4096` (fixed for v1; there is no volume-definition field yet) |
| `provisioning` | definition value, else omit (provider default) |

Attach:

| Field | Source |
|---|---|
| `vm_id` | CHV VM id |
| `host_id` | node id |
| `attachment_id` | CHV attachment id |
| `expected_volume_generation` | last inspected generation |
| `access_mode` | `single_writer`; `read_only` only when the definition says so |
| `requested_frontend` | `virtio-blk` |
| `vmm_disk_id` | the CHV disk id when the VMM configured one |

Detach:

| Field | Source |
|---|---|
| `attachment_id` | the attachment being released (required in the JSON body; the path carries only `volume_id`) |
| `expected_attachment_generation` | attach response / last inspect |
| `vm_stopped_or_io_drained_proof` | `vm_stopped` when the VM is stopped; `io_drained` only after CHV's own drain check |

Close uses the same request shape when an attachment record exists, always with
`vm_stopped` (a create unwind only runs before the VM starts). With no record,
close makes no backend call.

Grow:

| Field | Source |
|---|---|
| `new_size_bytes` | requested size |
| `expected_generation` | last inspected volume generation |

Report attachment state (only when the pin advertises `attachment_state_report`):

| Field | Source |
|---|---|
| `attachment_id` | the attachment being reported (required in the JSON body) |
| `expected_attachment_generation` | attach response / last inspect (the detach fence) |
| `state` | `advertised` only in v1 (CHV configured the frontend); `active` refused without guest confirmation |
| `evidence` | `vmm_configured` for an `advertised` report |
| `reporter` | CHV agent identity, as an untrusted label (at most 1024 bytes, no control characters) |
| `detail` | optional bounded diagnostic |

Destroy:

| Field | Source |
|---|---|
| `expected_generation` | last inspected volume generation |
| `data_erasure_policy` | operator policy; no implicit default |

### 11.4 Response consumption

- Attach returns `frontend` and `state`. For `native-local` v1, `frontend` is
  `{"virtio_blk":{"host_device_path":"..."}}`.
- CHV passes `host_device_path` to Cloud Hypervisor as the disk path, and
  records `attachment_id`, `attachment_generation`, and
  `volume_generation`. It mints a fresh `attachment_id` per attach and never
  reuses one after detach; a `consumed id` refusal is
  `IDEMPOTENCY_CONFLICT`, not a retryable transient.
- A `prepared` state is recorded as §8 requires. When the pin advertises
  `attachment_state_report`, CHV records `state_revision` and `evidence` from
  inspect/report verbatim; `attachment_generation` is never treated as an
  evidence counter.
- Grow returns `backing_resized`, `guest_notification_status`, and
  `effective_size_bytes`, but no generation. The agent MUST re-inspect to
  record the new volume generation before the next mutation.
- Detach returns an inspect snapshot (`InspectVolumeResponse`); the agent
  records its `generation` and the remaining `attachment_ids`. A post-detach
  report is `NOT_FOUND` for a new operation; a replay of a recorded report
  returns the recorded outcome.
- `evidence_status` and `health` are recorded verbatim; `unknown` stays
  unknown.

### 11.5 Startup readiness

The agent MUST, before advertising the `native-local` class:

1. reach `/healthz`;
2. fetch `/v2/capabilities`;
3. verify API compatibility from the `/v2` route set and the capability
   vocabulary; the capabilities payload carries no `api_version`, and the
   `volvisor.volume.v2` envelope exists only on mutations, so the handshake
   cannot see it. The runtime backstop is mandatory: any `INVALID_REQUEST`
   returned for a mutation whose payload already passed agent-side validation
   MUST be treated as an envelope/API-version rejection and disable the
   owner/class (fail closed, no stord fallback), rather than be retried per
   operation;
4. verify the provider is `lvm`; `fake` is refused outside dev/test builds;
5. verify the required capability tokens are present.

Failure keeps the class disabled and the volume owner unusable. It MUST NOT
fall back to stord for Volvisor-owned volumes.

## 12. Legacy `chv-stord` binding

1. The legacy binding keeps its existing semantics exactly. This contract
   adds no new stord features.
2. `seed_from`, snapshot, clone, restore, and disk migration remain available
   **only** for `legacy-stord` volumes through the existing stord paths. The
   `nfs` class does not gain them through this contract: E11 adds separate
   shared-storage snapshot/clone/restore RPCs and the snapshot lease.
3. The legacy path MUST route through the same backend interface so that both
   the Core runtime and the legacy reconcile path share one dispatch point.
   Behaviour MUST be equivalent to the current stord calls, including error
   codes and idempotency expectations.
4. The legacy class normalisation (`""` → `local`, `local-file`/`localdisk` →
   `local`) stays scoped to the legacy backend.
5. No new code may read `stord_config_path` to decide an owner.
6. A `legacy-stord` snapshot-family verb (`snapshot`, `clone`, `restore`,
   `delete-snapshot`) does not require a live session for a volume whose
   selected backend serves the detached local carrier. The detached handle is
   derived only from the volume's existing canonical carrier
   (`{volume_id}.img` under the stord runtime dir), after the same
   path-allowlist, regular-file, and symlink gates as `open`; nothing is
   guessed and no new path traversal is introduced. `delete-snapshot` removes
   only the snapshot artifact — never the carrier. An attached or stopped-VM
   volume keeps using its recorded session handle.
   - A class whose backend does not serve a detached local carrier is refused
     with `SNAPSHOT_UNSUPPORTED_BACKEND` naming the backend that declined —
     never `NOT_FOUND` for an internal session that can never exist on a
     standalone volume.
   - A carrier-serving backend can cover several classes (the local file
     backend serves `local` and `nfs`). When its in-memory class registry
     still holds a non-`local` class for the volume, the verb is refused with
     the same typed code naming that class, and no runtime-dir file is used;
     one class's volume is never treated as another's carrier.
   - When the backend serves the carrier and the class is `local` (including
     the legacy `local-file`/`localdisk` aliases) or unknown (for example the
     registry is empty after a stord restart), an absent or non-regular
     carrier is a real `NOT_FOUND` naming the volume's artifact, not the
     session. Attach the volume to a (stopped) VM when the class needs a
     session.

## 13. Conformance

A backend implementation conforms only if it passes:

1. **Ownership:** cross-backend open/attach/detach refusals in both
   directions.
2. **Idempotency:** replay after a simulated crash at each boundary returns
   the recorded outcome and creates no second attachment.
3. **Conflict:** same `operation_id` with a different payload is
   `IDEMPOTENCY_CONFLICT`; stale generations are `STALE_GENERATION`.
4. **Capability refusal:** every unsupported operation is `UNIMPLEMENTED`
   before a backend call.
5. **Identifier conformance:** non-conforming ids are rejected, not rewritten.
6. **Phase honesty:** a `prepared` attachment is never reported as `active`.
7. **Error mapping:** every backend code in §9 maps to the stated CHV error
   and retry classification.
8. **Token hygiene:** the admin token never appears in logs, errors, metrics,
   or process arguments.
9. **Legacy regression:** the full existing stord suite is unchanged with the
   interface in place.
10. **Contract drift:** the Volvisor schema test fails when the pinned
    revision's request/response fields change.

Volvisor-specific conformance MUST run against the exact pinned revision. A
passing run against a different revision is not evidence.

## 14. Rollback

1. Ownership is per volume and immutable while attached. Rolling back a
   deployment means stopping new Volvisor creates, not rewriting owner rows.
2. A Volvisor-owned volume remains Volvisor-owned forever in v1. There is no
   in-place conversion to stord.
3. Stopping `volvisord` makes Volvisor-owned volumes unavailable. That is an
   honest failure; it MUST NOT be papered over by opening the volume with
   stord.
4. The agent MUST refuse to open, attach, or reconcile a volume whose owner
   cannot be served by an enabled backend on the node (fail the operation, not
   startup: unattached volumes are a control-plane concern and are not visible
   to the agent at boot). The control plane MUST refuse to schedule such
   volumes. The operator resolves this by enabling the backend, and there is
   no silent per-owner bypass.

## 15. Non-goals

- Cross-host migration of `native-local`.
- Snapshot/clone/restore for Volvisor-owned volumes.
- `ceph-rbd` or `nearline-replicated` in v1.
- Automatic adoption of stord volumes.
- Exposing Volvisor's API to any component other than `chv-agent`.
- Treating Volvisor capability presence as a production-support claim.
