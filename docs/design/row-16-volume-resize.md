# Row 16 design writeup — Core-managed standalone volume resize

**Status:** Implemented for detached local raw `data` standalone volumes only
(growth-only). Legacy-authority parity row 16 remains **Open — local detached
raw growth-only qualification**; non-local classes (`lvm`, `ceph`, `iscsi`,
`nfs`), qcow2/unknown images, and attached volumes remain refused on
core-managed nodes and legacy-only. No all-class or all-case retirement claim
is made.

## Problem

Before this change, the BFF accepted `POST /v1/volumes/mutate` with
`action = "resize"` and the control plane journaled/dispatched `ResizeVolume`
without authority-mode handling. On a core-managed node the legacy agent
handler returned `unimplemented`, leaving an accepted-then-unimplemented path.
The legacy session-first resize also depended on an open stord session and
handle, so it was not a safe detached-volume primitive and did not have
operation-scoped crash/concurrency evidence.

## Scope and qualification

The qualified Core path is deliberately narrow:

- standalone `volume_kind = "data"` volume;
- backend class `local` (absent/NULL is normalized to local);
- raw image only (`image_type` absent or `raw`);
- no NFS export linkage or NFS spec fields;
- detached (no durable attachment and no live/ambiguous stord session);
- safe volume and owner IDs;
- positive expected generation;
- positive bounded sizes within `MAX_VOLUME_BYTES`, with strict growth-only
  (`new_size_bytes > current capacity_bytes`).

Anything else is refused on core-managed nodes before journaling or side
effects and remains on the unchanged legacy path. A caller cannot lower a
class, supply provenance, bypass growth checks, or convert an attached resize
into a detached Core operation.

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
- **Durable provenance only.** The BFF/CP derive owner, kind, class, capacity,
  attachment state, image/migratable facts, and desired-state generation from
  durable `volumes`/`volume_desired_state`/node rows. Supplied additive proto
  facts are checked against durable rows and contradictions refuse; nothing is
  inferred from an ephemeral session or trusted from the caller.
- **Owner-guarded marker and capacity.** CP migration
  `0102_volume_resize_operation_identity.sql` adds `resize_operation_id` to
  `volume_desired_state`. `set_volume_resize` and PATCH guards prevent a stale
  or other-operation ack from clearing or overwriting a newer marker/capacity.
  Terminal completion is one `BEGIN IMMEDIATE` transaction: only the active
  operation owner may clear its marker, and success updates capacity
  monotonically; a failed Core resize releases only its owned marker without
  changing capacity. Legacy resize behavior and marker semantics are preserved.
- **Authoritative proto carrier.** Additive fields on control-plane
  `ResizeVolumeRequest` carry `expected_generation`, durable `backend_class`,
  `owner_id`, `volume_kind`, `current_size_bytes`, and the normalized
  `volume_spec_json`; `CoreOperationKind` gains the `ResizeVolume` mapping.
  Generated Rust is produced by the workspace build, not hand-edited.

## Agent, Core journal, and runtime

- **Pre-journal validation.** The legacy adapter validates and translates the
  legacy RPC into `MutationCommand::ResizeVolume` only after checking safe
  IDs/owner, local class, raw image, no NFS fields, `data` kind, bounded
  positive growth-only sizes, and positive generations. The handler submits to
  Core and waits for the terminal ack; `GetOperationStatus` maps
  `ResizeVolume` to a volume subject.
- **Core model and migration.** `OperationKind::ResizeVolume` is a
  volume-subject operation whose `source_generation` is the dispatch target and
  whose distinct `expected_generation` is the caller's pre-resize generation.
  Additive migration `0011_resize_volume_operation.sql` extends operation
  kind/subject constraints after Row 1's `0010`; it introduces no standalone
  Core volume table — the journaled operation is the Core authority record.
- **Defense in depth at execution.** The Core runtime re-validates the command
  subject against the operation volume, provenance, class, raw option, sizes,
  growth-only bound, generation oracles, and durable/in-memory attachment
  before calling `HostResourceController::resize_volume`. Attached volumes
  stay legacy-only and are refused on the Core path.
- **Projection.** On terminal success the projection records the observed
  volume generation (preferring request metadata dispatch generation when
  present, otherwise `source_generation`) while preserving cached
  handles/fragments and never creating a VM-axis projection. Detached resize
  creates no session or lease.

## Stord operation-scoped detached resize

- **Transport selection.** Additive stord `ResizeVolumeRequest` fields
  (`backend` locator, `expected_old_size_bytes`, `expected_generation`,
  `owner_id`, `volume_kind`, `image_type`) select the Core path when present.
  When all are absent/empty/zero, the legacy session-first attached resize path
  runs byte-for-byte unchanged.
- **Per-volume serialization and durable claims.** The Core path holds the
  per-volume mutation gate and reuses durable `volume_mutation_claims` kind
  `resize`. The parameter digest binds volume ID + backend class + locator +
  expected old size + new size + canonical options; the operation ID is
  separately bound as the durable claim key. Committed replay succeeds only for
  the same operation and identical parameters; changed parameters for that
  operation conflict.
- **Session-free safety.** Any open or ambiguous session refuses the Core
  path. The locator must be the canonical local `{volume_id}.img` carrier with
  no-follow/symlink-safe validation and an allowlisted raw option set; NFS
  fields are rejected.
- **Exact-size durability and recovery.** A first attempt probes the exact old
  size and absence of an in-flight `.part` sibling before beginning the pending
  claim. Pending recovery commits only when the artifact exists with exactly
  the requested new size and no `.part` sibling; otherwise it fails closed as
  ambiguous. The backend grows only to exactly the requested size and syncs
  both the carrier file and its parent directory entry before success. A
  reported backend failure aborts the pending claim so replay cannot promote a
  false success.

## Tests and residual risk

Coverage spans Core operation validation/store/migration rewrite preservation,
BFF/CP qualification/refusal/expected-generation/operation/outbox/marker/stale
ack guards, orchestrator dispatch/backfill/failure/mode-change/durable
revalidation, agent adapter/handler/status/projection/runtime/mock, stord
claims/digest/concurrency/open-session/`.part`/pending-recovery/backend-failure
and legacy preservation, route boundary parsing, chvctl contract compilation,
and immutable migration checksums.

Residual and explicitly non-scope: resize for `lvm`/`ceph`/`iscsi`/`nfs`,
qcow2/unknown images, and attached volumes remains legacy-only; row 16 stays
**Open — local detached raw growth-only qualification** until those classes are
implemented/qualified or explicitly dispositioned and the legacy handler is
removed. No online/attached resize claim is made.
