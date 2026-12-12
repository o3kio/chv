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
  - *deviation (core-managed mode):* VM telemetry currently reports the
    desired state as `runtime_status` with `health_status: "Unknown"`
    (observed power state is not yet reported). Consumers must not treat
    `runtime_status` as an observation while health is `Unknown`.
    Observed power-state reporting is planned follow-up work. The BFF now
    surfaces desired versus observed VM power state separately and never
    labels the Core projection as observed (#799); a Core-journal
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
