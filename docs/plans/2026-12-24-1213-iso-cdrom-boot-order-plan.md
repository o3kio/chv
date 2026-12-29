# Issue #1213 plan: stopped-VM ISO media and boot-order editing

**Status:** maintainer decisions recorded 2026-12-27; Wave 8 Lane L7
implemented 2026-12-28 with deep-review hardening; split-enablement/closure
decision recorded 2026-12-29 in
[`2026-12-29-wave9-maintainer-decisions.md`](2026-12-29-wave9-maintainer-decisions.md)
§3.2. Capability tokens remain default-off/unadvertised; non-root DAC
unreadable-media refusal, UI/browser qualification, and firmware boot-order
behavioral proof remain qualification gaps, and `#1213` remains open.
**Issue:** #1213 (ISO/CD-ROM attach/detach and boot-order editing; cloud-init
editing is context from the same day-2 gap).

**Baseline:** `origin/main` at `d9e2f1cf` (Wave 8 lane worktree).
Core migrations end at `0019_inject_nmi_operation.sql`; CP migrations end at
`0115_vm_snapshot_lifecycle.sql`. Core operation journal and attachment `CHECK`
constraints are SQL-enforced; CP `operations.operation_type` is
application-validated, but CP VM desired state has no media or boot-order
carrier today.

**Recorded maintainer decisions (2026-12-27, governing this slice):**

1. Media source is a node-local path under the node-configured media-root
   allowlist; admins register/approve media and owner-level operators may
   attach approved media.
2. API/UI naming is “ISO media (read-only disk)”; no ATAPI/CD-ROM/eject claim.
   `read_only` is always true and `read_only=false` is rejected.
3. Routes are `POST /v1/vms/iso-media/attach`,
   `POST /v1/vms/iso-media/detach`, `POST /v1/vms/boot-order`; CLI is
   `chvctl vm iso attach/detach` and `chvctl vm boot-order ...`.
4. Boot order is restricted to storage/media attachment ids (no network/PXE);
   non-empty boot order is rejected for direct-kernel boot.
5. Capability tokens `iso-media-attach` and `boot-order-ordering` stay
   default-false and unadvertised; absent tokens refuse typed before side
   effects.
6. Create-time parity and cloud-init editing are deferred follow-ups.
7. Migration slots Core `0020` and CP `0116` are reserved after confirming one
   migration per store suffices.

**Design authority:**
[`ADR-053`](../specs/adr/053-online-volume-and-network-attachment.md),
[`ADR-022`](../specs/adr/022-dual-vm-boot-model.md),
[`chv-vm-boot-contract-v1`](../specs/contracts/chv-vm-boot-contract-v1.md),
[`cloud-hypervisor-reference.md`](../specs/ops/cloud-hypervisor-reference.md),
[`2026-12-24-day2-phase-d-migration-rehome-plan.md`](2026-12-24-day2-phase-d-migration-rehome-plan.md),
and [`CONTRIBUTING.md`](../../CONTRIBUTING.md) high-risk rules.

This document is a plan only. It changes no product code, migration, release
asset, qualification claim, or legacy authority behavior.

## 1. Scope, truthful semantics, and non-claims

### 1.1 In scope

A stopped-only, Core-managed slice for existing VMs:

1. **ISO media attach/detach** as a separate, read-only raw media attachment
   (`attachment_id`, node-local `source_path`) added to the VM's next-boot
   configuration.
2. **Boot-order editing** as a validated ordered list of existing device
   attachment ids, persisted as desired next-boot configuration and applied
   only as a qualification-gated device ordering hint for firmware-boot VMs.

### 1.2 Explicit non-claims and out of scope

- **No live/online media or boot-order operation.** Attach, detach, and
  boot-order edits require a durably stopped VM (desired `Stopped`/`Created`
  and observed stopped). Running, paused, transitioning, failed, and unknown
  states fail closed before journaling. No stop/restart/recreate side effect,
  no hotplug, no legacy `AddDisk`/`RemoveDevice`, and no silent fallback to a
  different path.
