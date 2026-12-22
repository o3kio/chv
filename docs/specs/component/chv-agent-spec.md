# `chv-agent` Component Spec

## Purpose
`chv-agent` is the sole node-side orchestrator. It is the only process that communicates with the control plane and the only process that communicates with Cloud Hypervisor.

## Responsibilities
- node enrollment and certificate lifecycle
- fetch and reconcile desired state
- maintain the local durable cache
- enforce the node state machine
- supervise `chv-stord` and `chv-nwd`
- translate VM specs into Cloud Hypervisor configuration
- launch and control Cloud Hypervisor processes
- report inventory, health, events, and observed state
- provide local operator-safe debug hooks via `chvctl`

## Inputs
- desired state from control plane
- local durable cache
- node inventory
- health from `chv-stord` and `chv-nwd`
- Cloud Hypervisor API responses

## Outputs
- VM lifecycle actions
- service supervision intents
- observed state and telemetry reports
  - *core-managed VM telemetry:* the agent reports the Core/desired
    projection as `runtime_status` with `health_status: "Unknown"` and sends
    a separate additive `observed_power_state` only from a real hypervisor
    observation (`vm.info`): `Running`, `Paused`, `Stopped` for `Shutdown`,
    and `Created` for other non-running states. The field is left empty when
    the probe is unavailable or the VM has a `Failed`/`Pending` create
    authority; health stays honestly `Unknown` when unmeasured. Successful
    Core-managed lifecycle effects and periodic adapter observations persist
    the observed power state to Core's `vms.observed_power_state` through
    `AuthorityHandle::persist_observed_vm_state` (log-and-continue when
    persistence fails; a failed probe never overwrites persisted state). The
    control plane stores empty/`unknown` as SQL NULL. Consumers qualify
    authority `Failed`/`Pending` first, then explicit observed power, then
    legacy health-based observation, then the desired projection; the BFF
    surfaces desired versus observed VM power state separately and never
    labels the Core projection as observed (#799). A Core-journal
    `runtime_status="Failed"` remains a real authority signal.
  - *network observed state (core-managed mode):* the agent reports network
    observed state from `nwd`'s authoritative namespace topology
    (`ListNamespaceState`) on every tick: `ensured` maps to
    `runtime_status: "Ready"` / `health_status: "healthy"`, anything else to
    `"Pending"` / `"degraded"`. When `nwd` is unreachable or owns no
    topology, the agent falls back to legacy desired-state fragments (reported
    as `Ready`/`healthy`). Networks with no delivered fragment report observed
    generation `"0"` while their runtime/health still update (#794). Runtime
    and health are now truthful for these networks, but generation convergence
    for core-managed networks remains a separate gap: there is no ack path, so
    they may still be counted as drifted.
- structured events with operation IDs

## Hard rules
- no storage datapath
- no network datapath
- no remote Cloud Hypervisor exposure
- no silent divergence from control-plane desired state
- stale desired-state generations must be rejected
- generation values are monotonic decimal strings, non-numeric values are invalid

Lifecycle ordering (#801): every control-plane lifecycle submission carries
its acceptance generation (`legacy_generation`). The agent's Core journal
refuses a new submission whose generation is below the highest already
journaled for that VM (`StaleGeneration`, surfaced to the control plane as
`failed_precondition`). This closes the in-flight-RPC residual left by #798:
the arrival-time version probe reads the post-newer resource version, so
optimistic concurrency alone cannot see the ordering. Exact replays are
resolved before the fence and create re-drives use the dedicated requeue
primitive, so only a genuinely superseded new submission is refused.
Generations must remain monotonic per node; if they ever regress (for example
a control-plane database restore below the journal's high-water), new
mutations fail closed instead of silently reordering.

Reservation (#972): the control plane does not mint a generation for a
mutation by reading the highest committed value. The durable floor is a
*reserved sequence* — the single-row `generation_sequence` table — and every
acceptance of a mutation to an existing resource reserves from it with
`last = max(max(last, durable floor) + 1, now_ms)` inside the same
`BEGIN IMMEDIATE` transaction as the operation INSERT that consumes the number.
Every mutation-acceptance mint shares the allocator — the control-plane accept
path, BFF VM delete and resize, BFF volume delete, BFF network delete and
update, and the VM-delete detach completion (one reservation per retained
volume); no mutation-acceptance path mints a row-local `+ 1`.

Initial resource creation is outside the sequence: VM create, volume create,
template-created VM, import-created VM, and network create write generation `1`
directly inside the creating transaction. The resource id is newly generated
and has no prior intent to order against, and generations are scoped per
resource, so two concurrent creations of *different* resources may both use
`1` safely. Every later mutation of either resource reserves above the durable
floor.

The control-plane accept path defers to the allocator by carrying the `auto`
sentinel in `RequestMeta.desired_state_version`: the `auto` value is replaced
by the reserved decimal generation before the operation is journaled, so the
agent never observes a non-numeric generation. `auto` is an internal
BFF→lifecycle handoff, not a wire value: the gRPC lifecycle adapter rejects it
with `INVALID_ARGUMENT` before the service runs. An idempotent replay returns
the recorded generation without reserving, and a failed admission rolls the
reservation back with its transaction. A crash between reservation and commit
can therefore burn a generation; that is acceptable, because the fence only
requires that generations never repeat or move backwards.

The operation INSERT and its desired-state persist may be separate
transactions (for example an attach or start-network accept). If a later
acceptance commits in between, it reserves the higher number and wins; the
earlier persist then carries the lower generation and is refused against the
newer row (or its `Deleting` tombstone) rather than rewinding it. This is the
intended #801 arrival-order semantics: the later acceptance is authoritative,
and the earlier intent is the one that loses.

The refusal class is carried in gRPC response metadata under
`chv-refusal-reason` (`REFUSAL_REASON_METADATA_KEY` in `chv-errors`), so the
control plane never has to match the human-readable message. Two values are
currently defined:

- `stale-generation` (`STALE_GENERATION_REFUSAL`) is deterministic for the
  offered intent: the control plane terminalises the operation (`Stale`, error
  code `STALE_GENERATION`) instead of retrying it.
- `core-operation-pending` (`CORE_OPERATION_PENDING_MARKER`, #951) means the
  agent accepted the mutation into the Core journal but the operation was still
  `Accepted`/`Running` when its bounded wait expired. The same operation id is
  still in flight, so the control plane observes/retries it, does not
  terminalise it, and does not revert the optimistic attachment topology.

An unmarked `failed_precondition` is unclassified and keeps the historical
`Internal` mapping — several agent preconditions are explicitly retryable — so
consumers must not treat the bare code as terminal and must not string-match
messages.

Core operation status observation (#947): `LifecycleService/GetOperationStatus`
is a read-only, node-scoped view of one Core journal row for the mapped
`CoreOperationKind` values 1–10: volume kinds `SnapshotVolume`, `CloneVolume`,
`DeleteVolume`, `DeleteVolumeSnapshot`, `CreateVolume`, `ResizeVolume`, and
`RestoreVolume`; and VM kinds `SnapshotVm`, `UpdateVm`, and `RestoreSnapshot`.
`PauseVm`/`ResumeVm` have no `CoreOperationKind`/`GetOperationStatus` mapping.
The control plane's execution poll uses it to terminalise an operation whose
terminal ack was lost. The caller passes the persisted dispatch identity
(control-plane operation id, kind, journal subject, desired generation); the
agent derives the
Core operation id with the same helpers the dispatch uses (the clone subject is
the TARGET volume) and never accepts a caller-supplied Core id. The journal row
must match the derived id, external operation id, kind, subject, and legacy
generation, otherwise the answer is `IDENTITY_MISMATCH` even for a terminal row.

The RPC is strictly read-only — no completion, resolution, requeue, or event
append. Terminal Core outcomes are `SUCCEEDED`, `FAILED`, and `UNSUPPORTED`;
`ACCEPTED`, `RUNNING`, and `INSPECT_REQUIRED` are non-terminal, and
`INSPECT_REQUIRED` (running plus the durable restart marker) can only be
resolved by the operator inspection flow. `NOT_FOUND`, `IDENTITY_MISMATCH`, and
`OBSERVATION_UNSUPPORTED` are successful responses; a failed read is gRPC
`UNAVAILABLE` and an agent that predates the RPC answers gRPC `UNIMPLEMENTED`.
`OBSERVATION_UNSUPPORTED` is the typed answer when the agent has no Core
journal (legacy-only mode); this deliberately differs from the core-only
`ResolveInspectRequiredOperation` mutation, which fails closed with
`UNIMPLEMENTED`, because for a read "not observable here" is a first-class
answer. All non-terminal and error answers keep the control plane's fail-closed
poll unchanged.

## Required capabilities
- idempotent reconcile loop
- local state recovery after restart/reboot
- per-VM API socket path handling
- operation correlation IDs across all downstream actions
- clean degraded-mode handling
- safe retry behavior

## Failure behavior
- if `chv-stord` or `chv-nwd` becomes unhealthy, mark node `Degraded`
- existing workloads may continue when safe
- no new placements when node is not `TenantReady`

## Security
- mTLS with control plane
- least-privilege local access
- strict filesystem and socket ownership
