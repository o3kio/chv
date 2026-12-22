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
  `deployment.topology = multi-host`. ADR-051/E14 (design-only) proposes an
  additional default-off `control_plane_replication.enabled` gate, not present
  in the current binary; when implemented it must be added to this fence, and
  `ha.enabled` is planned to become a refusal/no-op compatibility gate.
- `cmd/chv-agent/src/main.rs` — legacy startup composition: explicit warning,
  `Reconciler::new_legacy`, legacy provider/console/metrics/supervisor/
  AgentServer wiring, and legacy volume-lease restoration. `core-native`
  returns before this stack; `core-managed` still composes a compatibility
  `AgentServer`, console, metrics, and supervisor, but uses
  `Reconciler::new_observe_only` and `CoreRuntimeOwner`.
- `crates/chv-agent-core/src/inventory.rs` — reports `AuthorityMode::Legacy`
  from config; advertises `legacy_copy_replay_v1 = true` only for exact
  `legacy` authority (row 10). `core-managed` and `core-native` advertise
  `false`, so a stale or old control plane cannot route Core-managed copies
  into the legacy replay lane. `ServiceVersions.feature_capabilities`
  advertises `live-migration` and `live-migration.shared-storage` only for
  Core-managed/core-native; explicit legacy advertises neither token so a
  shared-storage dispatch must refuse as `FEATURE_UNAVAILABLE` rather than
  silently downgrade (pinned by
  `inventory_advertises_live_migration_capabilities_only_for_core_modes`).
- `crates/chv-agent-runtime-ch/src/core_runtime.rs` — single Core executor
  dispatch; core-managed/core-native paths do not call the legacy reconciler.

### Legacy gRPC `AgentServer` handlers (`crates/chv-agent-core/src/agent_server.rs`)

Compatibility-routed to Core in `core-managed` (translate and submit through
`legacy_core_adapter`): `create_vm`, `start_vm`, `stop_vm`, `reboot_vm`,
`delete_vm`, `delete_volume`, `create_volume` (standalone local `data`
volumes only; non-local classes fail closed before journaling),
`attach_volume`, `detach_volume`, `snapshot_volume`, `clone_volume`,
`delete_volume_snapshot` (standalone `data` volumes on the local carrier
family; non-local classes fail closed), `resize_volume` (detached local raw
`data` standalone volumes growth-only with a positive `expected_generation`;
non-local classes, qcow2/unknown images, and attached volumes fail closed
before side effects), `restore_volume` (Row 3: detached local raw `data`
standalone volumes only with a positive matching `expected_generation`;
non-local classes, qcow2/unknown images, attached volumes, and live/ambiguous
leases are refused by Core, while the legacy direct-stord path remains only
when no Core authority is attached), `snapshot_vm`, `restore_snapshot`
(Row 4: stopped-VM Core-journaled restore under exact `core-managed` authority
with a positive
matching `expected_generation`; the legacy direct-CH path is unchanged for
exact `legacy`), `resize_vm`, `pause_vm`, `resume_vm` (Row 9 pause/resume
slice: Core-journaled `PauseVm`/`ResumeVm` under additive migration
`0014_pause_resume_operations.sql`; the agent ack waits for the executor
outcome through re-dispatch replay; `resume_vm` keeps the D-CL1 rule 8
current-epoch authority check, persists an operation-scoped non-clearing
resume authorization under the derived Core operation id before submission,
does not mint a start authorization, and does not lift the lease fence; the
executor consults the durable fence, admits only the matching resume
authorization, and clears only that authorization after success; start/reboot
fence authorizations also use the derived Core operation id; desired
`Paused` is treated as live by the volume snapshot/clone copy gate; no proto
`CoreOperationKind`/`GetOperationStatus` mapping is added for these two kinds), `apply_vm_desired_state` (generation 1
creates, including desired state `Paused`; generations ≥ 2 are compute-only
`UpdateVm` desired-definition updates), and Row 5 P7-4 `migrate_vm` /
`cancel_migration` (Core-managed shared-storage migration and journaled
cancellation control through the additive Core migrations
`0015_migration_operations.sql` and `0016_migration_cleanup_pending.sql`
(pinned in `tests/fixtures/immutable-migrations.sha256`); missing Core
authority fails closed as `FEATURE_UNAVAILABLE`, unknown/legacy/unsupported
modes and per-volume authorizations are refused before journaling,
destination binds only its advertised migration address, advertises
`receiver_url` only after durable `receiver_ready_at`, and fails closed on
terminal refusal/rollback or active `NeedsAttention` without advertising an
endpoint, cancel reports
`not_tracked`/`cancelled`/`UNAVAILABLE` truthfully without touching the
legacy registry, and explicit `legacy` retains the legacy path).

The remaining 14 Core-gated handlers fail closed as gRPC `unimplemented` in
`core-managed`, with the legacy effector still present for `legacy`:
`apply_node_desired_state`, `apply_volume_desired_state`,
`apply_network_desired_state`, `power_button_vm`, `add_disk`, `remove_device`,
`add_net`, `resize_disk`, `coredump_vm`, `start_network`,
`stop_network`, `restart_network`, `update_overlay`, and
`send_gratuitous_arp`. `remove_node` is also gRPC
`unimplemented` in every authority mode because node removal is a control-plane
lifecycle action, not a Core-gated legacy effector.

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
  the supported subset (`Create` including desired state `Paused`, `Start`,
  `Stop`, `Reboot`, `Pause`, `Resume`, `Delete`, compute-only `UpdateVm` for
  VMs; `AttachVolume`/`DetachVolume`; volume
  `Create` (local raw `data` only), `Delete`, `Snapshot`, `DeleteSnapshot`
  (standalone local-carrier `data` only), `Resize` (detached local raw `data`
  growth-only only), `Clone`; VM `Snapshot`, VM `RestoreSnapshot` (row 4:
  journal-only VM-subject command carrying a positive observed generation)),
  deterministic namespaced operation IDs/idempotency mapping,
  durable audit metadata, and fail-closed refusal of forced actions and
  unmapped or immutable legacy fields. This module is retained in `core-managed`
  until the Controller gRPC surface itself is retired or replaced.

### Legacy copy replay and CP copy lane

- `crates/chv-agent-core/src/legacy_copy_replay.rs` — per-agent single-flight
  and terminal-ack replay fence used only by legacy copy handlers; `AgentServer`
  still holds the registry in every non-`core-native` composition, but row 10
  routes `core-managed` `SnapshotVolume`/`CloneVolume`/`RestoreVolume`
  handlers to Core authority before replay-fence admission, so they never
  write or read legacy replay state even when a stale control plane sends the
  replay marker.
