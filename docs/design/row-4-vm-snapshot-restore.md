# Row 4 design writeup — Core-managed VM snapshot restore

**Status:** Implemented on `main` after the `v0.4.0-rc.23` cut; it is **not in
`v0.4.0-rc.22` or `v0.4.0-rc.23`**. Legacy-authority parity row 4 remains
**Open — narrow stopped-VM artifact qualification**. This is a Core-managed
path for restoring a stopped VM from a confined structural snapshot artifact
only; no snapshot-integrity, memory, device, or firmware compatibility
qualification is claimed, and no KVM/lab/release qualification or evidence
transfer is claimed. No Stage C change is made.

## Problem

Before this change, `restore_snapshot` was a legacy direct Cloud Hypervisor
effector and the agent returned gRPC `unimplemented` in `core-managed` mode,
while `snapshot_vm` itself was already routed to Core. That left no
Core-journaled VM snapshot restore, no durable replay or crash-recovery
identity for a restore, and no fail-closed authority or generation fence for a
lost restore response. The legacy path authorizes via durable VM authority,
preserves historical request-node acceptance, and dispatches to the effective
VM placement node (`operations.dispatch_node_id` NULL falls back to
`vm_desired_state.target_node_id`, then `live_vms.node_id`), but had no
marker or confined-artifact precondition for a retry after an agent restart.

## Scope and qualification

The Core-managed path implemented for Row 4 is deliberately narrow:

- durable VM placement resolved from
  `COALESCE(vm_desired_state.target_node_id, live_vms.node_id)`; a missing
  durable VM record or missing/invalid owning node fails closed;
- exact `legacy` or `core-managed` authority only; missing/NULL/`core-native`/
  unknown authority fails closed before journaling or side effects;
- positive caller-observed `expected_generation` (E) that fits `1..=i64::MAX`
  and equals the VM's current control-plane `desired_generation`; E is a
  control-plane desired-generation value (timestamp-shaped in practice) and is
  distinct from the Core VM `resource_version` CAS counter. The restore is
  journal-only and writes no desired state or generation bump;
- strict safe VM IDs and a structurally validated snapshot path: non-empty,
  at most 4096 bytes, no NUL, no `.`/`..` segments or traversal, no prefixes,
  no trailing slash, no double/backslash separators; a relative path is a
  single safe name and an absolute path must be structurally valid; the final
  filename must be a safe identifier with no `..`;
- VM is stopped: desired power state is exact `Stopped` or `Created`, and the
  observed runtime status from the left join is absent/NULL or one of exact
  `Stopped`/`Created`/`Shutdown`; a missing desired-state row or any other
  runtime status fails closed;
- BFF independently requires the VM's runtime status not to be
  `Running`/`Starting`/`Resuming`, rejects `health_status = "Unknown"`, and
  preserves the existing owner/authorization checks;
- runtime artifact qualification is structural and read-only before any
  marker write or hypervisor effect: the snapshot directory is resolved under
  the canonical confined root `{runtime_dir}/vms/{vm_id}/snapshots` through
  pinned no-follow directory fds with an existing real root and no symlink
  ancestors or leaf, `config.json` and `state.json` are strict
  duplicate-key-free JSON (bounded regular files, non-empty), and
  `memory-ranges` is a bounded regular file; the snapshot config is
  cross-checked against the persisted `vm-config.json` through a strict
  allowlisted Cloud Hypervisor v53 normalizer (disk ordering/attributes,
  payload/CPU/memory defaults and ranges, device identifiers, and
  serial/console/vsock/tpm/rng/platform shape, including v53 defaults such as
  `debug_console` `Off`/iobase 233). Unsupported sections or unknown keys fail
  closed; every path string must be authorized by the persisted config or a
  known normalized default and every path under the VM runtime directory is
  verified component-by-component against symlinks.

Anything else is refused before journaling, at dispatch, or at the runtime
boundary. This qualification proves structural confinement and configuration
consistency only. It does **not** prove snapshot data integrity, guest memory
contents, device compatibility, or firmware compatibility; the fresh VMM
restore must leave the restored VM exactly `Paused`; `Created` or
any other state fails closed with teardown, and the separate controlled resume
path is required before the guest runs. No successful boot or workload
qualification is claimed.

## Control plane and BFF