- **No ATAPI/removable CD-ROM claim.** Pinned Cloud Hypervisor v53 has no
  documented CD-ROM device type. The ISO is attached as an ordinary read-only
  raw virtio block disk (`readonly=true`, raw image type), the same mechanism
  already used for the cloud-init seed ISO. UI/API wording must say “ISO media
  (read-only disk)” or equivalent; “CD-ROM” is only a user-facing shorthand,
  not a device or eject capability claim.
- **No guest boot-order guarantee.** Cloud Hypervisor v53 exposes no boot-order
  field. A boot-order edit can only order devices in the generated payload
  and persisted `vm-config.json`; firmware/guest boot selection is not proven
  by acceptance or config convergence. Execution stays behind a default-off,
  unadvertised node capability token until qualification evidence exists.
- **No guest ejection/removal signal and no file deletion.** Detach removes the
  media from next-boot configuration only; it never unlinks or modifies the
  host ISO file and does not signal a running guest.
- **No live device presence claim.** While stopped, successful attach/detach
  means desired next-boot configuration converged, not that a guest saw a
  device. Observed device truth remains separate.
- **No cloud-init edit in this slice.** Cloud-init userdata is currently
  create-time only and the seed ISO has network-rebuild behavior. Editing it
  safely needs its own stopped-only command, seed rebuild/rollback, and
  desired-state semantics; record it as follow-up rather than smuggling it
  through this plan.
- **No legacy authority change.** Core-managed operations never fall back to
  legacy handlers; missing/NULL/`core-native`/unknown authority fails closed.
- **No create-time ISO/boot-order surface in the minimal slice** unless a
  maintainer explicitly expands it (see §11). VMs can be created normally and
  edited while stopped.

## 2. Current state and gap

- `VmDefinition` (`crates/cellhv-core-types/src/lib.rs`) carries `boot`,
  `storage`, `networks`, cloud-init userdata, tuning, and vsock; `BootSpec`
  has only `kernel`, `firmware`, and legacy `initial_disk`. There is no media
  attachment model or boot-order field.
- Core `UpdateVm` (`crates/cellhv-core-operations/src/lib.rs`) deliberately
  rejects changes to boot, storage, networks, cloud-init, tuning, and vsock;
  only compute and operator metadata may change. Metadata updates dispatch
  through `ApplyVmDesiredState`/`UpdateVmEffect::MetadataOnly`.
- Core `attachments.kind` allows only `network`/`storage`; Core
  `operations.kind` has a fixed `CHECK` list. Adding a media kind or new
  operation kinds requires a new Core migration.
- CP `vm_desired_state` has `boot_mode`, `image_ref`, `cloud_init_userdata`,
  and compute fields, but no media rows or boot-order storage. CP's agent VM
  spec has disks/NICs only. CP `operations.operation_type` has no SQL `CHECK`,
  but CP durability for this feature needs a migration.
- Runtime `chv-agent-runtime-ch` already builds read-only raw disks in
  `vm.create`, persists `vm-config.json` for next boot, and has safe
  stopped/next-boot attach/detach seams for volumes and NICs. It has no ISO
  media or boot-order handling.
- BFF `handlers/vms.rs` has auth/owner/audit/idempotency patterns
  (`update_vm_metadata`, `mutate_vm`) and `/v1/vms/nics/*` routes; UI
  `VmDisksSection.svelte` has disk dialogs; CLI has `vm disk` commands.
- Legacy `AddDiskRequest`/`RemoveDeviceRequest` remain unreachable/unimplemented
  on core-managed nodes and are not a design basis.

## 3. Bounded model and schema additions

### 3.1 Core model

Add additive, serde-compatible fields so pre-existing definitions and journal
entries parse and serialize byte-identically when absent/empty:

- `IsoMediaAttachmentRef` (or a clearly named media ref):
  - `attachment_id: String` — safe id, unique per VM across storage, network,
    and media attachments.
  - `source_path: String` — node-local absolute path; never a URL or relative
    path. `read_only` is not caller-settable; the type is read-only by
    definition (API rejects a `read_only=false` input; executor always emits
    `readonly=true` and `image_type=raw`).
  - Validation rejects control characters/NUL, empty/pathological paths, and
    unsafe ids.
- `VmDefinition` gains `media: Vec<IsoMediaAttachmentRef>` (default empty,
  omitted when empty). `VmDefinition::validate()` checks:
  - unique `attachment_id` across storage, networks, and media;
  - media path syntax/format constraints;
  - boot-order references after all attachments validate.
- `BootSpec` (or a dedicated `boot_order` field on `VmDefinition`) gains an
  additive ordered list of `attachment_id`s (default empty, omitted when
  empty). `RawBootSpec`/`RawVmDefinition` mirror the default so older JSON
  still deserializes.
- Boot-order validation:
  - every entry is a safe id, unique, and references an existing attachment
    in the same definition (storage or media only per the recorded decision in
    §11; network/PXE ids are not eligible);
  - non-empty boot order is refused for direct-kernel boot (`kernel` direct
    boot has no device selection), or explicitly documented as inapplicable;
  - detaching a media/device still referenced by boot order is refused until
    boot order is updated first (no dangling references);
  - an empty list clears the hint/uses runtime default.
- New Core operation kinds and commands:
  - `AttachIsoMedia`, `DetachIsoMedia`, `UpdateBootOrder` (or one clearly
    reviewed equivalent command family) with explicit expected VM version,
    idempotency/canonical-request binding, and VM-subject journaling.
  - `UpdateVm` remains compute/metadata-only; do not weaken its immutable-field
    rejection. New operations are the only path for media/boot changes.
  - Add media sync to the Core `attachments` projection (`kind='media'`),
    preserving storage/network behavior and row-order migration guarantees.

### 3.2 Proto additions

Additive proto only; regenerate via workspace `cargo build` and never
hand-edit `gen/rust`:

- Lifecycle service requests/responses for the stopped operations (mirroring
  the B1 `AttachNetwork`/`DetachNetwork` shape): e.g.
  `AttachIsoMediaRequest`, `DetachIsoMediaRequest`, `UpdateBootOrderRequest`
  carrying `RequestMeta`, `node_id`, `vm_id`, safe attachment id/path or
  ordered ids, and expected/generation fencing. Old peers fail closed rather
  than treating a missing/unknown operation as success.
- Additive fields in VM desired-state/agent spec payloads for media attachments
  and boot order, omitted when empty so existing payload bytes stay unchanged.
- Reuse the generic `node_feature_capabilities` table from CP `0107` and
  `ServiceVersions.feature_capabilities`. Proposed default-false,
  unadvertised tokens: `iso-media-attach` and `boot-order-ordering` (or a
  single reviewed token); no agent advertises them until the qualification
  evidence in §8 exists.

### 3.3 CP desired-state schema

CP needs durable operator intent for media attachments and boot order:

- Additive CP table for per-VM ISO media desired state (vm_id, attachment_id,
  source_path, desired/observed status or attachment state, timestamps,
  uniqueness on `(vm_id, attachment_id)` and safe-id constraints), or an
  equivalently bounded additive representation; no changes to existing pinned
  migrations.
- Additive `vm_desired_state` boot-order carrier (e.g. `boot_order_json TEXT`
  validated as a JSON array of safe ids) or a bounded companion table.
- CP operations use new `operation_type` strings (application-validated) with
  replay/idempotency/placement/audit behavior matching existing lifecycle
  operations.

### 3.4 Migration reservations and sequencing

Existing pinned migrations must not be edited. New migrations must be pinned in
`tests/fixtures/immutable-migrations.sha256` and Core migrations registered in
`crates/cellhv-core-store/src/lib.rs`.