- `crates/chv-controlplane-service/src/orchestrator.rs` — the
  `SupervisedLegacyCopy` dispatch lane, `LegacyCopyRegistry`,
  `[orchestrator.legacy_copy]` policy, legacy copy admission/reaping, and
  capability lookup against `node_inventory.legacy_copy_replay_v1` (reported
  by `crates/chv-controlplane-service/src/inventory.rs` and persisted by
  `crates/chv-controlplane-store/src/nodes.rs` / migration `0057` adjacent
  inventory fields). Row 10 fences this compatibility machinery to explicit
  `legacy` authority: only unmarked legacy rows on a `legacy` node that
  advertises the capability are eligible. Core-managed
  `SnapshotVolume`/`CloneVolume` rows carry a durable
  `volume-copy-authority=core-managed;` identity marker, resolve authority
  fail-closed, dispatch directly through the Core RPC path without the legacy
  replay marker, and use the Core ack/observation/status family. Core-marked
  or malformed rows are refused pre-send even if the lane is bypassed or a
  stale inventory row still advertises the capability; legacy timeout-policy
  deadlines are reused but lane budgets and legacy metrics never govern Core
  rows. The proto field `legacy_copy_replay_v1` and its schema remain reserved
  for ADR-014 wire compatibility; the field is not repurposed.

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
  `restore_volume` resolves explicit authority from the durable volume/node
  row: exact `core-managed` routes detached local raw `data` restores through
  the qualified Core path (positive caller-observed generation, canonical safe
  snapshot name, snapshot-existence probe before journaling), while exact
  `legacy` keeps the historic direct-stord path; missing/NULL/`core-native`/
  unknown authority fails closed before journaling. `delete_volume_snapshot`
  resolves explicit authority the same way: exact `core-managed` routes
  standalone local-carrier `data` deletions through Core (#1103), while exact
  `legacy` keeps the historic direct-stord path (missing/unknown authority
  fails closed). Row 10 applies explicit fail-closed authority resolution to
  `snapshot_volume` and `clone_volume` from the durable volume-owning node:
  exact `legacy` keeps the historical direct-stord accept and unmarked
  idempotency key, exact `core-managed` journals a Core operation whose
  generated/fixed/request idempotency key carries the durable
  `volume-copy-authority=core-managed;` prefix while raw correlation/dispatch
  payloads stay unchanged, and missing/NULL/`core-native`/unknown authority
  fails closed before journaling. Core-row replay resolves marked natural and
  explicit keys, returns terminal success without mutation, conflicts
  mismatched generation/name/identity, and refuses replay after downgrade to
  `legacy`; a legacy-row replay after upgrade to `core-managed` is refused
  symmetrically without mutation. The old
  `ensure_volume_snapshot_family_supported` /
  `ensure_node_not_core_managed` blanket restore refusal was removed with
  row 3. `restore_snapshot` resolves the durable VM placement/authority: exact
  `core-managed` routes the stopped-VM restore through the narrow Core path
  (positive matching `expected_generation`, strict path/safe VM id, desired
  power `Stopped`/`Created`, observed runtime absent/`Stopped`/`Created`/
  `Shutdown`), while exact `legacy` authorizes via durable VM authority,
  preserves historical request-node acceptance, and dispatches to the effective
  VM placement node (`dispatch_node_id` NULL falls back to
  `vm_desired_state.target_node_id`, then `live_vms.node_id`) on the historic
  direct-CH path while
  journaling `expected_generation = NULL`; missing/NULL/`core-native`/unknown
  authority fails closed before journaling. The node-removal
  stop/force-stop branch uses the reported
  `authority_mode` to avoid `ForceStopVm` on core-managed nodes.
- `crates/chv-controlplane-service/src/orchestrator.rs` — core-managed
  `ForceStopVm` fast-fail and authority-aware `CreateVolume`/`ResizeVolume`/
  `RestoreVolume`/`RestoreSnapshot` dispatch, plus the core-managed async
  execution/observation paths that coexist with legacy dispatch. Restore
  snapshot resolves authority fail-closed (exact `legacy`/`core-managed`
  only), distinguishes Core rows by a positive journaled
  `expected_generation`, refuses Core-marked rows on a legacy node and
  non-Core rows on a core-managed node, requires a non-empty source, joins
  Core restore rows to the Core observation family (excluded from the legacy
  copy lane), and keeps pre-send/store-read refusals in the bounded retry arm.
  Create and resize dispatch resolve
  authority fail-open: missing/NULL is treated as `legacy` (preserving
  pre-#378 nodes), explicit `core-managed` enters the Core lane, explicit
  `core-native`/unknown values and a replay mode mismatch refuse pre-send
  (pre-marker rows are implicitly legacy-accepted, dispatch on legacy/NULL
  nodes, and refuse on core-managed nodes). Restore resolves authority
  fail-closed (only exact `legacy`/`core-managed`), distinguishes Core rows
  by durable positive `expected_generation` (legacy rows keep NULL), rechecks
  durable provenance/generation/attachment/lease/marker before dispatch, and
  never sends Core restore rows through the legacy copy replay lane even
  after a node downgrade; the Core-managed arms derive all provenance from durable
  volume rows. Create qualifies only local raw `data` volumes with no NFS export
  linkage; resize qualifies only detached local raw `data` standalone volumes
  with no NFS export linkage, positive bounded growth-only sizes, and a positive
  caller `expected_generation`. The legacy arms preserve all classes, NFS
  resolution, and attached resize behavior. Only core-managed-marked
  `CreateVolume`/`ResizeVolume` rows participate in Core ack/observation;
  legacy and pre-marker rows keep the bounded lifecycle retry path. Row 10
  copy dispatch validates the durable copy authority before send: marked
  Core `SnapshotVolume`/`CloneVolume` rows dispatch direct Core RPCs (with the
  capacity-scaled copy deadline reused from #959, no legacy replay metadata,
  and Core ack/observation handling), while explicit legacy/unmarked rows keep
  the legacy lane and bounded retry contract. Malformed markers and
  core-to-legacy/legacy-to-core transitions refuse pre-send as bounded typed
  `InvalidArgument` rather than silently changing authority.
- `crates/chv-webui-bff/src/handlers/volumes.rs` (`mutate_volume`) — accepts
  the explicit `action = "resize"` payload and routes it to the control-plane's
  journaled `ResizeVolume` accept (`bff_mutations.rs`). The create and resize
  routes are authority-aware: both treat missing/NULL authority as `legacy`
  (pre-#378 fail-open compatibility), accept explicit `legacy`/`core-managed`
  authority, and refuse explicit unknown/`core-native` authority before
  journaling anything. On `core-managed`, create requires local/raw/data/no-NFS
  qualification and resize requires provenance/class/raw/detached/no-export/
  data/growth qualification plus a positive `expected_generation`, refusing
  unqualified or stale requests before any journal/marker side effect; legacy
  create and resize preserve all classes and attached behavior. The agent's
  `resize_volume` routes only qualified core-managed requests to Core
  submit/wait-ack and fails closed otherwise.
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
| 3 | Volume restore (`restore_volume`) | Legacy direct-stord restore is preserved only on explicit `legacy` nodes and journals `expected_generation = NULL`. Core-managed restore is qualified **only** for detached standalone local raw `data` volumes with no NFS/export linkage, safe volume/owner IDs, canonical safe snapshot name (≤255 bytes), a positive caller-observed `expected_generation` (≤`i64::MAX`) matching current desired generation, snapshot existence proven by the read-only probe before journaling, and no attachments/leases/marker conflicts: Core-journaled `RestoreVolume` (additive migration `0012_restore_volume_operation.sql`), executor/projection, and operation-scoped stord pending/committed restore claims requiring backend verified-restore capability with verified xattr-identity/no-follow restore. Missing/NULL/`core-native`/unknown authority, non-local classes (`lvm`/`ceph`/`iscsi`/`nfs`), qcow2/unknown images, attached volumes, and live/ambiguous leases fail closed; Core-row replay after a downgrade to legacy is refused when it carries an explicit operation id or positive caller-observed generation (an `E = 0`/`desired_state_version = "auto"` replay retains the historical legacy path). `StatVolumeSnapshot` proves existence only, so restore has no accept-time capacity/size qualification | Non-local classes, qcow2/unknown images, and attached volumes remain refused on core-managed nodes and legacy-only; no all-class/all-case retirement claim is made | **Open — local detached raw qualification** |
| 4 | VM snapshot restore (`restore_snapshot`) | Row 4 narrow stopped-VM artifact qualification (on `main` after the rc.23 cut; not in rc.22/rc.23): exact `core-managed` authority routes a stopped VM (desired `Stopped`/`Created`, observed runtime absent/`Stopped`/`Created`/`Shutdown`) with a positive matching `expected_generation` through the Core-journaled `RestoreSnapshot` operation (additive migration `0013_restore_snapshot_operation.sql`, VM-subject journal-only command), with durable replay/authority/dispatch-node fences, a confined structural config cross-check before any marker write, and a durable `restore_intent`/`restored_paused`/`resuming` marker for retries/process recovery (fresh VMM restore with `resume: false`, no `/vm.create`, controlled resume). Exact `legacy` keeps the unchanged direct-CH path and journals `expected_generation = NULL`; missing/NULL/`core-native`/unknown authority fails closed. Snapshot integrity/memory/device/firmware compatibility and KVM/lab/release qualification are not claimed; P5-L4 exposes read-only VM `desired_generation` through `/v1/vms`, `/v1/vms/get`, `chvctl vm get`, and the UI detail, and the Web UI restore now sends the observed value as `expected_generation` and fails closed when it is missing/0/invalid (stale conflicts surface as 409). Running-VM restore, changed/unmatched attached-disk or device configurations, snapshot integrity, memory, device/firmware compatibility, and broader cases remain explicitly unsupported/unqualified | Broader snapshot-restore cases beyond confined structural stopped-VM artifacts remain unqualified; keep the legacy handler until those cases are implemented/qualified or explicitly dispositioned | **Open — narrow stopped-VM artifact qualification** |
| 5 | Live migration (`migrate_vm`/`MigrateVm`) | P7-4 agent parity landed (additive Core migrations `0015_migration_operations.sql` and `0016_migration_cleanup_pending.sql` pinned in `tests/fixtures/immutable-migrations.sha256`, P7-3 operation/record/fence substrate): Core-managed `migrate_vm` routes source/destination shared-storage memory migration through Core submit/wait-ack, validates authorized/role-bound requests and fails closed on absent authority (`FEATURE_UNAVAILABLE`), unknown/legacy modes, pause-first shared mode, per-volume authorizations, and invalid receiver URLs before journaling; destination binds only its advertised address, reuses the durable receiver URL on exact replay, rejects caller-supplied URLs, and does not acknowledge `receiver_url` until the durable destination `receiver_ready_at` marker exists (bounded wait; terminal pre-ready refusal/rollback returns a failed ack with journaled code/reason, active `NeedsAttention` fails closed without an endpoint on both fresh/replay paths, and timeout returns `UNAVAILABLE`); `cancel_migration` journals idempotent durable cancellation control without touching the legacy task registry, reports `not_tracked` when no active target operation exists, reports `cancelled=true` only after a tracked pre-send target operation/record confirms stop within the bounded wait (`MIGRATION_CANCEL_CONFIRM_TIMEOUT`, 4s), and returns `UNAVAILABLE` without false confirmation while a task is at or past the send/receiver-ready boundary or when confirmation times out (it performs no hypervisor effect itself); `GetOperationStatus` observes source/destination/cancel migration kinds with identity binding. Explicit `legacy` behavior is unchanged (mismatched attached authority fails closed). Runtime/Core tests cover preflight refusal codes, standby no-write/no-boot and activation promotion, receiver-ready boundary, pre/post-send cancel, source/destination restart ambiguity, unresolved source intent blocking recovery, and forward-completion. Evidence: `core_managed_migrate_vm_routes_source_and_destination_to_core`, `core_managed_migrate_vm_destination_replay_reuses_durable_receiver_url`, `core_managed_migrate_vm_destination_ack_times_out_until_durable_receiver_ready`, `core_managed_migrate_vm_destination_terminal_failure_returns_journaled_code`, `core_managed_migrate_vm_destination_needs_attention_fails_closed_on_replay`, `core_managed_migrate_vm_destination_refuses_caller_receiver_url_and_unadvertised_bind`, `core_managed_migrate_vm_without_authority_fails_closed`, `legacy_mode_with_attached_authority_refuses_migration_authority_mismatch`, `core_managed_migrate_vm_rejects_unsupported_modes_before_journaling`, `core_managed_migrate_vm_preflight_refusals_carry_contract_codes`, `core_managed_cancel_migration_journals_control_without_legacy_registry`, `core_managed_cancel_migration_confirms_tracked_pre_send_rollback`, `core_managed_cancel_migration_refuses_false_confirmation_after_send_or_receiver_ready`, `core_managed_cancel_migration_timeout_keeps_request_queued`, `core_managed_cancel_migration_refusal_carries_code_metadata`, `core_operation_status_observes_migration_role_and_cancel_kinds`, and `migration_core_runtime_test` scenarios. CP core-managed orchestration/reaper/observation lane (P7-5) is not yet implemented, and no KVM/lab/release qualification is claimed | Add CP core-managed orchestration/observation, receiver ticket/standby/activation coordination, forward recovery, cancellation and drain/re-homing callers; qualify in a reviewed lab run and record evidence (P7-5/P7-6/P7-7; design in [`core-managed-live-migration-design.md`](../cluster/core-managed-live-migration-design.md)) | **Open — agent parity landed; CP core-managed lane and qualification pending** |
| 6 | Drain semantics / CP-driven re-homing | Legacy reconciler requests migrations and tracks drain; core-managed blocks drain + raises `drain_blocked`, no re-home path implemented | Implement CP-driven re-home/evacuation for core-managed nodes (and its failure/rollback semantics), or record explicit operator procedure and verify no supported deployment relies on auto-evacuation; align docs/tests. Proposed bounded explicit-plan semantics recorded in [`core-managed-live-migration-design.md`](../cluster/core-managed-live-migration-design.md) (Phase 7 P7-2; design only — implementation/evidence not landed) | **Open** |
| 7 | VM spec update/resize (`UpdateVm`, `ApplyVmDesiredState` gen ≥ 2, direct `resize_vm`) | Implemented: Core `UpdateVm` is a compute-only desired-definition update; legacy desired-state generation ≥ 2 and direct `resize_vm` route to Core; stopped/non-running VMs atomically persist verified next-boot compute config; running VMs already at target converge without a VMM side effect; running VMs needing a live compute change are refused typed (`Unsupported`) before any config write/VMM side effect and are never implicitly restarted. Native `PATCH` journals compute-only updates; CP observes `ResizeVm` through `GetOperationStatus` (`CORE_OPERATION_KIND_UPDATE_VM = 6`); NodeCache projection preserves attachment generations and never regresses generation. Live CPU/memory resize is not implemented or advertised (`live_update_vcpus=false`, `live_update_memory=false`). Evidence: `update_vm_is_compute_only_and_rejects_every_immutable_field`, `update_vm_acceptance_cas_replay_and_topology_preservation`, `update_vm_compute_*`/`legacy_resize_persists_next_boot_compute`, `update_vm_*` runtime tests, `update_vm_projection_preserves_attachment_generations_and_monotonic_generation`, `resize_vm_in_progress_ack_polls_core_update_journal`, `native_update_vm_persists_compute_only_and_rejects_immutable_changes`, `resize_does_not_succeed_before_executor_completion_and_retry_replays_acceptance` | Retain evidence; stopped/next-boot compute updates are supported, while running live compute changes remain explicitly rejected typed until create-time hotplug reservation and guest qualification exist. Design-only [ADR-052](../adr/052-live-vm-cpu-memory-hotplug-reservations.md) defines that future create-time reservation and qualification model; it is not implemented, does not change this **Closed** stopped/next-boot scope, and live CPU/memory resize remains not implemented or advertised (`live_update_vcpus=false`, `live_update_memory=false`) | **Closed** |
| 8 | Network attach/detach and legacy network handlers (`AttachNetwork`/`DetachNetwork`, `add_net`, `remove_device`, `start_network`, `stop_network`, `restart_network`, `apply_network_desired_state`) | Executor returns `Unsupported` for AttachNetwork/DetachNetwork; AgentServer network handlers `unimplemented` in core-managed; legacy reconcile network mutation arms exist. P3-L1: CP lifecycle admission for `add_net`/`remove_device` fails closed before journaling on exact `core-managed` nodes with typed `Unsupported` (matching the agent's `unimplemented` message); legacy/absent mode fail-open behavior is preserved. `apply_network_policy` is an explicit core-managed carve-out accepted by #355 M2.2b (pinned by `apply_network_policy_accepted_in_core_managed_mode`). The executable disposition matrix below pins all Row 8 surfaces, their evidence tests, and the remaining caller/admission disposition gaps | Implement Core network attachment/operation model or explicitly retire/unsupported-document the affected call paths; confirm no supported network lifecycle depends on them. Retain `apply_network_policy` as shared/core-managed behavior and do not delete it blindly during removal | **Open** |
| 9 | Other legacy-only AgentServer effectors: `pause_vm`, `resume_vm`, `power_button_vm`, `add_disk`, `resize_disk`, `coredump_vm`, `update_overlay`, `send_gratuitous_arp`, `cancel_migration`, `apply_node_desired_state`, `apply_volume_desired_state` | Guarded Pause/Resume Core-managed slice (migration `0014_pause_resume_operations.sql`, migration fixture pinned in `tests/fixtures/immutable-migrations.sha256`): `RequestedPowerState::Paused`, `OperationKind::{PauseVm,ResumeVm}`, adapter/executor arms, NodeCache projection (`Paused`/`Running`) and legacy-cache import acceptance for `Paused`; `resume_vm` retains the handler current-epoch authority check, persists an operation-scoped non-clearing resume authorization on the existing fence under the derived Core operation id before submission, and neither mints a start authorization nor lifts the lease fence; the executor consults the durable fence, admits only the matching resume authorization, and clears just that authorization after adapter resume success while retaining the fence; CP acks both through the execution-ack set with bounded dispatch-error retry (no Core observation/durable CP marker, no `CoreOperationKind`/`GetOperationStatus` mapping). P3-L1: CP lifecycle admission for `add_disk`/`resize_disk`/`send_gratuitous_arp` fails closed before journaling on exact `core-managed` nodes with typed `Unsupported` (matching the agent's `unimplemented` message); legacy/absent mode fail-open behavior is preserved. P7-4 moved `cancel_migration` to Core-routed journaled cancellation control (additive Core migrations `0015_migration_operations.sql` and `0016_migration_cleanup_pending.sql`; missing authority fails closed `FEATURE_UNAVAILABLE`, explicit `legacy` retained, and the Core handler never signals the legacy task registry). The remaining effectors still fail closed `unimplemented` in core-managed; legacy implementations remain. The executable disposition matrix below pins each Row 9 surface and its evidence test | For each remaining effector: replace with Core operation/API, or record intentional unsupported disposition and remove the handler/caller before deleting legacy code. Pause/Resume are not yet a legacy-removal closure claim: no KVM/lab/release qualification or retirement of their legacy implementations is recorded here | **Open — pause/resume and migration cancel Core-routed; remaining effectors disposition required** |
| 10 | Legacy copy replay / supervised copy lane (`legacy_copy_replay.rs`, `legacy_copy_replay_v1`, CP `SupervisedLegacyCopy`, `[orchestrator.legacy_copy]`) | Row 10 route: core-managed `SnapshotVolume`/`CloneVolume` resolve authority fail-closed, carry a durable `volume-copy-authority=core-managed;` key marker, dispatch/replay/observe through Core without the legacy replay fence, lane, capability, replay metadata, or legacy lane metrics; the agent advertises `legacy_copy_replay_v1` only for exact `legacy`; legacy lane/eligibility/seams exclude core-managed rows and malformed markers and refuse mixed-version/mismatched-authority rows pre-send. Explicit `legacy` compatibility (unmarked keys, lane, replay fence/marker, `[orchestrator.legacy_copy]` parsing) is preserved; the replay fence, lane, capability field, and legacy metrics still exist for that compatibility mode | Keep explicit legacy compatibility until its migration gate closes; then remove legacy replay fence, capability advertisement/field (reserved per ADR-014), CP lane, legacy config behavior, and metrics. Row 10 is not closed by the Core-managed path alone; #1050 remains OPEN/NO-GO | **Open — Core-managed copy path fenced; legacy compatibility retained** |
| 11 | Legacy `Reconciler` mutation surface (`new_legacy`, `LegacyMutation`, `reconcile_networks/volumes/vms`) | Structurally absent in core-managed (`new_observe_only`); legacy code retained only for opt-in mode | Delete after rows 5–9 no longer require legacy effectors and legacy removal gate passes | **Retained — removal after gate** |
| 12 | Legacy NodeCache authority + `cellhv-nodecache-migration` import/cutover | Retained compatibility projection/import path; core-native refuses live cache; unsupported fields fail closed | Keep migration path through supported upgrade window; document final legacy-node migration and archive retention/rollback before removing legacy | **Retained — migration gate** |
| 13 | Shared Controller-facing stack in core-managed (legacy gRPC `AgentServer`, enrollment/inventory, console server, metrics listener, stord/nwd supervisor, `apply_network_policy` carve-out) | Still composed in core-managed; some are not authority-specific. `apply_network_policy` is accepted by #355 M2.2b as a shared policy carrier, not a legacy mutation blocker | Decouple/keep product-required surfaces; retire only authority-specific legacy parts in the removal change; do not delete still-supported console/metrics/supervisor behavior or `apply_network_policy` blindly | **Retained — decouple at removal** |
| 14 | Authority-mode branching in CP/BFF/agent (`legacy` vs `core-managed` special cases, config enum, inventory mapping) | Code branches exist for accept-time guards and mode reporting | Delete legacy branches with mode collapse; stale `legacy` config must fail closed with migration error; historical rows retained | **Retained — removal after gate** |
| 15 | Release/rollback/migration gate (mode-matrix exit criteria 5–7) | v0.4.0 deprecation announcement planned/added in this change (see CHANGELOG); no published removal release; compatibility matrix lacks removal-era row; no maintainer removal record | Ship deprecation/migration guidance in released notes; update compatibility/rollback matrix to drop `legacy` rollback target; record maintainer removal decision/date and go/no-go evidence | **Open** |
| 16 | Standalone volume resize (`ResizeVolume` / AgentServer `resize_volume`; explicit BFF `mutate_volume` `action = "resize"`) | Legacy path unchanged for all classes and attached volumes. Core-managed resize is qualified **only** for detached local raw `data` standalone volumes with no NFS export linkage, safe IDs/owner, positive bounded growth-only size, and a positive caller `expected_generation`: fail-open missing/NULL authority as `legacy` plus explicit `legacy`/`core-managed` authority (explicit unknown/`core-native` and mode changes refuse pre-journal/pre-send) and durable-row provenance resolution, Core-journaled `ResizeVolume` (additive migration `0011_resize_volume_operation.sql`; CP migration `0102` persists `resize_operation_id`), executor/projection, and stord operation-scoped detached resize with durable claims and no session/lease. Non-local classes (`lvm`, `ceph`, `iscsi`, `nfs`), qcow2/unknown images, and attached volumes remain refused on core-managed nodes and legacy-only; no claim of all-class/all-case retirement is made. Distinct from VM resize row 7 | Non-local and attached core-managed resize still need backend-qualified Core implementations or an explicit unsupported disposition/removal before the legacy `resize_volume` handler can be deleted | **Open — local detached raw growth-only qualification** |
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
   3 (non-local/qcow2/attached restore remains legacy-only), 4 (narrow
   stopped-VM artifact qualification only), 5–6, 8–10, 13, and 16 (non-local
   classes remain legacy-only; row 16 non-local/attached resize remains
   legacy-only).
3. Compatibility adapter paths have replacement or documented intentionally
   unsupported status — blocked by rows 1 (non-local classes), 3 (non-local/
   qcow2/attached restore), 4 (narrow stopped-VM artifact qualification only),
   5–6, 8–10, 13, and 16 (non-local and attached resize).
4. Remaining Core executor gaps implemented or explicitly out of scope —
   blocked by row 8 (network attach/detach), the non-local/qcow2/attached
   volume-restore qualification gap in row 3, the row 4 narrow stopped-VM
   artifact qualification gap, the non-local/attached volume-resize
   qualification gap in row 16, and the other open lifecycle parity gaps.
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
error; it does not claim live vCPU/memory resize support. Proposed design-only
[ADR-052](../adr/052-live-vm-cpu-memory-hotplug-reservations.md) records the
future create-time hotplug reservation model and qualification gates without
implementing or advertising live resize and without reopening or changing this
stopped/next-boot closure.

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

Row 16 update (2026-12-18, local detached raw growth-only qualification):

- standalone volume resize now has a Core-managed path **only** for detached
  local raw `data` standalone volumes without NFS export linkage, safe
  IDs/owner, positive bounded growth-only sizes (`new_size_bytes > current
  capacity_bytes`), and a positive caller-supplied `expected_generation`.
  **Non-local classes (`lvm`, `ceph`, `iscsi`, `nfs`), qcow2/unknown images,
  and attached volumes remain refused on core-managed nodes and legacy-only**;
  the legacy path preserves all classes and attached behavior byte-for-byte.
  No claim of all-class/all-case retirement is made.
- BFF/CP resolve missing/NULL authority fail-open as `legacy` (pre-#378
  compatibility), recognize explicit `legacy`/`core-managed` authority, and
  refuse explicit unknown/`core-native` authority or a replay after mode change
  before journaling; provenance is derived only from durable `volumes`/
  desired-state/node facts and contradicted/NFS/unsafe facts refuse
  pre-journal/pre-send.
  CP migration `0102_volume_resize_operation_identity.sql` adds
  `resize_operation_id` to `volume_desired_state`; `set_volume_resize` and
  PATCH guards prevent stale/other-operation acks from clearing or overwriting
  a newer marker/capacity, and owner-guarded completion persists expected
  generation and idempotent replay.
- the agent adapter validates and translates the legacy RPC into Core
  `MutationCommand::ResizeVolume` before journaling and the handler
  submits/waits for the terminal ack; `GetOperationStatus` maps the new
  operation to a volume subject. The Core runtime re-validates subject,
  provenance, class, raw image, size/growth, generation oracles, and durable
  attachment before calling `HostResourceController::resize_volume`; no
  VM-axis projection/session is created for detached resize.
- additive Core migration `0011_resize_volume_operation.sql` extends the
  operation kind/subject constraints for `ResizeVolume`; no standalone Core
  volume table is introduced.
- stord reuses durable `volume_mutation_claims` kind `resize` with a
  per-volume mutation gate and an operation-keyed parameter digest binding
  volume + backend class + locator + expected old size + new size + canonical
  options. It rejects open
  or ambiguous sessions, requires a canonical local `{volume_id}.img` locator
  with no-follow validation, probes exact old size on first attempt, grows
  only to exactly the requested size with file+parent sync/durability, commits
  pending recovery only on an exact new-size artifact with no `.part` sibling
  (otherwise failing closed), and aborts the pending claim on a reported
  backend failure. The legacy session-first attached resize path is unchanged
  when the additive Core fields are absent.
- Row 16 remains **Open — local detached raw growth-only qualification** until
  non-local/attached classes are implemented/qualified or explicitly
  dispositioned and the legacy handler is removed; this change does not claim
  full row 16 retirement. Design writeup:
  [`row-16-volume-resize.md`](../../design/row-16-volume-resize.md).

Row 3 update (2026-12-18, local detached raw qualification):

- standalone volume restore now has a Core-managed path **only** for detached
  local raw `data` standalone volumes without NFS/export linkage, safe
  volume/owner IDs, a canonical safe snapshot name, a positive caller-observed
  `expected_generation` equal to the volume's current desired generation,
  snapshot existence proven by the read-only probe before journaling, and no
  attachments, live/ambiguous leases, or conflicting snapshot-family marker.
  **Non-local classes (`lvm`, `ceph`, `iscsi`, `nfs`), qcow2/unknown images,
  attached volumes, and lease-blocked volumes remain refused on core-managed
  nodes and legacy-only**; the legacy direct-stord path preserves all other
  behavior byte-for-byte and journals `expected_generation = NULL`. No claim
  of all-class/all-case retirement is made. Row 3 remains
  **Open — local detached raw qualification** until those classes/cases are
  implemented/qualified or explicitly dispositioned and the legacy handler is
  removed.
- authority resolution is explicit and fail-closed: exact `legacy` keeps the
  historic direct-stord restore, exact `core-managed` enters the Core path,
  and missing/NULL/`core-native`/unknown authority refuses before journaling
  or side effects. A Core-journaled row replayed after a downgrade to `legacy`
  refuses rather than silently reverting to direct-stord behavior when it
  carries an explicit operation id or positive caller-observed generation (an
  `E = 0`/`desired_state_version = "auto"` replay retains the historical
  legacy path). The BFF restore mutation accepts optional
  `expected_generation` (absent/NULL/zero stays legacy-compatible; malformed
  values are `BadRequest`; Core-managed accept requires a positive value
  fitting the signed journal column).
- the control plane derives provenance only from durable `volumes`/
  `volume_desired_state`/node facts, re-validates qualification before
  journaling and before dispatch, preserves the `snapshot_op = "restore"`
  marker and operation-owner terminal clearing, and maps Core restore into the
  execution-acked/observation/status families. Legacy `RestoreVolume` rows
  keep bounded/synchronous copy behavior; Core restore rows (durable positive
  expected generation) are excluded from the legacy copy replay lane even if
  the node later reports `legacy`.
- additive proto fields carry durable provenance; the Core model adds
  `OperationKind::RestoreVolume`/`MutationCommand::RestoreVolume` with additive
  migration `0012_restore_volume_operation.sql` (no standalone Core volume
  table). The agent adapter validates and translates the legacy RPC before
  journaling, maps `GetOperationStatus` to a volume subject, and the Core
  runtime re-validates subject/provenance/class/raw/no-export/kind/generation/
  attachment/lease/session facts under the volume lock before calling the
  operation-scoped stord restore. Succeeded operation replay returns the
  original operation without mutating state; stale generations conflict.
- stord requires the selected backend to advertise
  `supports_verified_snapshot_restore()` (default false; local opts in) and
  refuses other backends with `SNAPSHOT_UNSUPPORTED_BACKEND` before probe,
  claim insertion, or byte copy. It persists durable `snapshot_restores`
  pending/committed claims (committed records retained for 7 days; an expired
  committed claim is treated as absent on probe and lazily deleted/reclaimed on
  begin so it is not replay authority; pending claims are never pruned or
  expired) keyed by operation + volume + snapshot + expected generation and
  bound to the snapshot xattr identity. Snapshot names are capped at 255 bytes
  and generations must fit `1..=i64::MAX` across Core/agent/runtime/stord
  boundaries. Replay of a pending claim with a missing or changed snapshot
  identity fails closed instead of inferring success. Verified restore opens
  the canonical snapshot with no-follow/cloexec flags, proves the xattr
  identity on the same descriptor the copy reads, refuses symlink/non-regular/
  missing/empty/mismatched artifacts and non-regular destinations, creates its
  temporary exclusively with `create_new` + `O_NOFOLLOW` (unlinking a stale
  regular temp before exclusive retry, never truncating or following it), and
  keeps the cancellation-safe temp cleanup/atomic rename behavior. When the
  additive Core fences are absent/zero the legacy restore path is byte-for-byte
  unchanged. Legacy rows journal `expected_generation = NULL` and gain no Core
  fence; a Core-row replay after a downgrade to legacy is refused only when it
  carries an explicit operation id or positive caller-observed generation (an
  `E = 0`/`desired_state_version = "auto"` replay retains the historical
  legacy path).
- **Capacity/size boundary:** the accept-time `StatVolumeSnapshot` probe
  returns only existence, not snapshot size or destination capacity. Core
  restore therefore performs no accept-time capacity/size comparison; the
  stord copy preserves the verified snapshot bytes and surfaces filesystem
  exhaustion (`ENOSPC`/`EDQUOT`) as a runtime resource-exhaustion refusal.
  Design writeup: [`row-3-volume-restore.md`](../../design/row-3-volume-restore.md).

Row 4 update (2026-12-18, narrow stopped-VM artifact qualification; on `main`
after the rc.23 cut, not in rc.22/rc.23):

- VM snapshot restore now has a Core-managed path **only** for a stopped VM
  (desired power `Stopped`/`Created`, observed runtime absent/NULL or exact
  `Stopped`/`Created`/`Shutdown`) with a positive caller-observed
  `expected_generation` (≤`i64::MAX`) equal to the VM's current desired
  generation, strict safe VM id, structurally valid confined snapshot path,
  and a self-contained snapshot artifact directory. Authority is resolved from
  durable VM placement: exact `legacy` authorizes via durable VM authority,
  preserves historical request-node acceptance, and dispatches to the
  effective VM placement node (`dispatch_node_id` NULL falls back to
  `vm_desired_state.target_node_id`, then `live_vms.node_id`) on the historic
  direct-CH path while
  journaling `expected_generation = NULL`, exact `core-managed` enters the
  Core path, and missing/NULL/`core-native`/unknown authority fails closed
  before journaling or side effects. The Core restore
  is journal-only and writes no desired state or generation bump. Row 4
  remains **Open — narrow stopped-VM artifact qualification**; no
  snapshot-integrity, memory, device, or firmware compatibility claim and no
  KVM/lab/release qualification is made.
- the BFF `/v1/vms/snapshots/restore` route reads `snapshot_id` and optional
  `expected_generation` (not `vm_id`; the VM is derived from the stored
  snapshot row), rejects malformed/out-of-range generations before dispatch,
  rejects a final artifact symlink for restore, keeps owner/health/running
  gates (`health_status = "Unknown"` and running states fail closed), and
  forwards absent/null as zero. A Core-journaled row replayed after a node
  downgrade is refused when it carries an explicit operation id or positive
  caller-observed generation (an `E = 0`/`desired_state_version = "auto"`
  replay retains the historical legacy path). The P5-L4 update below adds
  read-only generation exposure and wires the Web UI to send the observed
  value or fail closed.
- the control plane validates the Core stop/generation/path fences in
  `prepare_core_restore_snapshot`, resolves replay before validation/probes/
  power gate by operation id (`request:<id>`, `RestoreSnapshot:<node>:<vm>:
  <generation>:source=<source>`) and natural observation `(vm, source,
  expected_generation)` with ambiguity conflict, returns any terminal
  `Succeeded` replay without probes/writes, refuses `Failed/NODE_REMOVED`,
  reuses retryable journaled operations, and conflicts other terminal states.
  It records `expected_generation`, `desired_generation`, and
  `dispatch_node_id`, preserves source correlation and dispatch-payload
  backfill, and leaves `SnapshotVm` unchanged. The orchestrator resolves
  restore-snapshot authority fail-closed, passes `expected_generation`,
  reconciles lost responses without redispatch, polled empty acks, keeps
  pre-send/store-read refusals in bounded retry, and keeps Core restore rows
  in the Core observation family and out of the legacy copy lane.
- additive proto fields add
  `RestoreSnapshotRequest.expected_generation = 5` and
  `CORE_OPERATION_KIND_RESTORE_SNAPSHOT = 10`; the Core model adds
  `OperationKind::RestoreSnapshot` (VM subject, never volume subject, ordinary
  running-interrupted `InspectRequired` restart policy) and journal-only
  `MutationCommand::RestoreSnapshot { vm_id, snapshot_path, expected_generation }`
  that binds the caller-observed generation into the canonical request
  fingerprint and journaled command, requires a positive `expected_generation`
  ≤`i64::MAX` equal to `expected_vm_version`, and validates the same strict
  path shape. Additive migration
  `0013_restore_snapshot_operation.sql` preserves existing rows/order and five
  indexes and extends the kind/subject constraints with `restore_snapshot`
  (immutable-migration fixture hash updated); no standalone Core snapshot
  table is introduced. The agent handler validates target node/expected
  generation/safe VM id, adapts to Core with a replay-stable expected version,
  submits/waits for the terminal ack, maps `GetOperationStatus` to a VM
  subject, and projects the operation as a journal-only VM no-op. The legacy
  direct-CH path ignores the additive field and keeps its stale-generation
  check.
- the runtime validates and confines the snapshot artifact under
  `{runtime_dir}/vms/{vm_id}/snapshots` through pinned no-follow fds (no
  symlink ancestors/leaf, strict bounded `config.json`/`state.json` and
  regular `memory-ranges`) and cross-checks the snapshot config against the
  persisted `vm-config.json` through a strict Cloud Hypervisor v53 allowlisted
  normalizer (defaults/ranges, disk/payload/device sections, device IDs,
  authorized absolute paths, and symlink-free path components) before any
  marker write or hypervisor effect. This is a structural/config cross-check
  only; it does not qualify snapshot integrity, guest memory contents, device
  compatibility, or firmware compatibility. The runtime validates persisted
  config/existing marker, stages a private 0700/0400 copy of the three
  artifacts, spawns a fresh VMM with `--no-shutdown --api-socket` and no
  `/vm.create`, proves no live VMM before stale-socket cleanup, retires a dead
  tracked console generation, uses no-follow stderr logs and an atomic
  no-follow pidfile, issues `PUT /api/v1/vm.restore` with `resume: false`
  against the staged copy, requires exact `Paused`, acquires the console,
  writes `restored_paused` before registering ownership, and removes the
  staging copy; failure or cancellation tears down the
  child/socket/pid/staging and rolls the marker back.
- durable `restore-marker.json` phases (`restore_intent`, `restored_paused`,
  `resuming`) are written atomically with bounded/strict-JSON/symlink-refusing
  reads and a validated absolute path. Core operation retries re-restore dead
  `restore_intent` after revalidation, accept live paused `restored_paused`
  idempotently, revalidate and re-run the fresh restore for dead/absent
  `restored_paused`, and conflict on mismatched paths/wrong states/`resuming`.
  Process start recovery re-validates live
  marker snapshot path/config before resume/convergence, re-validates and
  re-restores/re-adopts dead phases, refuses live `restore_intent`, retries
  resume for live paused `resuming`, converges live running `resuming`, and
  refuses dead `resuming` (`RESTORE_MARKER_RESUMING_DEAD`) without
  cold-booting. Resume writes `Resuming` before `vm.resume`, waits up to 5 s
  for `Running`, confirms boot, clears the marker, and ensures vsock; normal
  paused VMs are unchanged; stop/delete clear the marker. Runtime codes include
  `RESTORE_RUNTIME_ROOT_UNAVAILABLE`, `RESTORE_VM_DIR_INVALID`,
  `RESTORE_CONFIG_INVALID`, `RESTORE_MARKER_INVALID`,
  `RESTORE_MARKER_SNAPSHOT_INVALID`, `RESTORE_STATE_UNEXPECTED`,
  `RESTORE_VMM_ALREADY_RUNNING`, `RESTORE_MARKER_UNEXPECTED_LIVE`, and
  `RESTORE_MARKER_RESUMING_DEAD`. Design writeup:
  [`row-4-vm-snapshot-restore.md`](../../design/row-4-vm-snapshot-restore.md).

Row 4 P5-L4 update (2026-12-20, VM `desired_generation` exposure and UI
restore boundary; row 4 remains **Open — narrow stopped-VM artifact
qualification**):

- **Read-only generation exposure.** `/v1/vms` (`items[].desired_generation`)
  and `/v1/vms/get` (`summary.desired_generation`) additively return
  `COALESCE(vm_desired_state.desired_generation, 0)` as a JSON number, with
  additive proto fields `VmListItem.desired_generation = 11` and
  `VmSummary.desired_generation = 9` (regenerated via the workspace build).
  Missing desired-state rows read as `0`; existing authentication,
  ownership/read authorization, and redaction behavior are unchanged.
  `chvctl vm get` prints the raw detail response including
  `summary.desired_generation`; `chvctl vm list` keeps its existing table
  columns while structured output carries the additive item field. The UI VM
  detail configuration shows the value read-only.
- **Fail-closed restore fencing.** `ui/src/lib/webui/snapshot-restore.ts`
  validates a positive safe integer from the detail summary and builds the
  restore payload with that value as `expected_generation`; missing, zero,
  negative, non-integer, or unsafe values fail closed locally before any API
  call. `VmSnapshots.svelte` sends the payload through `mutateWithRefresh` and
  surfaces a stale-generation `409 CONFLICT` (or any mutation error) truthfully
  without reporting success. BFF/Core `expected_generation` fencing, replay
  identity, and legacy `expected_generation = NULL` behavior are unchanged.
- **Evidence.** BFF exposure, missing/zero, auth, and redaction tests:
  `crates/chv-webui-bff/tests/vm_observed_state_fields.rs`
  (`vm_list_qualifies_desired_and_observed_power_state`,
  `vm_detail_qualifies_desired_and_observed_power_state`,
  `vm_generation_exposure_is_authorized_redacted_and_zero_when_missing`);
  restore forwarding/auth/ownership/typed-conflict tests:
  `crates/chv-webui-bff/tests/vm_snapshot_restore_route.rs`
  (`vm_snapshot_restore_forwards_optional_expected_generation`,
  `vm_snapshot_restore_preserves_typed_mutation_errors`,
  `vm_snapshot_restore_enforces_auth_ownership_and_forwards_admin_generation`);
  CLI exposure test: `cmd/chvctl/tests/contract.rs`
  (`vm_generation_exposure_row`); UI helper/component/detail tests:
  `ui/src/lib/webui/snapshot-restore.test.ts`,
  `ui/src/lib/components/vms/VmSnapshots.test.ts`, and
  `ui/src/lib/webui/vm-detail-page.test.ts`. Core accept/replay/refusal coverage
  remains in `crates/chv-controlplane-service/src/tests.rs`
  (`restore_snapshot_accepts_core_managed_vm`,
  `restore_snapshot_core_replays_success_without_writes`,
  `restore_snapshot_core_pre_journal_refusals`) and
  `crates/chv-controlplane-service/src/bff_mutations.rs`
  (`restore_snapshot_forwards_expected_generation`,
  `restore_snapshot_failed_precondition_surfaces_as_conflict`,
  `restore_snapshot_rejects_unrepresentable_expected_generation`).
- **Explicit boundary for broader cases.** Only the narrow stopped-VM
  structural/config-qualified restore is supported on core-managed nodes.
  Running-VM restore, changed/unmatched attached-disk or device
  configurations, snapshot-data integrity, guest-memory contents,
  device/firmware compatibility, snapshots of running VMs, and real
  boot/guest-state qualification remain explicitly unsupported/unqualified
  and are refused where a gate applies or are not claimed; no KVM/lab/release
  qualification is claimed.

Row 10 update (2026-12-20, core-managed copy authority; #1050 remains
OPEN/NO-GO):

- Core-managed `SnapshotVolume`/`CloneVolume` now dispatch, replay, and observe
  through Core instead of the legacy copy replay lane. Lifecycle accept
  resolves authority fail-closed from the durable volume-owning node (exact
  `legacy` or `core-managed` only; missing/NULL/`core-native`/unknown refuses
  before journaling). Core-managed keys carry the durable
  `volume-copy-authority=core-managed;` prefix on generated/fixed request keys
  while raw `correlation_id` payloads and explicit legacy keys remain
  unchanged. Replay/restart lookups use marked keys and natural
  type/volume/payload identity, return terminal success without mutation,
  and refuse mismatched authority/generation/identity; Core-to-legacy and
  legacy-to-Core replays conflict without rewriting operations, markers, or
  clone targets.
- CP copy dispatch validates durable authority before send. Only marked Core
  rows join the Core ack/observation family and use direct Core snapshot/clone
  RPCs without legacy replay metadata, reusing the #959 capacity-scaled
  deadline helper while never entering the legacy lane or emitting legacy
  lane metrics. Marked Core rows, malformed markers, and authority mismatches
  are refused pre-send from the legacy lane and send seams; stale/mixed-version
  nodes that still advertise `legacy_copy_replay_v1 = true` cannot route Core
  rows into legacy replay. The agent now advertises
  `legacy_copy_replay_v1 = true` only for exact `legacy` authority and routes
  Core copy handlers before replay-fence admission, so even a stale CP replay
  marker leaves `legacy_copy_replay` untouched.
- Explicit `legacy` compatibility is preserved: unmarked legacy keys, the
  bounded supervised lane, replay fence/marker, and deterministic
  `[orchestrator.legacy_copy]` parsing/defaults remain for legacy nodes.
  Config lane budget fields remain legacy-only; the timeout formula is shared
  with direct Core copy dispatch. Proto field
  (`legacy_copy_replay_v1 = 19`), migration
  `0094_node_legacy_copy_replay.sql` hashes, and generated Rust remain
  untouched; no retirement claim is made.
- Evidence: lifecycle key/accept/replay/transition tests
  `core_managed_copy_keys_are_marked_and_legacy_keys_stay_unmarked`,
  `core_managed_copy_replay_is_idempotent_and_survives_service_restart`,
  `core_managed_copy_auto_replay_reuses_marked_journal_identity`,
  `core_managed_copy_explicit_replay_rejects_mismatched_dispatch_generation`,
  `copy_authority_transitions_refuse_replay_without_mutation`,
  `snapshot_family_fails_closed_without_explicit_authority`,
  `snapshot_volume_accepts_core_managed_node`,
  `clone_volume_accepts_core_managed_placement_node`, and
  `snapshot_volume_accepts_legacy_node_unchanged`; CP tests
  `core_managed_snapshot_dispatches_without_legacy_lane_or_metrics`,
  `core_managed_clone_dispatches_directly_without_legacy_lane`,
  `core_managed_copy_timeout_observes_without_terminal_write`,
  `legacy_copy_lane_excludes_core_marked_rows_under_mixed_version_capability`,
  `copy_dispatch_authority_mismatch_is_bounded_pre_send_refusal`,
  `legacy_copy_seams_refuse_core_marked_snapshot_and_clone`,
  `explicit_legacy_copy_still_uses_lane_and_replay_marker`, and
  `core_managed_copy_orphan_is_reaped_after_grace_without_marker_loss`;
  agent `core_managed_copies_bypass_the_legacy_replay_fence` and
  `inventory_reports_legacy_copy_replay_capability`; config
  `legacy_copy_config_parses_defaults_and_round_trips`,
  `legacy_copy_config_defaults_and_validation`, and
  `load_controlplane_config_rejects_invalid_legacy_copy_section`.

Row 9 update (2026-12-18, pause/resume Core-managed slice; on `main` after the
rc.23 cut, not in rc.22/rc.23):

- exact `core-managed` `pause_vm`/`resume_vm` legacy lifecycle RPCs submit
  VM-subject Core operations (`PauseVm`/`ResumeVm`) through additive migration
  `0014_pause_resume_operations.sql` (migration fixture pinned). The Core model
  extends `RequestedPowerState` with `Paused`; NodeCache projection maps
  `PauseVm`/`ResumeVm` to desired `Paused`/`Running`, legacy-cache import
  accepts desired `Paused`, and the live-disk copy gate treats a desired
  `Paused` VM as live for volume snapshot/clone. `resume_vm` retains the handler
  D-CL1 rule 8 current-epoch lease-fence authority check, persists an
  operation-scoped, non-clearing resume authorization on the existing fence
  under the derived Core operation id before submission, mints no start
  authorization, and never lifts the lease fence; the executor consults the
  durable fence, admits only the matching resume authorization, and clears just
  that authorization after adapter resume success while retaining the fence.
  Start/reboot fence authorizations also record the derived Core operation id.
  CP treats both as execution-acked operations with terminal outcome replay on
  re-dispatch and bounded dispatch-error retry, but adds no Core observation or
  durable CP marker and no `CoreOperationKind`/`GetOperationStatus` mapping for
  pause/resume. Exact `legacy` implementations remain and the other Row 9
  effectors still fail closed `unimplemented` in core-managed. No KVM/lab/release
  qualification or legacy-removal claim is made; Row 9 remains
  **Open — pause/resume Core-routed; remaining effectors disposition required**.

Row 8/9 update (2026-12-18, P3-L1 CP admission-without-dispatch fix; on `main`
after the rc.23 cut, not in rc.22/rc.23):

- CP lifecycle admission for `AddDisk`, `RemoveDevice`, `AddNet`, `ResizeDisk`,
  and `SendGratuitousArp` now fails closed **before** journaling on exact
  `core-managed` nodes with `ControlPlaneServiceError::Unsupported` and the
  exact agent-aligned message `<handler> is unsupported in core-managed mode`
  (`add_disk`, `remove_device`, `add_net`, `resize_disk`,
  `send_gratuitous_arp`). The guard checks both the request node and the
  durable effective claim target using the same full `COALESCE` precedence as
  `CLAIM_ACCEPTED_OPERATIONS_SQL` for these five non-special operations:
  `vm_desired_state.target_node_id` by resource id, then `volumes.node_id` by
  resource id, then `networks.node_id` by resource id (no
  `live_vms`/`vms`/dispatch-node special cases apply to these operation
  types). One shared resolver serves both VM-subject operations and
  `SendGratuitousArp`, so admission cannot drift from claim SQL across
  missing/NULL primary rows or cross-table resource-id collisions. A legacy or
  no-inventory request node therefore cannot bypass a core-managed durable
  placement, and a core-managed request node is not accepted against a legacy
  durable target. Existing missing/tombstoned request-node `NODE_NOT_FOUND`
  and explicit `desired_state_version` validation ordering are preserved ahead
  of the authority refusal. No operation row, event, task, or audit-outbox
  row is created, and no accepted ack is returned. The gRPC adapter maps this
  to `UNIMPLEMENTED` and records one direct failed audit row (`status_code`
  501, no outbox row); BFF callers map the same `Unsupported` error to HTTP
  501 `NOT_IMPLEMENTED`. Evidence:
  `core_managed_rejects_undispatchable_lifecycle_admissions_before_journaling`,
  `non_core_managed_authority_preserves_legacy_admission_for_undispatchable_surfaces`,
  `undispatchable_durable_fail_open_rows_accept_legacy_admission`,
  `undispatchable_effective_node_mismatch_refuses_in_both_directions_without_rows`,
  `undispatchable_vm_ops_resolve_claim_coalesce_fallbacks_without_rows`,
  `send_gratuitous_arp_resolves_claim_coalesce_fallbacks_without_rows`,
  `undispatchable_missing_or_tombstoned_request_node_returns_not_found_without_rows`,
  `undispatchable_invalid_desired_state_version_is_invalid_argument_before_refusal`,
  `send_gratuitous_arp_invalid_network_id_is_invalid_argument_before_refusal`,
  `server_audit_core_managed_undispatchable_lifecycle_rpcs_refuse_before_journaling`,
  and `map_ack_unsupported_maps_to_bff_not_implemented`.
- Authority handling follows the existing #378 fail-open contract: explicit
  `legacy`, absent/NULL inventory, `core-native`, and unknown authority modes
  keep the historical accept/journal behavior; existing handlers, proto
  fields, gate variants, and dispatch behavior are unchanged. Legacy/absent
  acceptance still journals an `Accepted` row with no orchestrator dispatch
  arm, which is preserved intentionally pending explicit legacy removal rather
  than silently narrowed.
- Adjacent node-control operation truth finding (fixed in P5-L1): the CP node
  scheduling/maintenance controls (`PauseNodeScheduling`,
  `ResumeNodeScheduling`, `DrainNode`, `EnterMaintenance`, `ExitMaintenance`)
  synchronously apply node-state changes and previously journaled/accept
  operation rows (`resource_kind = node`), but `CLAIM_ACCEPTED_OPERATIONS_SQL`
  resolves a dispatch node only from VM/volume/network rows. Those rows were
  claimed with `node_id = NULL`, `dispatch_operation` refused with "no target
  node", and the generic retry path eventually marked them
  `Failed/DISPATCH_FAILED` even though the CP mutation succeeded. They now
  journal `Pending`, stay non-claimable through the intent and required
  membership write, and terminalize `Succeeded` synchronously in the control
  plane with `dispatch_attempts = 0`; no `Accepted` row, orchestrator claim,
  or agent dispatch is created or fabricated. Replay with the same
  `meta.operation_id` reuses the recorded row. Fresh-id retries from the
  BFF/WebUI (empty `meta.operation_id` + auto-generation) atomically reuse
  the newest retryable `Pending`/legacy `Accepted`/`Failed` row for the same
  node/control; an explicit `meta.operation_id` with the auto-generation
  handoff resolves its exact `request:<id>` key, and a legacy NULL-generation
  row reserves and records a generation in the same `BEGIN IMMEDIATE` reuse
  transaction while keeping that key resolvable. Reuse reads the node's
  durable desired generation in that transaction and allocates/records a
  strictly newer generation for a reused retryable row whose recorded
  generation is missing or not newer (and refreshes an older recorded
  generation on a fixed-key replay while keeping strict terminal status and
  failure fields immutable); node desired-state patches refuse lower
  generations and tombstoned nodes. Reuse also revalidates node liveness in
  the transaction and reactivates a legacy retryable `Failed` row to active
  `Pending` so a concurrent removal terminalizes it `Failed/NODE_REMOVED`.
  After the required writes and audit commit succeed, remaining stale
  retryable siblings are reconciled to `Succeeded` for all five controls; a
  process-wide lock serializes the five handlers across service clones so a
  retry cannot complete another in-process handler's in-flight `Pending` row
  before its writes are known committed (the lock is not cross-process;
  single-writer control-plane deployment is assumed).
  Legacy `Accepted` or retryable `Failed` rows (including
  `Failed/DISPATCH_FAILED`) complete to
  `Succeeded` on retry only after the control's state is applied, while
  `Failed/NODE_REMOVED` stays terminal. `EnterMaintenance` on an
  already-Maintenance node re-applies/verifies the membership projection
  before terminalizing; a `DrainNode` request or already-draining retry
  whose `allow_workload_stop=true` `StopVm` journal fails reconciles every
  retryable row for that node/control under one `BEGIN IMMEDIATE`
  node-liveness fence. When the node stays live each transitioned row gets a
  guarded `Failed/DRAIN_BLOCKED` update and one `OperationFailed` event
  (strict terminal rows unchanged; no claimable row) and the call returns
  409. When removal is observed — before the scan, for an empty scan, or
  between the scan and a row update — `Failed/NODE_REMOVED` takes precedence:
  retryable rows including legacy `Failed` rows are terminalized
  `Failed/NODE_REMOVED` rather than `DRAIN_BLOCKED`, no `DRAIN_BLOCKED` event
  is emitted, and the removed-node refusal (404 `NODE_NOT_FOUND`) is returned.
  `RemoveNode` also terminalizes legacy retryable `Failed` node-control rows
  `Failed/NODE_REMOVED` in its tombstone transaction. Already-applied acks
  return the newest recorded operation id (including strict terminal
  history) over a synthetic id. Intent or required membership-write failure
  fails the active or requested row truthfully; `RemoveNode` remains on its
  own removal/tombstone terminalization. Evidence:
  `complete_node_control_succeeded_is_truthful_and_retry_safe`,
  `fail_node_control_retryable_is_guarded_and_retry_safe`,
  `fail_node_control_operations_fenced_prefers_node_removed_over_drain_blocked`,
  `tombstone_node_terminalizes_legacy_node_control_failed_row_node_removed`,
  `create_or_reuse_auto_node_control_reuses_retryable_and_skips_strict_terminal`,
  `create_or_reuse_auto_node_control_reactivates_failed_row_and_refuses_removed_node`,
  `node_desired_state_patches_refuse_lowering_generation_and_removed_nodes`,
  `test_auto_generation_fixed_key_backfills_legacy_null_generation`,
  `latest_completable_node_control_operation_skips_strict_terminal_states`,
  `test_node_controls_terminalize_succeeded_without_agent_dispatch`,
  `test_node_controls_terminalize_succeeded_in_core_managed_mode`,
  `test_node_control_idempotent_replay_returns_the_recorded_operation`,
  `test_legacy_node_control_failed_dispatch_retry_terminalizes_succeeded`,
  `test_node_control_retry_of_legacy_accepted_row_completes_succeeded`,
  `test_node_control_auto_fresh_id_retry_reuses_and_reconciles_stale_rows`,
  `test_node_control_membership_failure_does_not_mark_succeeded`,
  `fixed_key_replay_of_stale_succeeded_row_refreshes_generation_without_rewriting_status`,
  `test_node_control_node_removed_race_preserves_node_removed_outcome`,
  `test_node_control_auto_retry_legacy_failed_row_races_node_removal`,
  `test_node_control_explicit_id_auto_retry_backfills_legacy_null_generation_row`,
  `test_enter_maintenance_already_maintenance_applies_membership_before_completion`,
  `test_enter_maintenance_already_maintenance_membership_failure_fails_recorded_rows_truthfully`,
  `test_drain_stop_journal_failure_terminalizes_drain_blocked_and_retry_succeeds`,
  `test_drain_already_draining_stop_journal_failure_fails_recorded_operation`,
  `test_drain_stop_journal_failure_removal_before_scan_active_rows_returns_node_not_found`,
  `test_drain_stop_journal_failure_removal_before_scan_legacy_failed_row_returns_node_not_found`,
  `test_drain_stop_journal_failure_removal_between_scan_and_row_update_returns_node_not_found`,
  `test_drain_legacy_failed_dispatch_already_draining_retry_returns_recorded_operation`,
  `test_already_applied_retry_prefers_newest_recorded_id_including_strict_terminal`,
  `test_node_control_auto_retry_waits_for_in_flight_handler_before_completing_pending`,
  `server_audit_node_transitions_adopt_outbox_per_rpc`,
  `server_audit_legacy_failed_dispatch_node_control_retry_completes_and_adopts_outbox`,
  `server_audit_enter_maintenance_membership_failure_patches_adopted_outbox_row`,
  `server_audit_drain_already_draining_stop_journal_failure_fails_recorded_row_and_audits_directly`,
  `mutate_node_controls_all_terminalize_succeeded_with_committed_audit`,
  `mutate_node_controls_fresh_auto_retry_reconciles_stale_rows_for_all_five`, and
  `node_control_succeeded_tasks_project_without_active_task_count`. This
  truth slice does not close #1050 and makes no PauseNodeScheduling or
  multi-host evacuation capability claim.
- Rows 8 and 9 remain **Open**, and #1050 remains **NO-GO**; no legacy
  handler/code removal or qualification claim is made.

### Row 8/9 executable disposition audit (2026-12-18)

`crates/chv-agent-core/src/agent_server.rs` carries the executable source of
truth for the currently composed Row 8/9 surfaces: `Row89Effector`,
`row_89_effectors!`, and the completeness/count test
`row_8_9_effector_disposition_table_is_complete`. The table classifies 48
legacy `AgentServer`/Core-executor surfaces audited for Row 8/9 disposition
(including Core-routed compatibility handlers owned by other rows and explicit
gate/contract surfaces): 14 Core-gated legacy-only RPCs, 22 Core-routed
compatibility RPCs, 2 Core executor-only network commands, and 10 explicit
carve-out/gate/observation/control-plane-only/shared-carrier contracts. This
audit is behavior-neutral: it does not close rows 8/9, delete legacy handlers,
or claim qualification.

Scope boundary: `AgentServer` also implements 10 agent-served proto RPCs
outside the Row 8/9 effector table — read-only observation
(`acknowledge_desired_state_version`, `stat_volume_snapshot`,
`probe_volume_artifact`, `ping_vmm`), cache-only backfill observation
(`observe_volume_generation` records and persists agent cache generations but
never touches stord storage), and node scheduling/maintenance controls
(`pause_node_scheduling`, `resume_node_scheduling`, `drain_node`,
`enter_maintenance`, `exit_maintenance`). The completeness test parses the
authoritative `ReconcileService`/`LifecycleService`/`MigrationControlService`
RPC list from
`proto/controlplane/control-plane-node.proto` and fails if an agent-served RPC
is neither in `Row89Effector` nor in the explicit out-of-scope allowlist, if a
table gRPC surface is absent from the proto, or if a table evidence test name
is absent from `agent_server.rs` / `core_runtime_test.rs`. This pins
inventory/test-reference coverage only; it makes no runtime or qualification
claim about the out-of-scope RPCs.

#### Fail-closed legacy-only RPCs (14)

All fail closed in `core-managed` with gRPC `unimplemented` and the exact
handler-specific message `<handler> is unsupported in core-managed mode`.
The same degenerate node-targeted requests reach legacy request validation in
`legacy` mode (not `unimplemented`), proving the legacy bodies remain behind
the gate. Evidence:
`core_managed_legacy_effectors_fail_closed` and
`legacy_only_effectors_remain_reachable_in_legacy_mode`.

| Surface | Owner row | Disposition / note |
|---|---|---|
| `apply_node_desired_state` | 9 | Fail closed; legacy body retained; no production CP→agent dispatch caller found |
| `apply_volume_desired_state` | 9 | Fail closed; legacy body retained; best-effort legacy post-migration cleanup caller |
| `apply_network_desired_state` | 8 | Fail closed; legacy body retained; no production CP→agent dispatch caller found |
| `power_button_vm` | 9 | Fail closed; legacy body retained; CP orchestrator forwards |
| `add_disk` | 9 | Fail closed; legacy body retained; CP admission rejects pre-journal on exact `core-managed` (P3-L1) and has no orchestrator dispatch arm |
| `remove_device` | 8 | Fail closed; legacy body retained; CP admission rejects pre-journal on exact `core-managed` (P3-L1) and has no orchestrator dispatch arm |
| `add_net` | 8 | Fail closed; legacy body retained; CP admission rejects pre-journal on exact `core-managed` (P3-L1) and has no orchestrator dispatch arm |
| `resize_disk` | 9 | Fail closed; legacy body retained; CP admission rejects pre-journal on exact `core-managed` (P3-L1) and has no orchestrator dispatch arm |
| `coredump_vm` | 9 | Fail closed; legacy body retained; CP orchestrator forwards |
| `start_network` | 8 | Fail closed; legacy body retained; reachable through CP lifecycle/BFF network mutate |
| `stop_network` | 8 | Fail closed; legacy body retained; reachable through CP lifecycle/BFF network mutate |
| `restart_network` | 8 | Fail closed; legacy body retained; reachable through CP lifecycle/BFF network mutate |
| `update_overlay` | 9 | Fail closed; legacy body retained; CP internal fan-out fast-fails `UNSUPPORTED_BY_AGENT` |
| `send_gratuitous_arp` | 9 | Fail closed; legacy body retained; best-effort legacy post-migration cleanup caller; CP admission rejects pre-journal on exact `core-managed` (P3-L1) and has no orchestrator dispatch arm |

#### Core-routed compatibility RPCs (22)

These are not gated at request entry in `core-managed`: the generic
degenerate-request test proves they reach request validation
(`InvalidArgument`, never `Unimplemented`), not that a particular payload
completes Core routing. Qualified slices and actual Core submission are
outside this generic gate-placement test and remain with each slice's own
tests. Legacy bodies are retained. Generic gate-placement evidence:
`core_managed_routed_lifecycle_is_not_unimplemented`; pause/resume also have
`core_managed_pause_and_resume_ack_wait_for_terminal_outcome`.

| Surface | Owner row | Qualified slice / note |
|---|---|---|
| `apply_vm_desired_state` | baseline/7 | Generation-1 creates (including desired `Paused`) are baseline VM lifecycle; generation ≥ 2 routes to Row 7 compute-only `UpdateVm` |
| `create_vm` | baseline | Core VM lifecycle |
| `create_volume` | 1 | Local-class standalone volume create only; non-local refused pre-journal |
| `delete_volume` | 2 | Core volume delete with provenance/lease/attachment/generation checks |
| `start_vm` | baseline | Core VM lifecycle |
| `stop_vm` | baseline | Core VM lifecycle |
| `reboot_vm` | baseline | Core VM lifecycle |
| `delete_vm` | baseline | Core VM lifecycle |
| `resize_vm` | 7 | Compute-only desired-definition update; no live vCPU/memory resize |
| `pause_vm` | 9 | Core-journaled `PauseVm` (migration 0014); execution-acked replay; no `GetOperationStatus` kind mapping |
| `resume_vm` | 9 | Core-journaled `ResumeVm` (migration 0014) with non-clearing operation-scoped resume fence authorization; execution-acked replay; no `GetOperationStatus` kind mapping |
| `attach_volume` | E07 | Core durable attach path |
| `detach_volume` | E07 | Core durable detach path |
| `resize_volume` | 16 | Detached local raw growth-only qualification |
| `snapshot_volume` | E04 | Core volume snapshot path |
| `restore_volume` | 3 | Detached local raw qualification; unqualified classes/cases refused before side effects |
| `delete_volume_snapshot` | 17 | Local-carrier-family standalone delete qualification |
| `clone_volume` | E04 | Core volume clone path |
| `snapshot_vm` | E04 | Core VM snapshot path |
| `restore_snapshot` | 4 | Narrow stopped-VM artifact qualification; unqualified cases refused before side effects |
| `migrate_vm` | 5 | P7-4 Core-routed shared-storage memory migration (additive migrations `0015_migration_operations.sql` and `0016_migration_cleanup_pending.sql`): source/destination Core submit/wait-ack, preflight refusal metadata, destination advertised-address bind, durable receiver-URL replay and receiver-ready-gated ACK (failed journaled code on refusal/rollback or active `NeedsAttention`, `UNAVAILABLE` on timeout), fail-closed missing authority/unknown mode/authority mismatch; explicit legacy retained; CP core-managed orchestration pending P7-5 |
| `cancel_migration` | 9 | P7-4 Core-routed journaled cancellation control (additive migrations `0015_migration_operations.sql` and `0016_migration_cleanup_pending.sql`): durable marker, idempotent replay, `not_tracked` for absent/terminal targets, bounded stop-confirmed `cancelled` only pre-send, `UNAVAILABLE` without false confirmation post-boundary or on timeout, never signals the legacy task registry and performs no hypervisor effect itself; missing authority fails closed `FEATURE_UNAVAILABLE`; explicit legacy retained; CP reaper/forward recovery for the Core lane pending P7-5 |

#### Core executor-only and explicit contract surfaces (12: 2 executor-only + 10 explicit)

| Surface | Owner row | Class | Contract / evidence |
|---|---|---|---|
| `AttachNetwork` | 8 | Core executor unsupported | No gRPC RPC; executor returns `RuntimeFailure::Unsupported` with no adapter/controller side effect and no cache projection side effect. Evidence: `row_8_network_attachment_commands_return_unsupported` (seeded-VM unchanged plus empty adapter/controller call logs) and `projection_noop_arms_leave_cache_untouched` |
| `DetachNetwork` | 8 | Core executor unsupported | Same as `AttachNetwork` |
| `apply_network_policy` | 8 | Shared carve-out | Accepted shared core-managed firewall-policy carrier; retain, do not fold into fail-closed removal. Evidence: `apply_network_policy_accepted_in_core_managed_mode` and `row_8_9_shared_and_gate_surfaces_keep_explicit_contracts` |
| `migrate_volume` | E08 | Shared carve-out (CP-journaled storage carrier) | Accepted in `core-managed` as the offline local→nfs storage carrier; the CP owns the `MigrateVolume` operation, `volume_migrations` journal, and destination `volume_lease`; the agent relays stord copy/commit/close/reap under that lease and derives node-local locators from the CP-supplied export identity (D-E08-1/D-E08-10). Legacy body retained; no Core-native byte-copy operation kind is claimed. Evidence: `core_managed_e08_volume_migration_carrier_is_reachable` and `core_managed_migrate_volume_passes_the_gate_into_stord_relay` |
| `get_volume_migration_status` | E08 | Shared carve-out (CP-journaled storage carrier) | Accepted in `core-managed` as the read-only copy status/progress carrier for the CP-journaled migration; legacy body retained. Evidence: `core_managed_e08_volume_migration_carrier_is_reachable` |
| `cancel_volume_migration` | E08 | Shared carve-out (CP-journaled storage carrier) | Accepted in `core-managed` as the CP-orchestrated copy-cancel carrier; legacy body retained. Evidence: `core_managed_e08_volume_migration_carrier_is_reachable` |
| `commit_volume_migration` | E08 | Shared carve-out (CP-journaled storage carrier) | Accepted in `core-managed` as the CP-orchestrated verified-rename carrier (the CP compares node-attested digests first); legacy body retained. Evidence: `core_managed_e08_volume_migration_carrier_is_reachable` |
| `close_volume_migration` | E08 | Shared carve-out (CP-journaled storage carrier) | Accepted in `core-managed` as the CP-orchestrated copy-session close carrier; legacy body retained. Evidence: `core_managed_e08_volume_migration_carrier_is_reachable` |
| `destroy_volume_migration` | E08 | Shared carve-out (CP-journaled storage carrier) | Accepted in `core-managed` as the CP-reaper temp-destroy carrier; legacy body retained. Evidence: `core_managed_e08_volume_migration_carrier_is_reachable` |
| `resolve_inspect_required_operation` | gate | Core-only inverse gate | Core-managed only; legacy fails closed `unimplemented`. Evidence: `legacy_mode_resolve_inspect_required_fails_closed` and `row_8_9_shared_and_gate_surfaces_keep_explicit_contracts` |
| `get_operation_status` | gate | Observation surface | Legacy returns typed `ObservationUnsupported`; core reads journal read-only; never gRPC `unimplemented`. Evidence: `core_operation_status_legacy_mode_reports_observation_unsupported` and `row_8_9_shared_and_gate_surfaces_keep_explicit_contracts` |
| `remove_node` | gate | Control-plane-only action | Agent refuses gRPC `unimplemented` in both authority modes. Evidence: `remove_node_is_control_plane_only_in_both_authority_modes` |

#### Caller/reachability disposition notes (no behavior change here)

- **Network lifecycle is externally reachable through BFF.** BFF
  `/v1/networks/mutate` `start`/`stop`/`restart` enters CP lifecycle dispatch
  and reaches the core-managed agent's fail-closed `unimplemented`, which CP
  terminalises as `UNSUPPORTED_BY_AGENT`. No UI or `chvctl` caller was found.
  `apply_network_policy` remains an accepted shared carve-out.
- **E08 storage carrier is shared, not fail-closed.** `storage.nfs.enabled`
  is fenced on the legacy authority path, so the CP-journaled offline migration
  can only run on `core-managed` nodes. The six E08 agent RPCs therefore stay
  reachable in `core-managed` as shared storage-carrier contracts (the CP owns
  the operation/journal/lease; the agent relays stord and keeps legacy bodies
  retained). This does not close rows 8/9, remove a legacy handler, or claim a
  Core-native offline byte-copy operation; #1050 remains **NO-GO**.
- **CP admission-without-dispatch gap (P3-L1).** `add_disk`, `remove_device`,
  `add_net`, `resize_disk`, and `send_gratuitous_arp` now fail closed in CP
  admission before journaling on exact `core-managed` request nodes or durable
  effective claim-target nodes resolved by the full claim `COALESCE` chain
  (`vm_desired_state.target_node_id`, then `volumes.node_id`, then
  `networks.node_id`); no BFF/UI/CLI caller was found, and the typed
  `Unsupported` maps to gRPC `UNIMPLEMENTED`/BFF 501. Legacy and
  absent/NULL/other authority modes keep the historical accept/journal behavior
  and the orchestrator still has no dispatch arm for these five (generic
  `unsupported operation_type` error).
  Separately, the CP node scheduling/maintenance controls
  (`PauseNodeScheduling`, `ResumeNodeScheduling`, `DrainNode`,
  `EnterMaintenance`, `ExitMaintenance`) previously journaled accepted `node`
  operations that the claim SQL could not resolve to a node, so they failed
  via retries with `DISPATCH_FAILED` despite the synchronous CP mutation
  succeeding; P5-L1 fixed that operation truth gap (truthful synchronous
  `Succeeded` terminalization, legacy replay/retry completion, no agent
  dispatch; see the P3-L1 row 8/9 update above). This does not advance rows
  8/9 or close #1050.
- **Migration-track callers remain.** `migrate_vm` is reachable through
  BFF/UI/`chvctl`/CP migration state machines, and `cancel_migration` through
  the admin cancel route/`chvctl`/migration reaper. In `core-managed`,
  `migrate_vm`/`cancel_migration` are P7-4 Core-routed for qualified requests
  and fail closed as typed `FEATURE_UNAVAILABLE` when no Core authority is
  attached; no silent legacy/pause-first downgrade occurs. CP core-managed
  orchestration/observation (P7-5) is still absent, and the reaper retains the
  permanent classification for unavailable responses. Row 5 remains open, and
  `migration.live` is fenced off for legacy config.
- **Legacy-only callers are best-effort/internal.** `apply_volume_desired_state`
  and `send_gratuitous_arp` are called by best-effort legacy post-migration
  cleanup; `update_overlay` is CP internal fan-out; `power_button_vm` and
  `coredump_vm` have orchestrator arms. No production CP→agent dispatcher was
  found for `apply_node_desired_state` or `apply_network_desired_state`.
- **No transfer or closure claim.** All evidence above is code/test support
  only; it is not KVM/lab/release qualification. Rows 8 and 9 remain **Open**
  and issue #1050 remains **NO-GO**.

Not changed (intentionally, because removal is not yet safe):

- no legacy code path, reconciler arm, adapter, copy-replay lane, proto/schema
  field, or `AgentAuthorityMode` variant was deleted;
- no legacy-authority schema migration was added or modified; the only schema
  additions are the additive Core operation-kind/migration migrations
  (`0007_snapshot_clone_operations.sql` through
  `0016_migration_cleanup_pending.sql`, all pinned in
  `tests/fixtures/immutable-migrations.sha256`);
- no qualification or removal claim is made; the target stays `2027-06-30`
  and the gate remains **NO-GO** until the rows above close.