- **Explicit fail-closed authority.** `restore_snapshot` resolves the durable
  VM placement and authority. Exact `legacy` keeps the historical
  request-node acceptance/direct-Cloud-Hypervisor path, dispatches to the
  effective VM placement node (NULL `dispatch_node_id` falls back to
  `vm_desired_state.target_node_id`, then `live_vms.node_id`), and journals
  `expected_generation = NULL`; exact `core-managed` enters the narrow Core
  path (status **Open — narrow stopped-VM artifact qualification**) and
  journals the durable VM node with the caller-observed
  `expected_generation`. Missing/NULL/`core-native`/unknown authority fails
  closed with `FailedPrecondition`. A Core-journaled row replayed after a node
  downgrade is refused rather than silently reverting to the direct path,
  with the same downgrade caveat as row 3: an `E = 0` request with
  `desired_state_version = "auto"` replayed after a downgrade retains the
  historical legacy path because the Core identity was never journaled.
- **Replay ordering and identity.** Core replay resolution precedes
  validation, probes, and the power gate. Lookup uses the explicit operation
  id (`request:<id>`, `RestoreSnapshot:<node>:<vm>:<generation>:source=<source>`)
  and the natural observation key `(vm, source, expected_generation)`; an
  ambiguous natural-key match conflicts. The replay validator checks operation
  type/resource, source correlation, positive matching expected generation,
  positive/matching desired generation, and the durable dispatch node. A
  terminal `Succeeded` replay returns the original operation without probes or
  writes; `Failed/NODE_REMOVED` is refused; retryable non-terminal/retryable
  statuses reuse the journaled operation/key; other terminal statuses
  conflict. Operations record `expected_generation`, `desired_generation`, and
  `dispatch_node_id`; for a Core-managed restore, `operations.correlation_id`
  carries the bare source dispatch payload, the `source=<source>` discriminator
  participates in the generation-derived idempotency key
  `RestoreSnapshot:<node>:<vm>:<generation>:source=<source>`, and the NULL-only
  correlation backfill applies only on replay, never rewriting a fresh
  dispatch.
  `SnapshotVm` is unchanged.
- **Generation and power gate.** `prepare_core_restore_snapshot` requires a
  positive `expected_generation` (≤`i64::MAX`) matching the current desired
  generation, strict path and safe VM id, desired power `Stopped`/`Created`,
  and observed runtime `None` or `Stopped`/`Created`/`Shutdown`. A missing
  observed row is accepted; a missing desired row fails. No desired state or
  generation is mutated. For a fresh insert, the control-plane store
  rechecks the same desired-power and left-joined observed-runtime gates
  inside its `BEGIN IMMEDIATE` accept transaction alongside the generation
  check, so an asynchronous observed-state update cannot race the admission
  pre-check; replay branches return before this fresh-insert gate, so a
  journaled operation remains replayable after later state changes.
- **BFF route, generation exposure, and UI boundary.**
  `/v1/vms/snapshots/restore` is a `POST` that reads `snapshot_id` and optional
  `expected_generation` from the payload; it does not read `vm_id` and derives
  the VM from the stored snapshot row. Absent/null `expected_generation` is
  forwarded as zero; malformed or non-unsigned-integer values are `BadRequest`,
  and values that do not fit `i64` (including `i64::MAX + 1` and `u64::MAX`)
  are rejected before dispatch. Mutation-service typed errors propagate as
  HTTP 400/409 (including `FailedPrecondition` → 409 `CONFLICT`, `Conflict`,
  `BadRequest`, and other typed lifecycle classes) instead of being masked as
  an internal error. The Core-managed accept therefore fails closed when no
  positive generation is supplied.
  For P5-L4, `/v1/vms` and `/v1/vms/get` additively expose
  `desired_generation` as a JSON number (`COALESCE(vds.desired_generation, 0)`,
  so a missing desired-state row reads as `0`), with additive proto fields
  `VmListItem.desired_generation = 11` and `VmSummary.desired_generation = 9`.
  Reads keep their existing authentication/authorization and redaction
  behavior. `chvctl vm get` prints the raw detail response, exposing
  `summary.desired_generation`; `chvctl vm list` keeps its existing table
  columns, while structured list output carries the additive per-item field.
  The Web UI displays the detail value read-only and its restore flow computes
  `expected_generation` from that observed value through
  `ui/src/lib/webui/snapshot-restore.ts`: missing, zero, negative,
  non-integer, or unsafe values fail closed locally before any API call, a
  matching value is forwarded, and a stale-generation `409 CONFLICT` is
  surfaced truthfully without a success notice.
  Snapshot-artifact path resolution for restore mirrors the strict Core path
  and safe-VM-id shape checks as well as lexical confinement; malformed
  stored rows are server-side corrupt-row `Internal` errors. Restore rejects
  a final symlink (the delete path keeps its historical allowance, and a
  missing leaf is allowed). Existing owner, health (`Unknown` fails closed),
  and running-state gates are preserved.
