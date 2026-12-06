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
