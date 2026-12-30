# Authority-Mode Feature Matrix

Status: current behavior plus a maintainer removal target and the
[ADR-050](../adr/050-retire-legacy-authority.md) deprecation/freeze decision.
This document does not claim that legacy mode has been removed, and the
parity-gap checklist in
[`legacy-authority-retirement.md`](legacy-authority-retirement.md) is the
tracking source for the remaining removal work.

`chv-agent` accepts `authority_mode = "legacy" | "core-managed" |
"core-native"` ([`crates/chv-config/src/lib.rs`](../../../crates/chv-config/src/lib.rs),
`AgentAuthorityMode`). The config-loader default is `core-managed` (a missing
key fails closed), and every shipped configuration also selects it explicitly:
`packaging/config/chv.yaml`, `docs/examples/agent.toml`, and the
`scripts/install.sh` template. `core-native` is an explicit opt-in production
composition; it is not the shipped default.

> **Legacy removal target gate: 2027-06-30; no removal date is recorded.**
> This is a maintainer target recorded here and in
> [ADR-050](../adr/050-retire-legacy-authority.md), not a claim that removal
> has happened or a guarantee that legacy will remain until that date. The
> target remains a gate and may slip only by amendment to ADR-050. Legacy is
> still selectable in the current release for single-host compatibility.
> Removal requires the exit criteria in §"Legacy exit criteria" to be met and
> recorded; `#1050` remains **OPEN/NO-GO** because the tracked parity gaps are
> open.

## Feature freeze and legacy fence

New features are `core-managed` only (or `core-native` where explicitly
decided). `AgentConfig::validate_authority_mode_features()` in
[`crates/chv-config/src/lib.rs`](../../../crates/chv-config/src/lib.rs) is
called by `load_agent_config()` and refuses `authority_mode = "legacy"` at
config load when any cluster-1.0 feature gate is enabled:
`cluster.enabled`, `migration.live.enabled`, `storage.nfs.enabled`,
`network.vlan.enabled`, `ha.enabled`, `backup.enabled`, or
`deployment.topology = "multi-host"`. The error names the offending key(s) and
the `core-managed` remediation. ADR-051/E14 (design-only) proposes a separate
default-off `control_plane_replication.enabled` gate, not present in the
current binary; when implemented it must be added to this fence, and
`ha.enabled` is planned to become a refusal/no-op compatibility gate.

Single-host `legacy` with those gates off remains a compatibility path for
existing nodes; it still logs the explicit opt-in warning and keeps the
checksum-bound NodeCache import/cutover route in
[`cellhv-core-startup-authority.md`](../cellhv-core-startup-authority.md).
Existing legacy multi-host/live-migration lab configurations are no longer
runnable as written until those capabilities land on the Core path (see the
parity checklist, rows 5–6).

## Matrix

“Yes” means the component is composed and reachable in that mode. “No” means
the mode returns before that component is constructed. “Compatibility” means
the surface exists but delegates to the Core authority or fails closed instead
of performing its legacy side effect.