- **Dispatch and observation.** The orchestrator resolves restore-snapshot
  dispatch authority fail-closed (exact `legacy`/`core-managed` only). Legacy
  authority refuses a Core-marked row; Core-managed authority refuses a
  non-Core row, requires a non-empty source and a positive journaled
  `expected_generation`. Dispatch passes `expected_generation` (legacy sends
  zero). Core restore rows join the Core observation family and are excluded
  from the legacy copy lane. Pre-send refusals (`InvalidArgument`/`Conflict`/
  `FailedPrecondition`/control-plane-store `BackendUnavailable`) stay in
  bounded retry; a store read error is a bounded retry; a lost Core restore
  response reconciles without redispatch; an empty ack is polled.

## Agent, Core journal, and runtime

- **Proto, Core model, and migration.** Additive
  `RestoreSnapshotRequest.expected_generation = 5` and
  `CORE_OPERATION_KIND_RESTORE_SNAPSHOT = 10`. `OperationKind::RestoreSnapshot`
  is a VM-subject operation and never a volume subject; it uses the ordinary
  running-interrupted restart policy `InspectRequired`.
  `MutationCommand::RestoreSnapshot { vm_id, snapshot_path,
  expected_generation }` is journal-only (`source_generation()` is `None`),
  binds the caller-observed control-plane desired generation E into the
  canonical request fingerprint and journaled command, validates the same path
  shape, and requires a positive `expected_generation` E ≤`i64::MAX`. E is not
  compared to the submission's `expected_vm_version`: the envelope carries the
  Core VM CAS target V, and submit/desired-state checks require the VM to exist
  and V to equal the live VM `resource_version`, writing no desired state or
  generation bump. E and V are separate namespaces and need not be equal.
  Additive migration `0013_restore_snapshot_operation.sql` preserves existing
  rows/order and the five indexes and extends the kind/subject constraints
  with `restore_snapshot`; the immutable-migration fixture hash is updated. No
  standalone Core snapshot table is introduced.
- **Agent adapter and projection.** The Core handler in `agent_server.rs`
  requires `meta.target_node_id == node_id`, a positive `expected_generation`
  E (≤`i64::MAX`), and a safe VM id; it resolves the Core CAS version V
  (`legacy_expected_core_version`: the journaled envelope version on replay,
  the live VM `resource_version` on first arrival), passes V unchanged as
  `expected_core_version` into the adapted submission's `expected_vm_version`,
  and passes E unchanged into `LegacyVmMutation::RestoreSnapshot`, without
  requiring E == V. It submits to Core and waits for the terminal ack.
  `GetOperationStatus` maps `RestoreSnapshot` to a VM subject. Projection treats `RestoreSnapshot` as a
  journal-only VM no-op that saves no cache fragment or generation. Replay
  binds the caller's E in the command fingerprint and resolves the journaled
  Core V (a changed E conflicts without a second row); a fresh timestamp E may
  differ from Core V. The legacy direct Cloud Hypervisor path ignores the
  additive field and preserves its stale-generation check; `SnapshotVm` is
  unchanged.
