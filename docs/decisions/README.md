# Architecture Decision Records (ADRs)

This directory indexes all Architecture Decision Records for CHV. The canonical storage location is [`docs/specs/adr/`](../specs/adr/); this file provides a quick-reference index.

## Core ADRs

| ADR | Title | Status | Summary |
|-----|-------|--------|---------|
| [ADR-001](../specs/adr/001-node-runtime-split.md) | Node Runtime Split | **Accepted** | Defines `chv-agent` (orchestrator), `chv-stord` (storage), `chv-nwd` (network), and `cloud-hypervisor` (VMM) as separate node-side daemons. Forbids collapsing storage/network into the agent. |
| [ADR-002](../specs/adr/002-control-plane-boundary.md) | Control Plane to Node Boundary | **Accepted** | Control plane communicates only with `chv-agent`: single-host uses Unix-socket gRPC with a peer-UID check and a per-node agent credential (#1054; legacy shared bearer token only as single-host compatibility fallback); explicitly configured multi-host uses TCP/mTLS with certificate identity plus a required per-node credential (code-supported, unqualified; ADR-029). Cloud Hypervisor is local-only. Control plane owns desired state; nodes report observed state. |
| [ADR-003](../specs/adr/003-node-state-machine.md) | Node State Machine | **Accepted** | Defines explicit node states (`Discovered` → `TenantReady`) and scheduling rules. Only `TenantReady` nodes are schedulable. |
| [ADR-004](../specs/adr/004-storage-datapath.md) | Storage Datapath Model | **Accepted** | Rejects storage-VM/NBD for MVP-1 in favor of host-side `chv-stord`. Defines supported storage classes and runtime limits. |
| [ADR-005](../specs/adr/005-network-service-model.md) | Network Service Model | **Accepted** | Defers network-VM approach; `chv-nwd` is a host-side Linux bridge/netns/veth/nftables daemon. Defers eBPF and distributed overlay. |
| [ADR-006](../specs/adr/006-partition-policy.md) | Partition and Autonomy Policy | **Accepted** | Defines node behavior during control-plane outages: preserve runtime, allow limited local ops, deny destructive mutations, converge on reconnection. |
| [ADR-007](../specs/adr/007-upgrade-rollback.md) | Upgrade and Rollback Policy | **Accepted** | Mandates bundle-tested node upgrades with one-step rollback. Tracks versions for control plane, all node daemons, Cloud Hypervisor, and host helpers. |
| [ADR-008](../specs/adr/008-error-handling-patterns.md) | Error Handling Patterns | **Accepted** | Structured errors via `chv-errors`; no panics in service code; graceful mutex poison recovery; explicit gRPC/HTTP mapping. |
| [ADR-009](../specs/adr/009-logging-and-observability.md) | Logging and Observability | **Accepted** | `tracing` for structured logging; no `println!` in library crates; secret redaction; Prometheus metrics endpoint. |
| [ADR-010](../specs/adr/010-async-runtime-safety.md) | Async Runtime Safety | **Accepted** | `tokio::sync::Mutex` in async contexts; `std::sync::Mutex` only in sync helpers with graceful poison handling; minimize lock scope. |
| [ADR-011](../specs/adr/011-single-node-controlplane.md) | Single-Node Control Plane with SQLite | **Accepted — amended by ADR-051** | One active control plane per cluster (~20 nodes), SQLite WAL as sole persistence, no automatic HA/leader election. Running workloads survive CP outage via agent NodeCache and partition autonomy (ADR-006). ADR-051 (design-only) permits one passive, non-serving SQLite replica and verified snapshots with manual fenced promotion; DR no longer relies on raw DB copy alone. |
| [ADR-012](../specs/adr/012-disk-migration-precopy.md) | Block-Level Disk Migration (Pre-Copy) | **Accepted** | Live VM migration uses block-level pre-copy disk replication coordinated with Cloud Hypervisor's memory migration. Defines phases, convergence criteria, and rollback. |
| [ADR-013](../specs/adr/013-network-overlay-vxlan-ebpf.md) | Network Overlay (VXLAN + eBPF Policy) | **Accepted — partially superseded by ADR-021** | Multi-node networking uses VXLAN overlay with kernel datapath and eBPF for security policy. Extends ADR-005's host-side `chv-nwd` model with `TopologySpec`, `VtepEndpoint`, `SecurityPolicy`, `RateLimitPolicy`. |
| [ADR-014](../specs/adr/014-api-evolution.md) | API Evolution and Compatibility | **Accepted** | Proto/gRPC compatibility rules (no field-number reuse, additive evolution), `buf` lint/breaking CI gate, naming-rule deferrals tracked, pagination and error contract. |
| [ADR-015](../specs/adr/015-layered-ecosystem-compatibility.md) | Evidence-Driven Ecosystem Integration Strategy | **Proposed** | Time-boxes OpenStack discovery and leaves libvirt versus native adapter choices provisional. Defers CloudStack and OpenNebula until the Core authority and first OpenStack path are stable. |
| [ADR-016](../specs/adr/016-evolve-chv-agent-into-cellhv-core.md) | Evolve `chv-agent` into CellHV Core | **Accepted** | The existing `chv-agent` evolves in place into the standalone Core runtime. No parallel `cellhvd`, state store, operation engine, or VM authority is introduced. |
| [ADR-017](../specs/adr/017-core-compatibility-invariants.md) | Core Compatibility Invariants | **Accepted** | Locks native Core authority, Cloud Hypervisor as the Core 1.0 VMM, truthful VMM identity, independent compatibility axes, and evidence-backed support claims. Other VMMs are outside the active programme. |
| [ADR-018](../specs/adr/018-libvirt-delegation-over-core-api.md) | Optional Libvirt Delegation Over the CellHV Core API | **Proposed** | If productised, libvirt compatibility is an optional adapter outside `chv-agent` Core that uses only the versioned public Core API. `chv-agent` remains the sole lifecycle and Cloud Hypervisor process authority. |
| [ADR-019](../specs/adr/019-stable-core-host-identity-and-nodecache-authority.md) | Stable Core Host Identity and NodeCache Authority Modes | **Proposed** | A Core host keeps one opaque `HostId` resolved with strict precedence (existing Core DB, importable NodeCache, configured seed, generated UUID) and never replaced afterward. NodeCache authority modes freeze the VM-authoritative projection in Core mode. |
| [ADR-020](../specs/adr/020-per-vm-systemd-supervision-and-exclusivity.md) | Per-VM Systemd Supervision and Exclusivity | **Proposed** | Proposes per-VM systemd units as a supervision and exclusivity boundary for Cloud Hypervisor processes. Systemd supervises processes only; `chv-agent` retains all VM lifecycle authority. |
| [ADR-021](../specs/adr/021-stretched-l2-vxlan-her-wireguard-fabric.md) | Stretched-L2 Fabric (VXLAN Head-End Replication over WireGuard) | **Accepted** | Tenant networks behave as one literal L2 segment (shared VLAN) across all nodes: ARP/DHCP/BUM traverse via VXLAN head-end replication to enrolled peers, with kernel MAC learning; inter-site transport is an encrypted WireGuard mesh (`wg-chv` in a `chv-fabric` netns, per-host keys provisioned at enrollment). Partially supersedes ADR-013's `nolearning`/no-BUM and encryption-non-goal decisions; keeps ADR-013's eBPF policy role and proto surface. |
| [ADR-022](../specs/adr/022-dual-vm-boot-model.md) | Dual VM Boot Model: Firmware Boot and Direct Kernel Boot | **Proposed** | Defines explicit `firmware` and `direct_kernel` VM boot modes, content-addressed boot artifacts, runtime-only path resolution, no silent fallback, and separate real-KVM qualification for direct kernel boot. |
| [ADR-023](../specs/adr/023-netbox-projection.md) | NetBox Projection as a Bounded Downstream Inventory Adapter | **Accepted** (implemented 2026-10) | Projects applied CHV architectures into NetBox as a one-way, idempotent downstream copy via a `chv-netbox-adapter` crate in the management layer. Ownership is carried only by `chv_*` custom fields; foreign objects are never written; projection failure never affects apply results; no delete by default. |
| [ADR-024](../specs/adr/024-netbox-test-doubles-and-demo-gate.md) | NetBox Test Doubles and the Plain-HTTP Demo Gate | **Accepted** (implemented 2026-10) | Adds a dev-only stateful NetBox simulator (`chv-netbox-sim`) with golden fixtures and `__`-prefixed test-control endpoints; real-NetBox qualification runs the same scenarios on demand/weekly as a drift tripwire; the demo harness's plain-HTTP escape hatch is double-gated (compile feature + runtime env) and never shipped. |
| [ADR-025](../specs/adr/025-native-monitoring-architecture.md) | Native Monitoring Without a Mandatory Stack | **Proposed** | Read-only Core sampling, truthful metrics, native BFF dashboards, bounded monitoring storage; external monitoring remains optional. |
| [ADR-026](../specs/adr/026-optional-monitor-agent-and-guest-identity.md) | Optional Guest Monitoring Agent and Identity | **Proposed** | Opt-in Linux agent for guest OS checks, authenticated enrollment, bounded local plugins, and future vsock; no VM authority. |
| [ADR-027](../specs/adr/027-monitoring-history-alerts-and-export.md) | Monitoring Storage, Alerts, and Optional Export | **Proposed** | Isolated bounded time-series history, native alert state, secure notifications, and optional external metrics backend. |
| [ADR-028](../specs/adr/028-volvisor-storage-orchestration.md) | Adopt Volvisor for CHV Storage Orchestration | **Accepted; runtime integration pending** | Volvisor owns provider-side volume state, provisioning, and storage lifecycle; CHV keeps the tenant API, VM desired state, and scheduling. All node storage mutations still flow through `chv-agent`. |
| [ADR-029](../specs/adr/029-multi-host-dispatch.md) | Multi-Host Dispatch: Opt-In Agent gRPC over mTLS | **Accepted; P1 transport implemented — code-supported and lab-exercised, not qualified or supported** | Adds an optional TCP/mTLS agent listener for multi-host dispatch while keeping the Unix socket as the default and the qualified/supported single-host path. Plaintext and optional-client-auth listeners are forbidden. |
| [ADR-030](../specs/adr/030-cluster-topology-and-control-plane-availability.md) | Cluster Topology and Control-Plane Availability | **Proposed — amended by ADR-051** | Defines a single active control plane plus 3–5 qualified workers (soft bound 20), persistent cluster identity/epoch, membership/liveness/quorum invariants, and (as amended) active-passive SQLite replication with verified snapshots and manual fenced promotion. |
| [ADR-031](../specs/adr/031-shared-storage-migration-substrate.md) | Shared-Storage Migration Substrate: the Interim `nfs` Class | **Proposed** | Defines a proposed, time-boxed interim `nfs` class using operator-mounted NFS v4.1 (with a constrained v3 fallback) at one absolute path on every host as the v1 live-migration substrate. No NFS support is claimed until qualification gates pass. |
| [ADR-032](../specs/adr/032-cluster-network-vlan-model.md) | Cluster Network and VLAN Model | **Proposed** | Adds a per-network `vlan_id` (`1–4094` or explicitly untagged), access-mode host uplinks, and the L2 rules required for multi-host migration. |
| [ADR-033](../specs/adr/033-live-migration-shared-storage.md) | Live Migration on Shared Storage (Memory-Only Cutover) | **Proposed** | Adds a `shared_storage_memory` migration mode that skips disk pre-copy when every volume is on validated shared storage, while leaving `local_precopy` unchanged. |
| [ADR-034](../specs/adr/034-ha-fencing-and-failure-recovery.md) | HA-Lite: Fencing and Failure Recovery | **Superseded by ADR-051** | Historical only: proposed VM host failover gated on IPMI/Redfish fencing, shared storage, and quorum. Replaced by active-passive control-plane replication (no automatic host/VM failover). |
| [ADR-035](../specs/adr/035-rolling-upgrade-and-cluster-compatibility.md) | Rolling Upgrade and Cluster Compatibility | **Proposed** | Adds component version/capability handshakes, an N-1 compatibility matrix, and a cluster rollback model based on backup restore plus reinstall. |
| [ADR-036](../specs/adr/036-backup-and-restore-architecture.md) | Backup and Restore Architecture | **Proposed** | Defines crash-consistent per-VM volume-group backups with VM metadata; tenant backup remains hard-fenced. Control-plane state recovery is owned separately by ADR-051 (verified bundles/replication), not the tenant backup API. |
| [ADR-049](../specs/adr/049-storage-class-roadmap.md) | Storage Class Roadmap and Interim NFS Sunset | **Proposed** | Per-class owners and lifetimes for `local`, `lvm`, `nfs`, `iscsi`, and `ceph`; the interim NFS sunset trigger plus a proposed 2027-12-31 backstop; and the Volvisor integration start gate. Roadmap policy only; no evidence-tier change. |
| [ADR-050](../specs/adr/050-retire-legacy-authority.md) | Retire the Legacy Lifecycle Authority Mode | **Proposed** | Deprecates `authority_mode = "legacy"`, freezes new features on the legacy path with a fail-closed config fence, targets retirement at the 2027-06-30 gate, and requires the parity-gap checklist to close before code removal or `AgentAuthorityMode` collapse. Plan only; no removal or qualification claim. |
| [ADR-051](../specs/adr/051-active-passive-control-plane-replication.md) | Active-Passive Control-Plane SQLite Replication and Recovery | **Proposed** (design-only) | Replaces HA-lite host failover: one active CP SQLite writer plus one passive non-serving replica on a second host, verified encrypted bundles (DB + credential key + certs + cluster identity), checkpoint-safe commit-ordered stream with durable peer ack, optional S3 in v1 that can become mandatory later via `required = true` (RustFS reference; default-flip deferred), manual fenced `adopt --new-instance` promotion, and truthful WebUI sync status. |
| [ADR-052](../specs/adr/052-live-vm-cpu-memory-hotplug-reservations.md) | Live VM CPU and Memory Hotplug Reservations and Update Model | **Proposed** (design-only) | Defines create-time vCPU and memory hotplug reservations (`max_vcpus`, `max_memory_bytes`, ACPI-first / virtio-mem-optional), defaults and bounds, additive API/persistence/CAS direction, Core-journaled live resize with fail-closed unsupported/legacy behavior, guest qualification and default-off capability gates, and truthful reservation-vs-allocation UX. No live capability implemented or advertised. |
| [ADR-053](../specs/adr/053-online-volume-and-network-attachment.md) | Online Volume Resize, Disk Attach, and NIC Attach | **Proposed** (O2a volume-resize, O2b disk-attach, and O2c live NIC attach default-off implementations) | Defines explicit online intent, matching active-session safety, storage-then-device and port-then-device ordering, fail-closed old-peer behavior, and default-off capability gates (`online-volume-resize`, `online-volume-attach`, `online-nic-attach`) for running-VM volume growth, disk attach, and NIC attach. O2a implements online volume resize, O2b implements online disk attach, and O2c implements live NIC attach, each behind an internal default-false gate where the agent does not advertise the token and CP/BFF require exact `core-managed` authority plus an exact durable owning-node capability report (reusing CP migration `0107_node_feature_capabilities.sql`; no new Core/CP migration); all three are unqualified, no UI/CLI online controls exist, no guest-network/live-KVM qualification is claimed, and current stopped/offline behavior, stopped-only detach/replace, and canonical requests/digests remain unchanged. |
| [ADR-054](../specs/adr/054-virtio-balloon-and-memory-reclaim.md) | Virtio-Balloon and Memory Reclaim | **Accepted** (scoped live qualification) | Adds an opt-in per-VM virtio-balloon reclaim device (`balloon` absent = no device, byte-identical legacy payloads), strict zero-size/headroom validation, additive CP migration `0113_vm_balloon.sql`, live target resize through Cloud Hypervisor `vm.resize` with truthful configured/actual readback, admin-only BFF mutation and CLI controls, and no memory overcommit accounting. Scoped live evidence covers free-page-reporting RSS drop, inflate/deflate, same-host snapshot/restore, and same-host unix migration with shared memory and serial off; hugepage/shared-memory reclaim, other migration modes, and full-stack API/UI/CLI qualification remain open. |
| [ADR-055](../specs/adr/055-vm-performance-profiles.md) | VM Performance Profiles, CPU Topology, and Core Scheduling | **Proposed** (slices 1–2 implemented; slice 2 unqualified; slices 3–4 follow-ups, #1256 open) | Defines `standard`/`dedicated`/`numa-aligned` profiles and truthful scope; slice 1 adds only optional Cloud Hypervisor v53 `cpus.topology` and `cpus.core_scheduling` through durable Core/legacy definitions and `VmConfig`, with strict validation, boundary profile resolution (`standard` supported; `dedicated`/`numa-aligned` refused typed unsupported), exact payload emission only when configured, next-boot persistence, restore mismatch refusal, and explicit-placement migration refusal because no control-plane durable carrier/DB migration exists yet. Slice 2 implements the bounded, unqualified hugepage policy/accounting design from the 2026-12-27 amendment: explicit additive hugepage-size/carrier and tri-state boundary patch, host inventory, durable reservation accounting without a Core migration (retaining tombstones until cleanup/VMM-release proof), non-live-only Core/legacy update contract with atomic reservation deltas, node-local serialized materialization revalidation, the `hugepage-accounting` compatibility-matrix token with CP create/dispatch/update enforcement and typed legacy direct refusal, complete node→CP refusal mapping, shared terminal status/phase classification for update blocking, CP preflight limited to inventory-based fast-fail with node Core admission authoritative, cross-node migration only (same-node hugepage transfer out of scope), and the nested-KVM evidence plan. No host CPU pinning/allocation, scheduler exclusivity, NUMA, live hotplug, migration re-pin, or hugepage live qualification is claimed; #1256 stays open. |
| [ADR-056](../specs/adr/056-migration-memory-stream-tls.md) | Native TLS for the Cloud Hypervisor Migration Memory Stream | **Accepted** (implemented fail-closed in #1246; unqualified) | Requires Cloud Hypervisor v53 native mTLS via `tls_dir` for every `tcp:` memory migration (no unencrypted fallback), using a dedicated migration CA and agent-local CSR-issued identities materialized under confined `0700`/`0600` per-migration runtime directories. Refuses missing/malformed/expired/mismatched material fail-closed before journaling/`migration_intent`, defines rotation/cleanup and attributable handshake-failure behavior with the source running/resumable only under observed proof, and keeps D-CL7 network isolation mandatory. `unix:` same-node migration and the stord disk channel are unchanged. Implementation is fail-closed but **unqualified**: pinned CH v53 runtime assumptions and nested-KVM packet-capture evidence remain required before any encrypted-migration claim. |
| [ADR-057](../specs/adr/057-graphical-console-proxy.md) | Graphical Console Proxy for Cloud-Image Guests | **Proposed** (design-only) | Selects an authenticated `chv-agent` WebSocket-to-TCP proxy to guest-side VNC (`5900..=5909`, `noVNC`) and RDP (`3389`, `IronRDP` WASM) for v1, minted via `POST /v1/vms/:vm_id/graphical-console-session` with `AuditTicket` outbox auditing, HS256 JWT (`aud = chv:gfx-console`, 60s TTL, single-use `jti`, `Sec-WebSocket-Protocol` only), and fail-closed anti-SSRF guest IP resolution through `chv-nwd` `ResolveVmAddress`. Designates `virtio-vsock` for future isolated networks and defers `vhost-user-gpu` behind an upstream Cloud Hypervisor gate. |
| [ADR-058](../specs/adr/058-console-trust-and-enrollment-hardening.md) | Per-Node Console Trust, Joined-Node Enablement, and Enrollment Secret Retirement | **Proposed** (decision/threat-model preparation only; not accepted or implemented) | Evaluates options and recommends (unapproved) a CP-only per-node console signing/verification-key target, key rotation/revocation and ticket audience/claim schema; joined-node `console_enabled=false`/no-`jwt.secret`/no-CP-minted-node-key invariants; token-only WebUI CSR migration and bounded legacy bootstrap/`/internal/bootstrap-token` retirement; no `:8444`/new node port; fail-closed `503 CONSOLE_ROUTE_UNAVAILABLE`; and nginx-free direct-CP serial-console proof or explicit limitation disposition. Includes threat model, stop conditions, and open maintainer decisions; changes no behavior, defaults, claims, or issue state. |

## Web UI ADRs

| ADR | Title | Status | Summary |
|-----|-------|--------|---------|
| [ADR-043](../specs/adr/043-webui-product-principles.md) | WebUI Product Principles | **Accepted** | 7 principles: cluster-first nav, tasks as first-class, legible state, no browser-to-node coupling, progressive depth, predictable mutation UX, private-cloud-first usability. |
| [ADR-044](../specs/adr/044-webui-architecture-boundary.md) | WebUI Architecture Boundary | **Accepted** | Browser talks only to the control-plane backend-for-frontend (BFF). Direct access to `chv-agent`, `chv-stord`, `chv-nwd`, or Cloud Hypervisor APIs is forbidden. |
| [ADR-045](../specs/adr/045-webui-navigation-model.md) | WebUI Navigation Model | **Superseded by ADR-048** | Primary navigation hierarchy and detail-page tab structure. |
| [ADR-046](../specs/adr/046-webui-task-and-state-model.md) | WebUI Task and State Model | **Accepted** | Tasks and state are first-class UI objects. Every mutation creates a task. Defines task states and resource health states. |
| [ADR-047](../specs/adr/047-webui-design-system-direction.md) | WebUI Design System Direction | **Accepted** | Modern but restrained, enterprise-serious, light-mode first, high information density, border-first surfaces, strong typography. Avoids copying Proxmox/Xen Orchestra visually. |
| [ADR-048](../specs/adr/048-webui-navigation-revised.md) | Revised WebUI Navigation Model (Cloud/Hosts/Instances) | **Accepted** | Supersedes ADR-045. Operator-facing taxonomy: Default Cloud → Hosts → Instances. Renames Nodes→Hosts and Virtual Machines→Instances to match private/public cloud conventions. |

## Architecture Designer ADRs

These ADRs scope the Architecture Designer feature (design-time topology editor with YAML source-of-truth, validation, plan/apply via the CHV task system, and drift detection). All **Accepted** as of 2026-06-16 with the landing of Phase 7 (hardening).

| ADR | Title | Status | Summary |
|-----|-------|--------|---------|
| [ADR-037](../specs/adr/037-designer-first-class-surface.md) | Architecture Designer as First-Class Surface | **Accepted** | Adds a `DESIGN` group above Fleet Overview with `Architecture Designer` and `Saved Topologies` routes. Designer is the design-time view; Fleet Overview remains the operational view. |
| [ADR-038](../specs/adr/038-designer-svelte-flow.md) | Use Svelte Flow for the Editable Designer Canvas | **Accepted** | Adopts Svelte Flow for the editable canvas; existing CHV live-topology canvas stays as the read-only operational view. |
| [ADR-039](../specs/adr/039-designer-yaml-source-of-truth.md) | CHVArchitecture YAML as Source of Truth | **Accepted** | `CHVArchitecture` YAML (`apiVersion: chv.kubedo.io/v1alpha1`) is the authoritative serialized form; the graph is derived. Schema lives at [`docs/schemas/chvarchitecture-v1alpha1.schema.json`](../schemas/chvarchitecture-v1alpha1.schema.json). |
| [ADR-040](../specs/adr/040-designer-validation-plan-apply.md) | Validation-, Plan-, and Task-Gated Deployment | **Accepted** | Deployment is forbidden without static validation, fleet consistency check, and a confirmed plan. Apply runs through the existing CHV task system. |
| [ADR-041](../specs/adr/041-designer-separate-desired-vs-live.md) | Separate Desired Topology from Live Fleet Topology | **Accepted** | The Designer's desired-state graph is intentionally separate from live-fleet topology data. Drift detection compares baseline vs current. |
| [ADR-042](../specs/adr/042-designer-no-tosca-engine.md) | Do Not Adopt a Generic Cloudify/TOSCA Engine | **Accepted** | The Designer borrows the topology-orchestrator pattern but stays scoped to CHV-native virtualization resources. No generic TOSCA/Cloudify DSL compatibility. |

Feature documentation (contracts, prompts, research notes, READMEs) lives at [`docs/specs/architecture-designer/`](../specs/architecture-designer/). Component specs live alongside other component specs at [`docs/specs/component/architecture-designer-*.md`](../specs/component/). The phased implementation history is at [`docs/plans/2026-06-13-architecture-designer-implementation-plan.md`](../plans/2026-06-13-architecture-designer-implementation-plan.md).

## Lifecycle

```
PROPOSED → ACCEPTED → (SUPERSEDED by ADR-XXX or DEPRECATED)
```

Do not delete old ADRs. When a decision changes, write a new ADR that references and supersedes the old one.

## Naming Convention

Every ADR has one globally unique numeric identifier (`ADR-NNN`). Numbers are
assigned sequentially across the whole repository, never reset per track:

- **Core ADRs** keep their original `ADR-001` through `ADR-036` identifiers;
  later core decisions continue in the same global sequence.
- **Architecture Designer ADRs** are `ADR-037` through `ADR-042`.
- **Web UI ADRs** are `ADR-043` through `ADR-048`.
- **Storage roadmap:** `ADR-049`.
- **Legacy authority retirement:** `ADR-050`.
- **Active-passive control-plane replication:** `ADR-051`.
- **Live compute hotplug reservations:** `ADR-052`.
- **Online disk/network attachment:** `ADR-053`.
- **Virtio-balloon and memory reclaim:** `ADR-054`.
- **VM performance profiles:** `ADR-055`.
- **Native TLS migration memory stream:** `ADR-056`.
- **Graphical console proxy for cloud-image guests:** `ADR-057`.
- **Per-node console trust, joined-node enablement, and enrollment secret retirement:** `ADR-058`.

A new ADR takes the next free number after the highest canonical ADR. Do not
reuse a number in another track. Cross-references use the bare `ADR-NNN` form;
the retired `-Designer`/`-WebUI` suffixes are redirect-only.

### Legacy identifier redirects

The designer and WebUI tracks originally reused `001`–`006`. They were
renumbered into the free range after ADR-036 so that bare references are
unambiguous. The old track-qualified identifiers remain valid as redirect
stubs:

| Legacy identifier | Canonical identifier |
|-------------------|----------------------|
| `ADR-001-Designer` | [ADR-037](../specs/adr/037-designer-first-class-surface.md) |
| `ADR-002-Designer` | [ADR-038](../specs/adr/038-designer-svelte-flow.md) |
| `ADR-003-Designer` | [ADR-039](../specs/adr/039-designer-yaml-source-of-truth.md) |
| `ADR-004-Designer` | [ADR-040](../specs/adr/040-designer-validation-plan-apply.md) |
| `ADR-005-Designer` | [ADR-041](../specs/adr/041-designer-separate-desired-vs-live.md) |
| `ADR-006-Designer` | [ADR-042](../specs/adr/042-designer-no-tosca-engine.md) |
| `ADR-001-WebUI` | [ADR-043](../specs/adr/043-webui-product-principles.md) |
| `ADR-002-WebUI` | [ADR-044](../specs/adr/044-webui-architecture-boundary.md) |
| `ADR-003-WebUI` | [ADR-045](../specs/adr/045-webui-navigation-model.md) |
| `ADR-004-WebUI` | [ADR-046](../specs/adr/046-webui-task-and-state-model.md) |
| `ADR-005-WebUI` | [ADR-047](../specs/adr/047-webui-design-system-direction.md) |
| `ADR-006-WebUI` | [ADR-048](../specs/adr/048-webui-navigation-revised.md) |

`scripts/check-adr-identifiers.py` enforces unique canonical numbers,
filename/H1 agreement, index completeness, and redirect integrity. Every
canonical ADR must have a first-cell index row linking its canonical filename.
Redirects must use a legacy track-qualified identifier, point directly at a
canonical ADR, and link that target from the stub body; chains and loops are
rejected. ADR-looking malformed filenames are rejected; unrelated files such
as `README.md` are ignored.

## Contributing

When making a significant architectural decision:

1. Write a new ADR following the documentation guidance in [`CONTRIBUTING.md`](../../CONTRIBUTING.md#documentation)
2. Store it in `docs/specs/adr/` with the next globally unique number
3. Update this index
4. If the decision changes an existing ADR, mark the old one as `Superseded by ADR-XXX`
