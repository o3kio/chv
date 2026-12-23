# Row 16 design writeup — Core-managed standalone volume resize

**Status:** Implemented for local raw `data` standalone volumes only
(growth-only), both detached and attached to a VM proven `Stopped` in durable
desired and observed power state (B3 step 1, #1203). Legacy-authority parity
row 16 remains **Open — local raw detached and offline-attached growth-only
qualification**; non-local classes (`lvm`, `ceph`, `iscsi`, `nfs`),
qcow2/unknown images, online/running/paused/transitioning/unobserved attached
volumes remain refused on core-managed nodes and legacy-only. No all-class,
online, or all-case retirement claim is made. `chvctl vm disk resize` remains
deferred to C1b. [ADR-053](../specs/adr/053-online-volume-and-network-attachment.md)
defines the proposed design-only online extension (explicit online intent,
matching active-session safety, storage-then-device ordering, capability token
`online-volume-resize` default false/unadvertised, and nested-KVM gates); it
implements nothing and changes no current qualification.

## Problem

Before this change, the BFF accepted `POST /v1/volumes/mutate` with
`action = "resize"` and the control plane journaled/dispatched `ResizeVolume`
without authority-mode handling. On a core-managed node the legacy agent
handler returned `unimplemented`, leaving an accepted-then-unimplemented path.
The legacy session-first resize also depended on an open stord session and
handle, so it was not a safe detached-volume primitive and did not have
operation-scoped crash/concurrency evidence. B3 step 1 extends the Core path
to offline attached local raw volumes without opening a session or hot-plugging
the running VM.

## Scope and qualification

The qualified Core path is deliberately narrow:

- standalone `volume_kind = "data"` volume;
- backend class `local` (absent/NULL is normalized to local);
- raw image only (`image_type` absent or `raw`);
- no NFS export linkage or NFS spec fields;
- either:
  - detached (no durable attachment and no live/ambiguous stord session); or
  - attached to exactly one VM whose durable attachment owner matches the
    explicit `attached_vm_id` and whose desired and observed power states are
    both `Stopped` (unobserved, `unknown`, created, running, paused, failed, or
    transitioning states fail closed);
- safe volume, owner, and attached-VM IDs;
- positive expected generation;
- positive bounded sizes within `MAX_VOLUME_BYTES`, with strict growth-only
  (`new_size_bytes > current capacity_bytes`).

Anything else is refused on core-managed nodes before journaling or side
effects and remains on the unchanged legacy path. A caller cannot lower a
class, supply provenance or attachment ownership, bypass growth checks, or
convert an attached resize into a detached Core operation. Online resize is
not implemented: step 1 never hot-plugs a disk or calls Cloud Hypervisor
`vm.resize-disk`; the guest sees the new capacity only at its next boot, and
growing the guest filesystem remains the operator's responsibility.

## Control plane and BFF

- **Fail-open authority resolution.** Both the BFF mutate route and the CP
  `ResizeVolume` dispatch resolve missing/NULL node authority fail-open as
  `legacy` (pre-#378 compatibility) and recognize explicit `legacy` or
  `core-managed` authority. Explicit unknown/`core-native` authority and a
  replay whose recorded authority differs from the node's current mode refuse
  before journaling or dispatch; pre-marker rows are implicitly legacy-accepted,
  dispatch on legacy/NULL nodes, and refuse on core-managed nodes.
- **Optional caller generation.** The BFF mutation trait and resize route carry
  `expected_generation: Option<u64>` (legacy callers may omit it; Core resize
  requires a positive value and rejects zero/non-integer/overflow). A Core
  request persists and revalidates `expected_generation`; fixed-key replay is
  checked before generation allocation.
- **Durable provenance and attachment evidence.** The BFF/CP derive owner,
  kind, class, capacity, attachment state/owner and attached-VM desired/observed
  power state, image/migratable facts, and desired-state generation from
  durable `volumes`/`volume_desired_state`/node/VM rows. Supplied additive proto
  facts are checked against durable rows and contradictions refuse. An attached
  Core resize must supply the durable attachment owner as `attached_vm_id`;
  the VM must exist and be strictly `Stopped` in both desired and observed
  state. Missing, unobserved, non-stopped, mismatched, supplied-without-
  attachment, or ambiguous-owner evidence refuses fail-closed with typed
  codes. Nothing is inferred from an ephemeral session or trusted from the
  caller.
- **Owner-guarded marker and capacity.** CP migration
  `0102_volume_resize_operation_identity.sql` adds `resize_operation_id` to
  `volume_desired_state`. `set_volume_resize` and PATCH guards prevent a stale
  or other-operation ack from clearing or overwriting a newer marker/capacity.
  Terminal completion is one `BEGIN IMMEDIATE` transaction: only the active
  operation owner may clear its marker, and success updates capacity
  monotonically; a failed Core resize releases only its owned marker without
  changing capacity. Legacy resize behavior and marker semantics are preserved.
  No new CP migration is added by B3 step 1.
- **Authoritative proto carrier.** Additive fields on control-plane
  `ResizeVolumeRequest` carry `expected_generation`, durable `backend_class`,
  `owner_id`, `volume_kind`, `current_size_bytes`, the normalized
  `volume_spec_json`, and for offline attached resize the durable
  `attached_vm_id`; `CoreOperationKind` keeps the `ResizeVolume` mapping.
  Generated Rust is produced by the workspace build, not hand-edited.
- **Dispatch and replay.** The journaled correlation/idempotency payload
  carries `;attached_vm_id=<safe_id>` only for attached resize; detached and
  legacy payloads remain byte-compatible. Replay compares journaled vs
  requested attached ownership, and dispatch revalidates durable ownership and
  strict stopped state before sending the owner to the node.

## Agent, Core journal, and runtime

- **Pre-journal validation.** The legacy adapter validates and translates the
  legacy RPC into `MutationCommand::ResizeVolume` only after checking safe
  IDs/owner/attached VM, local class, raw image, no NFS fields, `data` kind,
  bounded positive growth-only sizes, and positive generations. The additive
  `attached_vm_id` is absent/skipped for detached requests and parsed into
  `Option<VmId>` only when present. The handler submits to Core and waits for
  the terminal ack; `GetOperationStatus` maps `ResizeVolume` to a volume
  subject.
- **Core model and migration.** `OperationKind::ResizeVolume` is a
  volume-subject operation whose `source_generation` is the dispatch target and
  whose distinct `expected_generation` is the caller's pre-resize generation.
  Additive migration `0011_resize_volume_operation.sql` extends operation
  kind/subject constraints after Row 1's `0010`; it introduces no standalone
  Core volume table — the journaled operation is the Core authority record.
  For an attached resize, `lock_subjects()` includes
  `OperationSubject::Vm(attached_vm_id)` alongside the volume subject so
  execution cannot race `StartVm` (which uses the VM subject).
- **Core admission validation.** The Core store validates `attached_vm_id`
  against durable attachment evidence before journaling and transactionally
  inside accepted desired-state persistence: ambiguous multiple owners,
  mismatched/required missing VM IDs, missing VMs, unobserved state, and
  non-stopped observed state fail with typed `RESIZE_*` refusals
  (`RESIZE_ATTACHMENT_AMBIGUOUS`, `RESIZE_ATTACHED_VM_REQUIRED`,
  `RESIZE_ATTACHED_VM_MISMATCH`, `RESIZE_VM_NOT_FOUND`,
  `RESIZE_VM_NOT_STOPPED`, `RESIZE_VM_STATE_UNOBSERVED`). Idempotency replay
  resolves before validation so detached canonical requests/fingerprints stay
  byte-compatible.
- **Defense in depth at execution.** The Core runtime re-validates the command
  subject against the operation volume, provenance, class, raw option, sizes,
  growth-only bound, generation oracles, and attachment evidence before calling
  `HostResourceController::resize_volume`. It uses a distinct resize predicate
  (`VolumeInUseOracle::resize_attachment`) returning detached, attached
  ownership plus desired/observed power state, active-handle, or ambiguous
  evidence; the shared destructive `VolumeInUseOracle::any_attachment` used by
  delete/snapshot gates remains fail-closed and unchanged. The runtime still
  checks in-memory resident/open side-effect handles separately, so an active
  attachment handle or open session is refused distinctly from a durable
  stopped-VM projection. The bound Core authority is rechecked strictly for
  desired+observed `Stopped`; the validated owner is forwarded to stord and no
  session, lease, hot-plug, or `vm.resize-disk` call is made.
- **Projection.** On terminal success the projection records the observed
  volume generation (preferring request metadata dispatch generation when
  present, otherwise `source_generation`) while preserving cached
  handles/fragments and never creating or mutating a VM-axis projection.
  Offline attached resize creates no session or lease and does not touch VM
  power/device state.

## Stord operation-scoped detached and offline-attached resize

- **Transport selection.** Additive stord `ResizeVolumeRequest` fields
  (`backend` locator, `expected_old_size_bytes`, `expected_generation`,
  `owner_id`, `volume_kind`, `image_type`, and B3 `attached_vm_id`) select the
  Core path when present. When all are absent/empty/zero, the legacy
  session-first attached resize path runs byte-for-byte unchanged.
- **Per-volume serialization and durable claims.** The Core path holds the
  per-volume mutation gate and reuses durable `volume_mutation_claims` kind
  `resize`. The parameter digest binds volume ID + backend class + locator +
  expected old size + new size + canonical options, plus `attached_vm_id` only
  when non-empty so detached digests remain unchanged; the operation ID is
  separately bound as the durable claim key. Committed replay succeeds only for
  the same operation and identical parameters; changed parameters for that
  operation conflict.
- **Session-free safety.** Any open or ambiguous session/active handle refuses
  the Core path. The locator must be the canonical local `{volume_id}.img`
  carrier with no-follow/symlink-safe validation and an allowlisted raw option
  set; NFS fields are rejected. Stord validates safe `attached_vm_id` for
  provenance/digest purposes but does not verify durable VM ownership or power
  state itself; the CP/runtime Core authority checks remain the gate.
- **Exact-size durability and recovery.** A first attempt probes the exact old
  size and absence of an in-flight `.part` sibling before beginning the pending
  claim. Pending recovery commits only when the artifact exists with exactly
  the requested new size and no `.part` sibling; otherwise it fails closed as
  ambiguous. The backend grows only to exactly the requested size and syncs
  both the carrier file and its parent directory entry before success. A
  reported backend failure aborts the pending claim so replay cannot promote a
  false success.

## Web UI

Hardware → Disks enables Resize only for an attached volume whose BFF capability
evidence proves a local raw `data` volume with no export, a safe owner, a
positive capacity/desired generation, and a VM whose desired and observed power
states are both `Stopped`. Missing capability evidence, unobserved/running/
paused state, or unsupported class/image keeps Resize disabled with a truthful
per-volume reason. The resize dialog uses `mutateWithRefresh()` only, sends
`volume_id`, `action = "resize"`, `force = false`, `resize_bytes`, and
`expected_generation`, preserves backend refusals verbatim, and shows the note
that growing the guest filesystem is the operator's job. The existing
`/volumes/[id]` resize path and payload behavior are preserved.

## Online extension (ADR-053, proposed design-only)

[ADR-053](../specs/adr/053-online-volume-and-network-attachment.md) extends the
contract for a future qualified online attached resize without changing the
implemented stopped-only slices. The target design is additive:

- `ResizeVolumeRequest` gains `online` (control-plane field 13, stord field
  12) and `attachment_id` (control-plane field 12, stord field 11). Absent/
  false preserves the existing detached and offline-attached behavior; when
  online is true, `attached_vm_id` and `attachment_id` are required and the
  attachment/disk id is never derived from `volume_id`.
- CP/BFF admission requires strict desired+observed `Running`, the
  `online-volume-resize` capability token, positive `expected_generation`, and
  growth-only local raw `data` bounds; refusal happens before journaling. No
  token is advertised today.
- Stord keeps its per-volume gate and durable resize claim, but the online
  path allows exactly the matching active session `(volume_id,
  attachment_handle = attachment_id)` bound to `attached_vm_id` with matching
  local export path/class/kind; it rejects missing/extra/unbound/mismatched/
  copy sessions, grows the carrier to exact new size with file+parent sync,
  keeps the matching session open, and binds online/attachment identity into
  the claim digest. The offline path's session-free refusal is unchanged.
- Only after durable storage growth does the Core runtime call
  `adapter.resize_disk` with the exact disk id and desired size against the
  reachable running VMM. Proven-not-applied VMM failure records a typed
  storage-grown/device-pending partial state; ambiguous/lost-reply outcomes
  enter `InspectRequired`; no automatic truncate/close/restart/legacy fallback
  is allowed. Success is claimed only after both steps are observed; the guest
  still must rescan/detect the device and grow its filesystem.
- Implementation, tests, nested-KVM qualification, token enablement, and UI/
  CLI updates are deferred to ADR-053 Phases O2–O4. Row 16 remains **Open —
  local raw detached and offline-attached growth-only qualification**.

## Tests and residual risk

Coverage spans Core operation validation/store (attached stopped acceptance,
replay, VM subject lock, typed refusals for missing/mismatched/ambiguous/
unobserved/non-stopped VMs), BFF/CP qualification/refusal/expected-generation/
operation/outbox/marker/stale-ack guards, CP lifecycle/orchestrator accepted
stopped-attached resize, replay, changed-attachment conflict, dispatch owner
forwarding/capacity convergence/marker clearing, and dispatch revalidation
refusals, agent adapter/handler/status/projection/runtime/mock (stopped
attached success, running/paused and active-handle refusal, `any_attachment`
delete/snapshot regression, failure/retry, no session/hot-plug), stord
claims/digest/concurrency/open-session/`.part`/pending-recovery/backend-failure,
legacy preservation, BFF VM-detail capability evidence, Web UI Vitest and
Hardware → Disks e2e coverage, route boundary parsing, chvctl contract
compilation, and immutable migration checksums.

Residual and explicitly non-scope: resize for `lvm`/`ceph`/`iscsi`/`nfs`,
qcow2/unknown images, online/running/paused/transitioning/unobserved attached
volumes, disk hot-plug, guest filesystem growth automation, and
`vm.resize-disk` remain unsupported/legacy-only or design-only per ADR-053;
`chvctl vm disk resize` remains deferred to C1b. Row 16 stays **Open — local
raw detached and offline-attached growth-only qualification** until those
classes/cases are implemented/qualified or explicitly dispositioned and the
legacy handler is removed.
