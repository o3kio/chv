# Legacy Authority Retirement — Inventory and Parity-Gap Checklist

Status: **tracking document for [issue #1050](https://github.com/o3kio/chv/issues/1050)**.
It records what remains to remove the legacy authority path; it is not a
removal claim. The decision and gate are in
[ADR-050](../adr/050-retire-legacy-authority.md); mode behavior is in the
[authority-mode feature matrix](mode-feature-matrix.md).

Legend: **Open** blocks removal; **Closed** has linked code/test evidence;
**Retained** is a compatibility path that must stay until its own migration
gate closes; **Disposition required** means the surface must either gain a
Core replacement or be explicitly removed/declared unsupported before the
legacy handler can be deleted.

## 1. Legacy-only call-path inventory

All paths below exist in the current tree and are reachable only when
`authority_mode = "legacy"`, except where noted as compatibility code still
composed in `core-managed`. Line references are illustrative anchors; the
symbol names are the contract.

### Configuration and startup

- `crates/chv-config/src/lib.rs` — `AgentAuthorityMode::Legacy`,
  `AgentConfig::authority_mode`, `materialize_agent_jwt_secret` legacy branch,
  and the #1050 fence `AgentConfig::validate_authority_mode_features()` called
  by `load_agent_config()`. The fence refuses `legacy` with
  `cluster.enabled`, `migration.live.enabled`, `storage.nfs.enabled`,
  `network.vlan.enabled`, `ha.enabled`, `backup.enabled`, or
  `deployment.topology = multi-host`.
- `cmd/chv-agent/src/main.rs` — legacy startup composition: explicit warning,
  `Reconciler::new_legacy`, legacy provider/console/metrics/supervisor/
  AgentServer wiring, and legacy volume-lease restoration. `core-native`
  returns before this stack; `core-managed` still composes a compatibility
  `AgentServer`, console, metrics, and supervisor, but uses
  `Reconciler::new_observe_only` and `CoreRuntimeOwner`.
- `crates/chv-agent-core/src/inventory.rs` — reports `AuthorityMode::Legacy`
  from config; always advertises `legacy_copy_replay_v1 = true` on every
  authority mode.
- `crates/chv-agent-runtime-ch/src/core_runtime.rs` — single Core executor
  dispatch; core-managed/core-native paths do not call the legacy reconciler.

### Legacy gRPC `AgentServer` handlers (`crates/chv-agent-core/src/agent_server.rs`)

Compatibility-routed to Core in `core-managed` (translate and submit through
`legacy_core_adapter`): `create_vm`, `start_vm`, `stop_vm`, `reboot_vm`,
`delete_vm`, `delete_volume`, `create_volume` (standalone local `data`
volumes only; non-local classes fail closed before journaling),
`attach_volume`, `detach_volume`, `snapshot_volume`, `clone_volume`,
`delete_volume_snapshot` (standalone `data` volumes on the local carrier
family; non-local classes fail closed), `snapshot_vm`, `resize_vm`, and
`apply_vm_desired_state` (generation 1 creates; generations ≥ 2 are
compute-only `UpdateVm` desired-definition updates).

Fail closed as gRPC `unimplemented` in `core-managed`, with the legacy
effector still present for `legacy`: `apply_node_desired_state`,
`apply_volume_desired_state`, `apply_network_desired_state`,
`resize_volume`, `restore_volume`, `pause_vm`,
`resume_vm`, `power_button_vm`, `add_disk`, `remove_device`, `add_net`,
`resize_disk`, `restore_snapshot`, `coredump_vm`, `start_network`,
`stop_network`, `restart_network`, `migrate_vm`, `update_overlay`,
`send_gratuitous_arp`, and `cancel_migration`.

Explicit core-managed carve-out (accepted, not a legacy-only mutation):
`apply_network_policy` (`crates/chv-agent-core/src/agent_server.rs`) applies
the network firewall policy to an existing topology through nwd
`SetFirewallPolicy`, writes no NodeCache state, and does no unprompted
topology ensure. It is accepted in `core-managed` per #355 M2.2b §3 DP3
(design: `docs/design/issue-355-network-policy-dispatch.md`; pinned by
`apply_network_policy_accepted_in_core_managed_mode`) and is retained/shared
behavior that must not be deleted blindly during legacy removal.

`observe_volume_generation` seeds legacy cache maps in legacy mode and the
Core observation in core-managed mode (#1080). `resolve_inspect_required_operation`
is the inverse gate: available only in core-managed mode.

### Legacy-to-Core compatibility adapter

- `crates/chv-agent-core/src/legacy_core_adapter.rs` — lossless mapping for
  the supported subset (`Create`, `Start`, `Stop`, `Reboot`, `Delete`,
  compute-only `UpdateVm` for VMs; `AttachVolume`/`DetachVolume`; volume
  `Create` (local raw `data` only), `Delete`, `Snapshot`, `DeleteSnapshot`
  (standalone local-carrier `data` only), `Clone`; VM `Snapshot`),
  deterministic namespaced operation IDs/idempotency mapping,
  durable audit metadata, and fail-closed refusal of forced actions and
  unmapped or immutable legacy fields. This module is retained in `core-managed`
  until the Controller gRPC surface itself is retired or replaced.

### Legacy copy replay and CP copy lane

- `crates/chv-agent-core/src/legacy_copy_replay.rs` — per-agent single-flight
  and terminal-ack replay fence used by legacy copy handlers; `AgentServer`
  still holds the registry in every non-`core-native` composition.
- `crates/chv-controlplane-service/src/orchestrator.rs` — the
  `SupervisedLegacyCopy` dispatch lane, `LegacyCopyRegistry`,
  `[orchestrator.legacy_copy]` policy, copy-operation admission/reaping, and
  capability lookup against `node_inventory.legacy_copy_replay_v1` (reported by
  `crates/chv-controlplane-service/src/inventory.rs` and persisted by
  `crates/chv-controlplane-store/src/nodes.rs` / migration `0057` adjacent
  inventory fields). In `core-managed`, snapshot/clone RPCs submit to Core,
  but this supervised-copy compatibility lane and capability handshake are
  still active for copy operation types.

### Legacy reconciler and drain divergence

- `crates/chv-agent-core/src/reconcile.rs` — `Reconciler::new_legacy`
  (the only mutation-capable constructor), `LegacyMutation` state,
  `require_mutation()`, and the legacy provider-mutation arms in
  `reconcile_networks`, `reconcile_volumes`, and `reconcile_vms`. In
  `core-managed`, `Reconciler::new_observe_only` structurally has no mutation
  state and those methods fail closed at their first statement.
- `reconcile.rs` `NodeState::Draining`: legacy requests evacuations through
  `PublishEventRequest` (`DrainMigrateRequest`) and tracks
  `drain_requested_vms`; core-managed observe-only issues no migration
  requests, blocks `Draining` → `Maintenance` while any desired-Running (or
  undecodable) fragment remains, and raises the `drain_blocked` alert.

### Legacy NodeCache authority and migration

- `crates/chv-agent-core/src/cache.rs` and the core-managed compatibility
  projection — legacy NodeCache remains writable/authoritative only in
  `legacy`; in `core-managed` it is a projection rebuilt from the Core store
  and projected after successful Core execution; `core-native` refuses a live
  legacy NodeCache.
- `cellhv-nodecache-migration` + `cellhv-core-startup` — read-only importer and
  checksum-bound `StartupTransaction` import/cutover for existing legacy
  nodes. Unsupported fields fail closed; no automatic adoption, no cache or
  process deletion. This is the compatibility/migration path, not a legacy
  provider effector.

### Control-plane/BFF authority-mode branches

- `crates/chv-controlplane-service/src/lifecycle.rs` —
  `ensure_volume_snapshot_family_supported` / `ensure_node_not_core_managed`
  reject the still-unsupported volume restore (`restore_volume`) surface on
  core-managed nodes. `clone_volume` and snapshot-create do not call this
  check because E04 routed them to the Core execution path, and
  `delete_volume_snapshot` resolves explicit authority: exact `core-managed`
  routes standalone local-carrier `data` deletions through Core (#1103),
  while exact `legacy` keeps the historic direct-stord path (missing/unknown
  authority fails closed). The node-removal stop/force-stop branch uses the
  reported `authority_mode` to avoid `ForceStopVm` on core-managed nodes.
- `crates/chv-controlplane-service/src/orchestrator.rs` — core-managed
  `ForceStopVm` fast-fail and authority-aware `CreateVolume` dispatch, plus
  the core-managed async execution/observation paths that coexist with legacy
  dispatch. Create dispatch resolves authority fail-open: missing/NULL is
  treated as `legacy` (preserving pre-#378 nodes), explicit `core-managed`
  enters the Core lane, explicit `core-native`/unknown values and a replay
  mode mismatch refuse pre-send (pre-marker rows are implicitly
  legacy-accepted, dispatch on legacy/NULL nodes, and refuse on core-managed
  nodes); the Core-managed arm derives all
  provenance from durable volume rows and qualifies only local raw `data`
  volumes with no NFS export linkage, while the legacy arm preserves all
  classes and NFS resolution. Only a core-managed-marked `CreateVolume`
  participates in Core ack/observation; legacy and pre-marker rows keep the
  bounded lifecycle retry path.
  `ResizeVolume` accept/journaling is not gated by authority mode, while the
  agent's `resize_volume` fails closed as `unimplemented` in core-managed
  mode.
- `crates/chv-webui-bff/src/handlers/volumes.rs` (`mutate_volume`) — accepts
  the explicit `action = "resize"` payload and routes it to the
  control-plane's journaled `ResizeVolume` accept (`bff_mutations.rs`), with
  no core-managed rejection; the agent's `unimplemented` response is the
  current fail-closed backstop. The same file's standalone create route is
  authority-aware: it treats missing/NULL authority as `legacy` (pre-#378
  fail-open compatibility), accepts Core-managed local raw creates with no NFS
  export_ref (recording the accepted authority on the operation row), and
  refuses explicit unknown/`core-native` authority, non-local classes on
  core-managed nodes, qcow2, and NFS export linkage before journaling anything.
  Legacy create behavior is unchanged for all classes.
- Proto/schema carriers retained for compatibility (not removed here):
  `proto/controlplane/control-plane-node.proto` `AuthorityMode` and
  `legacy_copy_replay_v1`, migration `0057_node_authority_mode.sql`, and
  `node_inventory.authority_mode`. No proto or schema change is made by #1050.

## 2. Parity-gap checklist

Statuses are the baseline on 2026-12-16 at commit `6b1b66b0` plus the #1050
fence/documentation change. Closing a row requires linked code and test
evidence plus an updated mode-matrix/checklist row; do not close by prose.

| # | Gap / legacy behavior | Core-managed status today | Closure / disposition required | Status |
|---|---|---|---|---|
| 1 | Standalone `CreateVolume` (`AgentServer::create_volume`, BFF `/v1/volumes/create`) | Accepted on legacy for all classes. Core-managed create is qualified **only** for backend class `local` raw `data` volumes with no NFS export linkage: BFF/CP authority checks, Core-journaled `CreateVolume` (migration `0010_create_volume_operation.sql`), executor/projection, and stord operation-scoped provision-only path with durable claims and no session/lease. Non-local classes remain refused on core-managed nodes and legacy-only; no claim of all-class retirement is made | Non-local core-managed create still needs either a backend-qualified Core provision/probe implementation or an explicit unsupported disposition/removal before the legacy handler can be deleted | **Open — local-only qualification** |
| 2 | Volume delete | Legacy stord destroy; #1080 added Core `DeleteVolume` with provenance/class/lease/attachment/generation checks, executor reclaim, and tests (`6b1b66b0`) | Retain evidence; no removal blocker remaining for delete itself | **Closed — #1080** |
| 3 | Volume restore (`restore_volume`) | Legacy effector; agent returns `unimplemented`, CP `ensure_volume_snapshot_family_supported` returns `InvalidArgument` on core-managed | Implement Core operation/executor/projection or explicitly retire the supported API and remove handlers/routes | **Open** |
| 4 | VM snapshot restore (`restore_snapshot`) | Legacy effector; agent returns `unimplemented` in core-managed (`snapshot_vm` itself is routed to Core) | Implement Core restore or explicitly scope out/snapshot-restore-disallow with call-path removal | **Open** |
| 5 | Live migration (`migrate_vm`/`MigrateVm`) | Core-managed agent returns `unimplemented`; CP migration state machine has no core-managed lane; E09 lane ran legacy (lane deviation); #1050 fence now refuses `migration.live` on legacy | Add Core migration/re-homing commands, executor state machine and CP orchestration; qualify in core-managed and record evidence (no qualification claim now) | **Open** |
| 6 | Drain semantics / CP-driven re-homing | Legacy reconciler requests migrations and tracks drain; core-managed blocks drain + raises `drain_blocked`, no re-home path implemented | Implement CP-driven re-home/evacuation for core-managed nodes (and its failure/rollback semantics), or record explicit operator procedure and verify no supported deployment relies on auto-evacuation; align docs/tests | **Open** |
| 7 | VM spec update/resize (`UpdateVm`, `ApplyVmDesiredState` gen ≥ 2, direct `resize_vm`) | Implemented: Core `UpdateVm` is a compute-only desired-definition update; legacy desired-state generation ≥ 2 and direct `resize_vm` route to Core; stopped/non-running VMs atomically persist verified next-boot compute config; running VMs already at target converge without a VMM side effect; running VMs needing a live compute change are refused typed (`Unsupported`) before any config write/VMM side effect and are never implicitly restarted. Native `PATCH` journals compute-only updates; CP observes `ResizeVm` through `GetOperationStatus` (`CORE_OPERATION_KIND_UPDATE_VM = 6`); NodeCache projection preserves attachment generations and never regresses generation. Live CPU/memory resize is not implemented or advertised (`live_update_vcpus=false`, `live_update_memory=false`). Evidence: `update_vm_is_compute_only_and_rejects_every_immutable_field`, `update_vm_acceptance_cas_replay_and_topology_preservation`, `update_vm_compute_*`/`legacy_resize_persists_next_boot_compute`, `update_vm_*` runtime tests, `update_vm_projection_preserves_attachment_generations_and_monotonic_generation`, `resize_vm_in_progress_ack_polls_core_update_journal`, `native_update_vm_persists_compute_only_and_rejects_immutable_changes`, `resize_does_not_succeed_before_executor_completion_and_retry_replays_acceptance` | Retain evidence; stopped/next-boot compute updates are supported, while running live compute changes remain explicitly rejected typed until create-time hotplug reservation and guest qualification exist | **Closed** |
| 8 | Network attach/detach and legacy network handlers (`AttachNetwork`/`DetachNetwork`, `add_net`, `remove_device`, `start_network`, `stop_network`, `restart_network`, `apply_network_desired_state`) | Executor returns `Unsupported` for AttachNetwork/DetachNetwork; AgentServer network handlers `unimplemented` in core-managed; legacy reconcile network mutation arms exist. `apply_network_policy` is an explicit core-managed carve-out accepted by #355 M2.2b (pinned by `apply_network_policy_accepted_in_core_managed_mode`) | Implement Core network attachment/operation model or explicitly retire/unsupported-document the affected call paths; confirm no supported network lifecycle depends on them. Retain `apply_network_policy` as shared/core-managed behavior and do not delete it blindly during removal | **Open** |
| 9 | Other legacy-only AgentServer effectors: `pause_vm`, `resume_vm`, `power_button_vm`, `add_disk`, `resize_disk`, `coredump_vm`, `update_overlay`, `send_gratuitous_arp`, `cancel_migration`, `apply_node_desired_state`, `apply_volume_desired_state` | Fail closed `unimplemented` in core-managed; legacy implementations remain | For each: replace with Core operation/API, or record intentional unsupported disposition and remove the handler/caller before deleting legacy code | **Disposition required** |
| 10 | Legacy copy replay / supervised copy lane (`legacy_copy_replay.rs`, `legacy_copy_replay_v1`, CP `SupervisedLegacyCopy`, `[orchestrator.legacy_copy]`) | Still used for copy-operation admission/replay/observation; core-managed copy RPCs submit to Core but the legacy replay/capability lane remains | Move copy dispatch/replay/observation to Core-native operation projection/status; then remove legacy replay fence, capability advertisement, CP lane and metrics; keep wire/schema compatibility per ADR-014 | **Open** |
| 11 | Legacy `Reconciler` mutation surface (`new_legacy`, `LegacyMutation`, `reconcile_networks/volumes/vms`) | Structurally absent in core-managed (`new_observe_only`); legacy code retained only for opt-in mode | Delete after rows 5–9 no longer require legacy effectors and legacy removal gate passes | **Retained — removal after gate** |
| 12 | Legacy NodeCache authority + `cellhv-nodecache-migration` import/cutover | Retained compatibility projection/import path; core-native refuses live cache; unsupported fields fail closed | Keep migration path through supported upgrade window; document final legacy-node migration and archive retention/rollback before removing legacy | **Retained — migration gate** |
| 13 | Shared Controller-facing stack in core-managed (legacy gRPC `AgentServer`, enrollment/inventory, console server, metrics listener, stord/nwd supervisor, `apply_network_policy` carve-out) | Still composed in core-managed; some are not authority-specific. `apply_network_policy` is accepted by #355 M2.2b as a shared policy carrier, not a legacy mutation blocker | Decouple/keep product-required surfaces; retire only authority-specific legacy parts in the removal change; do not delete still-supported console/metrics/supervisor behavior or `apply_network_policy` blindly | **Retained — decouple at removal** |
| 14 | Authority-mode branching in CP/BFF/agent (`legacy` vs `core-managed` special cases, config enum, inventory mapping) | Code branches exist for accept-time guards and mode reporting | Delete legacy branches with mode collapse; stale `legacy` config must fail closed with migration error; historical rows retained | **Retained — removal after gate** |
| 15 | Release/rollback/migration gate (mode-matrix exit criteria 5–7) | v0.4.0 deprecation announcement planned/added in this change (see CHANGELOG); no published removal release; compatibility matrix lacks removal-era row; no maintainer removal record | Ship deprecation/migration guidance in released notes; update compatibility/rollback matrix to drop `legacy` rollback target; record maintainer removal decision/date and go/no-go evidence | **Open** |
| 16 | Standalone volume resize (`ResizeVolume` / AgentServer `resize_volume`; explicit BFF `mutate_volume` `action = "resize"`) | BFF accepts the resize action and control-plane `resize_volume` journals/dispatches `ResizeVolume` with no authority-mode guard; agent `resize_volume` returns `unimplemented` in core-managed (legacy stord + hypervisor disk resize remains legacy-only). Distinct from VM resize row 7 | Add Core-journaled volume-resize story (command/executor/projection plus CP/BFF mode handling and qualification) or explicitly remove the supported resize surface and its handlers/routes; do not leave an accepted-then-unimplemented core-managed path | **Open** |
| 17 | Standalone volume snapshot delete (`DeleteVolumeSnapshot`) | Core-routed in core-managed mode (#1103, additive migration `0009_delete_volume_snapshot_operation.sql`) for detached, lease-clean standalone `data` volumes on the local carrier family: accept-time existence/ambiguity probe via read-only `StatVolumeSnapshot`, generation fencing/replay, authority/provenance checks, executor runtime, and stord operation-scoped pending/committed deletion records. Legacy direct-stord deletion is preserved; non-local classes, attached volumes, and invalid authority fail closed | Retain evidence; non-local carrier classes remain refused on core-managed nodes and legacy-only, consistent with their unqualified storage-class status | **Closed for local carrier family — #1103** |

## 3. Exit criteria traceability

The seven criteria in the [authority-mode feature matrix](mode-feature-matrix.md#legacy-exit-criteria)
map to this checklist as follows:

1. `core-managed` qualified default in every supported topology, no shipped
   selector uses legacy — shipped configs already select `core-managed`; still
   verify every supported topology/installer lane and keep this criterion open
   until recorded.
2. No supported deployment depends on legacy mutation/AgentServer-only RPCs —
   blocked by checklist rows 1 (non-local classes remain legacy-only),
   3–6, 8–10, 13, and 16.
3. Compatibility adapter paths have replacement or documented intentionally
   unsupported status — blocked by rows 1 (non-local classes), 3–6, 8–10,
   and 16.
4. Remaining Core executor gaps implemented or explicitly out of scope —
   blocked by row 8 (network attach/detach), the standalone volume-resize gap
   in row 16, and the other open lifecycle parity gaps.
5. Deprecation announcement and migration guidance shipped in CHANGELOG and
   release notes for at least one published minor release — #1050 adds the
   unreleased announcement; a released minor still must ship it.
6. Upgrade/rollback compatibility matrix no longer lists `legacy` as a
   supported rollback target — blocked by row 15 / compatibility matrix update.
7. Maintainer records removal decision and date — not yet recorded; target is
   2027-06-30 and may slip only by amendment.

## 4. What #1050 changed and what it did not

Changed:

- added the enforceable legacy feature fence in `chv-config` and targeted
  tests (single-host legacy remains accepted; cluster-1.0 gates/multi-host
  fail closed);
- added ADR-050, this inventory/checklist, and truthful matrix/architecture/
  changelog updates;
- clarified the stale executor-gap note in the mode matrix
  (`AttachVolume`/`DetachVolume` are supported; `UpdateVm`, `AttachNetwork`,
  `DetachNetwork` remain `Unsupported`); and
- recorded the #1080 `DeleteVolume` closure, the standalone volume-resize gap
  (`mutate_volume` `action = "resize"` / `resize_volume`), the
  `apply_network_policy` core-managed carve-out, and the remaining open gaps.

Subsequent Row 7 closure (not part of #1050) added compute-only Core
`UpdateVm` execution, legacy desired-state generation ≥ 2 and direct
`resize_vm` routing, CP `GetOperationStatus` observation, NodeCache projection,
and native API/BFF tests. It supports stopped/non-running next-boot compute
updates and refuses running live compute changes with a typed unsupported
error; it does not claim live vCPU/memory resize support.

Row 1 update (2026-12-18, local-only qualification):

- standalone `CreateVolume` now has a Core-managed path for backend class
  `local` only (raw `data`, no NFS export linkage, safe IDs/owner, bounded
  positive size). BFF/CP resolve missing/NULL authority fail-open as `legacy`
  (pre-#378 compatibility), recognize explicit `legacy`/`core-managed`, refuse
  explicit unknown/`core-native` authority, and refuse a replay after a mode
  change (including a pre-marker row on a core-managed node); legacy and
  pre-marker rows keep bounded retry rather than Core observation. CP derives provenance from durable rows and refuses non-local/
  qcow2/export facts before dispatch. The Core operation
  (additive migration `0010_create_volume_operation.sql`) is projected without
  VM-axis mutation, and stord provisions through a provision-only RPC with a
  durable operation-scoped claim and per-volume mutation gate, leaving no open
  session or lease. Local provisioning uses the canonical `{volume_id}.img`
  carrier and refuses overwrite/ambiguous recovery.
- **Non-local classes (`lvm`, `ceph`, `iscsi`, `nfs`) remain unsupported for
  core-managed standalone create and stay on the legacy path.** Row 1 remains
  Open until those classes are implemented/qualified or explicitly dispositioned
  and the legacy handler is removed; this change does not claim full row 1
  retirement.

Not changed (intentionally, because removal is not yet safe):

- no legacy code path, reconciler arm, adapter, copy-replay lane, proto/schema
  field, or `AgentAuthorityMode` variant was deleted;
- no data/schema migration was added or modified;
- no qualification or removal claim is made; the target stays `2027-06-30`
  and the gate remains **NO-GO** until the rows above close.
