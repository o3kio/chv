# CHV Cluster Compatibility Matrix v1
**Status:** Proposed — 2026-12-08
**Consumers:** `chv-controlplane-service` (`crates/chv-controlplane-service/src/compat.rs`), `chv-agent-core` (handshake), `chvctl` (`cmd/chvctl/src/compat.rs`), CI, release engineering, support-matrix docs
**Authority:** ADR-035 (rolling upgrade and cluster compatibility), constrained by ADR-014 (API evolution), ADR-011 as amended by ADR-051 (single active control plane plus passive artifact peer), and the replication contract where passive-artifact compatibility applies

## 1. Purpose and scope

This contract defines the machine-readable compatibility matrix for a
mixed-version cluster, the handshake that populates it, the refusal rules, and
the upgrade/downgrade policy.

In scope:

- CP ↔ agent N-1 compatibility during a rolling upgrade;
- required handshake fields;
- feature capability tokens and their negotiation;
- upgrade order, downgrade prohibition, and rollback posture;
- storage owner/class and volume-schema compatibility;
- the table format consumed by CI and rendered into support docs.

Out of scope:

- automatic control-plane HA, active-active/multi-serving CP version skew, or serving-CP failover (ADR-011 as amended by ADR-051). The passive artifact peer is not a serving CP; its artifact-format compatibility and fail-closed behavior are in ADR-051/[`chv-control-plane-replication-v1`](chv-control-plane-replication-v1.md);
- Volvisor's own API compatibility (`chv-volume-backend-v1` owns the pin);
- Cloud Hypervisor version compatibility with guest operating systems;
- package repository layout and signing (release pipeline).

## 2. Normative terms

The key words **MUST**, **MUST NOT**, **SHOULD**, and **MAY** are normative.

| Term | Meaning |
|---|---|
| Release pair | A `(control plane version, agent version)` combination that this contract declares supported. |
| N-1 | The immediately preceding minor release of a component. |
| Handshake | The version/capability exchange at enrollment, at agent startup against the CP, and on every inventory cycle. |
| Feature token | A stable string a component advertises when it can execute a capability. |
| Schema version | A monotonic integer for a durable store schema (`volume_schema_version`), independent of semver. |
| Downgrade | Running a component version lower than one it has previously run against the same store. |

## 3. Wire/API shape

### 3.1 Handshake fields

`ServiceVersions` in `proto/controlplane/control-plane-node.proto` already
carries `node_id`, `chv_agent_version`, `chv_stord_version`,
`chv_nwd_version`, `cloud_hypervisor_version`, and `host_bundle_version`. v1
adds, additively and with generated numbering:

| Field | Type | Purpose |
|---|---|---|
| `control_plane_version` | string | The CP version the agent last handshook with. |
| `api_schema` | string | `v1`; a CP bumping the major HTTP schema changes this. |
| `feature_capabilities` | repeated string | §3.3 tokens. |
| `deployment_topology` | string | `single-host` \| `multi-host` (ADR-029 §7). |
| `agent_endpoint_generation` | uint64 | Endpoint fence (ADR-029 §4). |
| `volume_schema_version` | uint32 | Durable volume-store schema the agent understands. |
| `build_commit` | string | Optional; used for support evidence, not gating. |

The CP MUST record the handshake per node and re-evaluate on change. The agent
MUST send the handshake at enrollment and on every inventory cycle; a value
that changes without a restart is a bug and is logged.

### 3.2 Matrix file

The matrix is a TOML document loaded the same way `CHV_COMPAT_MATRIX_PATH`
already loads `docs/examples/compat.toml`, extended with release pairs and
feature rows:

```toml
[compatibility]
schema = 1

[[compatibility.entry]]
component = "agent"
min_version = "0.4.0"
max_version = "0.5.x"

[[compatibility.release_pair]]
cp = "0.5.0"
agent = "0.5.0"
status = "supported"

[[compatibility.release_pair]]
cp = "0.5.0"
agent = "0.4.0"
status = "supported"        # N-1 during the upgrade window

[[compatibility.release_pair]]
cp = "0.5.0"
agent = "0.3.0"
status = "refused"

[[compatibility.feature]]
token = "live-migration"
min_cp = "0.5.0"
min_agent = "0.5.0"
default = false

[[compatibility.feature]]
token = "nfs"
min_cp = "0.5.0"
min_agent = "0.5.0"
default = false
```

