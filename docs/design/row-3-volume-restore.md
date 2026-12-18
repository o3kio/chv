# Row 3 design writeup — Core-managed standalone volume restore

**Status:** Implemented for detached local raw `data` standalone volumes only.
Legacy-authority parity row 3 remains **Open — local detached raw
qualification**; non-local classes (`lvm`, `ceph`, `iscsi`, `nfs`), qcow2/unknown
images, and attached volumes remain refused on core-managed nodes and
legacy-only. No all-class or all-case retirement claim is made.

## Problem

Before this change, `restore_volume` was a legacy direct-stord effector and the
control plane refused it on core-managed nodes. That left no Core-journaled
restore path, no durable replay or crash-recovery identity for a restore, and
no safe way to reconcile a lost restore response without risking a second copy
over a newer carrier. The legacy path also depended on an open stord session
and handle and followed the snapshot path without proving artifact identity on
the descriptor that was copied.

## Scope and qualification

The qualified Core path is deliberately narrow:

- standalone `volume_kind = "data"` volume;
- backend class `local` (absent/NULL is normalized to local);
- raw image only (`image_type` absent or `raw`);
- no NFS export linkage or NFS spec fields;
- detached (no durable attachment, no in-memory attachment/handle, and no
  live or ambiguous stord session);
- no live/ambiguous storage lease and no conflicting snapshot-family marker;
- safe volume and owner IDs;
- canonical safe snapshot name (non-empty, at most 255 bytes, single path
  component, no `snapshot_name=` prefix);
- positive caller-observed `expected_generation` equal to the volume's current
  desired generation;
- snapshot existence proven by the read-only `StatVolumeSnapshot` probe before
  journaling.

Anything else is refused on core-managed nodes before journaling, at dispatch,
or at the runtime/stord boundaries, and remains on the unchanged legacy path.
A caller cannot lower a class, supply contradictory provenance, bypass
generation or detachment checks, or convert an attached restore into a
detached Core operation.

**Capacity/size boundary:** the accept-time `StatVolumeSnapshot` probe returns
only existence, not snapshot size or destination capacity. Core restore
therefore performs no accept-time capacity/size comparison or growth/truncate
preflight; the verified stord copy preserves the snapshot bytes and surfaces
filesystem exhaustion (`ENOSPC`/`EDQUOT`) as a runtime resource-exhaustion
refusal through the shared capacity-refusal mapping.

## Control plane and BFF

- **Explicit fail-closed authority.** `restore_volume` resolves authority from
  the durable volume/node rows. Exact `legacy` keeps the historic direct-stord
  restore and journals `expected_generation = NULL`; exact `core-managed`
  enters the qualified Core path; missing/NULL/`core-native`/unknown authority
  refuses before journaling or side effects. A Core-journaled row replayed
  after the node downgrades to `legacy` is refused rather than silently
  reverting to direct-stord behavior. **Legacy parity caveat:** legacy rows
  journal `expected_generation = NULL` and keep the historical direct-stord
  restore shape with no Core generation/detachment/verified-identity fence
  added. **Downgrade replay caveat:** the downgrade refusal lookup keys on an
  explicit request `operation_id` or a positive caller-observed generation; an
  `E = 0` request with `desired_state_version = "auto"` replayed after a
  downgrade retains the historical legacy path rather than claiming a Core
  identity that was never journaled.
- **Optional caller generation.** The BFF restore mutation trait and
  `/v1/volumes/restore-snapshot` route accept optional
  `expected_generation: Option<u64>`. Absence, explicit JSON `null`, and zero
  remain legacy-compatible (the lifecycle forwards zero); malformed or
  non-unsigned-integer values are `BadRequest` before the mutation service, and
  values that cannot fit the signed journal column are rejected at the BFF
  seam. A Core-managed restore requires a positive value matching the current
  desired generation; stale generations conflict.
- **Durable provenance only.** The BFF/CP derive owner, kind, class, image,
  migratable, attachment, and desired-state facts from durable rows. Additive
  proto fields carrying `backend_class`, `volume_spec_json`, `owner_id`, and
  `volume_kind` are transport only; supplied values must not contradict durable
  rows, and NFS/export fields are refused.
- **Durable replay and marker ownership.** Replay lookup is keyed by volume,
  snapshot name, and expected generation, with request/operation-id and
  generation correlation keys mirroring snapshot delete. Succeeded replay
  returns the original operation without probes, intent writes, or state
  mutation; `Failed/NODE_REMOVED` is refused; retryable statuses reuse the
  journaled operation/key; other terminal statuses conflict. The
  `snapshot_op = "restore"` marker and operation-owner terminal clearing are
  preserved, and an existing live snapshot-family marker refuses a second
  owner before journaling.
- **Dispatch and observation.** Orchestrator dispatch distinguishes Core rows by
  durable positive `expected_generation` (legacy rows keep NULL), re-validates
  durable qualification/generation/attachment/lease/marker ownership, performs
  a side-effect-free observation probe, and dispatches with provenance fields.
  Core restore responses join the execution-acked and Core-observation/status
  families with snapshot-name correlation preserved. Legacy rows keep their
  bounded/synchronous legacy copy behavior, and Core restore rows are excluded
  from the legacy copy replay lane even after a node downgrade.