- **Fresh VMM restore.** The runtime requires and validates the persisted
  `vm-config.json` (and never overwrites it) plus any existing marker before
  staging or spawning, then copies only `config.json`, `state.json`, and
  `memory-ranges` from the pinned snapshot directory into a private staging
  directory (`.restore-staging-{pid}.{counter}`, mode 0700, artifact copies
  0400, bytes verified, removed on success/error/cancellation). It starts a
  fresh VMM with `--no-shutdown --api-socket` and no `/vm.create`, refuses a
  live/untracked/tracked VMM before stale-socket cleanup (else
  `RESTORE_VMM_ALREADY_RUNNING`), retires a dead tracked console generation,
  removes stale api/serial/vsock sockets only after pinned no-follow
  validation (only `S_IFSOCK` entries are unlinked; regular files and symlinks
  are refused/preserved), and writes the pidfile atomically without following
  a symlink (fresh restore reads/validates but never writes `vm-config.json`).
  The shared adapter paths use confined no-follow helpers for the operations
  each performs: `create_vm` writes both `ch.pid` and `vm-config.json`
  atomically and refuses a non-socket stale api socket; `respawn_vmm` writes
  `ch.pid` atomically and cleans stale sockets; `reboot_vm` cleans its stale
  vsock socket; tracked/untracked delete and the Core runtime orphan-delete
  fallback remove `ch.pid`/`vm-config.json` and delete sockets only after
  no-follow validation; hot-remove reads its config through the confined
  loader and writes it atomically, and migration adoption writes its received
  config atomically, both without following a symlink leaf. Best-effort cleanup
  preserves suspicious entries and logs. Stderr logging uses no-follow open
  (falling back to null); the console log writer is no-follow. The restore
  request is `PUT /api/v1/vm.restore` with
  `{source_url: "file://<private staged copy>", resume: false}`; the durable
  marker records the canonical original snapshot path, never the staging path.
  The adapter requires the restored state to be exactly `Paused` (rejecting
  `Created`/other states), acquires the console from the persisted serial
  mode, writes the `restored_paused` marker before registering the owned
  child/broadcaster/console log/vsock/pid, and removes the staging copy after
  success. Any failure tears down the child (kill/reap), exact runtime
  sockets/pidfile/staging, and rolls the marker back to its previous phase or
  clears it; dropping the in-flight future (including cancelling a teardown
  mid-wait) keeps cleanup and child ownership armed, applies the same
  synchronous artifact cleanup/rollback, and hands an unreaped child to a
  detached OS reaper that retains ownership until the child is actually reaped
  (with a synchronous wait/reap fallback if the reaper thread cannot be
  spawned).

## Restore marker, process recovery, and resume

- **Durable marker.** `restore-marker.json` records a phase
  (`restore_intent`, `restored_paused`, `resuming`) and a validated absolute
  snapshot path (≤4096 bytes, no backslash separators). Reads are bounded
  (marker 16 KiB, JSON artifacts 4 MiB, memory ranges 256 MiB), use strict
  duplicate-key-free JSON, and reject symlink/non-regular/malformed/unknown
  content; writes are atomic (exclusive temp, fsync, rename, directory fsync)
  while refusing an existing symlink/non-regular marker and requiring a real
  VM directory. `clear_marker` unlinks and fsyncs the directory; a post-unlink
  fsync failure is logged rather than masking the completed unlink.
- **Core runtime operation semantics.** `restore_snapshot` validates the
  command/journal VM id, safe id, and then reads/validates any existing marker
  before snapshot artifact and persisted-config validation so malformed,
  mismatched, or `Resuming` markers fail closed without being masked; it
  validates confined artifacts and config before any marker write. With no
  marker it writes `RestoreIntent`, performs the fresh restore, and writes
  `RestoredPaused`. On retry: a path-mismatched marker
  conflicts; `RestoreIntent` refuses a live VMM and revalidates/re-restores
  when dead or not found; `RestoredPaused` is idempotent success when a live
  VMM is `Paused`, conflicts on a live wrong state, and revalidates/re-runs
  the fresh restore when the VMM is dead or absent; `Resuming` conflicts live
  or dead. A failed fresh restore leaves `restore_intent` recorded as
  retryable. This path never cold-boots or calls `/vm.create`.
