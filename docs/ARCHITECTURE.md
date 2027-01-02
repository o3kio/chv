# CHV Architecture

This document describes the high-level architecture of CHV, the boundaries between components, and the current implementation phase.

## System Overview

CHV is a Linux-first, cloud-image-first virtualization platform. It targets sovereign private cloud and edge environments. Operators get full control over the hypervisor stack without the operational complexity of OpenStack or the licensing cost of VMware vSphere. VMs run on Cloud Hypervisor (the VMM); the binary is `cloud-hypervisor`.

The host runtime has four daemons: `chv-controlplane`, `chv-agent`, `chv-stord`,
and `chv-nwd`. The release tarball also carries the `chvctl` management CLI.
A separate optional guest package ships `chv-monitor-agent`. Volvisor is the
selected storage target; its `volvisord` node service has not been integrated
into CHV releases.

| Binary | Responsibility | Runtime | Status |
|--------|---------------|---------|--------|
| `chv-controlplane` | Orchestration, desired-state management, node enrollment, Web UI BFF | Control-plane host | Shipped host daemon |
| `chv-agent` | VM lifecycle, Cloud Hypervisor runtime, serial console, local telemetry | Hypervisor host | Shipped host daemon |
| `chv-stord` | Current storage path; retained for existing volumes during the Volvisor transition | Hypervisor host (sidecar to agent) | Shipped host daemon; current implementation |
| `chv-nwd` | Network topology, bridges, firewall/NAT, DHCP, DNS | Hypervisor host (sidecar to agent) | Shipped host daemon |
| `chvctl` | CLI client for the BFF/API | Operator or management host | Shipped in the release tarball and standalone package |
| `chv-monitor-agent` | Optional read-only guest metrics and identity enrollment | Inside a Linux guest VM; never on the host | Shipped as a separate optional guest package |
| `volvisord` | Provider records, capabilities, capacity/health and storage lifecycle | Hypervisor host, called through `chv-agent` | Selected target; **not shipped or integrated** |

## Architectural Boundaries

### Control Plane ↔ Agent

