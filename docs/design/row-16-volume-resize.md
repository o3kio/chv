# Row 16 design writeup — Core-managed standalone volume resize

**Status:** Implemented for local raw `data` standalone volumes only
(growth-only), both detached and attached to a VM proven `Stopped` in durable
desired and observed power state (B3 step 1, #1203). Legacy-authority parity
row 16 remains **Open — local raw detached and offline-attached growth-only
qualification; O2a online default-off/unqualified**; non-local classes (`lvm`,
`ceph`, `iscsi`, `nfs`), qcow2/unknown images, and default
online/running/paused/transitioning/unobserved attached volumes remain refused
on core-managed nodes and legacy-only. No all-class, online, or all-case
retirement claim is made. The merged C1b stopped/offline-only
`chvctl vm disk resize` CLI exists for the B3 path but sends no online intent
and exposes no online resize capability; online remains default-off/unqualified.
[ADR-053](../specs/adr/053-online-volume-and-network-attachment.md) also
defines the online extension (explicit online intent, matching active-session
safety, storage-then-device ordering, capability token `online-volume-resize`
default false/unadvertised, and nested-KVM gates). O2a implements the online
volume-resize Core/stord/runtime path only behind a default-false internal
gate; the agent does not advertise the compatibility token, while CP/BFF admit
online intent only when the owning node's durable `ServiceVersions` capability
report contains the exact `online-volume-resize` token (additive CP migration
`0107_node_feature_capabilities.sql`); no UI/CLI control is added, and no
live-KVM qualification is claimed.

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
convert an attached resize into a detached Core operation. The default B3
step 1 path never hot-plugs a disk or calls Cloud Hypervisor `vm.resize-disk`;
for that offline path the guest sees the new capacity only at its next boot,
and growing the guest filesystem remains the operator's responsibility. The
separate O2a online path below is available only behind its default-off
internal gate and is likewise not qualified or advertised.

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

## Online extension (ADR-053 O2a default-off implementation, unqualified)

[ADR-053](../specs/adr/053-online-volume-and-network-attachment.md) extends the
contract for online attached resize. O2a implements the additive carrier and
Core/stord/runtime path behind a default-false internal CP/BFF gate only. The
agent does not advertise `online-volume-resize`; CP/BFF admission additionally
requires the owning node's durable `ServiceVersions.feature_capabilities` report
to contain that exact token (additive CP migration
`0107_node_feature_capabilities.sql` persists the report; absent, empty,
malformed, stale, or case/near-mismatched reports fail closed
`FEATURE_UNAVAILABLE` before journaling); no UI/CLI online control exists;
legacy/NULL/`core-native`/unknown authority refuses online intent before
journaling with no legacy fallback; and no nested-KVM/live qualification is
claimed. The implemented carrier is
additive:

- `ResizeVolumeRequest` gains `online` (control-plane field 13, stord field
  12) and `attachment_id` (control-plane field 12, stord field 11). Absent/
  false preserves the existing detached and offline-attached behavior
  byte-for-byte, including canonical requests, fingerprints, dispatch
  payloads, and stord digests. When online is true, `attached_vm_id` and
  `attachment_id` are required, safe, and non-empty, and the attachment/disk
  id is never derived from `volume_id`. Malformed or partial online fields
  fail closed before journaling or side effects.
- Core `MutationCommand::ResizeVolume` binds online intent, `attached_vm_id`,
  and exact `attachment_id` only when online, includes both volume and VM lock
  subjects, and validates durable attachment ownership/identity plus strict
  desired+observed `Running`, positive bounded sizes/generations, local raw
  `data`, and growth-only bounds with typed `RESIZE_*` refusals. Idempotent
  replay preserves offline canonical bytes.
- BFF `POST /v1/volumes/mutate` resize ingress strictly validates resize
  fields (boolean `online`, safe non-empty ASCII `attachment_id`, complete
  pairing, typed `force`/`resize_bytes`/`vm_id`, positive generation, and
  unknown/misspelled-field refusal) before owner lookup/journaling; a default
  adapter that does not override the online carrier fails closed
  `FEATURE_UNAVAILABLE` without offline delegation. CP admission enforces the
  default-off internal gate, the owning node's exact durable capability report
  (withdrawn at dispatch too), and durable
  volume/owner/kind/class/format/attachment-VM/strict-`Running`/generation
  facts. CP schema has no durable storage `attachment_id` evidence, so CP
  carries the caller's explicit safe `attachment_id`; exact equality is
  enforced by Core durable attachment evidence, stord exact matching-session
  validation, and runtime evidence. It is never inferred from `volume_id`.
- Stord keeps its per-volume gate and durable resize claim, but the online
  path allows only exactly one active session keyed `(volume_id,
  attachment_handle = attachment_id)` bound to `attached_vm_id` with matching
  local raw/canonical path/class; missing/extra/unbound/wrong-owner/path/
  class/copy/volume-copy/ambiguous sessions and conflicting resize claims fail
  closed. It grows only to the exact requested new size with file and
  parent-directory sync, keeps the matching session open, commits the durable
  claim binding online flag/VM/attachment/old+new sizes/options, and recovers
  pending claims only on exact new size with no `.part` sibling while never
  closing a live session. The offline path's session-free refusal is
  unchanged.
- Only after durable storage growth does the Core runtime append durable
  storage-grown evidence, verify VM/attachment authority under the VM lock,
  and call the owning VMM adapter `resize_disk(vm_id,
  disk_id=attachment_id, desired_size=new_size_bytes, operation_id)` against a
  reachable `Running` VMM. It never stops/restarts/pauses/recreates the VMM,
  never uses the legacy CP resize path or legacy fallback, and records durable
  device-resize evidence before reporting success. Durable step events reuse
  the existing Core `events` table with no new Core migration; additive CP
  migration `0107_node_feature_capabilities.sql` persists the durable node
  capability report used for admission and dispatch recheck.
- Proven-not-applied device failure records a typed partial
  storage-grown/device-pending outcome (`RESIZE_STORAGE_GROWN_DEVICE_PENDING`).
  Because the existing operation status constraint has no partial status, the
  row is terminal `Failed` with that typed error and same-operation rearm
  revalidates the exact carrier size/claim and retries only the device step;
  the CP orchestrator treats the code as non-terminal partial pending and
  keeps the retry/marker path pending rather than terminalizing. Ambiguous/
  lost-reply outcomes retain the claim in `InspectRequired`/outcome-unknown
  with no destructive rollback, truncate, session close, or blind resend; new
  different-size operations are refused until the existing operation is
  resolved/inspected; success-ack loss replays via `GetOperationStatus`/replay
  without second growth; restart classifies in-flight online resize for
  inspection with no automatic retry loop. Success reports capacity exposed,
  not guest-grown.
- Hermetic/fake tests cover canonical byte compatibility and malformed/partial
  fields, shared locks, online admission/refusals/no side effects, stord exact
  grow/fsync/claim/recovery/session retention/offline byte compatibility/
  digest, runtime ordering/exact disk id/size/no lifecycle/partial retry/
  ambiguous/ack loss/new-size conflict, delete/snapshot `any_attachment`
  regression, agent_server Core/partial/rearm/restart inspection/legacy
  refusal, and CP/BFF gate/admission/ingress refusal/no-journal/no-fallback/
  partial non-terminal behavior.

Nested-KVM qualification, token enablement, and online UI/CLI updates remain
scoped to ADR-053 Phases O3–O4; the merged C1b stopped/offline-only CLI is not
an online control. Row 16 remains **Open — local
raw detached and offline-attached growth-only qualification; O2a online
default-off/unqualified**.

## Tests and residual risk

Coverage spans Core operation validation/store (attached stopped acceptance,
replay, VM subject lock, typed refusals for missing/mismatched/ambiguous/
unobserved/non-stopped VMs, plus O2a online canonical byte compatibility,
partial/malformed refusal, durable attachment binding, strict running state,
and partial rearm), BFF/CP qualification/refusal/expected-generation/operation/
outbox/marker/stale-ack guards, O2a online ingress/gate/default-off/
no-journal/no-fallback/partial non-terminal coverage, CP lifecycle/orchestrator
accepted stopped-attached and online dispatch, replay, changed-attachment
conflict, dispatch owner forwarding/capacity convergence/marker clearing, and
dispatch revalidation refusals, agent adapter/handler/status/projection/
runtime/mock (stopped attached success, running/paused and active-handle
refusal, `any_attachment` delete/snapshot regression, failure/retry, no
session/hot-plug, plus O2a ordered storage-then-device evidence, exact disk
id/size, ambiguous/ack-loss behavior, restart inspection, and legacy online
refusal), stord claims/digest/concurrency/open-session/`.part`/pending-
recovery/backend-failure plus O2a matching-session/online claim/recovery/offline
compatibility coverage, legacy preservation, BFF VM-detail capability evidence,
Web UI Vitest and Hardware → Disks e2e coverage, route boundary parsing,
chvctl contract compilation, and immutable migration checksums.

Residual and explicitly non-scope: resize for `lvm`/`ceph`/`iscsi`/`nfs`,
qcow2/unknown images, online/running/paused/transitioning/unobserved attached
volumes in production (O2a online remains default-off and unqualified), guest
filesystem growth automation, live-KVM qualification, and UI/CLI online
controls remain unsupported/legacy-only or default-off/unqualified per
ADR-053; online disk attach (O2b) is implemented separately behind a
default-off/unqualified internal gate with no UI/CLI control or advertised
token; the merged C1b stopped/offline-only `chvctl vm disk resize` CLI exists
but exposes no online intent or capability, so online remains default-off/
unqualified. Row 16 stays **Open — local raw detached and offline-attached
growth-only qualification; O2a online default-off/unqualified** until
classes/cases are implemented/qualified or explicitly dispositioned and the
legacy handler is removed.