## Agent, Core journal, and runtime

- **Pre-journal validation.** The legacy adapter validates safe IDs/owner,
  canonical snapshot name, positive expected generation, known backend class
  (local only), `data` kind, raw/null image type, and absence of NFS/export
  spec fields, then translates the request into
  `MutationCommand::RestoreVolume`. The handler submits to Core and waits for
  the terminal ack; `GetOperationStatus` maps `CoreOperationKind::RestoreVolume`
  to a volume-subject `OperationKind::RestoreVolume`. Projection records the
  observed volume generation without creating a VM-axis projection/session.
- **Core model and migration.** `OperationKind::RestoreVolume` is a
  volume-subject operation whose distinct durable `expected_generation` fences
  the restore against the caller-observed generation. Additive migration
  `0012_restore_volume_operation.sql` extends operation kind/subject
  constraints and preserves existing rows/kinds/indexes; no standalone Core
  volume table is introduced.
- **Defense in depth at execution.** The Core runtime re-validates
  subject/command binding, safe IDs, canonical snapshot name, local backend
  class, `data` kind, strict spec JSON/image type/migratable facts,
  `legacy_generation == source_generation`, observed generation == expected
  generation, and absence of durable/in-memory attachments before calling the
  host resource controller under the volume lock. The controller re-checks safe
  IDs/canonical name/positive generation and live/cached lease gates before
  calling the operation-scoped stord restore with `require_detached=true`,
  `require_exists=true`, and `expected_generation`.

## Stord operation-scoped detached restore

- **Transport selection.** Additive stord `RestoreSnapshotRequest` fields
  (`require_detached`, `require_exists`, `expected_generation`) select the Core
  path when any fence is set. When all are absent/false/zero the legacy restore
  path runs byte-for-byte unchanged.
- **Per-volume serialization and durable claims.** The Core path holds the
  per-volume mutation gate and persists `snapshot_restores` pending/committed
  records keyed by operation + volume + snapshot + expected generation and bound
  to the snapshot xattr identity. Committed records are retained for 7 days;
  pending records are never pruned or expired. An expired committed claim is
  treated as absent by the probe and lazily deleted/reclaimed by the begin
  path, so a replay presented after expiry must re-prove qualification as a new
  operation; only a live committed claim short-circuits replay before mutable
  attach state is read. Succeeded replay returns success without re-reading
  mutable attach state. Pending replay re-proves the same snapshot identity; a
  missing snapshot or changed/empty identity fails closed as a conflict rather
  than inferring success. Executor/backend failure keeps the pending claim
  because the carrier may already have been published; a commit persistence
  failure likewise leaves the pending claim for verified replay. Snapshot
  names are capped at 255 bytes; volume IDs and the canonical snapshot name
  are strict safe ASCII IDs at operation, adapter, runtime, controller, and
  stord boundaries, while owner IDs are validated as strict safe ASCII IDs at
  CP accept and the operation/adapter/runtime validation boundaries (owner is
  not carried in the stord restore request).
- **Backend capability precheck.** The Core handler requires the selected
  backend to advertise `supports_verified_snapshot_restore()` (default
  `false`; the local backend opts in). A backend without that capability is
  refused with `SNAPSHOT_UNSUPPORTED_BACKEND` before probe, claim insertion, or
  any byte copy, so a custom/legacy backend never gets a pending restore
  record it cannot verify.
- **Verified restore.** The verified backend API opens the canonical local
  snapshot with `O_NOFOLLOW|O_CLOEXEC|O_NONBLOCK`, proves the
  `user.chv.snapshot.identity` xattr on the same descriptor the copy reads, and
  refuses missing/empty/mismatched identity, symlink, and non-regular
  artifacts. The destination carrier must be a regular non-symlink file. The
  verified copy creates its temporary exclusively with `create_new` and
  `O_NOFOLLOW`; a pre-existing regular stale temp is unlinked before an
  exclusive retry (never truncated or written through), while a symlink or
  other non-regular temp is refused untouched. The copy reuses the
  cancellation-safe temp cleanup and atomic rename pipeline; legacy restore
  keeps its existing create+truncate behavior unchanged.

## Tests and residual risk

Coverage spans Core operation validation/store/migration/fixture checks, stord
claim lifecycle/upgrade/pruning/replay/identity-mismatch/symlink/non-regular/
atomic-cleanup and legacy-preservation tests, agent adapter/handler/status/
projection/runtime/resource tests, control-plane lifecycle authority/replay/
qualification/refusal/marker tests, orchestrator dispatch provenance/pre-send
refusals/response-loss/status/legacy copy-lane tests, CP store replay tests, and
BFF route/mutation `expected_generation` parsing/validation tests.

Residual and explicitly non-scope: restore for `lvm`/`ceph`/`iscsi`/`nfs`,
qcow2/unknown images, and attached volumes remains legacy-only; row 3 stays
**Open — local detached raw qualification** until those classes/cases are
implemented/qualified or explicitly dispositioned and the legacy handler is
removed. No capacity/size qualification or online/attached restore claim is
made, and no KVM/qualification evidence is claimed.