- **Start/process recovery.** `start_vm` with a marker re-validates and
  recovers by phase: `RestoreIntent` refuses a live VMM
  (`RESTORE_MARKER_UNEXPECTED_LIVE`) and revalidates/re-restores+resumes when
  dead/not found; `RestoredPaused` resumes a live `Paused` VMM after
  revalidating the marker snapshot path/config, refuses a live wrong state
  (`RESTORE_STATE_UNEXPECTED`), and on a dead VMM re-readopts the persisted
  config, revalidates, re-restores, and resumes; `Resuming` refuses a missing
  config or dead VMM (`RESTORE_MARKER_RESUMING_DEAD`), converges a live
  `Running` VMM only after revalidating the marker snapshot path/config by
  confirming boot, clearing the marker, and ensuring vsock, retries resume on
  live `Paused` after the same revalidation, and refuses other states
  (`RESTORE_STATE_UNEXPECTED`). The controlled resume requires a tracked live
  `Paused` VMM, writes `Resuming` before `PUT /api/v1/vm.resume`, waits up to
  5 s for `Running`, confirms boot, clears the marker, and ensures vsock. A
  normal paused VM with no marker is unchanged; stop/delete clear the marker;
  clearing rejects a symlink/non-real VM dir (`RESTORE_MARKER_INVALID`).
- **Runtime error codes.** Includes `RESTORE_RUNTIME_ROOT_UNAVAILABLE`,
  `RESTORE_VM_DIR_INVALID`, `RESTORE_CONFIG_INVALID`, `RESTORE_MARKER_INVALID`,
  `RESTORE_MARKER_SNAPSHOT_INVALID`, `RESTORE_STATE_UNEXPECTED`,
  `RESTORE_VMM_ALREADY_RUNNING`, `RESTORE_MARKER_UNEXPECTED_LIVE`, and
  `RESTORE_MARKER_RESUMING_DEAD`.

## Tests and residual risk

Coverage spans Core operation validation/store/migration/fixture checks
(including timestamp-shaped E distinct from the Core VM CAS version V,
stale-V/missing-V refusal, changed-E idempotency conflict, and replay after V
advances), agent
adapter/handler/status/projection/legacy-preservation tests, control-plane
lifecycle authority/replay/qualification/refusal/stopped-gate/power-gate
tests, orchestrator dispatch provenance/pre-send refusal/response-loss/status/
copy-lane tests, CP store replay tests, BFF route/mutation
`expected_generation` parsing, authorization/ownership, and path-validation
tests, BFF/CLI generation exposure tests (`vm_observed_state_fields.rs`,
`cmd/chvctl/tests/contract.rs`), UI restore-generation helper/component tests
(`snapshot-restore.test.ts`, `VmSnapshots.test.ts`) and detail-load exposure
tests (`vm-detail-page.test.ts`), and runtime marker/
fresh-restore/recovery/process resume/stop-delete-clear tests, including
private staging cleanup, exact-`Paused` enforcement (`Created` rejection),
custom serial/vsock cleanup, cancellation rollback/teardown, `/proc`-verified
reaping without a runtime, stale console retirement, no-follow log/pidfile and
shared pidfile/config/socket confinement behavior, orphan-delete suspicious-
artifact preservation, hot-remove/migration-adoption no-follow config writes,
marker error precedence, unconfined/invalid-marker refusal, and live marker
snapshot tamper/missing revalidation.

Residual and explicitly non-scope: legacy direct-path snapshot-restore
behavior is unchanged except for the additive field being ignored. Shared
runtime pidfile/config/socket hardening is scoped to the create, re-spawn,
reboot-vsock cleanup, tracked/untracked adapter delete, Core runtime
orphan-delete fallback, hot-remove, and migration-adoption paths described
above; the compute-update and attach-persistence `vm-config.json` writers
retain their pre-existing atomic path-based writer, and the vsock monitoring
relay still directly unlinks its config-derived relay socket. Those remaining
paths are not claimed as confined in this slice. P5-L4 exposed the observed
VM `desired_generation` through the BFF/CLI/UI and the UI now supplies it as
`expected_generation` or fails closed when missing/0/invalid; this does not
broaden the qualified restore cases. Explicit unsupported/unqualified
boundary: running-VM restore, changed/unmatched attached-disk or device
configurations, snapshot-data integrity, guest-memory contents,
device/firmware compatibility, snapshots of running VMs, and real
boot/guest-state qualification are not implemented or claimed; those cases
remain unsupported/unqualified and fail closed where they reach a gate.
Row 4 stays **Open — narrow stopped-VM artifact qualification** until broader
cases are implemented/qualified or explicitly dispositioned and the legacy
handler is removed. No KVM/lab/release qualification is claimed and no
evidence is transferred from any earlier candidate.