`status` values: `supported`, `preview`, `refused`. Only `supported` is a
capability claim; `preview` MUST be surfaced to the operator and MUST NOT be
used in the support matrix as a shipped capability.

### 3.3 Feature tokens

| Token | Meaning | Absent means |
|---|---|---|
| `cluster` | Node supports the multi-host cluster API (ADR-030). | Single-host semantics; placement by explicit node only. |
| `live-migration` | Shared-storage memory migration (ADR-033). | Live route refused; pause-first only. |
| `live-migration.shared-storage` | Optional sub-token; the concrete mode. | `live-migration` alone does not imply it. |
| `live-migration.memory-stream-tls` | Native TLS for the Cloud Hypervisor `tcp:` memory migration stream via CH v53 `tls_dir` (ADR-056; implemented in #1246 and advertised by Core-managed/core-native agents, **unqualified**). | `tcp:` migration refused before journaling (`MIGRATION_TLS_UNSUPPORTED`); never sent to a pre-TLS agent that would run plaintext; no unencrypted fallback. `unix:` same-node migration is unaffected and carries no `tls_dir`. **No support-table entry may render it qualified/supported until the nested-KVM packet-capture evidence required by ADR-056 §11 is reviewed; implementation tests alone are not qualification.** |
| `nfs` | `nfs` class and lease support (ADR-031). | Class not advertised; placement refuses. |
| `vlan` | Access-mode VLAN realization (ADR-032). | VLAN fields refused. |
| `ha` | Superseded HA-lite policy and fencing (historical ADR-034/E12; replaced by ADR-051). | Historical HA-lite requests refused. |
| `ha.fencing.ipmi`, `ha.fencing.redfish` | Historical concrete fencing providers (superseded; not part of CP availability). | The corresponding provider is unavailable. |
| `control-plane-replication` | Node supports the additive passive artifact receiver/ack RPC (ADR-051). | Node cannot be selected as passive peer; status reports `local_only` or refuses configured peer. |
| `backup` | Backup engine (ADR-036). | Backup routes stay fenced (501). |
| `backup.nfs`, `backup.s3` | Backup target kinds. | Target refused. |
| `hugepage-accounting` | Durable host hugepage inventory and per-VM hugepage reservation accounting for explicit `memory.hugepage_size` and legacy boolean hugepages (ADR-055 slice 2; **implemented and advertised by slice-2 Core-managed/core-native agents only; explicit legacy mode advertises no token; unqualified; #1256 open**). | Create/update requesting effective `memory_hugepages=true` (including the global `hypervisor_settings` default and post-BFF/metadata-only updates) and hugepage migration preflight require the exact token on the owning/source and destination nodes. Absence refuses CP create, shared BFF metadata update, and CP-dispatched desired-state create/update with `FEATURE_UNAVAILABLE` (terminal for the operation, HTTP 501/gRPC `UNIMPLEMENTED`; node remains schedulable for other work) before desired-state mutation/journaling/agent RPC, and refuses migration preflight with `MIGRATION_HUGE_PAGE_UNSUPPORTED` before journaling; desired-state dispatch resolves the raw persisted `vms` row (including succeeded-delete tombstones and deleted-id reuse that retains hugepage columns) so the CP never sends explicit hugepage-size fields to a non-advertising agent. Legacy direct apply/create paths that cannot consult Core reservation state refuse hugepage policy typed `FEATURE_UNAVAILABLE` before persistence or VMM effects. Also refuses absent/stale/withdrawn/non-OK inventory (`HUGE_PAGE_INVENTORY_UNAVAILABLE`; migration `MIGRATION_HUGE_PAGE_INVENTORY_UNAVAILABLE`), unsupported host hstate/size (`HUGE_PAGE_SIZE_UNSUPPORTED`; migration `MIGRATION_HUGE_PAGE_UNSUPPORTED`), node admission/materialization capacity exhaustion (`HUGE_PAGE_CAPACITY_EXHAUSTED`, revalidated in a node-local serialized critical section with the fresh host probe and Core `BEGIN IMMEDIATE` before VMM materialization; free-page admission requires actual live-VMM ownership evidence rather than durable observed state, so stale `Running`/`Paused` rows with dead/missing VMMs still refuse rather than bypass the check; migration `MIGRATION_HUGE_PAGE_CAPACITY_EXHAUSTED`), and migration policy mismatch (`MIGRATION_HUGE_PAGE_POLICY_MISMATCH`). Live-VM hugepage tuning transitions, including Paused, refuse `HUGE_PAGE_UPDATE_REQUIRES_STOPPED`; in-flight update blocking excludes every terminal operation status (including `Rejected`/`Conflict`) and terminal migration phase (including `NeedsAttention`) from the shared vocabularies while unknown values stay fail-closed. CP migration preflight is inventory-based fast-fail only; the destination node's Core admission is authoritative for durable reservation capacity. |
| `cpu-allocation` | Reserved compatibility token for #1256 slice 3 CPU allocation; defined only as an unadvertised constant in slice 3b (unqualified; #1256 open). Slice 3b adds host CPU topology inventory ingestion behind a default-off internal agent gate and additive CP carrier tables, but no capability advertisement or placement acceptance. | Explicit affinity/`dedicated` CPU placement remains refused typed unsupported/`FEATURE_UNAVAILABLE` by existing paths; no node advertises this token and no CP/BFF gate consumes it in slice 3b. The additive inventory field is ignored by older control planes; absent/non-`OK`/stale/withdrawn facts fail closed for future placement consumers with `CPU_TOPOLOGY_INVENTORY_UNAVAILABLE`. Existing `MIGRATION_UNSUPPORTED_CPU_PLACEMENT` remains in force; full `MIGRATION_CPU_*` codes and re-pin behavior are later-stage work. |
| `online-volume-resize` | Core-managed online growth of an attached volume on a running VM (ADR-053; O2a carrier/stord/runtime path implemented behind a default-off internal gate, unqualified). | Online resize refused (`FEATURE_UNAVAILABLE`) by default. The agent does not advertise the token; CP/BFF admit online intent only when the internal gate is enabled and the owning node's durable `ServiceVersions.feature_capabilities` report contains the exact token (additive CP migration `0107_node_feature_capabilities.sql`); absent/empty/stale/malformed report fails closed before journaling. No UI/CLI online control exists; stopped/offline resize behavior unchanged. **Default false; not advertised today.** |
| `online-volume-attach` | Core-managed attachment of an additional disk to a running VM (ADR-053; O2b carrier/stord/runtime path implemented behind a default-off internal gate, unqualified). | Online disk attach refused (`FEATURE_UNAVAILABLE`/typed validation) by default. The agent does not advertise the token; CP/BFF admit explicit online intent only when the internal gate is enabled, authority is exact `core-managed`, the volume/VM/attachment/state are qualified (local raw data, clean detached ownership, strict desired+observed `Running`, safe exact `attachment_id != volume_id`), and the owning node's durable `ServiceVersions.feature_capabilities` report contains the exact token (reusing CP migration `0107_node_feature_capabilities.sql`); absent/empty/stale/malformed report and legacy/NULL/unknown/`core-native` authority fail closed before journaling and dispatch rechecks withdrawal. No UI/CLI online control exists; stopped/offline attach behavior and canonical requests/digests remain unchanged. **Default false; not advertised today.** |
| `online-nic-attach` | Core-managed addition of a NIC to a running VM (ADR-053; O2c distinct Core/runtime live path implemented behind a default-off internal gate, unqualified). | Online NIC attach refused (`FEATURE_UNAVAILABLE`/typed validation) by default. The agent does not advertise the token; CP/BFF admit explicit online intent only when the internal gate is enabled, authority is exact `core-managed`, the target is strict desired+observed `Running` with an access-mode network and explicit safe attachment id distinct from the network ref/derived id/VM id, canonical MAC, complete explicit IPv4 addressing, and no missing/duplicate/conflicting attachment, and the owning node's durable `ServiceVersions.feature_capabilities` report contains the exact token (reusing CP migration `0107_node_feature_capabilities.sql`); absent/empty/stale/malformed report and legacy/NULL/unknown/`core-native` authority fail closed before journaling and dispatch rechecks withdrawal. No UI/CLI online control or guest-network/live-KVM qualification exists; stopped-VM attach/detach/replace behavior and stopped B1 canonical requests/digests remain unchanged. **Default false; not advertised today.** |

The `hugepage-accounting` token is defined by the
[ADR-055](../adr/055-vm-performance-profiles.md) slice-2 amendment
(2026-12-27), implemented in #1256 slice 2 and advertised only by slice-2
Core-managed/core-native agents; explicit legacy authority advertises no token.
Slice 2 remains unqualified and #1256 stays open; a CP implementing slice 2
requires the exact token for every create/update requesting effective
`memory_hugepages=true` (including the global default and metadata-only
updates that preserve it) and every hugepage migration preflight; absence
refuses CP create/update and desired-state dispatch with `FEATURE_UNAVAILABLE`
(terminal for the operation, node remains schedulable) before mutation,
journaling, or agent RPC, and refuses migration preflight with
`MIGRATION_HUGE_PAGE_UNSUPPORTED` before journaling. The CP MUST NOT send
explicit hugepage-size fields to an older/non-advertising agent that would
ignore them; boolean-only legacy hugepages creates/updates also require the
token so accounting cannot be bypassed, and legacy direct apply/create paths
refuse hugepage policy typed `FEATURE_UNAVAILABLE` before persistence or VMM
effects. CP migration capacity checks are inventory-based fast-fail only; the
destination node's Core admission remains authoritative for durable reservation
capacity and revalidates materialization-time capacity in a node-local
serialized critical section with a fresh host probe and `BEGIN IMMEDIATE`.

The `cpu-allocation` token is defined by the
[ADR-055](../adr/055-vm-performance-profiles.md) slice-3b implementation note
(2026-12-29) only as the unadvertised `CPU_ALLOCATION_CAPABILITY` constant.
Slice 3b implements strict host CPU topology probing (`possible`/`online`/
`offline`/`isolated`, per-possible-CPU package/die/core and SMT sibling facts),
additive `NodeInventory.cpu_topology_inventory = 23` behind a default-off
internal test gate, CP migration `0119_vm_cpu_allocation_carrier.sql`
(`vm_cpu_placement`, `node_cpu_inventory`, `node_cpu_topology`), and validated
`OK` atomic replace/withdrawal with the existing 45 s freshness bound and
future-skew refusal. No node advertises `cpu-allocation`, no placement/affinity
create or update is accepted, no Cloud Hypervisor CPU pinning payload is
emitted, and no Core migration is added. Slice 3b remains unqualified; #1256
stays open.

The three online tokens are contract names defined by
[ADR-053](../adr/053-online-volume-and-network-attachment.md). They are
default false, unadvertised until Phases O3/O4 qualification and enablement
complete, and never inferred from the presence of additive proto fields or a
legacy endpoint. O2a (`online-volume-resize`), O2b (`online-volume-attach`),
and O2c (`online-nic-attach`) implement internal default-off paths only and no
token is advertised. A CP MUST refuse an online intent before journaling when the
token is absent and MUST NOT send online fields to an older/non-advertising
node.

The `live-migration.memory-stream-tls` token is defined by
[ADR-056](../adr/056-migration-memory-stream-tls.md) and implemented in #1246;
Core-managed/core-native agents advertise it, while the implementation remains
unqualified pending the nested-KVM packet-capture evidence. A CP implementing
ADR-056 requires it on both source and destination before a `tcp:` migration is
journaled, refuses absence with `MIGRATION_TLS_UNSUPPORTED`, and never sends TLS
fields to an older/non-advertising agent that would ignore them and run
plaintext. `unix:` same-node migration is unchanged, and this matrix renders no
support-table entry as qualified/supported from the implementation alone.

Negotiation rules:

1. The effective capability set per node is the intersection of what the
   component advertises, what the CP is allowed to use at its version, and what
   the operator enabled. A token is enabled only if all three agree.
2. The CP MUST refuse to place or dispatch an operation whose required token is
   absent, **before** journaling. It MUST NOT degrade to an older behaviour
   silently.
3. A token disappearing on re-handshake (downgrade, config change) MUST
   invalidate in-flight eligibility for new operations and MUST NOT abort
   running ones.

## 4. Data model and invariants

1. The compatibility matrix is versioned (`schema = 1`). A matrix the CP cannot
   parse is a startup error, not a permissive default.
2. Every enrolled node has a recorded handshake: component versions, schema
   version, feature tokens, topology, and observation time.
3. A node whose version is outside every `supported`/`preview` entry is
   `VERSION_INCOMPATIBLE` and MUST NOT be schedulable.
4. `volume_schema_version` is monotonic and separate from semver. It fences
   whether an agent can read the durable volume rows the CP writes.
5. `storage_owner` values (`legacy-stord`, `volvisor`) are never translated
   across versions. A CP that does not understand an owner value MUST refuse
   to schedule, not guess.
6. Class vocabularies are per-owner and additive. `nfs` joins the
   `legacy-stord` set; a pre-`nfs` agent MUST refuse it, and the CP MUST NOT
   place it on that agent.
7. The matrix is the single source for the support-matrix docs and the CI
   gate; a hand-maintained second table is a review defect.

## 5. Error codes and mapping

| Contract code | Condition | `ChvError` | gRPC | HTTP |
|---|---|---|---|---|
| `VERSION_INCOMPATIBLE` | Release pair absent or `refused`; major schema mismatch | `InvalidArgument` | `FAILED_PRECONDITION` | 409 |
| `FEATURE_UNAVAILABLE` | Required token absent on CP, agent, or operator enablement | `Unimplemented` | `UNIMPLEMENTED` | 501 |
| `DOWNGRADE_UNSUPPORTED` | Store schema or component version lower than the recorded high-water mark | `Conflict` | `FAILED_PRECONDITION` | 409 |

Rules:

1. `VERSION_INCOMPATIBLE` and `DOWNGRADE_UNSUPPORTED` are terminal. A retry
   cannot fix a version.
2. `FEATURE_UNAVAILABLE` is terminal for the operation but is not a node
   failure; the node remains schedulable for other work.
3. Unknown versions are treated as incompatible (`fail closed`), never as
   "probably fine".
4. A `401`/`403` from an agent is an identity problem, not a version problem,
   and maps to `AccessDenied`.

## 6. Idempotency and retries

1. The handshake is idempotent: re-sending the same values is a no-op and does
   not bump any generation.
2. A refused operation is journaled as terminal and is not retried by a reaper.
3. During a rolling upgrade, a node that is temporarily unreachable keeps its
   last handshake; the CP MUST mark the handshake stale after the freshness
   bound and MUST NOT schedule new work on stale capability data.
4. Re-running an upgrade step is idempotent at the package level; the CP's
   per-node upgrade state machine is durable and resumable.

## 7. Compatibility and versioning

### 7.1 CP/agent N-1 matrix

| CP | Agent | Status | Notes |
|---|---|---|---|
| N | N | supported | Steady state. |
| N | N-1 | supported | Upgrade window; CP must not use N-only fields against N-1 agents. |
| N-1 | N | refused | Worker-first is not supported; the CP refuses `VERSION_INCOMPATIBLE`. |
| N | N-2 | refused | `VERSION_INCOMPATIBLE`. |
| N-1 | N-1 | supported | Pre-upgrade steady state. |
| pre-cluster | N | bootstrap only | Stop-based upgrade (D-CL11); no live evacuation; `BootstrapUpgradeRequired` if the steady-state path is attempted. |

The release workflow MUST regenerate this table from the TOML and fail if the
two disagree.

### 7.2 Upgrade order and downgrade

1. **Upgrade order: control plane first, then agents one host at a time.**
   This matches D8 and keeps DB migrations ahead of the components that read
   them. Worker-first is refused; it MUST NOT be the documented procedure or a
   passing qualification path.
2. Every DB migration is forward-only and additive for the N-1 window: an N-1
   agent must continue to read and write the columns it knows.
3. **Downgrade is prohibited in v1.** There are no down migrations. Rolling
   back means restore-from-backup plus package reinstall, per the release
   docs.
4. A failed host upgrade blocks the rollout. "Skip and continue" is not
   permitted.
5. The CP MUST record a `store_schema_high_water_mark`; starting a component
   against a higher mark is `DOWNGRADE_UNSUPPORTED`.

### 7.3 Storage compatibility

| Concern | Rule |
|---|---|
| Owner vocabulary | `legacy-stord \| volvisor`; unknown value refuses scheduling. |
| Class vocabulary | Per-owner, additive. `nfs` is legacy-stord-only. |
| `nfs` class (interim, ADR-031) | Owner `legacy-stord` — **not** the strategic storage owner — with one shared export per cluster and no multi-export claim. Migratable volumes are raw-only and opened with `direct=true`. The control-plane `volume_lease` grant/epoch authority (D-CL1: single live claim, monotonic per-volume epochs, handoff tickets) and the stord export witness (`<mount>/.chv/leases/<volume_id>.lease`: `OpenVolume` grant + epoch comparison, additive `ReleaseVolumeLease`, `NFS_LEASE_FENCED`/`NFS_LEASE_STALE`/`NFS_LEASE_UNAVAILABLE`/`NFS_EXPORT_IDENTITY_MISMATCH`) are implemented; the agent-facing lease surface is Acquire/Renew/Release/Get plus the non-granting `ReportVolumeLeaseViolation`, and handoff activation is CP-internal (reserved for the E09 orchestrator after it verifies the source stopped). Agent acquire-before-open / release-after-close wiring (the grant threaded into `OpenVolume`) and the 10 s renewal / `t_self_pause` self-pause loop are implemented: renewal failure (or definitive `NFS_LEASE_STALE`/`FENCED`/`SUSPECT`) pauses attached VMs locally and never releases or transfers authority. The CP half of D-CL1 rule 3 is implemented: a `write_unfenced` report durably closes the volume as `suspect` (durable `violation_reason`) and refuses all new grants/renewals/releases/activation until operator reconciliation. The operator reconciliation tool is admin-only and evidence-recording (`POST /admin/volumes/:id/lease/force-release`): it clears only `suspect`/`fenced` rows, requires the observed holder + epoch, a second confirmation re-typing the holder (and, for `suspect`, echoing the durable `violation_reason`), and a non-empty reason, and refuses a healthy `held`/handoff row (`NFS_FORCE_RELEASE_REFUSED`); it is an attestation, not a liveness proof. The agent's 10 s stop fallback and its invocation of the report are implemented. Destroy gating is implemented in three layers: the BFF accept route refuses a live claim inside the `Deleting` tombstone transaction (the tombstone also refuses a new acquire), dispatch re-checks the row before the destroy carrier, and the agent destroys only after confirming the CP release, no remaining local live open, and no cached hint. Attach acquires the write lease before the stord open and detach closes then releases. The portable `export_ref` export registry/resolver (#893) is integrated into attach/detach/placement/cleanup and unit/integration-tested: it binds canonical `(server, export_path)` identity only (ignoring the registry's informational `mount_path` and per-node `fsid`), does not prove dataset/fsid lineage, and the cross-host/different-mount-path runtime lane remains unrun. Time-boxed ADR-028 deviation with the sunset condition recorded in [`chv-cluster-storage-profile-v1`](chv-cluster-storage-profile-v1.md#sunset-clause). |
| Volume schema | Additive columns; `volume_schema_version` fences readability. |
| Lease epoch | Persisted in the CP store; must survive agent upgrade. |
| Attachment fencing | Generations are opaque; never compared across components. |

The `nfs` row is **interim** by construction: it makes no strategic-owner,
multi-export, or Volvisor-equivalence claim, and it retires when the storage
profile's sunset condition is met.

## 8. Security

1. The handshake is authenticated by the ADR-029 mTLS channel; claimed
   versions are untrusted input and MUST be validated, not executed.
2. A component MUST NOT disable a security control (mTLS, denylist, lease)
   because a peer advertised an older version. Compatibility never weakens
   authentication. In particular, native TLS on a `tcp:` migration memory
   stream (ADR-056) is never downgraded for compatibility: a peer lacking
   `live-migration.memory-stream-tls` is refused before journaling
   (`MIGRATION_TLS_UNSUPPORTED`), never sent TLS fields it would ignore and
   run plaintext; `unix:` migration is unaffected.
3. The matrix file is operator-controlled; a writable matrix path by a
   non-privileged user is a privilege defect.
4. Capability tokens are claims, not permissions. A token never grants access
   the caller did not already have.
5. Version strings are logged but MUST be sanitized (bounded length, no control
   characters) before entering logs or UI.

## 9. Observability

| Metric | Type | Labels |
|---|---|---|
| `chv_compat_nodes_total` | gauge | `status` (`supported`/`preview`/`refused`) |
| `chv_compat_refusals_total` | counter | `code` |
| `chv_compat_handshake_age_seconds` | gauge | `node_id` |
| `chv_compat_feature_enabled` | gauge | `node_id`, `token` |
| `chv_upgrade_nodes_total` | gauge | `phase` |

Required logs: handshake accepted/refused with versions and tokens; feature
token transitions; every `VERSION_INCOMPATIBLE`/`DOWNGRADE_UNSUPPORTED` with
the concrete pair. Required audit: upgrade start/finish per node, matrix file
change, downgrade attempt.

## 10. Examples

Handshake refusal:

```json
{"code":"VERSION_INCOMPATIBLE","node_id":"node-c",
 "cp_version":"0.5.0","agent_version":"0.3.1",
 "message":"release pair (0.5.0, 0.3.1) is refused; N-1 is 0.4.x"}
```

Feature unavailable:

```json
{"code":"FEATURE_UNAVAILABLE","operation":"migrate","vm_id":"vm-9",
 "token":"live-migration",
 "message":"destination node-b does not advertise live-migration"}
```

Downgrade attempt:

```json
{"code":"DOWNGRADE_UNSUPPORTED","component":"controlplane",
 "store_schema_high_water_mark":14,"offered_schema":12}
```

Supported matrix row as rendered in docs:

| CP | Agent | `cluster` | `live-migration` | `live-migration.memory-stream-tls` | `nfs` | `vlan` | `ha` | `backup` |
|---|---|---|---|---|---|---|---|---|
| 0.5.0 | 0.5.0 | yes | yes | no | yes | yes | yes | yes |
| 0.5.0 | 0.4.x | yes | no | no | no | yes | no | no |

The online tokens `online-volume-resize`, `online-volume-attach`, and
`online-nic-attach` are **no** in every current pair until qualified and
advertised; O2a's default-off internal online volume-resize implementation,
O2b's default-off internal online disk-attach implementation, and O2c's
default-off internal live NIC attach implementation are not advertised by
agents and require an exact durable owning-node capability report that fails
closed when absent/stale/malformed; they change no support entry, and a support
table must not render any of them as supported from this design record.
`live-migration.memory-stream-tls` is advertised by Core-managed/core-native
agents, but is likewise **no** in the rendered support table until qualified;
its presence must not be read as a qualification or production-support claim.

## 11. Open questions

1. Is the N-1 window counted per component or per release? A single minor for
   every component is simpler but may strand `chvctl` users.
2. Should `preview` pairs be schedulable at all, or only usable for
   management-plane operations? Recommended: management only.
3. How is `store_schema_high_water_mark` stored so a restored backup does not
   inherit a stale mark that blocks a legitimate reinstall?
4. Does a feature token belong to the node, the owner (stord/volvisor), or
   both? Today nodes advertise classes and capabilities separately.
5. Should the matrix be signed and shipped in the release artifact so support
   can prove which pairs were qualified?
6. Does `chvctl` skew follow the same N-1 rule as agents, or a looser one?