- **Only `chv-agent` is reachable from the control plane.** The single-host path is gRPC over a local Unix-domain socket (`0600`), gated by Unix peer-UID verification (`SO_PEERCRED`). Since #1054 (ADR-029 §6.2), the control plane authenticates each dispatch with a per-node credential that is bound to the target node id/audience (`chv:agent:<node_id>`), minted at enrollment, rotated atomically with the node certificates, revoked per node, and checked in constant time by the agent before any handler runs. The credential secret is stored encrypted in the control plane, persisted `0600` as `node-credential.json` inside the agent's identity generation, and never logged, cached in `cache.json`, or written to audit rows. The legacy shared bearer token (`x-chv-agent-token`) remains only as a single-host compatibility fallback for nodes/agents without a per-node credential; a node whose credential was revoked never falls back to it. The multi-host path uses a learned `NodeEndpoint::Tcp` and `NodeClient::connect_tcp`: mTLS with the node identity pinned to the node id, a dedicated control-plane client CA, revocation checks, and a required per-node credential (the legacy shared token is never sent). The agent loads its managed node-server identity and serves the TCP listener through `AgentServer::serve_tcp`. This transport is code-supported and lab-exercised, and per-node credentials are code-supported with unit/integration tests, but neither is qualified or supported. The separately exposed control-plane management API remains mTLS-protected.
- **Per-purpose secrets.** User session JWTs, console JWTs, the legacy agent bearer token, and credential encryption use distinct keys under `[secrets]`; they are never the single shared `jwt_secret` (which remains only the legacy migration master). The credential-encryption key also encrypts per-node agent credentials at rest. See [ADR-002](./specs/adr/002-control-plane-boundary.md#secret-separation-662).
- The control plane owns **desired state**; the agent owns **observed state** and converges toward desired state.
See ADR-002: [Control Plane to Node Boundary](./specs/adr/002-control-plane-boundary.md)

### Agent ↔ Hypervisor Trait Boundary (`chv-hypervisor-api`)

- `chv-agent-core` is **fully decoupled** from Cloud Hypervisor and depends strictly on the `HypervisorAdapter` trait in `chv-hypervisor-api`.
- Low-level VMM interaction (process supervision, REST API over Unix socket, PTY master allocation) is isolated in `chv-agent-runtime-ch`.
- Alternative VMM backends (such as O3K or OpenStack Nova drivers) implement `chv_hypervisor_api::HypervisorAdapter` and `cellhv_core_executor::CoreVmRuntime`. Neither `chv-agent-core` nor `cellhv-core-*` needs modification.

### Agent ↔ Storage / Network

- The target architecture has `chv-agent` communicate with the node-local Volvisor service through its
  versioned authenticated internal API, and with `chv-nwd` via local gRPC.
  During the ownership transition it may also call `chv-stord` for volumes
  explicitly marked as legacy-owned. Volvisor and `chv-stord` must never
  independently mutate the same volume.
- These daemons may be upgraded independently inside a compatibility matrix, but the default is a bundle-tested node release.

See ADR-001: [Node Runtime Split](./specs/adr/001-node-runtime-split.md)

### Web UI ↔ Backend

- The browser talks **only** to the control-plane backend-for-frontend (BFF) HTTP service (`chv-webui-bff`).
- Direct browser access to `chv-agent`, Volvisor, `chv-stord`, `chv-nwd`, or Cloud Hypervisor APIs is forbidden.

See ADR-044: [WebUI Architecture Boundary](./specs/adr/044-webui-architecture-boundary.md)

## Data Flow

### VM Creation (Happy Path)

```
User (Web UI)
    │ POST /api/v1/vms
    ▼
chv-controlplane (BFF)
    │ validate, quota check, assign node
    ▼
SQLite (desired_state, operation_journal)
    │
    ▼
Reconcile loop (target after Volvisor integration)
    │ gRPC CreateVm
    ▼
chv-agent
    │ 1. Volvisor: prepare/attach; existing volumes remain on chv-stord until ownership migration
    │ 2. call chv-nwd   (ensure network)
    │ 3. call cloud-hypervisor (vm.create)
    ▼
Observed state streamed back ──► SQLite ──► Web UI polling
```

### Serial Console and Boot Logs

```
Browser ──► wss TLS edge ──► BFF /ws/vms/{node_id}/{vm_id}/console
                                    │ existing control-plane -> agent channel
                                    ├─ multi-host: mTLS gRPC :9443 ([agent.grpc])
                                    └─ single-host: Unix socket
                                    ▼
                              chv-agent ConsoleService ──► PTY / console.log ──► Cloud Hypervisor
```

Remote serial console and boot-log use the **existing** control-plane → agent
mTLS gRPC transport (`[agent.grpc]`, default `:9443`) on multi-host and the
existing Unix socket on single-host, bridged by the BFF behind the TLS edge.
There is **no new node port**. The BFF-issued console URL is same-origin
`/ws/vms/{node_id}/{vm_id}/console`; nginx proxies that path unchanged to the
BFF on `127.0.0.1:8080`. Direct binary `[http_tls]` supports basic WebUI/API
only; browser and `chvctl` serial console and boot-log access require the
installed proxy-only nginx TLS edge (#1345), and the edge alone does not enable
or qualify the managed relay. The BFF validates the user session/ticket, resolves and
authorizes the VM owner (`require_vm_owner`), checks that the path `node_id`
matches the VM's live owning node, enforces per-VM/user/node caps and frame
limits, and forwards console frames over the agent's gRPC `ConsoleService`.

The BFF mints a short-lived (60-second TTL), single-use, node-scoped console
ticket with `aud = "chv:console"` and a unique `jti` nonce and returns it
separately from the console URL; the UI offers it in the
`Sec-WebSocket-Protocol` header, never in the URL. The control plane signs it
with a CP-only Ed25519 (`EdDSA`) keypair as node-bound claims (`node_id`,
`aud`, `jti`, `vm_id`); each agent holds only the public verification key and
no signing material. Legacy HS256 remains single-host/loopback compatibility
only when no hardened keys are configured and is not accepted by a hardened
agent or for the managed relay. Default installations do **not** generate or
configure these keys; operators must provision the control-plane private key
(`[secrets] console_ticket_signing_key_path`) and matching agent public key
(`[secrets] console_ticket_verify_key_path`) before the managed
console/boot-log path is available (see [`docs/OPERATIONS.md`](OPERATIONS.md)).
The agent revalidates the ticket audience, exact node binding, VM/PTY,
replay/capacity/rate limits, and its mTLS/credential identity before bridging
to the VM PTY. A boot-log read uses a separate `aud = "chv:console-log"`
ticket so the interactive ticket `jti` stays single-use.

Boot logs take the separate BFF path `POST /v1/vms/console`: after the owner
check, the BFF mints a `chv:console-log` ticket and calls the owning node's
`ReadBootLog` RPC through the existing `NodeClientPool`/agent transport (UDS on
single-host, mTLS TCP on multi-host). It reads the owning node's bounded
`console.log` tail through the agent — **not** a control-plane-local
`agent_runtime_dir` filesystem read. The agent bounds the response (at most
256 KiB raw / 500 lines), reports truncation/log-present metadata, and returns
`{vm_id, content, lines}` to the BFF, which requires the response `vm_id` to
match the requested VM.

The managed relay is gated on hardened ticket signing plus a wired BFF
transport and the node advertising the `console.rpc-v1` capability (reported
in agent inventory). In the default configuration (legacy direct mode off),
missing signing/transport/capability, old agents, and boot-log reads all fail
closed with typed `503 CONSOLE_ROUTE_UNAVAILABLE`; the default path never
selects a direct `:8444` URL. Legacy direct mode is honored only when the
operator explicitly enables `console_legacy_direct_enabled = true` (default
`false`) and configures a valid `agent_ws_address`; `?proxied=false` explicitly
requests that opt-in legacy URL. An invalid address is a typed refusal, not a
fallback.

`console_bind = "127.0.0.1:8444"` remains the loopback default on all-in-one
and node roles and must **not** be exposed. Legacy/direct mode is opt-in only:
with `console_legacy_direct_enabled = true`, an explicit `agent_ws_address`
makes the BFF return a direct browser `ws(s)://.../vms/{vm_id}/console` URL
(when `?proxied=false` is requested or the managed gate is off), and legacy nginx
`/etc/nginx/conf.d/chv-console-backends.conf` `map $request_uri $ws_backend`
entries route `/ws/vms/{node_id}/...` directly to per-node `IP:8444` backends.
Both are preserved for compatibility, discouraged, not configured/required by
default, and carry plain HTTP/WS listener/TLS/firewall burden for the operator.
Only the existing management mTLS port (`:9443`) may be reachable from the
control plane to nodes, restricted to the control-plane/management network;
never open `8444` remotely for this feature (ADR-029).

The multi-host managed bridge is **`[CODE-SUPPORTED, UNQUALIFIED]`** until
live qualification evidence exists (single-host UDS and multi-host mTLS,
cross-node ticket rejection, replay/revocation/credential rotation, old-agent
refusal, VM stop/delete drain, reconnect/backpressure, and no-`:8444` firewall
evidence). Do not overclaim qualification.

This console path is **serial-only**. Pinned Cloud Hypervisor v53 in this tree
does not provide an emulated graphical VGA/display or VNC/SPICE endpoint, and
graphical display support requires a separate display/VFIO architecture
decision; VGA remains explicitly out of scope. The console's **Restart
instance** control is a convenience entry point for the audited VMM-level
restart mutation (`restart` → `RebootVm`), with confirmation and the same
role/power-state gating as other VM actions. It is not Ctrl-Alt-Del, may
interrupt a running guest, and never synthesizes a keyboard reset sequence
over serial.

## State Machines

### Node State

Nodes progress through explicit states before they are schedulable:

`Discovered` → `Bootstrapping` → `HostReady` → `StorageReady` → `NetworkReady` → `TenantReady`

Only `TenantReady` nodes receive new VMs. Nodes may also enter `Degraded`, `Draining`, `Maintenance`, or `Failed`.

#### Drain Evacuation Flow

When a node enters `Draining` (via `chvctl node drain` or the BFF API):

> **Qualification status:** The drain flow is code-supported but unqualified.
> No qualified path exercises node-drain evacuation.

1. Scheduling is paused on the node (no new VMs placed).
2. The agent reconcile loop detects `Draining` state and iterates running VMs.
3. The agent issues a migration request to the control plane for each VM. It tracks requests in `drain_requested_vms` to avoid duplicates.
4. When `vm_count` reaches 0 (all VMs evacuated or stopped), the node transitions to `Maintenance`.
5. After maintenance, an operator marks the node `TenantReady` to resume scheduling.

Implementation: `Reconciler` in `crates/chv-agent-core/src/reconcile.rs` handles the `NodeState::Draining` arm.

In core-managed (single-authority) mode the drain flow is deliberately
different: the reconcile loop is observe-only, issues **no** migration
requests (the control plane, not the agent, owns re-homing), and blocks the
`Draining` → `Maintenance` transition while any desired-Running or
undecodable fragment remains. A blocked drain raises a `drain_blocked`
control-plane alert on change; the control plane must re-home the VMs before
the node can reach `Maintenance`. **Truthful status:** that control-plane
re-home path is not implemented yet, so core-managed drain remains
fail-closed/blocked and is tracked as an open parity gap in
[ADR-050](./specs/adr/050-retire-legacy-authority.md) /
[`legacy-authority-retirement.md`](./specs/ops/legacy-authority-retirement.md).

See ADR-003: [Node State Machine](./specs/adr/003-node-state-machine.md)

### Task State

Every mutating action creates a task record with states:

`queued` → `running` → (`succeeded` | `failed` | `cancelled`)

Tasks are first-class UI objects; users can inspect progress, cancel queued tasks, and view history.

## Storage Datapath

CHV selects Volvisor as its storage lifecycle and provider authority. CHV keeps
the tenant API, tenant-visible volume IDs, and VM desired state; `chv-agent` is
the node integration point and remains the only component that calls Cloud
Hypervisor. Volvisor owns provider-side volume records and generations,
capabilities, capacity/health, and storage-side fencing.
This is the target architecture; Volvisor is a prototype and its capabilities
are not enabled for tenants until each CHV integration passes its qualification
gates. See [ADR-028](./specs/adr/028-volvisor-storage-orchestration.md) and
the [adoption plan](./plans/2026-10-13-volvisor-storage-adoption.md).

The selected fast path remains host-side; adopting Volvisor does not require a
storage VM or a mandatory NBD proxy. Current storage behavior remains on
`chv-stord` until the agent adapter and explicit volume-owner transition are
implemented. New Volvisor-backed classes can be enabled only after their
provider and CHV integration are qualified:

- `native-local` (initial integration target: LVM)
- `ceph-rbd` (later, existing Ceph cluster adapter)
- `nearline-replicated` (later, after replication and fencing qualification)
- Existing raw/qcow2 and other legacy classes remain on `chv-stord` until an explicit migration.

After the owner transition is implemented, `chv-stord` serves only volumes
explicitly marked as legacy-owned. Volvisor-backed volumes use advertised
capabilities and fail closed when a requested class or policy is unavailable.
The Web UI and `chvctl` continue to call CHV APIs; Volvisor is not a second
tenant-facing control plane.

Per-class support lifetimes and owners, the interim `nfs` sunset (including
its proposed 2027-12-31 calendar backstop), the stord iSCSI/Ceph disposition,
and the gate for starting Volvisor integration relative to cluster-1.0 are
consolidated in
[ADR-049](./specs/adr/049-storage-class-roadmap.md). That record is roadmap
policy, not qualification evidence.

The former storage-VM / NBD model remains rejected for the native-local
foreground path.

### Migration Security Model

Storage migration between nodes is secured with mandatory mTLS:

- **mTLS enforcement**: `MigrationSender` rejects plaintext connections. If `tls_config` is not provided, `start_migration()` returns `FAILED_PRECONDITION`. There is no fallback to `http://`.
- **Certificate validation**: The sender presents the node certificate issued by the CP CA and validates the destination's certificate against the same CA.
- **Backpressure**: The receiver can send `Backpressure` messages with a `slow_down_factor`. The sender inserts throttle sleeps proportional to this factor between chunk sends.
- **Flow control**: A sliding send window (default 128 unacknowledged chunks) prevents memory exhaustion on either side.
- **MigrationReaper**: A background task (`crates/chv-controlplane-service/src/migration_reaper.rs`) scans every 60s for migrations stuck beyond 2 hours and force-transitions them to `Failed`.

Current status: quiescent-volume (single-writer) disk migration is qualified. M4.6 exercised it between two `chv-stord` instances over mTLS on a single host ([evidence](./evidence/production-readiness/v0.3.0-rc1/04-real-host-qualification/m4.6-migration.md)). Concurrent-write ("live") migration remains unproven (issue #394) and is refused: the API and `chvctl` require `--pause-first` until it is ([#656](https://github.com/o3kio/chv/issues/656)). The control-plane-orchestrated `migrate_vm` path is outside the qualified surface.

Implementation: `crates/chv-stord-core/src/migration/sender.rs`

See ADR-004: [Storage Datapath Model](./specs/adr/004-storage-datapath.md)

## Network Service Model

MVP-1 uses Linux bridge + netns + veth + nftables via a host-side `chv-nwd` daemon. Advanced features:

- Kernel VXLAN overlay networking with explicit FDB cleanup on VM detach
- eBPF policy and rate-limit enforcement only; eBPF is not the VXLAN datapath
- VXLAN teardown via `delete_topology` (cleans up VXLAN interfaces)

See ADR-005: [Network Service Model](./specs/adr/005-network-service-model.md)

## Partition and Autonomy

During control-plane outages, nodes preserve runtime state and allow limited local operations (self-heal, VM stop/reboot). They deny new VM creation, migrations, and destructive topology mutations. Upon reconnection, nodes converge back to the control-plane desired state.

### Partition Reconnect Flush

When an agent detects that it has reconnected to the control plane after a partition (state transitions from `Disconnected` to `Connected`), it flushes all pending messages queued during the outage. The flush is ordered and atomic per message. A failed dispatch leaves the remaining messages queued for the next attempt. The queue is also drained on every agent tick (~5 s) while connected, so messages queued by always-on reporters (e.g. migration progress) are delivered during stable connections without waiting for a reconnect; each dispatch is bounded by a 10 s deadline.

Implementation: `drain_pending_control_plane_queue` in `crates/chv-agent-core/src/control_plane.rs`. Pending messages are stored in `NodeCache::pending_control_plane_messages`.

See ADR-006: [Partition and Autonomy Policy](./specs/adr/006-partition-policy.md)

## Upgrade and Rollback

ADR-007 defines the policy: bundle-tested node releases by default, selective component upgrades only inside a compatibility matrix, and one-step rollback to the previous tested bundle. The ADR scopes the matrix over the control plane, the node daemons, Cloud Hypervisor, and host helper tools. The implemented gate checks `chv-agent`, `chv-stord`, and `chv-nwd` versions from `node_inventory`.

### Upgrade orchestration

> **Qualification status:** The surfaces below are code-supported but
> unqualified. No qualified path exercises them. No automated end-to-end
> upgrade flow exists (the dead `chvctl upgrade` surface was removed via
> issue #427).

The former control-plane upgrade stack (`UpgradeOrchestrator`, `SystemdNodeUpgrader`) was deleted as dead code in PR #213. No automated agent binary-swap path survives. ADR-007 defines bundle policy; it does not describe a swap mechanism. The surviving surfaces are:

| Surface | Behavior | Code |
|---------|----------|------|
| Compatibility-matrix boot gate | Refuses control-plane startup when enrolled node versions violate the matrix | `cmd/chv-controlplane/src/bootstrap.rs` |
| `DrainNode` handler | Pauses scheduling on a node and starts evacuation | `crates/chv-agent-core/src/agent_server.rs` |
| `EnterMaintenance` handler | Moves a drained node into `Maintenance` | `crates/chv-agent-core/src/agent_server.rs` |

The boot gate is operator-opt-in via `CHV_COMPAT_MATRIX_PATH`. Once opted in, it fails closed: a boot-time inventory query failure refuses startup instead of bypassing the gate. The BFF wires `drain` and `enter_maintenance` node actions to the handlers above (`crates/chv-controlplane-service/src/bff_mutations.rs`).

The `chvctl upgrade` subcommands were removed (issue #427). They targeted `/v1/upgrades` BFF routes that were never registered — the routes' backing control-plane upgrade stack (`UpgradeOrchestrator`, `SystemdNodeUpgrader`) was deleted as dead code in PR #213, so the subcommands could only fail at runtime with a 404. No automated upgrade surface exists; node upgrades are a manual procedure.

See ADR-007: [Upgrade and Rollback Policy](./specs/adr/007-upgrade-rollback.md)

## Resilience

### Circuit Breaker

Node communication from the control plane is protected by a circuit breaker (`crates/chv-controlplane-service/src/circuit_breaker.rs`). States: `Closed` (normal) → `Open` (reject immediately after N failures) → `HalfOpen` (probe). Defaults: 5 failures to trip, 30s recovery timeout, 3 successful probes to close.

The `with_circuit_breaker()` helper wraps any async operation and automatically records success/failure. When open, calls return `ChvError::BackendUnavailable` without attempting the RPC.

### Deep Health Checks

The `GET /health/deep` endpoint reports component-level health:

- **database**: SQLite connectivity with latency measurement
- **agent_socket_dir**: Agent runtime directory exists and is readable
- **agent_connectivity**: Can establish a Unix socket connection to at least one agent

Status values: `healthy` (all pass), `degraded` (DB pass but agent issues), `unhealthy` (DB fail). Degraded returns HTTP 200 (still serving); unhealthy returns 503.

## Current Implementation Phase

**Phase:** Early-to-MVP transitioning to stability  
**Roadmap:** [`../PHASED_IMPLEMENTATION_PLAN.md`](../PHASED_IMPLEMENTATION_PLAN.md)  
**Gap analysis:** [`./GAP_ANALYSIS.md`](./GAP_ANALYSIS.md)

### What Works

- VM lifecycle (create, start, stop, reboot, delete) via desired-state reconciliation
- Node enrollment with mTLS and bootstrap tokens
- Certificate authority with optional CA-backed issuer
- SQLite repositories with desired/observed state tracking
- Operation journal with idempotency
- Prometheus metrics endpoint
- Web UI dashboard, VM list/detail, events, images, networks, storage pools
- Serial console backend (WebSocket → PTY → Cloud Hypervisor)
- Hypervisor settings DB + BFF (orchestrator merge partially wired)
- Basic CI (GitHub Actions)
- Compatibility-matrix boot gate and drain/maintenance handlers (code-supported, unqualified)
- Storage migration with mTLS enforcement, backpressure, and flow control; quiescent-volume (single-writer) migration is qualified (M4.6), concurrent-write migration remains unproven (#394)
- Circuit breaker on node communication
- Deep health checks (database, agent socket, agent connectivity)
- Migration reaper (auto-fails stuck migrations after 2h)
- Drain evacuation on node drain (code-supported, unqualified in legacy mode; core-managed mode is fail-closed/blocked pending a control-plane-driven re-home path tracked in ADR-050)
- Partition reconnect flush (pending messages delivered on reconnect)
- eBPF policy scope defined for policy/rate limiting; kernel VXLAN remains the overlay datapath
- FDB cleanup on VM detach
- VXLAN teardown on topology delete

### Remaining Gaps

| Area | Gap | Priority |
|------|-----|----------|
| Backend | Tenant backup/restore: **not implemented — API/UI hard-fenced (`501 NOT_IMPLEMENTED`)**; tenant-data protection is the operator's responsibility. Control-plane replication/recovery ([ADR-051](specs/adr/051-active-passive-control-plane-replication.md), E14) is design-only; current CP recovery is manual fenced backup/restore of DB + key + PKI, consistent with [DEPLOYMENT-ARCHITECTURE.md](DEPLOYMENT-ARCHITECTURE.md) UC-9 | P2 |
| Backend | Concurrent-write disk migration unproven (issue #394); control-plane-orchestrated migration path unqualified | P1 |
| Backend | iSCSI and Ceph RBD storage backend adapters planned, not production-complete | P2 |
| UI | 23 legacy `.svelte` components remain above 300 lines (largest: `login/+page.svelte` at 385, `FilterBar.svelte` at 373). The issue #1053 targets are all below the limit; `npm run check` runs `scripts/check-svelte-size.mjs`, which rejects new violations and growth of allow-listed legacy files | P2 |

## Technology Choices

| Layer | Technology | Rationale |
|-------|-----------|-----------|
| Backend language | Rust | Memory safety, async performance, single-binary deployments |
| Database | SQLite | Zero-config, embedded, sufficient for early phase; migration path to PostgreSQL documented |
| Frontend | SvelteKit + TailwindCSS | Compile-time optimizations, minimal runtime, design-token-friendly |
| RPC | gRPC / protobuf | Strong contracts, streaming, generated bindings |
| BFF HTTP | axum | Rust-native, async, integrates with tonic stacks |
| Metrics | Prometheus | Industry standard, pull-based, low overhead |
| VMM | Cloud Hypervisor | Modern, Rust-based, KVM-only, minimal attack surface |

## Related Documents

- [Architecture Decision Records](./specs/adr/)
- [Component Specifications](./specs/component/)
- [Phased Implementation Plan](../PHASED_IMPLEMENTATION_PLAN.md)
- [Deployment Guide](./DEPLOYMENT.md)
- [Operations Guide](./OPERATIONS.md)
- [Design System](../DESIGN.md)