| Feature / behavior | `legacy` | `core-managed` (shipped default) | `core-native` (explicit opt-in) |
|---|---|---|---|
| Selection | Explicit opt-in only; a missing key now defaults to `core-managed` (fail-closed) | Every shipped config (`chv.yaml`, `examples/agent.toml`, `install.sh` template) and the loader default | Explicit opt-in; standalone composition |
| Legacy Controller connection, enrollment, inventory, health reporting | Yes | Yes | **No** — returns before the legacy stack |
| Legacy gRPC `AgentServer` (lifecycle, reconcile, snapshot, migration, console) | Yes, full surface | Yes, as a compatibility adapter; Core-routed lifecycle mutations submit to Core, remaining legacy-only/unmigrated mutation handlers fail closed with `unimplemented`, and `apply_network_policy` is an accepted shared carve-out | **No** |
| Legacy `Reconciler` provider-mutation surface | Yes, full mutation surface | Observe-only (`Reconciler::new_observe_only`); structurally has no mutation state | **No** |
| Core journal + executor (`CoreRuntimeOwner`, `JournalExecutor`) | No | Yes; sole provider effector | Yes |
| Native local HTTP API at `/run/chv/core/core-v1.sock` | **Not started** | Yes | Yes |
| VM power actions (start/stop/reboot/pause/resume) | Legacy reconciler/AgentServer effectors | Accepted by the legacy lifecycle RPC, submitted to Core, executed by the executor; pause/resume are the Row 9 Core-managed slice (`Paused` projection/import, resume keeps the current-epoch lease-fence check, persists a non-clearing operation-scoped resume fence authorization checked by the executor, and retains the fence). Row 9 remains Open and unqualified (`CoreOperationKind`/`GetOperationStatus` is not mapped; the other Row 9 effectors still fail closed) | Native `POST /v1/vms/{id}/actions/{start,stop,reboot}` return structured `422 unsupported`; `/actions/pause` and `/actions/resume` are unregistered and return `404 not_found`; no legacy surface |
| VM create/delete | Legacy effectors | Core executor | Core executor via the native CRUD surface |
| Standalone volume create (`POST /v1/volumes/create`) | Legacy direct-stord path for all classes | Core executor for backend class `local` only (raw `data`, no NFS export linkage); non-local classes remain refused and legacy-only | No legacy RPC surface; no native volume-create route added by row 1 |
| Standalone volume snapshot/clone (`SnapshotVolume` / `CloneVolume`) | Legacy direct-stord copy path with the per-agent legacy replay fence and CP supervised legacy-copy lane on explicit `legacy` nodes | Explicit fail-closed authority from the durable volume-owning node (missing/NULL/`core-native`/unknown refused before journaling). Core-managed accept journals a Core operation whose generated/fixed/request idempotency key carries the durable `volume-copy-authority=core-managed;` marker (raw dispatch payloads unchanged); CP validates authority before send, dispatches direct Core snapshot/clone RPCs with no legacy replay metadata, uses Core ack/observation/status, and excludes the row from the legacy lane/capability/metrics; mismatched authority/malformed markers refuse pre-send. Explicit `legacy` compatibility (unmarked keys, lane, replay fence/marker) is preserved. Status: **Open — Core-managed copy path fenced; legacy compatibility retained** (row 10) | Core executor supports snapshot/clone/delete volume; no legacy RPC surface |
| Legacy copy replay capability / supervised legacy-copy lane (`legacy_copy_replay_v1`, `[orchestrator.legacy_copy]`) | Legacy copy handlers use the per-agent fence; CP lane admits only unmarked legacy copy rows on `legacy` nodes that advertise `legacy_copy_replay_v1`; lane budgets, deadline policy, and legacy metrics apply to that compatibility path | Agent advertises `legacy_copy_replay_v1 = true` only for exact `legacy`; CP lane/eligibility/send seams refuse Core-marked, malformed, and authority-mismatched rows pre-send; Core-managed copies never enter the lane or emit legacy-lane metrics (the capacity-scaled deadline formula is reused for direct Core RPCs). Existing `[orchestrator.legacy_copy]` config still parses deterministically, with lane budget fields legacy-only; the proto field/schema remain reserved for ADR-014 compatibility and are not repurposed. Explicit legacy compatibility remains a row 10 removal blocker | **No** — no legacy AgentServer, replay fence, supervised lane, or legacy lane metrics |
| Standalone volume snapshot delete (`POST /v1/volumes/delete-snapshot`) | Legacy direct-stord path | Core-journaled `DeleteVolumeSnapshot` for detached standalone `data` volumes on the local carrier family (positive generation, snapshot existence probe, operation-scoped pending/committed delete records); non-local classes, attached volumes, and invalid authority fail closed | No legacy RPC surface; no native standalone volume snapshot-delete route |
| Standalone volume restore (`POST /v1/volumes/restore-snapshot` / `RestoreVolume`) | Legacy direct-stord path for all classes/cases that opt in explicitly (journals `expected_generation = NULL`); missing/NULL/`core-native`/unknown authority fails closed | Explicit `legacy`/`core-managed` authority only. Core-journaled `RestoreVolume` qualified only for detached local raw `data` standalone volumes with no NFS/export linkage, safe volume/owner IDs, canonical safe snapshot name (≤255 bytes), positive caller-observed `expected_generation` fitting `1..=i64::MAX` and matching current desired generation, pre-journal snapshot-existence probe, and no attachments/leases/marker conflicts; operation-scoped stord pending/committed restore claims (committed retained 7 days with lazy expiry; pending never expired) requiring backend verified-restore capability and verified no-follow identity restore. Non-local classes, qcow2/unknown images, attached volumes, and live/ambiguous leases remain refused and legacy-only; status **Open — local detached raw qualification** | No legacy RPC surface; no native standalone volume-restore route added by row 3 |
| Standalone volume resize (`mutate_volume` `action = "resize"` / `ResizeVolume`) | Legacy path for non-local classes, qcow2/unknown images, and default online/non-stopped attached volumes | Missing/NULL authority resolves fail-open as `legacy`; explicit `legacy`/`core-managed` authority supported. Core executor qualified for local raw `data` standalone volumes with no NFS export linkage, positive growth-only sizes, and positive `expected_generation`, either detached or attached to a VM proven `Stopped` in durable desired and observed state with explicit matching `attached_vm_id` (B3 step 1; operation-scoped stord path, no session/lease, VM-subject race lock, no hot-plug/`vm.resize-disk`); non-local classes, qcow2/unknown images, and default online/running/paused/unobserved attached volumes remain refused and legacy-only; status **Open — local raw detached and offline-attached growth-only qualification; O2a online default-off/unqualified**. ADR-053 O2a implements the online carrier/stord matching-session claim + runtime `adapter.resize_disk` path only behind an internal default-false gate: agent does not advertise `online-volume-resize`, CP/BFF require the owning node's exact durable capability report (additive CP migration `0107_node_feature_capabilities.sql`; absent/empty/stale/malformed fails closed `FEATURE_UNAVAILABLE` before journaling and dispatch rechecks withdrawal), no UI/CLI, no live-KVM qualification | No legacy RPC surface; no native volume-resize route added by row 16; Hardware → Disks enables stopped-attached local raw resize with truthful disabled reasons; no UI/CLI online control |
| Online volume resize / disk attach / live NIC attach (ADR-053; O2a online volume resize, O2b online disk attach, and O2c live NIC attach default-off/unqualified) | Historical legacy direct paths may exist for some cases (for example legacy session-first resize, `add_disk`, or `add_net`), but no qualified online capability token is advertised; online disk/NIC attach refuse online/partial intent on non-Core nodes and no online intent path is added to legacy | **No (not qualified or advertised)** — `online-volume-resize`, `online-volume-attach`, and `online-nic-attach` compatibility tokens default false and are not advertised; default online volume resize, online disk attach, and online NIC attach are refused `FEATURE_UNAVAILABLE`/typed validation before journaling. The O2a online volume-resize, O2b online disk-attach carrier/stord/runtime, and O2c live NIC attach distinct Core/runtime paths are implemented only behind internal default-false gates: explicit online intent and exact attachment identity, no stopped/next-boot staging or downgrade, observed device apply required, proven-not-applied unwind vs ambiguous `InspectRequired`; O2c additionally attests topology/firewall + transactional nwd port/tap/DHCP, exact VMM `add_net` with observed device, atomic `vm-config.json` convergence, proven pre-device rollback with typed `NetworkAttachmentRollbackFailed`, ambiguity preserving port/device, post-device/config failure preserving the live NIC for idempotent convergence, no duplicate `add_net` retry, no stop/restart, and stopped-only detach/replace. The agent does not advertise any token, CP/BFF require exact `core-managed` authority and the owning node's exact durable capability report (reusing `0107_node_feature_capabilities.sql`; no new Core/CP migration) that fails closed when absent/empty/stale/malformed, dispatch rechecks withdrawal, no UI/CLI online control exists, and no live-KVM or guest-network qualification is claimed. Target enablement requires Phases O3–O4 lab qualification (ADR-053) | **No (not qualified or advertised)** — same capability gates through the Core executor; no legacy RPC surface; tokens unadvertised; O2a online resize, O2b online disk attach, and O2c live NIC attach gated internally default-false only |
| VM spec update / resize (`UpdateVm`) and metadata | Legacy path supports resize; metadata is projected/desired-state only with no new legacy runtime effector | Core `UpdateVm` covers compute and optional operator metadata (`display_name`, `description`, `labels`): stopped/non-running compute updates atomically persist verified next-boot compute config; metadata-only updates never call the VMM/adapter or write/remove `vm-config.json` and do not require a stopped VM; running VMs already at target converge; running VMs needing a live compute change fail typed `Unsupported` before side effects (no implicit restart). Legacy desired-state gen ≥ 2 and direct `resize_vm` route to Core; Core journals `metadata_only` for every compute-unchanged update (including a complete no-op) and `compute_changed` only when compute differs (legacy rows fall back to compute); CP `0106_vm_metadata.sql` projects metadata atomically with BFF `/v1/vms/metadata` CAS/audit and agent reconciliation preserves operator metadata; native `PATCH` accepts the same metadata | Same semantics through native `PATCH`; no legacy surface. Live resize is not implemented or advertised |
| VM snapshot restore (`POST /v1/vms/snapshots/restore` / `RestoreSnapshot`) | Legacy direct-CH effector on explicit `legacy` nodes routed via durable VM placement (`dispatch_node_id` NULL falls back to `vm_desired_state.target_node_id`, then `live_vms.node_id`; historical request-node acceptance preserved at admission; journals `expected_generation = NULL`); missing/NULL/`core-native`/unknown authority fails closed | Explicit `legacy`/`core-managed` authority only. Core-journaled `RestoreSnapshot` qualified only for a stopped VM (desired `Stopped`/`Created`, observed runtime absent/`Stopped`/`Created`/`Shutdown`; fresh accepts recheck both inside the store transaction while replays are exempt) with a positive caller-observed `expected_generation` (control-plane desired generation, distinct from the Core VM `resource_version` CAS counter) fitting `1..=i64::MAX` and matching current control-plane desired generation, strict safe VM id/path, confined strict structural artifact check and Cloud Hypervisor v53 allowlisted config cross-check before any marker/external effect, and durable `restore_intent`/`restored_paused`/`resuming` marker with private 0700/0400 staging, fresh VMM restore (`resume: false`, no `/vm.create`, exact `Paused`) and controlled resume. BFF reads `snapshot_id` and optional `expected_generation` (not `vm_id`) and additively exposes read-only VM `desired_generation` on `/v1/vms` and `/v1/vms/get` (`0` when no desired-state row exists); `chvctl vm get` exposes the detail summary and the UI detail shows it. The UI sends the observed positive safe-integer `desired_generation` as `expected_generation` and fails closed when missing/zero/invalid, surfacing stale `409 CONFLICT` truthfully. Running-VM restore, changed/unmatched attached-disk or device configurations, snapshot-integrity/memory/device/firmware compatibility and KVM/release qualification are not claimed; status **Open — narrow stopped-VM artifact qualification** (post-rc.23 on `main`, not in rc.22/rc.23) | No legacy RPC surface; no native VM snapshot-restore route added by row 4 |
| NodeCache | Legacy authoritative cache | Compatibility projection: rebuilt from the Core store at startup and projected after successful Core execution | **No** legacy cache; a present legacy NodeCache fails closed during activation |
| Console WebSocket / legacy console server (`127.0.0.1:8444` default) | Yes | Yes | **No** — no legacy console server (the Core adapter still owns VMM process/console cleanup) |
| Agent metrics listener (packaged default `127.0.0.1:9901`) and `chv_agent_journal_*` families | Yes (legacy metrics; journal families absent) | Yes (journal families present) | **No** — no legacy metrics listener |
| Supervised `chv-stord` / `chv-nwd` daemons | Yes | Yes | **No** — the Core resource controller connects to the sockets; it does not supervise the daemons |
| Core state prerequisites | None | `StartupTransaction` imports/prepares the Core store and archive | Cache, Core store/archive, and native socket parents must be pre-existing `chv`-owned `0700` directories; an absent database is created with the configured non-placeholder `node_id`, or a one-time UUID when that id is empty |
| Remaining legacy-only/unmigrated mutation RPCs after Core is authoritative | N/A — legacy is the authority | Remaining legacy-only/unmigrated mutation RPCs fail closed with gRPC `unimplemented` (e.g. `apply_node_desired_state`, `apply_volume_desired_state`, `apply_network_desired_state`, remaining legacy provider effectors); Core-routed handlers submit to Core and `apply_network_policy` is an accepted core-managed carve-out | N/A — no legacy RPC surface |
| Executor-fatal behavior | N/A | Agent exits non-zero for supervisor restart; in-flight `running` operations become InspectRequired | Same |