Current reservations (Day-2 Phase D plan), confirmed at baseline
`d9e2f1cf`:

| Track | Core | CP |
|---|---|---|
| P7-5 | **Merged outcome:** `0018_migration_destination_staging.sql` | **Merged outcome:** `0108_core_managed_migration_orchestration.sql` |
| P7-6 | **Merged outcome:** none (`0019` was later used by `inject_nmi_vm`) | **Merged outcome:** `0109_node_rehome_plans.sql` |
| #1213 (L7) | **Reserved:** `0020_iso_media_boot_order_operations.sql` — operation-kind `CHECK` expansion (`attach_iso_media`, `detach_iso_media`, `update_boot_order`) plus `attachments.kind='media'` and `(vm_id, kind)`/media indexes, preserving all rows/children/indexes. | **Reserved:** `0116_vm_iso_media_boot_order.sql` — additive media desired-state table and `vm_desired_state.boot_order_json` carrier. |
| L8 (#1208) | Do not use `0020`; next free `0021` only if unavoidable after stopping. | Do not use `0116`; next free `0117` only if unavoidable after stopping. |

This slice uses exactly one Core migration (operation-kind `CHECK` expansion
plus `attachments.kind='media'` and indexes) and one CP migration (media
desired state + boot-order carrier); no existing pinned migration is edited.

## 4. Validation and safety rules

- **Ids:** `vm_id`, `attachment_id`, node id, and all boot-order entries use
  `chv_common::is_safe_id`/`validate_safe_id` conventions (bounded ASCII,
  no `.`/`..`/`:` path tricks). Attachment ids are never derived from paths.
- **ISO raw/read-only path:**
  - API accepts only an explicit absolute path; reject relative paths, NUL/
    control characters, empty components, `..` traversal, and URLs. Do not
    accept `read_only=false` or non-raw declared image types for ISO media.
  - The node runtime is the authoritative validator and revalidates under the
    VM lifecycle lock at execution time: canonicalize path; require a regular
    file (not directory/device/FIFO/socket); require it remain within an
    explicitly configured node media-root allowlist; refuse symlink escape;
    require readable access; verify ISO9660/UDF (or explicitly accepted hybrid)
    media signature; enforce bounded path length.
  - Emit only `readonly=true`, `image_type=raw` to the VMM; never open media
    for write and never fall back to qcow2 autodetection.
  - If a separate `image_type` field is accepted at an API boundary, only
    `raw` is valid and the stored/executed value is normalized; validation
    failures are typed and pre-side-effect.
- **Boot order:**
  - Non-empty lists must reference only existing attachment ids in the same
    VM definition; duplicates, unknown ids, unsafe ids, and direct-kernel boot
    with a non-empty order are rejected.
  - Detach of a referenced media/device is rejected until the order is edited.
  - Boot-order updates are permitted only for firmware boot; direct-kernel VMs
    reject the operation with a clear unsupported/invalid-argument response.
- **Stopped-only admission:** CP rejects before journaling unless authority is
  exact durable `core-managed`, VM is live/not tombstoned, desired power state
  is `Stopped`/`Created`, and observed runtime is stopped/created (no
  transitioning/failed/unknown). Execution rechecks under the VM lock so a
  start racing an edit fails closed with no VMM call on a running VM.
- **Capability gates:** while tokens are absent/unadvertised, admission
  refuses `FEATURE_UNAVAILABLE` before journaling. Absent, empty, malformed, or
  mismatched capability reports fail closed. No legacy fallback.

## 5. Execution semantics (stopped/next-boot only)

- **Attach ISO:** validate/record intent, then under the VM lock verify stopped,
  revalidate path/media, update the persisted runtime config (`vm-config.json`)
  with a read-only raw disk entry carrying the safe attachment id, and
  converge desired state. No VMM start/reboot/add-device call. Success is
  next-boot config convergence; observed attachment/device stays distinct.
- **Detach ISO:** verify stopped, remove the media entry from persisted
  configuration, drop its desired attachment, and never touch the host file.
  No guest eject signal. If the VM is running, refuse before side effect.
- **Boot order:** verify stopped and firmware boot, validate existing device
  references, persist the ordered intent and deterministic payload ordering.
  Only behind the qualified capability token; success is config convergence,
  never “guest booted from device X.” Apply ordering only to devices the
  runtime actually emits; do not invent boot behavior for devices the pinned
  VMM cannot order.
- **Failure/ambiguity:** pre-effect validation failures are typed and leave
  config untouched. Any ambiguous post-effect persistence result maps to
  inspect-required/ambiguous rather than claiming success; retries are
  idempotent by operation identity and expected generation.

## 6. Authorization, audit, API/BFF/CLI/UI surfaces

### 6.1 Authorization and audit

- BFF handlers follow `update_vm_metadata`/`mutate_vm`/NIC patterns:
  `require_operator_or_admin` plus `require_vm_owner`/admin policy as
  appropriate; bearer claims; `AuditTicket` with resource `vm` and `vm_id`;
  audit outbox/adopted audit on the CP operation; correlation/idempotency
  fingerprint over VM id, action, safe attachment id, normalized path/order,
  and expected generation.
- Use the recorded source-path privilege model (§11): admins register/approve
  media under the node-configured media-root allowlist, owner-level operators
  may attach approved media, and host paths are never arbitrary relative paths
  or URLs.
- No new unauthenticated or legacy route. Replays return the recorded outcome;
  changed payload with the same key is a conflict.

### 6.2 Minimal API/BFF

Additive BFF routes beside `/v1/vms/nics/*` and `/v1/vms/metadata`:

- `POST /v1/vms/iso-media/attach` — `{vm_id, attachment_id?, source_path,
  expected_generation}`; optional attachment id generated by CP/BFF as a safe
  id; returns accepted operation id, not an observed-device claim.
- `POST /v1/vms/iso-media/detach` — `{vm_id, attachment_id,
  expected_generation}`; returns accepted operation only.
- `POST /v1/vms/boot-order` — `{vm_id, ordered_attachment_ids,
  expected_generation}`; validates references and stopped/firmware/gate
  constraints.
- Extend VM detail projection with `media_attachments`, `boot_order`, and
  capability/gate state; omit absent fields to preserve existing responses.

### 6.3 CLI

Minimal `chvctl` additions beside `vm disk`:

- `chvctl vm iso attach <vm> <source-path> [--attachment-id ...]`
- `chvctl vm iso detach <vm> <attachment-id>` (confirmation; states it removes
  next-boot media only and does not delete the file)
- `chvctl vm boot-order set <vm> <id,id,...>` and `... show`/clear if needed.

CLI output must say accepted/next-boot configuration only, mention the
stopped-VM requirement and firmware-dependent boot-order caveat, and echo the
operation id/outcome rather than claiming live device presence or boot success.

### 6.4 UI

Keep changes small and within component-size guidance:

- Add ISO media list/attach/detach controls in the hardware/disks area
  (`VmDisksSection.svelte` or a small sibling component) and a boot-order
  editor with an explicit “next boot, firmware-dependent” label.
- Disable controls with truthful explanation when VM is not stopped, node
  capability token is absent, or boot mode is direct-kernel; no online/live
  toggle, no CD-ROM/ATAPI/eject wording, no cloud-init editor.
- All mutations go through `mutateWithRefresh()` (never direct
  `refreshAll()`/`invalidatePattern()`), surface operation outcomes/errors, and
  refresh detail after adoption.

## 7. Tests and verification ladder

Start targeted and widen before PR:

- **Core types/store:** old definitions/journal entries parse/serialize
  unchanged; media and boot-order validation accepts/rejects safe ids,
  paths, duplicates, unknown references, detach-with-reference, direct-kernel
  rejection; Core `UpdateVm` still rejects boot/storage changes; new operation
  canonical requests/fingerprints replay idempotently; migration preservation
  tests cover row order, children/indexes, CHECK expansion, and pinned
  migration hash.
- **Core operations/executor/runtime:** stopped-only recheck under lock; running
  VM refuses with no VMM side effect; attach writes read-only raw disk to
  next-boot config only; detach removes it without deleting/unlinking file;
  path validation covers relative/traversal/NUL/control/symlink-escape/non-
  regular/non-ISO/missing/unreadable and allowed-root success; boot-order
  payload ordering only with gate/firmware/valid refs; ambiguous persistence
  becomes inspect-required; no legacy `AddDisk`/`RemoveDevice` calls.
- **CP/BFF/CLI/UI:** admission rejects non-stopped desired/observed states,
  legacy/missing authority, absent/malformed capability, stale generation,
  missing/duplicate/unknown attachments, and direct-kernel boot order before
  journaling; audit ticket/idempotency/owner/operator authorization tests;
  BFF and CLI contract tests; UI test/build and mutation-store compliance.
- **Full gates:** affected package checks/tests first, then workspace
  nextest/clippy/build, doctests, proto regeneration check, frontend build, and
  migration immutability test. High-risk disclosure and linked evidence are
  required in the implementation PR.

## 8. Qualification and evidence needs

The 2026-12-29 recorded decision splits enablement by capability; both tokens
stay default-off/unadvertised until their own evidence passes:

- **`iso-media-attach`:** before advertisement, prove non-root DAC unreadable
  media refusal (mode `000`/wrong ownership under the real non-root service
  user, or an explicitly documented environment blocker) and run real
  UI/browser qualification for the capability-gated controls with truthful
  naming and absent-token refusal. Also keep the pinned-stack lab evidence:
  attach a known ISO under the allowed media root, start from stopped, prove
  the guest sees a **read-only raw block device** (not ATAPI/removable), read
  media content, stop, detach, restart, and prove the device is absent; prove
  no host-file deletion and no live-change claim.
- **`boot-order-ordering`:** before advertisement, prove firmware boot-order
  behavioral fidelity on the pinned Cloud Hypervisor v53 + supported
  edk2/QEMU/firmware stack (and document device types it does not order). If
  the firmware does not predictably honor the changed hint, keep
  `boot-order-ordering` unadvertised and treat the edit as unsupported/no-op
  rather than shipping a false claim.
- Record negative evidence: running VM refusal, path/symlink escape refusal,
  non-raw/non-ISO file refusal, missing capability refusal, direct-kernel boot
  refusal, and detach-referenced-by-order refusal.
- Close `#1213` only after the evidence is recorded, any unqualified
  sub-capability is explicitly held unadvertised/unsupported, and the deferred
  create-time parity/cloud-init items are tracked in separate follow-up issues.
- No 3/5-node, HA, live migration, or online qualification claim is made by
  this slice. Do not enable tokens or close `#1213` inside the evidence branch.

## 9. Risks and rollback

- **Host-file exposure:** ISO paths can read host files. Mitigate with
  node-configured media-root allowlist, regular-file/ownership/permission
  checks, canonicalization/symlink refusal, raw read-only open, and admin/
  operator authz review. Never accept arbitrary relative paths or URLs.
- **TOCTOU/path swap:** revalidate under the VM lifecycle lock immediately
  before persisting/starting; ambiguous changes fail closed.
- **Guest expectation mismatch:** users may expect hotplug/eject/ATAPI/boot
  selection. Mitigate with truthful API/UI/CLI naming, capability gates, and
  docs; no “live” or “booted from” claim.
- **Boot-order no-op:** if firmware ignores payload order, the feature would
  be misleading; capability stays unadvertised until lab evidence proves
  behavior.
- **Compatibility:** additive JSON fields default empty; old definitions must
  stay byte-compatible; proto changes additive and regenerated. New Core
  migration is roll-forward only (old binaries cannot read expanded schema);
  binary rollback requires restoring the pre-migration Core/CP database
  backup. Withdrawing capability advertisement disables admission without data
  loss; detach never deletes backing media.

## 10. Dependencies on P7-5/P7-6

- Do not add Core/CP migrations until P7-5 (Core `0018`, CP `0108`) and P7-6
  (CP `0109`, Core `0019` only if needed) outcomes are known and the Day-2
  Phase D reservation table is updated. Do not edit pinned `0017`/`0107` or
  reuse reserved slots without coordination.
- P7-5/P7-6 touch shared CP migration, lifecycle, orchestrator, and dispatch
  files. This implementation branch should start from `origin/main` after
  those merges (or be explicitly stacked and disclosed) to avoid conflicting
  migration slots and dispatch/operation-kind edits.
- If P7-5/P7-6 are delayed, only this docs-only plan can proceed; no product
  PR should claim a reserved slot or ship an unpinned migration.

## 11. Recorded decisions and remaining enablement/closure gates

The 2026-12-27 decisions 1–7 above resolved the implementation questions. The
2026-12-29 recorded decision
([`2026-12-29-wave9-maintainer-decisions.md`](2026-12-29-wave9-maintainer-decisions.md)
§3.2) resolves enablement and closure as split per capability:

1. **`iso-media-attach` gate:** advertise only after non-root DAC unreadable
   media refusal plus real UI/browser qualification pass.
2. **`boot-order-ordering` gate:** advertise only after firmware boot-order
   behavioral proof passes; if pinned firmware does not predictably honor the
   changed hint, keep the token unadvertised and treat the edit as
   unsupported/no-op rather than shipping a false claim.
3. **Tokens:** both remain default-off/unadvertised until their own evidence
   passes; no combined enablement.
4. **Naming/scope:** retain truthful “ISO media (read-only disk)” naming with
   no ATAPI/CD-ROM/eject or cloud-init-edit claim; create-time parity and
   cloud-init remain separate follow-ups.
5. **Closure:** `#1213` closes only after the evidence is recorded, any
   unqualified sub-capability is explicitly held unadvertised/unsupported, and
   the deferred create-time parity/cloud-init items are tracked in separate
   follow-up issues. It is not closed by the decision record.


## 12. Implementation and deep-review hardening (2026-12-28)

The L7 slice is implemented on the pinned migration slots Core `0020` and CP
`0116` (`iso-media-attach` and `boot-order-ordering` remain default-off and
unadvertised). Deep-review findings were closed with regression coverage:

- **Start/respawn revalidation:** start and dead-VMM respawn re-read and
  revalidate `vm-config.json` and `vm-media-state.json` under the VM lifecycle
  lock immediately before `/vm.create` or `/vm.boot`; canonical media-root,
  symlink-component, regular-file, ISO9660/UDF, attachment-id/order, and
  read-only raw disk mismatches fail closed.
- **Create-time sidecar ambiguity:** the materialized side-effect handle is
  retained before initial sidecar persistence, and any post-materialization
  sidecar write/readback failure maps to `Ambiguous`/inspect-required rather
  than terminal `Internal`.
- **ISO/UDF validation:** validation checks ISO9660 Primary Volume Descriptor
  fields at sector 16 (including the standard ECMA-119 one-byte `0x00` root
  directory file identifier, not a zero-length identifier) and a coherent UDF
  VRS/AVDP contract when present; the old offset-`524288` fallback was removed
  and fake-signature fixtures are rejected. Negative malformed-root tests and
  positive full-validator tests against generated ISO9660 and ISO+UDF hybrid
  images cover both synthetic and real-tool output.
- **Explicit online storage attachment identity:** CP and BFF boot-order
  eligibility and media attachment-id collision checks resolve the explicit
  online storage `attachment_id` from the durable attach operation correlation;
  legacy/offline attachments use `volume_id`, while malformed/dangling
  correlation pointers fail closed.
- **Sidecar lifecycle hygiene:** `delete_vm`, `delete_untracked_vm`, and
  orphan-artifact cleanup remove the media sidecar (confined/symlink-safe), and
  initial sidecar creation uses `symlink_metadata`, refuses stale/symlink/
  non-regular sidecars, and atomically writes and verifies the initial state.
- **Persisted boot-order validation:** persisted-state revalidation now checks
  duplicate/safe ids independently within `boot_order` and `base_disk_order`
  (allowing their expected overlap), requires every id in both lists to
  reference an emitted disk (unknown/missing ids fail closed), validates
  strict `boot_order` positions, and validates relative baseline positions
  only for disk ids not promoted by `boot_order`. Positive validation plus
  actual `start_vm`/respawn succeed after non-empty boot-order updates and
  create-time boot orders; tamper/wrong-order tests still fail closed.
- **Typed error mapping:** `ISO_MEDIA_STATE_INVALID` maps explicitly through
  the generic runtime error mapping to typed `IsoMediaInvalid`; persisted
  boot-order duplicate/unknown `InvalidArgument` maps to `InvalidRequest`
  rather than `BootOrderDirectKernelUnsupported`, only the exact
  `BOOT_ORDER_DIRECT_KERNEL_UNSUPPORTED` precondition maps to the direct-kernel
  code, detach storage-disk collision `Conflict` stays `Conflict`, and only
  the exact `ISO_MEDIA_DETACH_REFERENCED_BY_BOOT_ORDER` precondition maps to
  `IsoMediaDetachReferencedByBootOrder`.
- **Shared detach contract:** Core, CP, and BFF reject a fresh detach of a
  non-existent ISO media attachment typed-invalid before journaling/version
  advancement while preserving exact idempotency replay; detach never deletes
  the operator-owned host media file.
- **Ordinary storage mutation coordination:** ordinary storage disk add/update,
  hot remove, and runtime `DetachVolume` coordinate any existing media-state
  sidecar with the persisted config in one checked, rollback/readback-verified
  commit. Detached disk ids are removed from `base_disk_order`; newly added
  ids are appended; same-path disk-id replacement remaps both baseline and
  `boot_order`; malformed, stale, or symlinked sidecars fail closed instead of
  desynchronizing, and VMs without a sidecar never gain one from ordinary
  storage mutation. Detaching a storage attachment still referenced by
  `boot_order` is refused before mutation at Core operations admission, Core
  store detach acceptance, CP admission (resolving explicit online attachment
  ids from durable attach correlation with volume-id fallback), the runtime
  detach preflight, and the process adapter before `/api/v1/vm.remove-device`,
  using `STORAGE_DETACH_REFERENCED_BY_BOOT_ORDER` and the typed runtime
  `StorageDetachReferencedByBootOrder` failure.
- **Create-time baseline capture:** `create_vm` captures the emitted disk-id
  order before applying `definition.boot_order` and passes that explicit
  baseline to initial media-state sidecar persistence, so clearing the boot
  order later restores the original storage/media disk order rather than a
  boot-promoted order.
- **Regression coverage:** process tests cover sidecar-preserving ordinary disk
  add/update/remove, boot-referenced storage refusal, stale/malformed/symlink
  fail-closed behavior, legacy no-sidecar compatibility, and start/respawn
  after ordinary storage detach; runtime tests cover pre-promotion baseline
  restore, storage-detach refusal without side effects, and sidecar update plus
  start after ordinary storage detach; Core operations/store and CP tests cover
  refusal before journaling/version advancement and explicit online versus
  legacy attachment-id resolution.

Qualification evidence remains the earlier isolated nested-KVM run (371 PASS /
0 FAIL / 1 root-DAC warning) with clean teardown. That run predates both the
initial deep-review hardening and these ordinary-storage lifecycle/create
baseline fixes; it is historical evidence only and must be rerun on the fixed
branch before any capability enablement or qualification claim. Firmware
boot-order behavioral proof and root-DAC bypass remain documented gaps. No
capability enablement or qualification claim is added by these fixes.