## Verified behavior notes

- **Core-managed volume snapshot/clone uses the Core copy path, not the
  legacy copy lane.** Row 10 moved core-managed `SnapshotVolume`/`CloneVolume`
  authority resolution, durable identity, dispatch, replay, and observation to
  the Core operation/ack family. Core-marked, malformed, and
  authority-mismatched copy rows are refused pre-send from the legacy lane and
  send seams even with stale/mixed-version capability rows, and the agent
  advertises `legacy_copy_replay_v1` only for exact `legacy`. Explicit
  `legacy` nodes retain the historical direct-stord copy path, supervised
  lane, replay fence/marker, and deterministic `[orchestrator.legacy_copy]`
  parsing; that retained compatibility keeps row 10 and #1050 open/NO-GO.
- **`core-managed` acceptance is not completion.** For the execution-acked
  node-agent lifecycle handlers (including explicit stop/pause/resume and the
  snapshot/clone/volume/VM execution-acked operation family), the legacy
  lifecycle RPC reports `status: "in_progress"` while the Core journal
  operation is non-terminal and replays the terminal outcome on re-dispatch;
  the executor performs the effect asynchronously. Create/start/reboot/delete
  handlers still ack `ok` at journal acceptance and execute asynchronously.
  Read `/v1/operations` for the real terminal state. See
  [VM Operation Failures](../../runbooks/vm-op-failures.md).
- **The native power action routes are deliberately not routed through the
  executor in v1.** Only the registered `start`, `stop`, and `reboot` routes
  return structured `422 unsupported`
  ([`crates/cellhv-core-api/src/lib.rs`](../../../crates/cellhv-core-api/src/lib.rs),
  `unsupported_action`); `/v1/vms/{id}/actions/pause` and
  `/v1/vms/{id}/actions/resume` are unregistered and return `404 not_found`.
  In `core-managed`, power actions still work through the legacy lifecycle RPC,
  which submits to Core (including the Row 9 pause/resume slice).
- **`core-native` still composes the executor and Cloud Hypervisor adapter.**
  It is not a read-only mode: the native CRUD surface accepts create/delete/
  compute or metadata update and the executor can perform them. The distinction from
  `core-managed` is the absence of the legacy Controller/`AgentServer`/
  reconciler/console/metrics/supervisor stack, not the absence of execution.
- **Remaining Core executor gaps.** The Core executor supports
  `AttachVolume` and `DetachVolume` (E07 durable journal + lease/device
  hot-plug) as well as create/delete/start/stop/reboot/pause/resume, standalone
  `CreateVolume` for backend class `local` only (raw `data` volumes with no
  NFS export linkage, provision-only stord path with operation-scoped claims
  and no session/lease), snapshot/clone/delete volume, standalone volume
  snapshot delete for detached local-carrier `data` volumes, standalone
  volume restore for detached local raw `data` standalone volumes with no
  NFS export linkage, positive `expected_generation`, and pre-journal
  snapshot-existence probe (operation-scoped stord pending/committed claims,
  verified no-follow identity restore, no session/lease), standalone
  `ResizeVolume` for local raw `data` standalone volumes growth-only with no
  NFS export linkage and a positive `expected_generation`, detached or
  attached to a VM proven `Stopped` in desired and observed state with explicit
  matching `attached_vm_id` (operation-scoped stord path, durable claims,
  VM-subject lock, and no session/lease or hot-plug), snapshot
  VM, Core-journaled VM `RestoreSnapshot` for a stopped VM under exact
  `core-managed` authority with a positive matching `expected_generation`,
  confined strict structural artifact/config validation, and durable restore
  markers (private staged copy, fresh VMM restore with `resume: false`, exact
  `Paused`, controlled resume; no `/vm.create`), and `UpdateVm` (compute and/or
  operator metadata). `UpdateVm` supports stopped/non-running next-boot config
  persistence, metadata-only updates without a VMM/adapter/config-write side
  effect, and refuses running live compute changes typed before any VMM side
  effect; it does not advertise live resize. It still
  returns `Unsupported` for `AttachNetwork` and `DetachNetwork`
  ([`crates/chv-agent-runtime-ch/src/core_runtime.rs`](../../../crates/chv-agent-runtime-ch/src/core_runtime.rs)).
  Network hot-plug is deferred; **non-local** standalone volume create (`lvm`,
  `ceph`, `iscsi`, `nfs`) remains unsupported for core-managed nodes and
  legacy-only, non-local standalone volume snapshot delete is likewise refused
  on core-managed nodes, and standalone volume resize for non-local classes
  (`lvm`, `ceph`, `iscsi`, `nfs`), qcow2/unknown images, or online/
  non-stopped attached volumes remains refused on core-managed nodes and
  legacy-only (row 16 status: **Open — local raw detached and offline-attached
  growth-only qualification**). Standalone volume
  restore for non-local classes (`lvm`, `ceph`, `iscsi`, `nfs`),
  qcow2/unknown images, and attached volumes remains refused on core-managed
  nodes and legacy-only (row 3 status: **Open — local detached raw
  qualification**); missing/NULL/unknown restore authority fails closed. VM
  snapshot restore has a narrow stopped-VM artifact qualification on
  `core-managed` (row 4 status: **Open — narrow stopped-VM artifact
  qualification**) but broader cases remain unqualified; VM
  `desired_generation` is exposed read-only and the Web UI restore sends it as
  `expected_generation` or fails closed when missing/zero/invalid. Running-VM
  restore, changed/unmatched attached-disk or device configurations, and
  snapshot-integrity/memory/device/firmware or KVM/release qualification are
  not claimed. Live migration still fails closed in `core-managed`. Both remain
  open parity gaps in
  [`legacy-authority-retirement.md`](legacy-authority-retirement.md).
- **Online volume resize (O2a), online disk attach (O2b), and live NIC attach
  (O2c) are default-off/unqualified.** [ADR-053](../adr/053-online-volume-and-network-attachment.md)
  specifies additive online intent fields (`ResizeVolumeRequest.attachment_id`/
  `online`, stord `attachment_id`/`online`, `AttachVolumeRequest.attachment_id`/
  `online`, `AttachNetworkRequest.online`, stord `OpenVolumeRequest.attachment_id`)
  and three default-false/unadvertised tokens (`online-volume-resize`,
  `online-volume-attach`, `online-nic-attach`). O2a implements the online
  volume-resize carrier, stord matching-session growth, and Core runtime
  storage-then-device path; O2b implements the online disk-attach carrier,
  explicit stord session identity, and Core runtime session-then-`add_disk`
  observed-device path; O2c implements the distinct live NIC attach Core/runtime
  path, nwd transactional port/tap/DHCP attach, exact VMM `add_net` with
  observed device, and atomic `vm-config.json` convergence. All three are only
  behind default-false internal CP/BFF gates; the agent does not advertise any
  compatibility token, CP/BFF require exact `core-managed` authority plus the
  owning node's exact durable capability report (reusing additive CP migration
  `0107_node_feature_capabilities.sql`; no new Core/CP migration;
  absent/empty/stale/malformed reports fail closed `FEATURE_UNAVAILABLE` before
  journaling and dispatch rechecks withdrawal), default online requests are
  refused, no UI/CLI online control exists, and no live-KVM or guest-network
  qualification is claimed. Online disk attach refuses unqualified/non-local/
  qcow2/NFS/attached/conflicting state, never stages `vm-config.json`, never
  stops/restarts/recreates the VM, and never uses legacy `AddDisk`/`add_disk`;
  observed VMM device presence is required, proven-not-applied unwinds only
  the new session, and ambiguous outcomes preserve it for `InspectRequired`.
  Online NIC attach requires an access-mode network, strict desired+observed
  `Running`, explicit safe `attachment_id` distinct from the network ref/
  derived `<vm_id>-<network_ref>` id/VM id, canonical MAC, and complete
  explicit IPv4 addressing; BFF strict ingress refuses malformed/partial/
  derived/synthesized values and online detach/replace. Runtime proven
  pre-device failure rolls back only newly created port/tap/DHCP state with
  typed `NetworkAttachmentRollbackFailed` propagation; proven `add-net`
  not-applied rolls back the new port while preserving reused-tap ownership;
  ambiguity preserves port/device and enters `InspectRequired`; post-device/
  config-write failure preserves the live NIC/port for idempotent config
  convergence; no duplicate `add_net` retry, no stop/restart/legacy fallback,
  and detach/replace remain stopped-only. Existing stopped/offline
  `AttachVolume` behavior, default Core `ResizeVolume` detached/stopped-only
  behavior, and Core `AttachNetwork` stopped-only behavior and B1 canonical
  requests/digests are unchanged; qualification requires isolated nested-KVM
  evidence on pinned Cloud Hypervisor v53.0 before any token is enabled.
- **`core-native` refuses a legacy cache.** Activation fails closed before
  migration/creation when a legacy `NodeCache` is present; this prevents a
  silent second source of truth
  ([`docs/specs/cellhv-core-native-authority-mode.md`](../cellhv-core-native-authority-mode.md)).
- **Unit dependencies are not mode-conditional.** The shipped
  `chv-agent.service` is ordered `After=chv-controlplane.service` but does not
  `Wants=` it. A standalone `core-native` deployment that must also drop the
  ordering uses a unit drop-in (documented in the same spec). The stock unit
  does not make the process contact Controller and does not request that
  Controller be started.

### Changing `authority_mode` on an existing node

`authority_mode = "legacy"` is deprecated and frozen: it is a single-host,
compatibility-only mode with the ADR-050 cluster-1.0 gates off, and is not a
supported target for new features, multi-host deployments, or rollback. Package
upgrade is forward only, and downgrade/rollback is unqualified; `legacy` is
**not** a supported rollback target for Core-managed nodes or features.

The mode is read when the agent starts. A raw `authority_mode` edit changes
which authority the agent consults; it does **not** run the supported
legacy→Core import/cutover and does not import legacy-only VMs or state.
Flipping the config back to `legacy` likewise does not revert Core authority,
journals, or schema state, and does not restore Core-managed state or features
to legacy authority. Pre-removal binaries cannot read newer schema state, so
state depending on a newer schema is roll-forward-only; keep existing data and
backups.

- The supported transition route is the checksum-bound NodeCache
  import/cutover (`cellhv-nodecache-migration` / `StartupTransaction`; see the
  [import/cutover path](../cellhv-core-startup-authority.md) and
  [NodeCache migration contract](../cellhv-nodecache-migration.md)), not a raw
  configuration edit.
- A VM created while the node was `legacy` has no Core journal entry. If the
  node is flipped to `core-managed` and the agent restarted, a `DeleteVm` for
  that VM is dispatched to the Core authority, refused as not found, retried
  within the normal bounded budget, and then terminalised `DISPATCH_FAILED`.
  That is the retry policy, not a stuck operation, and it does not repair the
  state.
- Delete legacy-only VMs while the node is still `legacy`, or make the
  transition through the checksum-bound
  [import/cutover path](../cellhv-core-startup-authority.md) rather than a raw
  configuration edit.
- The same rule applies before selecting `core-native`, which refuses to
  activate while a legacy cache is present.

No removal date is recorded. `#1050` remains **OPEN/NO-GO**; the 2027-06-30
target remains a gate and may slip only by amendment to
[ADR-050](../adr/050-retire-legacy-authority.md). See the
[compatibility matrix](compatibility-matrix.md#legacy-authority-mode-and-rollback-boundary)
and [upgrade rollback guidance](../../install/upgrade.md#rollback).

Lab observation and command output:
[`docs/evidence/cluster-1.0/2026-12-13-first-test-environment.md` §12.5](../../evidence/cluster-1.0/2026-12-13-first-test-environment.md).
This is an operator note; no code change is implied.

## Evidence map

| Claim | Evidence |
|---|---|
| Mode enum and default | `crates/chv-config/src/lib.rs` (`AgentAuthorityMode`) |
| Legacy deprecation, freeze, target, and go/no-go boundary | [`docs/specs/adr/050-retire-legacy-authority.md`](../adr/050-retire-legacy-authority.md) |
| Legacy-only inventory and parity-gap closure tracking | [`docs/specs/ops/legacy-authority-retirement.md`](legacy-authority-retirement.md) |
| Legacy config fence (cluster-1.0 gates/multi-host refused) | `crates/chv-config/src/lib.rs` (`AgentConfig::validate_authority_mode_features`, `load_agent_config`, `legacy_authority_*` tests) |
| Shipped configs select `core-managed` | `packaging/config/chv.yaml`, `docs/examples/agent.toml`, `scripts/install.sh`, `scripts/quick-install.sh` |
| `core-native` returns before the legacy stack | `cmd/chv-agent/src/main.rs` (`run_core_native`, early return in `main`) |
| `core-managed` composition | `cmd/chv-agent/src/main.rs` (`start_core_managed`, `CoreManaged` reconciler arm) |
| Remaining legacy-only/unmigrated mutation fail-closed | `crates/chv-agent-core/src/agent_server.rs` (`with_core_authority`, `Status::unimplemented` guards) |
| Native API routes/errors | `crates/cellhv-core-api/src/lib.rs` |
| Native mode composition and prerequisites | [`docs/specs/cellhv-core-native-authority-mode.md`](../cellhv-core-native-authority-mode.md) |
| Native API contract | [`docs/specs/cellhv-core-native-api-v1.md`](../cellhv-core-native-api-v1.md) |
| Operation states/attempt bound/InspectRequired | [`docs/specs/cellhv-core-operation-model.md`](../cellhv-core-operation-model.md) |
| Executor effectors and unsupported operations | [`docs/specs/cellhv-core-journal-executor.md`](../cellhv-core-journal-executor.md) |
| Failure behavior/severity | [`docs/specs/ops/failure-matrix.md`](failure-matrix.md) |

## Legacy exit criteria

Legacy mode may be removed only when all of the following are true and the
evidence is recorded (in this document or a linked decision record):

1. `core-managed` is the qualified default in every supported topology, and
   no supported installer, package, or example selects `legacy`.
2. No supported deployment depends on the legacy Controller mutation surface,
   the legacy `Reconciler` provider effectors, or the legacy
   `AgentServer`-only RPCs.
3. The compatibility adapter paths that still route legacy lifecycle RPCs to
   Core have a replacement that covers the supported lifecycle, or are
   documented as intentionally unsupported.
4. The remaining Core executor gaps (network attach/detach) and the other
   open core-managed lifecycle parity gaps (non-local standalone volume create
   or snapshot delete — local classes are Core-routed but `lvm`/`ceph`/`iscsi`/
   `nfs` remain legacy-only and refused by the Core snapshot-delete path;
   standalone volume resize — local raw detached and offline-attached
   (VM desired+observed `Stopped`) growth-only is qualified with status
   **Open — local raw detached and offline-attached growth-only
   qualification; O2a online default-off/unqualified**, while non-local
   classes remain legacy-only and online attached resize remains default-off/
   unqualified behind O2a's internal gate with the agent token unadvertised
   and exact durable owning-node capability report required; O2b online disk
   attach is likewise default-off/unqualified with the agent token unadvertised,
   exact durable owning-node capability report required, and no stopped/legacy
   fallback; O2c live NIC attach is default-off/unqualified with the agent
   token unadvertised, exact durable owning-node capability report required,
   distinct live path, and stopped-only detach/replace; standalone volume restore —
   detached local raw is qualified with status **Open — local detached raw
   qualification**, while non-local/qcow2/attached classes remain
   legacy-only; VM snapshot restore — narrow stopped-VM artifact qualification
   with status **Open — narrow stopped-VM artifact qualification**, while
   broader snapshot-restore cases remain unqualified; live migration and
   control-plane-driven re-homing) are either implemented or explicitly out of
   scope for the supported lifecycle.
5. A deprecation announcement and migration guidance have shipped in the
   CHANGELOG and release notes for at least one published minor release before
   removal.
6. The upgrade/rollback compatibility matrix no longer lists `legacy` as a
   supported rollback target.
7. A maintainer records the removal decision and date; this target may slip,
   but it must not be silently treated as already complete.

Until then, single-host `legacy` remains a selectable compatibility mode and
the shipped warning (`authority_mode=legacy: ... requires an explicit opt-in`)
continues to identify it. Cluster-1.0 feature gates on `legacy` fail closed at
config load per ADR-050.
