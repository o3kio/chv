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
family; non-local classes fail closed), `resize_volume` (B3 step 1: local raw
`data` standalone volumes growth-only with a positive `expected_generation`,
detached or attached to a VM proven `Stopped` in durable desired and observed
state with explicit matching `attached_vm_id`; non-local classes,
qcow2/unknown images, and online/running/paused/unobserved attached volumes
fail closed before side effects by default; the O2a online path exists only
behind a default-off internal gate where the agent does not advertise the
compatibility token and CP/BFF require an exact durable owning-node capability
report, unqualified), `restore_volume` (Row 3: detached local raw `data`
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
creates, including desired state `Paused`; generations ≥ 2 are
`UpdateVm` desired-definition updates covering compute resize and operator
metadata), Row 8 B1 step 1 explicit
`attach_network`, `detach_network`, and `replace_network_attachment` (exact
`core-managed` only, stopped VM only; explicit `legacy` refuses with typed
`Unsupported("<snake_case> requires core-managed mode")`; additive Core
migration `0017_network_attachment_operations.sql`), and Row 5 P7-4 `migrate_vm` /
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
`send_gratuitous_arp`. `add_net` and `remove_device` remain gRPC
`unimplemented` at the agent in `core-managed`; the control plane admits them
on core-managed nodes only for a durably stopped VM and routes them to the
explicit Core `AttachNetwork`/`DetachNetwork` operations instead of these
legacy RPCs (B1 step 1). `remove_node` is also gRPC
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
  `Stop`, `Reboot`, `Pause`, `Resume`, `Delete`, `UpdateVm` for VMs (compute
  resize and/or operator metadata); `AttachVolume`/`DetachVolume`; volume
  `Create` (local raw `data` only), `Delete`, `Snapshot`, `DeleteSnapshot`
  (standalone local-carrier `data` only), `Resize` (local raw `data`
  growth-only, detached or offline-attached with explicit matching
  `attached_vm_id` and a VM proven `Stopped` in desired+observed state),
  `Clone`; VM `Snapshot`, VM `RestoreSnapshot` (row 4:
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
  linkage; resize qualifies local raw `data` standalone volumes with no NFS
  export linkage, positive bounded growth-only sizes, and a positive caller
  `expected_generation`, either detached or attached to a VM proven `Stopped`
  in durable desired and observed state with explicit matching
  `attached_vm_id` (runtime keeps a Core VM-subject lock as the race fence and
  never hot-plugs). The legacy arms preserve all classes, NFS resolution, and
  attached resize behavior. Only core-managed-marked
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
  qualification and resize requires provenance/class/raw/no-export/data/growth
  qualification plus a positive `expected_generation`, either detached or
  attached to a VM proven `Stopped` in durable desired and observed state with
  explicit matching `attached_vm_id`, refusing unqualified or stale requests
  before any journal/marker side effect; legacy create and resize preserve all
  classes and attached behavior. The agent's `resize_volume` routes only
  qualified core-managed requests to Core submit/wait-ack and fails closed
  otherwise.
- Proto/schema carriers retained for compatibility (not removed here):
  `proto/controlplane/control-plane-node.proto` `AuthorityMode` and
  `legacy_copy_replay_v1`, migration `0057_node_authority_mode.sql`, and
  `node_inventory.authority_mode`. No proto or schema change is made by #1050.

## 2. Parity-gap checklist

Statuses are the baseline on 2026-12-16 at commit `6b1b66b0` plus the #1050
fence/documentation change, the 2026-12-29 maintainer decision record
([`2026-12-29-wave9-maintainer-decisions.md`](../../plans/2026-12-29-wave9-maintainer-decisions.md)
§4.2), and the 2026-12-30 row-15 documentation guidance. `#1050` remains
**OPEN/NO-GO**: the recorded row dispositions below keep legacy compatibility
until the named backend/lab/evidence gates close, set
no removal date, and authorize no legacy handler deletion. Closing a row
requires linked code and test evidence plus an updated mode-matrix/checklist
row; do not close by prose.

| # | Gap / legacy behavior | Core-managed status today | Closure / disposition required | Status |
|---|---|---|---|---|
| 1 | Standalone `CreateVolume` (`AgentServer::create_volume`, BFF `/v1/volumes/create`) | Accepted on legacy for all classes. Core-managed create is qualified **only** for backend class `local` raw `data` volumes with no NFS export linkage: BFF/CP authority checks, Core-journaled `CreateVolume` (migration `0010_create_volume_operation.sql`), executor/projection, and stord operation-scoped provision-only path with durable claims and no session/lease. Non-local classes remain refused on core-managed nodes and legacy-only; no claim of all-class retirement is made | Non-local core-managed create still needs either a backend-qualified Core provision/probe implementation or an explicit unsupported disposition/removal before the legacy handler can be deleted | **Open — local-only qualification** |
| 2 | Volume delete | Legacy stord destroy; #1080 added Core `DeleteVolume` with provenance/class/lease/attachment/generation checks, executor reclaim, and tests (`6b1b66b0`) | Retain evidence; no removal blocker remaining for delete itself | **Closed — #1080** |
| 3 | Volume restore (`restore_volume`) | Legacy direct-stord restore is preserved only on explicit `legacy` nodes and journals `expected_generation = NULL`. Core-managed restore is qualified **only** for detached standalone local raw `data` volumes with no NFS/export linkage, safe volume/owner IDs, canonical safe snapshot name (≤255 bytes), a positive caller-observed `expected_generation` (≤`i64::MAX`) matching current desired generation, snapshot existence proven by the read-only probe before journaling, and no attachments/leases/marker conflicts: Core-journaled `RestoreVolume` (additive migration `0012_restore_volume_operation.sql`), executor/projection, and operation-scoped stord pending/committed restore claims requiring backend verified-restore capability with verified xattr-identity/no-follow restore. Missing/NULL/`core-native`/unknown authority, non-local classes (`lvm`/`ceph`/`iscsi`/`nfs`), qcow2/unknown images, attached volumes, and live/ambiguous leases fail closed; Core-row replay after a downgrade to legacy is refused when it carries an explicit operation id or positive caller-observed generation (an `E = 0`/`desired_state_version = "auto"` replay retains the historical legacy path). `StatVolumeSnapshot` proves existence only, so restore has no accept-time capacity/size qualification | Non-local classes, qcow2/unknown images, and attached volumes remain refused on core-managed nodes and legacy-only; no all-class/all-case retirement claim is made | **Open — local detached raw qualification** |
| 4 | VM snapshot restore (`restore_snapshot`) | Row 4 narrow stopped-VM artifact qualification (on `main` after the rc.23 cut; not in rc.22/rc.23): exact `core-managed` authority routes a stopped VM (desired `Stopped`/`Created`, observed runtime absent/`Stopped`/`Created`/`Shutdown`) with a positive matching `expected_generation` through the Core-journaled `RestoreSnapshot` operation (additive migration `0013_restore_snapshot_operation.sql`, VM-subject journal-only command), with durable replay/authority/dispatch-node fences, a confined structural config cross-check before any marker write, and a durable `restore_intent`/`restored_paused`/`resuming` marker for retries/process recovery (fresh VMM restore with `resume: false`, no `/vm.create`, controlled resume). Exact `legacy` keeps the unchanged direct-CH path and journals `expected_generation = NULL`; missing/NULL/`core-native`/unknown authority fails closed. Snapshot integrity/memory/device/firmware compatibility and KVM/lab/release qualification are not claimed; P5-L4 exposes read-only VM `desired_generation` through `/v1/vms`, `/v1/vms/get`, `chvctl vm get`, and the UI detail, and the Web UI restore now sends the observed value as `expected_generation` and fails closed when it is missing/0/invalid (stale conflicts surface as 409). Running-VM restore, changed/unmatched attached-disk or device configurations, snapshot integrity, memory, device/firmware compatibility, and broader cases remain explicitly unsupported/unqualified | Broader snapshot-restore cases beyond confined structural stopped-VM artifacts remain unqualified; keep the legacy handler until those cases are implemented/qualified or explicitly dispositioned | **Open — narrow stopped-VM artifact qualification** |
| 5 | Live migration (`migrate_vm`/`MigrateVm`) | P7-4 agent parity landed (additive Core migrations `0015_migration_operations.sql` and `0016_migration_cleanup_pending.sql` pinned in `tests/fixtures/immutable-migrations.sha256`, P7-3 operation/record/fence substrate): Core-managed `migrate_vm` routes source/destination shared-storage memory migration through Core submit/wait-ack, validates authorized/role-bound requests and fails closed on absent authority (`FEATURE_UNAVAILABLE`), unknown/legacy modes, pause-first shared mode, per-volume authorizations, and invalid receiver URLs before journaling; destination binds only its advertised address, reuses the durable receiver URL on exact replay, rejects caller-supplied URLs, and does not acknowledge `receiver_url` until the durable destination `receiver_ready_at` marker exists (bounded wait; terminal pre-ready refusal/rollback returns a failed ack with journaled code/reason, active `NeedsAttention` fails closed without an endpoint on both fresh/replay paths, and timeout returns `UNAVAILABLE`); `cancel_migration` journals idempotent durable cancellation control without touching the legacy task registry, reports `not_tracked` when no active target operation exists, reports `cancelled=true` only after a tracked pre-send target operation/record confirms stop within the bounded wait (`MIGRATION_CANCEL_CONFIRM_TIMEOUT`, 4s), and returns `UNAVAILABLE` without false confirmation while a task is at or past the send/receiver-ready boundary or when confirmation times out (it performs no hypervisor effect itself); `GetOperationStatus` observes source/destination/cancel migration kinds with identity binding. Explicit `legacy` behavior is unchanged (mismatched attached authority fails closed). Runtime/Core tests cover preflight refusal codes, standby no-write/no-boot and activation promotion, receiver-ready boundary, pre/post-send cancel, source/destination restart ambiguity, unresolved source intent blocking recovery, and forward-completion. Evidence: `core_managed_migrate_vm_routes_source_and_destination_to_core`, `core_managed_migrate_vm_destination_replay_reuses_durable_receiver_url`, `core_managed_migrate_vm_destination_ack_times_out_until_durable_receiver_ready`, `core_managed_migrate_vm_destination_terminal_failure_returns_journaled_code`, `core_managed_migrate_vm_destination_needs_attention_fails_closed_on_replay`, `core_managed_migrate_vm_destination_refuses_caller_receiver_url_and_unadvertised_bind`, `core_managed_migrate_vm_without_authority_fails_closed`, `legacy_mode_with_attached_authority_refuses_migration_authority_mismatch`, `core_managed_migrate_vm_rejects_unsupported_modes_before_journaling`, `core_managed_migrate_vm_preflight_refusals_carry_contract_codes`, `core_managed_cancel_migration_journals_control_without_legacy_registry`, `core_managed_cancel_migration_confirms_tracked_pre_send_rollback`, `core_managed_cancel_migration_refuses_false_confirmation_after_send_or_receiver_ready`, `core_managed_cancel_migration_timeout_keeps_request_queued`, `core_managed_cancel_migration_refusal_carries_code_metadata`, `core_operation_status_observes_migration_role_and_cancel_kinds`, and `migration_core_runtime_test` scenarios. P7-5 CP core-managed orchestration/observation is now implemented (additive Core migration `0018_migration_destination_staging.sql` and CP migration `0108_core_managed_migration_orchestration.sql`, both pinned in `tests/fixtures/immutable-migrations.sha256`): CP lifecycle `migrate_vm` branches on the persisted migration lane/matching explicit node authority, fails closed on lane/authority mismatch (`MIGRATION_AUTHORITY_MODE_MISMATCH`) and missing/unknown Core rows without silent legacy fallback, performs the synchronous read-only `ObserveVmCoreState` preflight, and atomically accepts/journal the `Accepted` operation plus the complete immutable Core fence report row without a Pending window; synchronous preflight refusals journal nothing, and replay/retry/restart reuses persisted fences and tickets without re-reading live VM versions, rebuilding destination definitions, or deleting/recreating Core rows. The CP Core executor coordinates uniform destination handoff tickets at the persisted epoch, destination staging dispatch, durable receiver-ready observation/replay and URL validation, `mark_core_send_invoked` before source dispatch, strict migration-aware `GetOperationStatus` observation validation, cutover proof, the guarded `Cutover -> Activating` transition at the single persisted epoch, destination activation/promotion proof, and atomic placement completion with generation CAS (stale/conflicting placement is refused). Pre-send cleanup is owner-scoped (owner-scoped prepared-ticket release plus controlled staging tombstone only provably before send and durable receiver-ready); cleanup failures park `core_cleanup_pending`/`NeedsAttention`; any post-send/receiver-ready ambiguity parks `NeedsAttention` without cleanup, rollback, retry, or legacy source resume. Restart recovery defers Core rows to the forward executor instead of legacy reconcile and, before workers start, requeues Running parent `MigrateVm` operations of Core rows (including terminal migration rows) to `Accepted` through a guarded CAS so the orchestrator claim/dispatch path drives the idempotent forward executor; in the same `BEGIN IMMEDIATE` transaction it refreshes `updated_at` on every exact Core migration row whose parent `MigrateVm` operation is claimable/recoverable (`Accepted`, `Running`, or defensively `RetryPending`), so admitted-but-unclaimed Accepted rows and repeated crashes between requeue and claim cannot be reaped before dispatch while only `Running` transitions to `Accepted`; legacy and unknown-lane rows are never requeued or refreshed and remain untouched/fail-closed; the Core executor refreshes liveness while blocked in its bounded observation/promotion waits while a dead executor still stops refreshing and is reaped; progress reports cannot mutate Core rows; cancel is persisted as `requested` only before the durable boundary and confirmed only from durable destination observation, while post-boundary cancel parks `needs_attention` without false confirmation or a legacy agent-cancel queue; the reaper branches on persisted lane, drives Core pre-send cleanup/cancel drains and owner-scoped ticket/staging proofs, parks malformed Core fences or post-send/Cutover/Activating stalls `NeedsAttention` with blocked legacy resume, never queues Core/unknown rows for legacy source resume, and never calls legacy `resume_vm` for Core rows. The orphan handoff-ticket sweep releases only terminal legacy operation ids and excludes Core/unknown rows. Legacy rows and the explicit legacy shared state machine are unchanged. Evidence: `core_migration_admission_is_atomic_and_idempotent_replay_skips_live_observation`, `core_migration_synchronous_refusals_journal_nothing_and_never_use_legacy_lane`, `explicit_legacy_authority_keeps_legacy_shared_admission_unchanged`, `persisted_core_row_validates_all_fences_and_canonical_definition`, `persisted_core_row_refuses_lane_mismatch_pending_and_fence_tampering`, `lane_selection_requires_explicit_matching_authority_and_never_falls_back`, `source_and_destination_observations_enforce_identity_and_status_fences`, `strict_core_migration_observation_accepts_exact_identity_and_refuses_mutations`, `strict_observation_validates_cancel_identity_outcomes_and_start_fence`, `core_executor_happy_path_dispatches_once_and_completes_placement`, `core_executor_restart_reuses_persisted_fences_markers_and_never_redispatches_source`, `core_executor_destination_failure_pre_cutover_releases_tickets_and_confirms_cleanup`, `core_executor_source_send_failure_and_unknown_park_needs_attention_without_cleanup`, `core_executor_cancel_respects_durable_pre_send_and_post_boundary_proof`, `core_executor_placement_conflict_stale_generation_parks_without_overwriting_placement`, `core_rows_are_deferred_by_restart_recovery_and_never_reconciled_as_legacy`, `restart_recovery_requeues_only_running_core_migrate_vm_operations`, `core_restart_recovery_drives_prepared_transferring_once`, `core_restart_recovery_drives_presend_transferring_once`, `core_restart_recovery_drives_post_send_transferring_forward_without_redispatch`, `core_restart_recovery_drives_cutover_forward_without_redispatch`, `core_restart_recovery_drives_activating_forward_without_redispatch`, `core_restart_recovery_completes_completed_row_truthfully`, `core_restart_recovery_fails_terminal_row_truthfully_without_cleanup`, `core_restart_recovery_refreshes_stale_rows_before_reaper_and_converges`, `core_restart_recovery_refreshes_accepted_stale_rows_before_reaper_and_converges`, `core_restart_recovery_repeated_crash_before_claim_refreshes_accepted_rows_and_converges`, `core_restart_recovery_refreshes_retry_pending_claimable_rows_without_rewriting_retry_state`, `core_executor_wait_liveness_prevents_reaper_race_under_short_stall_timeout`, `restart_recovery_keeps_legacy_and_unknown_lane_fail_closed_through_orchestrator`, `core_cancel_is_requested_pre_send_and_parks_post_boundary_without_legacy_queue`, `progress_reports_cannot_mutate_core_rows_while_legacy_shared_regression_stays_green`, `core_completion_requires_all_markers_fences_and_matching_placement_generation`, `migrate_vm_core_authority_without_persisted_row_fails_closed_no_legacy_dispatch`, `migrate_vm_mixed_authority_without_persisted_row_refuses_lane_selection`, `migrate_vm_persisted_core_row_identity_mismatch_parks_and_never_uses_legacy`, `handle_dispatch_error_core_and_mixed_lane_migrate_vm_never_enters_legacy_retry`, `core_pre_send_reap_cleans_up_and_confirms_cancel_from_observation`, `core_pre_send_cleanup_failure_parks_needs_attention_without_cancel_confirmation`, `core_post_send_or_cutover_stall_parks_needs_attention_without_cleanup`, `core_lane_never_enters_pending_resumes_or_legacy_resume`, `unknown_lane_fails_closed_without_any_mutation_and_never_resumes`, `legacy_pre_send_reap_behavior_is_unchanged`, `core_pre_send_claim_and_finalize_reject_fresh_progress_without_mutation`, `core_cancel_drain_confirms_pre_send_only_from_observation_and_scopes_tickets`, `core_cancel_drain_parks_send_or_receiver_race_needs_attention_without_cleanup`, `core_cancel_cleanup_failure_parks_blocked_and_retry_clears_from_fresh_proof`, `core_cancel_fence_failure_parks_needs_attention_without_cleanup`, and `lane_aware_orphan_sweep_releases_legacy_only` (existing legacy migration/reaper tests remain green). No KVM/lab/release qualification, HA/auto-failover/self-healing/E09 claim, legacy authority deletion, or row closure is claimed; #1050 remains OPEN/NO-GO | Add P7-6 drain/re-homing callers and qualify P7-5/P7-6/P7-7 in a reviewed lab run and record evidence (design in [`core-managed-live-migration-design.md`](../cluster/core-managed-live-migration-design.md)); CP Core orchestration, observation, receiver ticket/standby/activation coordination, forward recovery, cancellation/cleanup, reaper, and lane-isolated orphan sweep are implemented on the persisted Core lane, while P7-6 drain/re-homing callers and lab qualification remain | **Open — CP Core orchestration/observation implemented on persisted Core lane; lab qualification and P7-6 drain/re-homing pending** |
| 6 | Drain semantics / CP-driven re-homing | Legacy reconciler requests migrations and tracks drain; core-managed blocks drain + raises `drain_blocked`. P7-6 is implemented on the stacked P7-6 branch as the explicit bounded CP-driven plan design (additive CP migration `0109_node_rehome_plans.sql` only, pinned in `tests/fixtures/immutable-migrations.sha256`, no Core `0019`; `0108` untouched): durable `NodeRehomeRepository` (`crates/chv-controlplane-store/src/rehome.rs`) stores explicit bounded per-node re-home plans and per-VM entries with immutable identity/binding fences, one unresolved plan per node, one in-flight entry per plan, CAS generations, idempotent replay/conflicting-request refusal, explicit `Blocked`/`NeedsAttention`/resolve/resume/cancel rules, fresh node-empty proof completion, bounded actionable convergence cursors, and convergence validation against linked P7-5 Core migration rows/proofs (the store never mutates node state or drives migrations). `crates/chv-controlplane-service/src/node_rehome_preflight.rs` is the single strict read-only evaluator and dispatch-time revalidation source used by runtime/tests, with fail-closed refusals for destination capacity (`MIGRATION_DEST_CAPACITY`), exact CPU baseline (`MIGRATION_CPU_INCOMPATIBLE` from `node_inventory.labels.cpu_baseline`), source lifecycle (`TenantReady` or `Draining`, source scheduling-paused allowed; destination strictly `TenantReady`, not paused, schedulable), volume leases, migration network, anti-affinity, destination conflict, and reused shared migration checks; explicit targets never fall back to automatic placement. `crates/chv-controlplane-service/src/node_rehome.rs` and `lifecycle.rs` implement core-managed `NodeRehomeService::drive_plans`/`observe_outcomes`, core-managed `DrainNode` explicit-plan creation/reuse, per-VM strict preflight and dispatch revalidation pinned to the exact plan/entry/migration binding before handoff-ticket preparation and source send, `allow_workload_stop` explicit `StopVm` only, pre/post-send cancellation semantics, sticky scheduling-blocking `NeedsAttention`, receiver-ready/post-send ambiguity returning `MIGRATION_CUTOVER_UNKNOWN` while parking `NeedsAttention` without rollback/stop/retry/legacy fallback, bounded convergence/plan paging with per-tick dedupe and store-error propagation, per-plan drive error isolation, and core-managed `enter_maintenance(force)` requiring a non-empty reason and refusing unresolved active plans/attention/in-flight migrations. `Completed` plans require fresh server-recorded node-empty proof and leave the node `Draining`; recovery never creates plans or auto-evacuates. Orchestrator drives existing explicit plans after reap/liveness and before operation claims; the migration reaper observes outcomes after stuck-migration reap and before the lane-aware orphan sweep; bootstrap wires one shared `NodeRehomeService` to both while preserving restart recovery before listener/workers. BFF `GET /v1/nodes/{node_id}/rehome` exposes truthful read-only persisted plan/entry status with bounded pagination/entries and bounded/redacted proof/preflight evidence with explicit truncation. Legacy drain/reconcile behavior is unchanged. Evidence: `crates/chv-controlplane-store/src/rehome.rs` (17 re-home tests), `crates/chv-controlplane-service/src/node_rehome_preflight_tests.rs` (26 tests), `node_rehome_tests` (20 tests), `node_rehome_convergence_tests` (9 tests), `migration_reaper` tests (54), `orchestrator` tests (288), bootstrap startup invariant test (1), `crates/chv-webui-bff/tests/node_rehome_status.rs` (8 integration tests) plus handler unit tests (2), migration immutability 15 tests, docs checks 43 tests, and full workspace `cargo nextest run --workspace --no-fail-fast` 6944 passed / 33 skipped at code commit `93569f9b`; `cargo test --workspace --doc`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo fmt --all -- --check`, `cargo build --workspace`, `make docs-check`, `git diff --check`, and forbidden closing-keyword grep all clean. Representative tests: `migration_0109_is_pinned_additive_and_schema_objects_exist`, `create_plan_is_idempotent_and_refuses_conflicting_requests`, `needs_attention_blocks_all_scheduling_until_explicit_resolution`, `completed_entry_and_plan_require_durable_fresh_proofs`, `cancel_plan_cancels_presend_entries_and_preserves_migrating_attention`, `actionable_convergence_pages_are_not_starved_by_large_pending_blocked_backlog`, `bounded_plan_entry_and_binding_queries_keep_stable_cursors`, `observe_outcomes_processes_each_actionable_entry_once_when_updates_span_pages`, `draining_source_is_eligible_while_destination_draining_refuses`, `cpu_baseline_absent_empty_malformed_or_mismatched_refuses`, `evaluator_is_read_only_for_eligible_and_refused_decisions`, `dispatch_revalidation_pins_destination_and_detects_changed_state`, `core_dispatch_revalidation`, `node_rehome_active_plan_serializes_persisted_entries_and_fences`, `node_rehome_blocked_and_needs_attention_truth_and_maintenance_block`, `node_rehome_auth_matrix_matches_live_node_read_surface`, `orchestrator_tick_converges_migrating_entry_from_terminal_evidence`, `orchestrator_tick_never_drives_blocked_plan_or_needs_attention_entries`, `restart_converges_interrupted_preflighting_and_bound_entries_without_legacy_fallback`, `wired_node_rehome_service_converges_completed_migration_on_tick`, and `restart_recovery_precedes_listener_and_workers`. No automatic evacuation, HA/auto-failover/self-healing, E09, lab/release/KVM qualification, operator enablement/runbook disposition, or legacy behavior deletion is claimed; #1050 remains OPEN/NO-GO and legacy drain/reconcile remains unchanged | Qualify P7-6/P7-7 in a reviewed lab run with recorded evidence; complete operator enablement/runbook disposition and the remaining #1050 removal-gate decision before closing row 6 (design in [`core-managed-live-migration-design.md`](../cluster/core-managed-live-migration-design.md) §6.2). Until then legacy drain/reconcile remains unchanged and is not deleted | **Open — bounded CP-driven re-home implementation landed; lab qualification, operator enablement, and P7-7/#1050 decision pending** |
| 7 | VM spec update/resize (`UpdateVm`, `ApplyVmDesiredState` gen ≥ 2, direct `resize_vm`) and VM metadata (#1202) | Implemented: Core `UpdateVm` is a desired-definition update over immutable identity/topology and mutable `compute` plus optional operator metadata (`display_name`, `description`, `labels` with bounded validation and additive serde defaults). Legacy desired-state generation ≥ 2 and direct `resize_vm` route to Core; stopped/non-running compute updates atomically persist verified next-boot config; running VMs already at target converge without a VMM side effect; running VMs needing a live compute change are refused typed (`Unsupported`) before any config write/VMM side effect and are never implicitly restarted. Core acceptance derives the authoritative effect from the stored definition, stores `MetadataOnly`/`ComputeChanged` in an operation-scoped `events` row outside `operation.request` (no new Core migration on the independent branch), classifies every compute-unchanged update (metadata changed or complete no-op) as `MetadataOnly`, rejects malformed/inconsistent classification fail-closed, and legacy rows without classification fall back to the compute path. Compute-unchanged execution converges without `update_vm_compute`, Cloud Hypervisor `vm.info`, `vm-config.json` writes/removes, or VMM teardown. CP additive migration `0106_vm_metadata.sql` (pinned `a90adf3f3ccbe417c3f8b745349f16c4b9fa33335ef953e39bbf734109fb2b59`) adds `vms.description`/`vms.labels` and recreates `live_vms`; `set_vm_metadata` commits projection/generation/audit atomically with CAS, and agent fragment reconciliation preserves operator display name/description/labels. BFF `POST /v1/vms/metadata` is operator/admin owner-gated, validates payloads, journals `UpdateVmMetadata` with idempotent replay/audit (terminal-failure retries retire the key with `:superseded:<operation_id>` and mint a fresh operation), invalidates caches, and exposes description/labels plus label filter/query matching on list/detail; CP dispatches metadata through generation ≥ 2 desired state to Core `UpdateVm` on core-managed nodes (no CP-only authority effect; legacy nodes keep projection/desired-state semantics). UI has inline header rename, description/labels editor, searchable labels, and no-reload refresh; CLI has `chvctl vm set` and `chvctl vm list --label`. Native `PATCH` accepts the same metadata updates; CP observes `ResizeVm`/`UpdateVmMetadata` through `GetOperationStatus` (`CORE_OPERATION_KIND_UPDATE_VM = 6`); NodeCache projection preserves attachment generations and never regresses generation. Live CPU/memory resize is not implemented or advertised (`live_update_vcpus=false`, `live_update_memory=false`). Evidence: `update_vm_is_compute_only_and_rejects_every_immutable_field`, `update_vm_metadata_only_and_compute_changes_derive_authoritative_effect`, `update_vm_rejects_invalid_metadata_and_caller_supplied_classification`, `pre_b2_update_vm_request_canonicalizes_without_metadata_fields`, `vm_metadata_is_serde_additive_and_omitted_when_default`, `vm_metadata_validation_is_bounded_and_rejects_unsafe_values`, `update_vm_acceptance_cas_replay_and_topology_preservation`, `update_vm_metadata_effect_event_persists_and_replays_after_reopen`, `update_vm_unchanged_metadata_and_compute_is_metadata_only`, `pre_b2_update_vm_without_effect_event_falls_back_and_replays`, `malformed_or_inconsistent_update_vm_effect_classification_fails_closed`, `update_vm_metadata_only_skips_adapter_vmm_probe_config_write_and_teardown`, `update_vm_noop_metadata_and_compute_skips_adapter_vmm_probe_config_write_and_teardown`, `update_vm_legacy_journal_without_classification_uses_compute_path`, `update_vm_compute_*`/`legacy_resize_persists_next_boot_compute`, `update_vm_projection_preserves_attachment_generations_and_monotonic_generation`, `resize_vm_in_progress_ack_polls_core_update_journal`, `native_update_vm_persists_compute_only_and_rejects_immutable_changes`, `resize_does_not_succeed_before_executor_completion_and_retry_replays_acceptance`, `test_set_vm_metadata_atomic_cas_clear_and_tombstone`, `test_vm_fragment_reconcile_preserves_operator_metadata`, `test_apply_vm_desired_state_after_rename_preserves_metadata`, `update_vm_metadata_dispatches_metadata_without_schedulable_node`, BFF `vm_metadata_route` tests (`metadata_update_journals_projects_round_trips_cas_and_audits`, `metadata_update_enforces_authz_ownership_and_admin_override`, `metadata_update_validates_payload_and_cas_without_journaling_on_refusal`, `metadata_update_terminal_failure_retires_key_and_mints_fresh_operation`), CLI `vm_set_row`/`vm_list_label_filter_row`, and UI `vm-metadata` unit/e2e suites | Retain evidence; stopped/next-boot compute updates are supported, while running live compute changes remain explicitly rejected typed until create-time hotplug reservation and guest qualification exist. Metadata changes never touch the VMM or require a stopped VM. Design-only [ADR-052](../adr/052-live-vm-cpu-memory-hotplug-reservations.md) defines that future create-time reservation and qualification model; it is not implemented, does not change this **Closed** stopped/next-boot scope, and live CPU/memory resize remains not implemented or advertised (`live_update_vcpus=false`, `live_update_memory=false`). CP `0106` follows the merged PR #1224 `0105`/Core `0017` ordering after rebasing onto main | **Closed** |
| 8 | Network attach/detach/replace and legacy network handlers (`AttachNetwork`/`DetachNetwork`/`ReplaceNetworkAttachment`, `add_net`, `remove_device`, `start_network`, `stop_network`, `restart_network`, `apply_network_desired_state`) | B1 step 1 Core-routes stopped-VM attach/detach/replace on exact `core-managed` nodes: additive Core migration `0017_network_attachment_operations.sql`, explicit attachment-bearing network RPCs, per-network serialized transactional nwd attach, persisted `vm-config.json`/nwd port updates with new-port tracking and compensating rollback (rollback failures typed `NetworkAttachmentRollbackFailed` preserving original failure code/context plus rollback details; nwd combines original and rollback causes), and strict stopped-state admission. CP `add_net`/`remove_device` on core-managed nodes are admitted only when durable desired/observed state proves the VM stopped (routed to `AttachNetwork`/`DetachNetwork`); running, unreachable, or missing-state fails closed with typed `Unsupported("stop the VM or wait for live NIC hot-plug")` by default. ADR-053 O2c adds a default-off/unadvertised internal live NIC attach path on `AttachNetwork.online` only: exact `core-managed` authority + durable owning-node `online-nic-attach` capability report (reusing Core `0017`/CP `0107`; no new Core/CP migration), strict explicit attachment/MAC/complete IPv4 addressing/access-mode and desired+observed `Running` validation, BFF strict online ingress, distinct Core/runtime path (nwd transactional port/tap/DHCP then exact VMM `add_net`, observed device, atomic `vm-config.json` convergence, durable step events, metadata convergence), proven pre-device rollback with typed `NetworkAttachmentRollbackFailed`, ambiguity preserving port/device for `InspectRequired`, post-device/config-write failure preserving the live NIC for idempotent convergence, no duplicate `add_net` retry, no stop/restart/legacy fallback, stopped-only/refused-live detach/replace, and legacy/old peers failing closed on online intent; no UI/CLI/token advertisement/live-KVM/guest-network qualification is claimed. Legacy agent `add_net`/`remove_device` and legacy network handlers remain `unimplemented` in core-managed; legacy/absent authority paths are preserved. `apply_network_policy` remains the explicit #355 M2.2b core-managed carve-out. The executable disposition matrix below pins all Row 8 surfaces, evidence tests, and remaining gaps | Complete/qualify the remaining live detach/replace, UI/CLI/token enablement, nested-KVM qualification, and retire or explicitly unsupported-document the remaining legacy network call paths; retain `apply_network_policy` as shared/core-managed behavior and do not delete it blindly during removal | **Open — stopped-VM attach/detach/replace Core-routed; live NIC attach default-off/unqualified** |
| 9 | Other legacy-only AgentServer effectors: `pause_vm`, `resume_vm`, `power_button_vm`, `add_disk`, `resize_disk`, `coredump_vm`, `update_overlay`, `send_gratuitous_arp`, `cancel_migration`, `apply_node_desired_state`, `apply_volume_desired_state` | Guarded Pause/Resume Core-managed slice (migration `0014_pause_resume_operations.sql`, migration fixture pinned in `tests/fixtures/immutable-migrations.sha256`): `RequestedPowerState::Paused`, `OperationKind::{PauseVm,ResumeVm}`, adapter/executor arms, NodeCache projection (`Paused`/`Running`) and legacy-cache import acceptance for `Paused`; `resume_vm` retains the handler current-epoch authority check, persists an operation-scoped non-clearing resume authorization on the existing fence under the derived Core operation id before submission, and neither mints a start authorization nor lifts the lease fence; the executor consults the durable fence, admits only the matching resume authorization, and clears just that authorization after adapter resume success while retaining the fence; CP acks both through the execution-ack set with bounded dispatch-error retry (no Core observation/durable CP marker, no `CoreOperationKind`/`GetOperationStatus` mapping). P3-L1: CP lifecycle admission for `add_disk`/`resize_disk`/`send_gratuitous_arp` fails closed before journaling on exact `core-managed` nodes with typed `Unsupported` (matching the agent's `unimplemented` message); legacy/absent mode fail-open behavior is preserved. P7-4 moved `cancel_migration` to Core-routed journaled cancellation control (additive Core migrations `0015_migration_operations.sql` and `0016_migration_cleanup_pending.sql`; missing authority fails closed `FEATURE_UNAVAILABLE`, explicit `legacy` retained, and the Core handler never signals the legacy task registry). The remaining effectors still fail closed `unimplemented` in core-managed; legacy implementations remain. The executable disposition matrix below pins each Row 9 surface and its evidence test. ADR-053 O2b adds Core-managed online disk attach on the existing `AttachVolume` carrier (`online` + explicit `attachment_id`, additive stord `OpenVolumeRequest.attachment_id`, no new Core/CP migration) behind a default-false internal CP/BFF gate only: the agent does not advertise `online-volume-attach`; CP/BFF admission requires exact `core-managed` authority and the owning node's exact durable `ServiceVersions.feature_capabilities` report (reusing migration `0107_node_feature_capabilities.sql`; absent/empty/stale/malformed report, legacy/NULL/unknown/`core-native` authority, unqualified state/class/ownership, or malformed/partial/unknown online fields fail closed `FEATURE_UNAVAILABLE`/typed validation before journaling; dispatch rechecks capability withdrawal), explicit local raw `data`, clean detached ownership, strict desired+observed `Running` VM, and safe exact `attachment_id != volume_id`; runtime opens/attaches the stord session with that exact identity, requires observed device presence after `adapter.add_disk` (RPC acceptance alone is not success), never stages `vm-config.json` under online intent, never stops/restarts/recreates the VM, and never falls back to legacy `AddDisk`/`add_disk`; proven-not-applied unwinds the new session while ambiguous outcomes preserve it for `InspectRequired`. Stopped/offline canonical requests/digests remain byte-compatible when online fields are absent/default; no UI/CLI online control or live-KVM qualification is claimed, and legacy `add_disk` remains unimplemented on core-managed. | For each remaining effector: replace with Core operation/API, or record intentional unsupported disposition and remove the handler/caller before deleting legacy code. Pause/Resume are not yet a legacy-removal closure claim: no KVM/lab/release qualification or retirement of their legacy implementations is recorded here | **Open — pause/resume and migration cancel Core-routed; remaining effectors disposition required** |
| 10 | Legacy copy replay / supervised copy lane (`legacy_copy_replay.rs`, `legacy_copy_replay_v1`, CP `SupervisedLegacyCopy`, `[orchestrator.legacy_copy]`) | Row 10 route: core-managed `SnapshotVolume`/`CloneVolume` resolve authority fail-closed, carry a durable `volume-copy-authority=core-managed;` key marker, dispatch/replay/observe through Core without the legacy replay fence, lane, capability, replay metadata, or legacy lane metrics; the agent advertises `legacy_copy_replay_v1` only for exact `legacy`; legacy lane/eligibility/seams exclude core-managed rows and malformed markers and refuse mixed-version/mismatched-authority rows pre-send. Explicit `legacy` compatibility (unmarked keys, lane, replay fence/marker, `[orchestrator.legacy_copy]` parsing) is preserved; the replay fence, lane, capability field, and legacy metrics still exist for that compatibility mode | Keep explicit legacy compatibility until its migration gate closes; then remove legacy replay fence, capability advertisement/field (reserved per ADR-014), CP lane, legacy config behavior, and metrics. Row 10 is not closed by the Core-managed path alone; #1050 remains OPEN/NO-GO | **Open — Core-managed copy path fenced; legacy compatibility retained** |
| 11 | Legacy `Reconciler` mutation surface (`new_legacy`, `LegacyMutation`, `reconcile_networks/volumes/vms`) | Structurally absent in core-managed (`new_observe_only`); legacy code retained only for opt-in mode | Delete after rows 5–9 no longer require legacy effectors and legacy removal gate passes | **Retained — removal after gate** |
| 12 | Legacy NodeCache authority + `cellhv-nodecache-migration` import/cutover | Retained compatibility projection/import path; core-native refuses live cache; unsupported fields fail closed | Keep migration path through supported upgrade window; document final legacy-node migration and archive retention/rollback before removing legacy | **Retained — migration gate** |
| 13 | Shared Controller-facing stack in core-managed (legacy gRPC `AgentServer`, enrollment/inventory, console server, metrics listener, stord/nwd supervisor, `apply_network_policy` carve-out) | Still composed in core-managed; some are not authority-specific. `apply_network_policy` is accepted by #355 M2.2b as a shared policy carrier, not a legacy mutation blocker | Decouple/keep product-required surfaces; retire only authority-specific legacy parts in the removal change; do not delete still-supported console/metrics/supervisor behavior or `apply_network_policy` blindly | **Retained — decouple at removal** |
| 14 | Authority-mode branching in CP/BFF/agent (`legacy` vs `core-managed` special cases, config enum, inventory mapping) | Code branches exist for accept-time guards and mode reporting | Delete legacy branches with mode collapse; stale `legacy` config must fail closed with migration error; historical rows retained | **Retained — removal after gate** |
| 15 | Release/rollback/migration gate (mode-matrix exit criteria 5–7) | Deprecation/migration/rollback guidance landed on `main` (docs-only, 2026-12-30): operator guidance in `docs/install/upgrade.md` and `docs/specs/ops/mode-feature-matrix.md`, compatibility/rollback wording in `docs/specs/ops/compatibility-matrix.md` stating `legacy` is not a supported rollback target, and a short `CHANGELOG.md` `[Unreleased]` docs note. The earlier deprecation announcement is in pre-stable RC notes (rc.20), not a published minor release's released notes; no published removal release; the compatibility matrix remains guidance-only with no tested/qualified removal-era version or rollback table. Maintainer decision recorded 2026-12-29: `#1050` remains OPEN/NO-GO and no removal date is recorded; the 2027-06-30 target remains a gate and may slip only by amendment | Ship deprecation/migration guidance in released notes for a published minor; record the real tested/qualified compatibility and rollback-matrix exit evidence (not just wording); set a removal date only after all rows are closed/dispositioned and the ADR-050 exit evidence exists; record go/no-go evidence | **Open — guidance landed on main (2026-12-30); released notes, real rollback-matrix exit evidence, and removal decision pending** |
| 16 | Standalone volume resize (`ResizeVolume` / AgentServer `resize_volume`; explicit BFF `mutate_volume` `action = "resize"`) | Legacy path unchanged for non-local/qcow2/online-attached cases. Core-managed resize is qualified **only** for local raw `data` standalone volumes with no NFS export linkage, safe IDs/owner, positive bounded growth-only size, and a positive caller `expected_generation`, either detached or attached to a VM proven `Stopped` in durable desired and observed state with explicit matching `attached_vm_id` (B3 step 1, #1203): fail-open missing/NULL authority as `legacy` plus explicit `legacy`/`core-managed` authority (explicit unknown/`core-native` and mode changes refuse pre-journal/pre-send) and durable-row provenance/attachment/power-state resolution, Core-journaled `ResizeVolume` (additive migration `0011_resize_volume_operation.sql`; CP migration `0102` persists `resize_operation_id`; no new B3 migration), Core VM-subject lock for attached resize, executor/projection, and stord operation-scoped resize with durable claims and no session/lease. Offline attached resize requires missing/running/paused/transitioning/unobserved/ambiguous evidence to fail closed typed and never hot-plugs or calls `vm.resize-disk`; shared delete/snapshot `any_attachment` remains fail-closed and a distinct resize oracle carries attachment/power evidence. Non-local classes (`lvm`, `ceph`, `iscsi`, `nfs`), qcow2/unknown images, and online/running/paused/unobserved attached volumes remain refused or unimplemented by default; the merged C1b stopped/offline-only `chvctl vm disk resize` CLI exists for the B3 path but sends no online intent and exposes no online resize capability (running/unknown-state VMs remain server-refused), and no claim of all-class/online/all-case retirement is made. O2a adds an additive Core/stord/runtime online path behind an internal default-false CP/BFF gate only: the agent does not advertise `online-volume-resize`, while CP/BFF admission requires the owning node's exact durable `ServiceVersions.feature_capabilities` report (additive CP migration `0107_node_feature_capabilities.sql`; absent/empty/stale/malformed reports fail closed `FEATURE_UNAVAILABLE` before journaling and dispatch rechecks withdrawal; the same `node_feature_capabilities` table is reused by O2b online disk attach with no new CP migration), no online UI/CLI control or capability exists, and online remains unqualified pending nested-KVM O3 and token/UI/CLI O4. Offline canonical requests/digests remain byte-compatible. CP admission validates durable volume/owner/kind/class/format/durable attachment-owner/VM evidence, strict desired+observed `Running`, and positive generation, but CP schema has no durable storage `attachment_id`, so it carries the caller's explicit safe `attachment_id`; Core durable attachment evidence, stord exact matching-session validation, and runtime evidence enforce exact equality and never derive the id from `volume_id`. Stord grows only the exact matching active session bound to `attached_vm_id` with file+parent sync, keeps it open, and binds online/VM/attachment/old+new sizes/options into the durable claim; runtime calls `adapter.resize_disk` with the exact disk id/size only after durable storage growth, records durable step events in the existing Core `events` table (no new Core migration; additive CP migration `0107_node_feature_capabilities.sql` persists durable node capability reports), never stops/restarts/pauses/recreates the VM, and never falls back to legacy session-first resize or legacy `resize_disk`. Proven-not-applied device failure records typed partial state (`RESIZE_STORAGE_GROWN_DEVICE_PENDING`) with same-operation rearm retrying only the device step; ambiguous/lost replies retain the claim in `InspectRequired`/outcome-unknown with no truncate/rollback/blind resend; new different-size operations are refused until resolved/inspected; restart classifies in-flight online resize for inspection; success reports capacity exposed, not guest-grown. Distinct from VM resize row 7 | Non-local classes and online attached resize still need backend-qualified Core implementations or an explicit unsupported disposition/removal before the legacy `resize_volume` handler can be deleted; O2a online scope still requires nested-KVM qualification (O3) and token/durable attachment-identity enablement (O4) before any production qualification | **Open — local raw detached and offline-attached growth-only qualification; O2a online default-off/unqualified** |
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
   classes remain legacy-only; row 16 non-local classes remain legacy-only and
   online attached resize remains unqualified/default-off behind O2a's internal
   gate with the agent token unadvertised and CP requiring an exact durable
   owning-node capability report; O2b online disk attach and O2c live NIC
   attach are likewise default-off/unqualified behind internal gates with
   unadvertised tokens).
3. Compatibility adapter paths have replacement or documented intentionally
   unsupported status — blocked by rows 1 (non-local classes), 3 (non-local/
   qcow2/attached restore), 4 (narrow stopped-VM artifact qualification only),
   5–6, 8–10, 13, and 16 (non-local resize classes remain legacy-only; online
   attached resize is default-off/unqualified with no qualification claim;
   O2b online disk attach is default-off/unqualified; O2c live NIC attach is
   default-off/unqualified with stopped-only detach/replace).
4. Remaining Core executor gaps implemented or explicitly out of scope —
   blocked by row 8 (network attach/detach; live detach/replace and token/UI/CLI
   enablement remain open, O2c live attach is default-off/unqualified), the
   non-local/qcow2/attached volume-restore qualification gap in row 3, the
   row 4 narrow stopped-VM artifact qualification gap, the non-local/
   online-attached volume-resize qualification gap in row 16 (O2a online resize
   remains default-off and unqualified pending O3/O4), and the other open
   lifecycle parity gaps.
5. Deprecation announcement and migration guidance shipped in CHANGELOG and
   release notes for at least one published minor release — the deprecation
   announcement is in pre-stable RC notes (rc.20), and the 2026-12-30 row-15
   guidance landed on `main` (unreleased), but a published minor release still
   must ship it in released notes.
6. Upgrade/rollback compatibility matrix no longer lists `legacy` as a
   supported rollback target — the 2026-12-30 wording on `main` explicitly
   states `legacy` is not a supported rollback target, but the matrix still
   lacks a tested/qualified removal-era compatibility table and rollback exit
   evidence; keep open until that evidence exists.
7. Maintainer removes legacy authority and sets the removal date — recorded
   decision 2026-12-29 keeps `#1050` OPEN/NO-GO and sets no removal date; set
   a date only after all checklist rows are closed/dispositioned and the
   ADR-050 exit evidence exists. The 2027-06-30 target remains a gate and may
   slip only by amendment.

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

Row 15 update (2026-12-30, docs-only guidance; `#1050` remains OPEN/NO-GO):

- added operator-facing legacy deprecation, migration, and rollback guidance
  in [`docs/install/upgrade.md`](../../install/upgrade.md) and the
  [authority-mode feature matrix](mode-feature-matrix.md): `legacy` is
  deprecated/frozen and single-host compatibility-only with the ADR-050 fences
  off, and not a supported target for new features, multi-host, or rollback;
  the supported transition is checksum-bound NodeCache import/cutover
  (`cellhv-nodecache-migration` / `StartupTransaction`), not a raw config edit,
  and a raw flip leaves legacy-only VMs unmanaged/refused; downgrade/rollback
  is unqualified, flipping config does not revert Core state, and newer-schema
  state is roll-forward-only for pre-removal binaries.
- updated the [compatibility matrix](compatibility-matrix.md) to state that
  `legacy` is not a supported rollback target and that no tested rollback
  target or removal-era version table is claimed; no version table, tested
  rollback, release disposition, or removal date was invented.
- recorded no removal date: `#1050` stays OPEN/NO-GO, and the 2027-06-30
  target remains a gate that may slip only by ADR-050 amendment. Row 15 stays
  Open until a published minor ships the guidance in released notes, real
  rollback-matrix exit evidence is recorded, and the maintainer removal
  decision is made.

Subsequent Row 7 closure (not part of #1050) added Core `UpdateVm` execution,
legacy desired-state generation ≥ 2 and direct `resize_vm` routing, CP
`GetOperationStatus` observation, NodeCache projection, and native API/BFF
tests. It supports stopped/non-running next-boot compute updates and refuses
running live compute changes with a typed unsupported error; it does not claim
live vCPU/memory resize support. The #1202 metadata slice extends `UpdateVm`
with VM display name, description, and labels: Core derives and journals a
metadata-only effect outside `operation.request` for every compute-unchanged
update (including complete no-ops), the runtime skips all adapter/VMM/config
paths for compute-unchanged changes, CP `0106_vm_metadata.sql`
projects metadata atomically with CAS/audit, BFF/UI/CLI expose rename and
metadata editing plus label search/filter, and agent reconciliation preserves
operator metadata. Metadata updates do not touch the VMM or restart a VM. Proposed design-only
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

Row 16 B3 step 1 update (2026-12-23, offline attached local raw growth-only
qualification, #1203):

- Core-managed `ResizeVolume` now also qualifies a local raw `data` volume
  attached to exactly one VM when durable evidence proves that VM `Stopped` in
  both desired and observed power state. Detached local raw behavior, growth-only
  bounds, positive caller `expected_generation`, provenance, CAS/replay,
  idempotency, and legacy behavior are preserved unchanged. Non-local classes,
  qcow2/unknown images, online/running/paused/transitioning/unobserved/ambiguous
  attachment cases, and hot-plug remain refused; the merged C1b
  stopped/offline-only `chvctl vm disk resize` CLI exists for this B3 path but
  exposes no online intent or capability. Status remains **Open — local raw
  detached and offline-attached growth-only qualification**.
- `MutationCommand::ResizeVolume` and the control-plane/stord `ResizeVolume`
  requests carry an optional additive `attached_vm_id` (omitted/skip-serialized
  when absent so pre-B3 detached canonical requests/fingerprints/digests and
  replays stay byte-compatible). The Core store validates durable attachment
  ownership and strict desired+observed `Stopped` state before journaling and
  transactionally on accept, with typed refusals
  (`RESIZE_ATTACHMENT_AMBIGUOUS`, `RESIZE_ATTACHED_VM_REQUIRED`,
  `RESIZE_ATTACHED_VM_MISMATCH`, `RESIZE_VM_NOT_FOUND`,
  `RESIZE_VM_NOT_STOPPED`, `RESIZE_VM_STATE_UNOBSERVED`). Attached resize
  includes `OperationSubject::Vm(attached_vm_id)` in `lock_subjects()` so it
  serializes against `StartVm`.
- The runtime adds a distinct fail-closed resize oracle
  (`VolumeInUseOracle::resize_attachment`) exposing attachment ownership and
  desired/observed power-state evidence; the shared destructive
  `VolumeInUseOracle::any_attachment` used by delete/snapshot gates is not
  loosened. The runtime separately refuses active/resident in-memory attachment
  handles/sessions, re-checks bound Core authority for stopped state, forwards
  the durable owner to stord, creates no VM-axis mutation/session, and never
  hot-plugs or calls `vm.resize-disk`.
- CP/BFF admission and orchestrator dispatch derive durable attachment and
  desired/observed VM power state, journal/replay/validate the explicit
  `attached_vm_id` (detached payloads unchanged), and recheck strict stopped
  state before send. No new CP or Core migration is added. Stord refuses any
  open/ambiguous session or active handle, binds `attached_vm_id` into the
  resize claim digest only when non-empty, and remains session-free.
- Web UI Hardware → Disks enables Resize for stopped attached local raw `data`
  volumes from BFF capability evidence, shows truthful per-volume disabled
  reasons and the guest-filesystem-growth-is-operator's-job note, uses
  `mutateWithRefresh()`, and preserves the existing volume-page path. Evidence
  spans Core/CP/BFF/runtime/stord tests, Vitest, and Hardware → Disks e2e.
  Design writeup:
  [`row-16-volume-resize.md`](../../design/row-16-volume-resize.md).

Row 16 online O2a update (2026-12-23, ADR-053 O2a default-off internal gate;
unqualified; agent capability unadvertised, durable owning-node capability
report required; no removal claim):

- [`ADR-053`](../adr/053-online-volume-and-network-attachment.md) defines the
  online contract: additive control-plane `ResizeVolumeRequest` fields
  `attachment_id = 12` and `online = 13` (stord `attachment_id = 11`,
  `online = 12`), absent defaults preserving existing detached/offline
  behavior, and a default-false, unadvertised `online-volume-resize`
  compatibility token. O2a implements the online volume-resize carrier below
  that internal default-false gate only; the agent does not advertise the
  token, while CP/BFF admission requires the owning node's exact durable
  `ServiceVersions.feature_capabilities` report (additive CP migration
  `0107_node_feature_capabilities.sql`; absent/empty/stale/malformed reports
  fail closed `FEATURE_UNAVAILABLE` before journaling and dispatch rechecks
  withdrawal), no online UI/CLI control is added (the merged C1b
  stopped/offline-only `chvctl vm disk resize` and `chvctl vm nic ...` commands
  expose no online intent or capability), and no nested-KVM/live qualification
  is claimed. Default online requests refuse `FEATURE_UNAVAILABLE` before
  journaling and legacy/NULL/`core-native`/unknown authority refuses before
  journaling with no legacy fallback.
- Core canonical `MutationCommand::ResizeVolume` binds online intent,
  `attached_vm_id`, and exact `attachment_id` only when online, keeps detached
  and offline-attached canonical bytes/fingerprints unchanged, rejects
  malformed/partial online fields fail-closed, requires strict durable
  desired+observed `Running`, matching durable attachment ownership/VM and
  volume+VM lock subjects, and keeps resize local raw `data` growth-only with
  positive bounded sizes/generations and no NFS/qcow2. CP/BFF ingress strictly
  validates resize fields (types, safe non-empty `attachment_id`, complete
  online pairing, unknown/misspelled field refusal) before lookup/journaling;
  CP admission validates durable volume/owner/kind/class/format/attachment
  VM/strict `Running`/generation and the default-off gate. CP schema has no
  durable storage `attachment_id`; CP carries the caller's explicit safe id
  and Core/stord/runtime enforce exact equality without deriving it from
  `volume_id`.
- Stord keeps its per-volume gate and durable resize claim but allows only the
  exact matching active session `(volume_id, attachment_handle =
  attachment_id)` bound to `attached_vm_id` with matching local raw/canonical
  path/class, rejecting missing/extra/unbound/wrong-owner/wrong-path/
  wrong-class/copy/volume-copy/ambiguous sessions and conflicting claims. It
  grows only to the exact new size with file+parent-directory sync, keeps the
  session open, binds online flag/VM/attachment/old+new sizes/options into the
  claim, and recovers pending claims only on exact new size with no `.part`
  sibling while never closing a live session. Offline resize stays
  session-free and byte-compatible.
- Only after durable stord growth does the runtime append durable
  storage-grown evidence, verify VM/attachment authority under the VM lock,
  and call the owning VMM adapter `resize_disk(vm_id, disk_id=attachment_id,
  desired_size=new_size_bytes, operation_id)` against a reachable `Running`
  VMM. It never stops/restarts/pauses/recreates the VMM, never uses the legacy
  CP resize path or legacy fallback, and records durable device-resize
  evidence before success. Step evidence uses the existing Core `events`
  table with no new Core migration; additive CP migration
  `0107_node_feature_capabilities.sql` persists durable node capability
  reports. Proven-not-applied device failure records
  typed partial `RESIZE_STORAGE_GROWN_DEVICE_PENDING` (terminal `Failed` row
  plus same-operation rearm because the status constraint has no partial
  value) and retries only the device step after revalidating the exact carrier
  size/claim; CP orchestrator treats that code as non-terminal partial pending
  and keeps the operation/retry path pending. Ambiguous/lost replies retain
  the claim in `InspectRequired`/outcome-unknown without destructive rollback,
  truncate, session close, or blind resend; new different-size operations are
  refused until resolved/inspected; success-ack loss replays via
  `GetOperationStatus`/replay without second growth; restart classifies
  in-flight online resize for inspection with no auto-retry loop. Success
  reports capacity exposed, not guest-grown.
- Hermetic fake tests cover canonical byte-compat/partial/malformed/replay,
  shared lock subjects, durable attachment binding/running state, stord exact
  grow/fsync/claim/recovery/session retention/offline byte-compat/digest,
  runtime ordering/exact disk id/size/no lifecycle/partial retry/ambiguous/
  ack-loss/new-size conflict, agent_server Core/partial/rearm/restart
  inspection/legacy refusal, and CP/BFF gate/admission/ingress/no-journal/
  no-fallback/partial non-terminal behavior. Row 16 remains **Open — local raw
  detached and offline-attached growth-only qualification; O2a online
  default-off/unqualified** pending nested-KVM O3 qualification, token/UI/CLI
  O4 enablement, durable CP attachment-identity evidence, and legacy-handler
  removal.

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
  that binds the caller-observed control-plane desired generation E into the
  canonical request fingerprint and journaled command, requires a positive
  `expected_generation` ≤`i64::MAX`, and validates the same strict path shape.
  E is distinct from the Core VM CAS counter carried in
  `expected_vm_version` (checked against the live VM `resource_version`); they
  are not required to be equal. Additive migration
  `0013_restore_snapshot_operation.sql` preserves existing rows/order and five
  indexes and extends the kind/subject constraints with `restore_snapshot`
  (immutable-migration fixture hash updated); no standalone Core snapshot
  table is introduced. The agent handler validates target node/expected
  generation/safe VM id, resolves the Core CAS version (journaled on replay,
  live on first arrival) and passes E and V through separately, adapts to Core
  with a replay-stable expected version, submits/waits for the terminal ack,
  maps `GetOperationStatus` to a VM subject, and projects the operation as a
  journal-only VM no-op. The legacy direct-CH path ignores the additive field
  and keeps its stale-generation check.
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

Row 8 online design note (2026-12-23, ADR-053 design-only; no implementation
or removal claim; superseded in implementation scope by the 2026-12-24 O2c
default-off update below):

- [`ADR-053`](../adr/053-online-volume-and-network-attachment.md) defines the
  proposed live NIC attach scope as adding/attaching a new NIC to a running VM
  (detach/replace remain stopped-only). Control-plane `AttachNetworkRequest`
  adds `online = 5`, absent/false preserving B1 step 1 stopped-VM behavior,
  gated by a default-off/unadvertised `online-nic-attach` token. Target
  execution keeps nwd's per-network serialization, transactional port/tap/
  DHCP/policy rollback, canonical `<attachment_id>::<network_ref>` identity,
  and `tap_created` rules, then uses a distinct Core/runtime live path calling
  the VMM `add_net` for the exact NIC on the Running VM, observes the device,
  and atomically converges `vm-config.json` with durable step recovery.
  Proven pre-device failure rolls back the new port; ambiguous outcome
  preserves it and enters `InspectRequired`; no duplicate NIC/port, no
  shutdown/restart, and no stopped/legacy fallback. Existing `AttachNetwork`/
  `DetachNetwork`/`ReplaceNetworkAttachment` remain stopped-only and the
  running-VM error stays truthful. Row 8 remains **Open — stopped-VM attach/
  detach/replace Core-routed; running hot-plug deferred** until implementation
  and nested-KVM qualification (ADR-053 Phases O2–O4; O2c later implements the
  default-off internal path, still unqualified).

Row 8 update (2026-12-23, B1 #1201 step 1 stopped-VM network attachments; on
`feat/day2-b1-network-attachments`, not in rc.23 and not a removal claim):

- Core operations (`crates/cellhv-core-operations/src/lib.rs`,
  `crates/cellhv-core-types/src/lib.rs`) implement `AttachNetwork`,
  `DetachNetwork`, and the atomic `ReplaceNetworkAttachment` command/kind on
  additive migration `0017_network_attachment_operations.sql` (SHA-256 pinned
  in `tests/fixtures/immutable-migrations.sha256`). Attachments validate
  `NetworkAttachmentRef`; uniqueness is by `attachment_id` only, so multiple
  NICs may share a network. Core definition validation rejects a duplicate MAC
  across the VM's NICs and a duplicate IP on the same network, while allowing
  the same IP on distinct networks. `NetworkAttachmentRef`/`NicAddressing`
  validation uses shared canonical IPv4/CIDR/gateway helpers from
  `chv-common`: noncanonical host-bit-set CIDRs (for example `10.0.0.5/24`),
  malformed or out-of-range prefixes, `/31`/`/32` host or gateway assignments,
  out-of-subnet addresses, network/broadcast/reserved gateways, empty gateway
  with a CIDR, and a gateway equal to the guest IP fail closed; legacy ip-only
  entries with both CIDR and gateway empty remain accepted when the IP itself
  is canonical. Attach/detach/replace compare-and-swap on `expected_generation`
  and converge idempotently on matching replay; a conflicting attachment under
  the same id and a replace with a missing target are `Invalid`. Replace
  changes the entry in one definition update and never produces an intermediate
  NIC-less definition; `UpdateVm` still rejects attachment-topology changes.
  Core store acceptance reconciles `vm_nic_desired_state` rows while leaving
  storage rows untouched.
- CP migration `0105_vm_nic_addressing_unique.sql` (SHA-256 pinned in
  `tests/fixtures/immutable-migrations.sha256`) adds partial unique expression
  indexes on `vm_nic_desired_state (vm_id, lower(trim(mac_address)))` and
  `(vm_id, network_id, trim(ip_address))`. `run_migrations` checks migration/table
  presence through `sqlite_master` and runs a fail-closed preflight scan of
  `vm_nic_desired_state` before applying 0105, propagating real database errors
  instead of swallowing them: pre-existing
  normalized duplicate MACs or same-network duplicate IPs return typed
  `StoreError::InvalidConfiguration` naming the migration, columns,
  VM/network, normalized values, conflicting `nic_id`s, and remediation
  guidance, and leave the database at its pre-0105 migration state with all
  rows preserved (no silent deletion or best-effort deduplication). If a
  duplicate row is inserted between preflight and the migration attempt, the
  failed migration is followed by a diagnostic rescan that returns the same
  actionable `InvalidConfiguration` report (with the migration error attached)
  while the database still stays pre-0105.
  `DesiredStateRepository::upsert_vm_nic` serializes sibling addressing
  validation and the upsert in one `BEGIN IMMEDIATE` transaction and maps
  unique-index violations to typed `StoreError::Conflict`; concurrent duplicate
  MAC or same-network IP admissions therefore accept only one request, while
  same-attachment replay/replace and the same IP on distinct networks remain
  valid. Node-removal revert is deterministic and folded per NIC: it orders
  failed queued network operations newest-first (`requested_at DESC,
  operation_id DESC`), strictly parses every correlation envelope, and folds
  overlapping queued ops for the same `(vm_id, nic_id)` so older ops cannot
  resurrect superseded addressing. Missing, empty, or malformed correlation
  JSON fails closed with typed `StoreError::InvalidConfiguration`; a prior
  addressing collision with another NIC performs no partial write and returns
  typed `StoreError::Conflict`, aborting/rolling back the node-removal
  transaction (the operation remains non-terminal and the failed attachment's
  optimistic row is not stranded). Terminal network-operation failure reverts
  propagate the same typed failures and roll back the terminal status write.
- Agent runtime (`crates/chv-agent-runtime-ch/src/core_runtime.rs`,
  `process.rs`) executes these commands through the adapter-owned whole-
  mutation seam: the adapter acquires the per-VM `vm_op_lock`, proves the VM
  durably stopped (`Stopped`/`Created`/`Shutdown`), and holds that lock across
  VMM teardown, the config/nwd side-effect, persistence, rollback, and the
  network-mutation callback. For every tracked VMM reporting
  `Stopped`/`Created`/`Shutdown` (including raw `Stopped`, whose loaded config
  would otherwise keep stale NIC state across the next start), VMM teardown
  and proof run before the callback and durable mutation: teardown failure
  restores the runtime entry/VMM and returns typed failure without config/nwd
  side effects, while a callback failure after successful teardown leaves the
  VMM truthfully retired and a retry converges. A tracked VMM whose liveness
  probe reports `Liveness::Exited` is also retired before the callback:
  removal from the runtime map, dead-VMM teardown finalization, console log
  rotation, vsock relay stop, boot-liveness clearing, and lifecycle completion
  all run before `mutation.apply()`, so a callback failure still returns typed
  failure with no stale dead-VMM runtime state left behind. Running, paused,
  unreachable, or unproven state returns typed
  `Unsupported("stop the VM or wait for live NIC hot-plug")` by default (O2c's
  optional default-off live path is separate; see Row 8 O2c update). Attach/replace
  ensure network topology/firewall (nwd holds the per-network
  `network_op_lock` across topology read/apply/upsert, ordered before
  `fabric_ops`, policy persistence, executor, DHCP, and nft locks) and create
  the nwd port through `AttachVmNic`. nwd policy saves, overlay update, delete,
  attach/detach, and DHCP/DNS scope handlers serialize on the same per-network
  lock; `refresh_policy_scope` snapshots firewall and NAT halves atomically
  under the caller-held lock and applies both without re-reading/releasing, so
  a concurrent policy save cannot be overwritten by a stale guard reversion and
  a policy save queued behind delete fails closed `NotFound` without
  resurrecting the durable journal. Direct nwd attach validates any non-empty
  MAC/IP/replace-MAC with shared canonical MAC/IPv4 helpers before
  topology/tap/DHCP mutation (empty remains a legacy no-op), failing typed
  `InvalidArgument`. nwd serializes NIC operations per network and makes attach
  transactional per call (tap-created vs reused tracking returned as
  `tap_created`, prior reused-tap master/MTU/up snapshot, DHCP hosts-file
  snapshot/undo): reused-tap restoration re-reads `ip link` detail before every
  conditional master/MTU/up restore so a master change that resets MTU/up is
  not skipped from a stale snapshot. Handler failures after attach (mandatory
  eBPF policy/ingress load or policy-guard refresh) roll back through executor
  compensation, deleting only a newly created tap and restoring reused-tap
  state plus the prior DHCP reservation. If compensation itself fails, nwd
  combines original and rollback causes into one typed error preserving the
  original failure code and appending `; rollback also failed: <rollback>`.
  Attach/replace policy refresh is sequential and network-scoped (firewall then
  NAT): if firewall apply succeeds and NAT refresh fails, attach fails closed
  and rolls back the NIC/DHCP state while the successful network-scoped
  firewall policy update intentionally persists and is not reverted. DHCP
  hosts-file and shared-config mutations (attach/replace, detach, DHCP/DNS
  scope ensure/update, network teardown) serialize per network under an
  in-process async mutex plus an OS exclusive lock file, rewrite
  atomically/fsynced, reload dnsmasq with `SIGHUP`, reject delimiter/newline
  MAC/IP input typed before writing, keep empty MAC/IP as no-ops, and propagate
  write failures so attach aborts without mutating the prior file.
  `ensure_dhcp_scope` stages dnsmasq config and initial hosts files and
  `ensure_dns_scope` stages the shared config through the same runtime-dir
  atomic temp/fsync/rename plus directory-fsync path, preserving DHCP/DNS lines
  written by the other scope and rolling back exact prior bytes (or removing
  newly created files) on any failed write or dnsmasq start; executor
  `start_dnsmasq` uses the same staged atomic path. Compensation failures
  preserve the original typed error and append
  `; rollback also failed: <rollback>`. nwd's local network-id validators
  (topology/policy/exposure journal store, DHCP/DNS scope, executor
  sanitization) delegate to canonical `chv_common::validate_safe_id` and match
  its parity vectors. `DetachVmNic` validates encoded
  `<attachment_id>::<network_ref>` port network against `req.network_id` and
  rejects malformed encoded values before locking/executor, and when resolved
  attachment metadata is available validates VM/network/non-empty canonical MAC
  against it, failing typed `InvalidArgument`, while preserving legacy
  bare/MAC ids without `::` and genuine already-gone detach. It removes the tap
  then the DHCP reservation; if the reservation rewrite fails the RPC fails
  with the tap already gone and retry converges. Attach then atomically updates
  the persisted `vm-config.json` `net` entry (temp-file fsync/rename, directory
  sync, post-write verification, previous-payload restore on post-rename
  failure) and, on config persistence failure, calls nwd detach only when nwd
  reported `tap_created=true`, preserving a reused pre-existing tap and its
  DHCP reservation; if that rollback also fails the mutation returns typed
  `NetworkAttachmentRollbackFailed` preserving original failure
  code/context and rollback failure rather than claiming restoration. Replace
  creates the new port before deleting the old one, with compensating rollback
  that re-attaches the previous port (using the preflighted network/MAC/IP) and
  detaches the replacement/config as appropriate; same-port replace reuses the
  tap, passes the previous MAC for DHCP replacement, and on failed replacement
  attach defensively re-attaches the previous port only when the failure
  occurred after the nwd attach phase began, not for pre-mutation
  validation/topology failures that never touched the old port. Failures
  compensate in reverse and attempt every applicable compensation: a new-port
  failure leaves the old port/config; an old-port detach failure detaches a
  newly created (`tap_created=true`) replacement port while preserving a reused
  pre-existing replacement tap; a config persistence failure re-attaches the
  old port (releasing a changed same-port reservation when needed) and always
  attempts to detach the new port if distinct even when old reattach fails.
  All rollback failures are collected and combined with the original in typed
  `NetworkAttachmentRollbackFailed` (preserving original code/context plus
  structured rollback details) rather than claiming restoration. These rollback
  steps are compensating actions, not an unconditional distributed transaction;
  the success path replaces the port/config as one Core operation and never
  leaves the VM without a NIC. Before any detach/replace side effect it
  preflights durable rollback addressing with the same canonical contracts nwd
  rollback attach requires: safe network id (`chv_common::validate_safe_id`),
  canonical MAC and guest IPv4, and when forwarded CIDR/gateway are present a
  usable addressing tuple with that IP (empty legacy forwarded fields remain
  accepted with a valid IP). Malformed, empty, or incomplete metadata refuses
  with typed `Conflict` before any nwd/config side effect (including
  persisted/legacy sidecar metadata cases), so it does not detach the old port
  and then have rollback reattach rejected typed `InvalidArgument`. Detach uses
  the same preflight, otherwise deletes the nwd port then updates config with
  reverse re-attach rollback, combines a post-mutation rollback failure with
  the original typed error rather than claiming restoration, and an
  already-detached attachment converges idempotently. Cloud-init seed rebuild
  compensation attempts every seed file and `seed.iso` restore, collects all
  open/write/remove failures, and folds them into the typed persistence error
  with `; cloud-init seed rollback also failed: <details>` while leaving any
  file whose compensation failed truthfully in its new state. Persisted/nwd port
  identity is derived from the attachment id/network ref so multiple NICs on
  one network stay distinct. Core, control-plane, agent, BFF, and UI share the
  canonical safe-id contract from `chv_common::validate_safe_id` (mirrored
  exactly in UI TS): non-empty, at most 128 ASCII bytes/characters,
  `[A-Za-z0-9._-]`, never `.` alone, and never any `..` substring, which
  rejects `:`, `/`, `\\`, whitespace, control characters, commas, and
  non-ASCII input; network attachment/network ids additionally reject `:`
  explicitly (`require_safe_network_attachment_id`). Decoding accepts only the
  exact colon-free `<attachment_id>::<network_ref>` and matches the attachment
  id exactly, never by prefix. Colon-free legacy bare ids, colon-free encoded
  ids, and legacy config entries without an id (matched by MAC fallback) remain
  compatible, but persisted definitions with colon-containing ids now fail
  validation and ambiguous colon-containing persisted port ids fail closed with
  typed `Conflict` before side effects instead of being guessed or migrated.
  Default attachment-id derivation is bounded and deterministic: legacy
  `{vm_id}-{network_id}` then `-2` through `-10000`, with long bases mapped to
  a safe <=128-character truncated prefix plus 16-hex FNV-1a hash (same
  algorithm in `chv-common` and UI); exhaustion prompts an explicit
  `attachment_id` (BFF typed error; UI optional explicit NIC-id recovery
  field).
- Agent compatibility surface (`crates/chv-agent-core/src/agent_server.rs`,
  `legacy_core_adapter.rs`, `spec.rs`, `projection.rs`) adds explicit
  `AttachNetwork`/`DetachNetwork`/`ReplaceNetworkAttachment` RPC handlers that
  require exact `core-managed` authority, preserve positive generation and
  operation-id identity checks, submit through Core, and return the terminal
  outcome; explicit `legacy` returns typed
  `Unsupported("attach_network|detach_network|replace_network_attachment
  requires core-managed mode")`. `DetachNetwork` validates its bare
  `attachment_id` with `require_safe_network_attachment_id` before journaling,
  and agent/control-plane proto attachment conversion shares one MAC contract
  (`None`/empty absent; any other value canonicalized verbatim without
  trimming, so uppercase lowercases while surrounding whitespace,
  whitespace-only, and malformed MACs fail closed). Legacy `add_net` and
  `remove_device` RPCs remain fail-closed `unimplemented` in `core-managed`.
- Control plane (`lifecycle.rs`, `network_attachment.rs`, `orchestrator.rs`,
  `node_client.rs`, `server.rs`, `bff_mutations.rs`) resolves network
  attachment authority from durable VM placement (`core-managed`/`legacy`
  only), requires durable `live_vms`, `vm_desired_state`, and
  `vm_observed_state` rows proving stopped with the shared BFF power-state
  precedence: desired power must be exact trimmed `Stopped` or `Created`;
  authority `runtime_status` trimmed to `Failed`/`Pending` fails closed before
  any explicit observed power; otherwise explicit observed power (trimmed;
  empty or case-insensitive `unknown` treated as absent) overrides legacy
  runtime status, and the resulting observed state must be exact trimmed
  `Stopped`/`Created`/`Shutdown`; missing/blank/`Failed`/`Pending`/unrecognized
  states fail closed. It also validates live non-`Deleting` network rows plus durable
  L2/firewall fields. Proto conversion and fill-defaulting validate addressing
  with the shared canonical IPv4/CIDR/gateway helpers before deriving a missing
  gateway or admitting the request (rejecting malformed/noncanonical CIDRs,
  `/31`/`/32`, out-of-subnet/network/broadcast/reserved gateways, empty
  gateway, and gateway equal to the guest IP with typed `InvalidArgument`).
  `AttachNetwork`/`DetachNetwork`/`ReplaceNetworkAttachment` journal and
  dispatch through the Core orchestrator with idempotent replay, network
  conflict checks, terminal failure revert of the optimistic NIC row, and
  bounded `CoreOperationPending` retry. Idempotent replay propagates the
  recorded outcome truthfully: `Pending` re-materializes the crash-interrupted
  intent, `Succeeded` and still-in-flight statuses acknowledge with `OK`
  without rewriting state, `Failed/NODE_REMOVED` keeps the typed node-removal
  refusal, and any other recorded terminal failure (`Failed`/`Rejected`/
  `Cancelled`/`Stale`/`Conflict`/other) returns the recorded non-`OK` status,
  `error_code`, and reason summary without claiming acceptance or reapplying
  the intent. BFF ack mapping preserves those structured non-`OK` replies as
  typed `ClusterApi` errors with the recorded code/reason instead of collapsing
  them to HTTP 400: `Conflict`/`Stale`/`Cancelled`/`Failed`/unknown map to 409
  and `Rejected` to 400, with default codes only when the ack omits one.
  Admission rejects a duplicate MAC
  across a VM's NICs and a duplicate IP on the same network with typed
  `Conflict` before journaling, comparing siblings only so same-attachment
  replay and replace preserving the same MAC/IP remain valid. Deterministic
  MAC/IP generation is attachment-scoped through shared `chv-common` helpers:
  the legacy default `{vm_id}-{network_id}` attachment id preserves legacy
  results, while additional attachment ids (for example `{base}-2`,
  `{base}-3`, ...) receive distinct MAC and IP values. Node tombstone reverts
  queued network operations' optimistic `vm_nic_desired_state` rows in the
  same transaction using deterministic newest-first ordering and per-NIC
  folding, failing closed typed on malformed/missing correlation JSON and on
  addressing collisions (collision returns typed `Conflict` and aborts/rolls
  back the node removal, leaving the operation non-terminal and no stranding
  optimistic row); terminal network-operation failure revert errors propagate
  and roll back the terminal status write. Core-managed
  `add_net`/`remove_device` admission no longer blanket-rejects
  in the stopped case: it routes through the explicit network operations after
  stopped-state proof and canonicalizes legacy `add_net` MACs to lowercase;
  while `add_disk`, `resize_disk`, `send_gratuitous_arp`, and running/unproven
  network changes keep the typed fail-closed refusal and legacy/absent
  authority preserves the historical path.
- BFF/WebUI: operator/admin-authenticated `POST /v1/vms/nics/attach`,
  `/detach`, and `/replace` enforce VM ownership before network/IPAM/MAC
  lookups, validate payloads, audit resource `vm`/id, dispatch through the
  control plane, and relay typed `Unsupported` as HTTP 501 and `Conflict` as
  HTTP 409 (`crates/chv-webui-bff/src/handlers/vm_nics.rs`). BFF payloads validate
  vm/network/attachment ids through the shared canonical safe-id contract.
  Attach derives a bounded deterministic attachment id (legacy
  `{vm_id}-{network_id}` first, then `-2`, `-3`, ... through
  `chv_common::MAX_DERIVED_ATTACHMENT_SUFFIX=10000`; bases that would exceed
  128 chars use the shared safe truncated-prefix plus 16-hex FNV-1a hash form),
  probes all bounded candidates, returns a typed error prompting an explicit
  `attachment_id` on exhaustion, synthesizes attachment-scoped MAC/IPAM
  addressing, and replace falls back to the same attachment-scoped MAC helper.
  Default-id allocation is serialized only for deterministic-allocation
  requests under a bounded, weakly-cleaned per-`(vm_id, network_id)` async
  lock; explicit-id attach and replace bypass that lock, derived-id `Conflict`
  retries are bounded (three attempts) before preserving typed `Conflict`, and
  an omitted `attachment_id` is documented as one-shot for lost-response retries
  (callers needing stable retry send an explicit id, which the WebUI does). Explicit
  addressing and stored network CIDR/gateway/derived gateway tuples validate
  through shared canonical IPv4/CIDR/gateway helpers, and network create/update
  reject malformed/noncanonical CIDRs, `/31`/`/32`, out-of-subnet or
  network/broadcast/reserved gateways, gateway equal to guest IP, and explicit
  empty gateway (`""` was previously accepted as L2-only and now returns typed
  `BadRequest`). NIC attach/replace preflight strictly requires both the live
  physical `networks` row and its `network_desired_state` row via INNER JOIN
  with a non-`Deleting` desired status: missing networks, missing desired-state
  rows, and tombstoned networks return typed `NotFound`, and a network with an
  empty or malformed CIDR/gateway returns typed `BadRequest` rather than
  fabricating a fallback address (the separate VM-creation implicit-network
  path keeps its existing lenient behavior). The VM list/detail summary
  additionally exposes raw `runtime_status` and `explicit_observed_power_state`
  so the UI can mirror CP admission exactly. Hardware → Network lists the same
  attachment truth as the VM summary, offers Add NIC (network picker, optional
  MAC), Remove with confirmation, and Change network as one replace operation,
  enabled only when CP and BFF shared precedence would admit the VM: desired
  power is exact trimmed `Stopped`/`Created`; authority runtime status
  `Failed`/`Pending` always disables actions before explicit observed power;
  otherwise explicit observed power (trimmed; empty or case-insensitive
  `unknown` absent) overrides raw runtime status and must resolve to exact
  trimmed `Stopped`/`Created`/`Shutdown`, with the exact disabled reason
  `stop the VM to change network attachments`; desired `Shutdown` stays
  disabled while observed `Shutdown` is enabled. Add NIC sends a bounded
  deterministic unique attachment id and reuses
  the pending id across retries; `nextAttachmentId` mirrors
  `derivedAttachmentIdCandidate` and `MAX_DERIVED_ATTACHMENT_SUFFIX` exactly
  (legacy base, `-2`..`-10000`, hashed safe <=128-char form for long bases),
  and on exhaustion shows an explicit prompt while the dialog's optional
  explicit NIC-id field (`VmNetworkAttachmentFields.svelte`, keeping changed
  Svelte components under 300 lines) recovers with a caller-supplied id. UI
  attach/replace payload builders prevalidate attachment/vm/network ids with
  the exact canonical shared safe-id rules (non-empty, <=128 ASCII,
  `[A-Za-z0-9._-]`, not `.`, no `..`, rejecting `:`/whitespace/control/comma/
  non-ASCII) matching BFF/Core. All UI mutations use `mutateWithRefresh()`.
- Evidence: `network_attach_detach_and_replace_build_the_next_topology_through_the_journal`,
  `network_attachment_ref_rejects_path_unsafe`, `network_attachment_l2_is_serde_additive_and_fail_closed`,
  `network_config_upsert_remove_replace_round_trip`,
  `network_config_post_rename_failure_restores_payload_and_retry_converges`,
  `stopped_vm_network_attach_writes_config_and_nwd_port`,
  `running_vm_network_attach_is_refused_typed`,
  `stopped_vm_network_attach_rolls_back_nwd_port_when_config_write_fails`,
  `stopped_vm_network_detach_removes_nwd_port_and_config_idempotently`,
  `stopped_vm_network_replace_creates_new_port_before_removing_old`,
  `stopped_vm_network_replace_rolls_back_new_port_when_old_detach_fails`,
  `core_managed_explicit_network_rpcs_accept_stopped_vm_and_mutate_nic_state`,
  `core_managed_network_attachment_accepts_quiescent_state_variants`,
  `core_managed_network_attachment_refuses_unproven_or_running_vm_without_side_effects`,
  `explicit_network_rpcs_require_core_managed_authority`,
  `core_managed_add_net_and_remove_device_route_stopped_vm_through_network_operations`,
  `core_managed_add_net_and_remove_device_refuse_running_vm_without_journaling`,
  `core_managed_network_attachment_rejects_conflicts_and_missing_replace_target`,
  `core_managed_network_attachment_same_network_nics_get_scoped_default_addressing`,
  `core_managed_network_attachment_rejects_duplicate_mac_and_same_network_ip_before_journaling`,
  `core_managed_network_attachment_replay_and_same_mac_ip_replace_remain_valid`,
  `vm_definition_rejects_duplicate_network_mac_and_same_network_ip`,
  `attachment_scoped_addressing_preserves_legacy_default_and_separates_multi_nics`,
  `tombstone_node_reverts_queued_network_attach_detach_and_replace`,
  `stopped_vm_network_mutation_teardown_failure_preserves_state_and_retry_converges`,
  `stopped_vm_network_mutation_callback_failure_after_teardown_is_truthful`,
  `detach_rollback_refuses_to_reattach_without_durable_addressing`,
  `detach_rollback_refuses_to_reattach_without_durable_mac`,
  `migration_0017_upgrades_populated_0016_schema_preserving_rows_and_network_uniqueness`,
  `concurrent_duplicate_vm_nic_upserts_are_rejected_atomically`,
  `node_removal_network_revert_fails_closed_on_colliding_prior_addressing`,
  `node_removal_network_revert_folds_overlapping_queued_ops_newest_first`,
  `node_removal_network_revert_fails_closed_on_missing_or_malformed_correlation`,
  `terminal_network_attachment_failure_propagates_revert_collision_and_rolls_back_status`,
  `terminal_network_attachment_failure_with_missing_or_malformed_correlation_fails_closed`,
  `concurrent_duplicate_network_attachment_admissions_accept_only_one`,
  `core_managed_network_attachment_rejects_colon_ambiguous_ids_before_journaling`,
  `stopped_vm_network_mutations_reject_colon_ids_and_ambiguous_legacy_ports`,
  `colon_ambiguous_port_ids_do_not_collide_or_prefix_match`,
  `vm_nic_routes_generate_unique_attachment_ids_and_scoped_addressing_for_same_network`,
  `vm_nic_routes_check_ownership_before_network_lookup_and_require_live_network_state`,
  `vm_nic_routes_dispatch_truthful_tasks_and_record_resource_audit`,
  `vm_nic_routes_forward_detach_and_replace_payloads`,
  `vm_nic_routes_deny_viewer_and_non_owner_before_dispatch`,
  `vm_nic_routes_validate_payloads_before_dispatch`,
  `vm_nic_routes_relay_typed_unsupported_as_501`,
  `vm_nic_routes_reject_stored_network_malformed_cidr_and_gateway`,
  `vm_nic_routes_reject_malformed_mac_addresses_before_dispatch`,
  `vm_nic_routes_concurrent_explicit_attach_does_not_wait_for_default_allocation_lock`,
  `vm_nic_routes_concurrent_replace_does_not_wait_for_default_allocation_lock`,
  `vm_nic_routes_explicit_attachment_id_retry_is_stable_after_lost_response`,
  `vm_nic_routes_default_attachment_id_omission_is_one_shot_on_lost_response_retry`,
  `vm_nic_routes_derived_attachment_conflict_reallocates_boundedly_and_returns_typed_conflict`,
  `network_attachment_adapter_resolves_vm_node_and_maps_ack`,
  `canonical_ipv4_cidr_parsing_rejects_malformed_and_noncanonical_forms`,
  `gateway_derivation_and_ipam_reject_unusable_or_malformed_cidrs`,
  `nic_addressing_validation_rejects_out_of_subnet_reserved_gateway_and_empty_fields`,
  `nic_addressing_validation_rejects_direct_serde_invalid_values`,
  `core_managed_network_rpc_rejects_malformed_mac_and_empty_addressing_without_side_effects`,
  `network_create_and_update_reject_malformed_or_unusable_cidr_and_gateway`,
  `migration_0105_preflight_propagates_database_errors`,
  `migration_0105_post_preflight_duplicate_insert_reports_conflict_and_stays_pre_0105`,
  `map_ack_preserves_structured_non_ok_status_code_and_reason`,
  `dhcp_hosts_write_failure_leaves_file_untouched_and_reports_error`,
  `attach_host_rollback_restores_exact_bytes_and_targeted_entries`,
  `attach_host_rejects_delimiters_and_newlines_without_writing`,
  `concurrent_dhcp_hosts_mutations_are_serialized_without_lost_updates`,
  `attach_ebpf_policy_and_ingress_failures_roll_back_via_executor`,
  `attach_policy_refresh_failure_rolls_back_and_reports_rollback_failure`,
  `attach_dhcp_write_failure_returns_error_and_preserves_prior_reservation`,
  `concurrent_attach_detach_replace_ipc_is_serialized_and_preserves_dhcp_state`,
  `stopped_vm_network_same_port_replace_failure_compensates_previous_port`,
  `stopped_vm_network_attach_reused_tap_is_preserved_when_config_persistence_fails`,
  `stopped_vm_network_replace_pre_mutation_failure_does_not_reattach_previous_port`,
  `stopped_vm_network_replace_config_failure_attempts_new_port_detach_after_old_reattach_fails`,
  `stopped_vm_network_attach_rollback_failure_reports_combined_error`,
  `stopped_vm_network_detach_rollback_failure_reports_combined_error`,
  `attach_nat_refresh_failure_rolls_back_nic_and_keeps_successful_firewall_policy`,
  `direct_attach_validates_nonempty_mac_ip_and_replace_mac_before_side_effects`,
  `direct_attach_empty_mac_and_ip_remain_legacy_noop`,
  `detach_validates_encoded_port_network_and_resolved_metadata`,
  `ensure_dhcp_scope_writes_config_and_hosts_atomically_and_preserves_existing_on_failure`,
  `ensure_dhcp_scope_second_write_failure_restores_prior_config`,
  `ensure_dhcp_scope_start_failure_restores_prior_files_or_removes_new_ones`,
  `ensure_dhcp_scope_start_failure_reports_combined_rollback_error`,
  `start_dnsmasq_with_config_rolls_back_conf_and_hosts_on_start_failure`,
  `ensure_dns_scope_restores_prior_config_on_start_failure`,
  `concurrent_dhcp_and_dns_scopes_serialize_without_clobbering_shared_config`,
  `concurrent_policy_save_waits_behind_attach_refresh_without_stale_reversion`,
  `concurrent_policy_save_waits_behind_delete_and_cannot_resurrect_journal`,
  `policy_update_waits_for_overlay_refresh_and_never_reverts_guard`,
  `restore_tap_state_rereads_link_detail_and_restores_master_mtu_and_up`,
  `detach_preflight_refuses_malformed_persisted_and_legacy_metadata_without_side_effects`,
  `network_attachment_seed_rollback_failure_surfaces_both_causes_and_truthful_state`,
  `validate_network_id_matches_canonical_safe_id_parity_vectors`,
  `dhcp_validate_network_id_matches_canonical_safe_id_parity_vectors`,
  `sanitize_id_matches_canonical_safe_id_parity_vectors`,
  `concurrent_ensure_and_attach_are_serialized_by_network_op_lock`,
  `attach_failure_with_rollback_surfaces_both_original_and_rollback_causes`,
  `vm_nic_routes_report_derived_id_exhaustion_and_accept_explicit_id_recovery`,
  `derived_attachment_id_is_bounded_deterministic_and_unique_when_base_is_long`,
  `derived_attachment_id_keeps_full_legacy_candidates_when_they_fit`,
  `resize_uses_shared_authority_and_explicit_unknown_power_precedence`,
  `canonical_safe_id_contract_matches_shared_cross_layer_vectors`,
  `network_attachment_from_proto_enforces_shared_safe_id_contract`,
  `is_safe_resource_id_rejects_path_components_and_dots`,
  and UI `vm-network.test.ts`/`VmNetworkSection.test.ts`/`vm-network-hardware.spec.ts`.
- Scope truth: B1 step 2 running-VM live NIC hot-plug is not implemented on
  the default stopped-only path (the running path and legacy
  `AddNet`/`RemoveDevice` surfaces stay rejected), no legacy handler or
  compatibility path was deleted, and no KVM/lab/release qualification claim is
  made. Row 8 remains **Open** (later ADR-053 O2c adds a default-off internal
  live path; see the O2c update below).

Row 8 update (2026-12-24, ADR-053 O2c live NIC attach default-off internal
implementation; on `feat/day2-o2c-live-nic-attach` stacked on O2b, not in
rc.23 and not a removal claim):

- Core/proto: additive explicit online intent on `AttachNetworkRequest.online`
  and the Core `AttachNetwork` command/model carries exact VM/node/attachment
  online correlation and authority; stopped B1 canonical requests/
  fingerprints/digests remain byte-identical when online is absent/default and
  offline replay conflicts are unchanged. No new Core or CP migration is
  added: O2c reuses Core migration `0017_network_attachment_operations.sql` and
  CP migration `0107_node_feature_capabilities.sql`. The only proto change is
  additive `DetachVmNicRequest.preserve_tap = 6` in
  `proto/node/chv-nwd-api.proto` for reused-tap rollback; generated Rust comes
  from the workspace build (never hand-edited).
- CP/BFF admission: default-false internal gate plus exact durable owning-node
  `online-nic-attach` capability report reuse of `node_feature_capabilities`;
  exact `core-managed` authority only. Absent/empty/stale/malformed capability
  reports, legacy/NULL/unknown/`core-native` authority, malformed/partial/
  unknown online fields, paused/stopped/unobserved/non-Running state,
  unsupported network mode, invalid/duplicate/derived attachment identity,
  missing canonical MAC or incomplete explicit IPv4 addressing fail closed
  `FEATURE_UNAVAILABLE`/typed validation before journaling. Dispatch rechecks
  correlation/authority, owning node, durable `online-nic-attach` capability,
  exact desired NIC row, and Running desired+observed VM without fallback. BFF
  strict online ingress requires explicit attachment id/network id/canonical
  MAC/explicit complete addressing, rejects unknown/partial/malformed/derived/
  synthesized values before mutation, refuses online detach/replace, and keeps
  absent/default `online=false` offline B1 behavior unchanged. The token is
  never advertised; no UI/CLI online control exists.
- Runtime/nwd: distinct live path never calls
  `apply_stopped_network_mutation` or legacy `AddNet`/`add_net`. It ensures
  topology/firewall and transactionally attaches the nwd port/tap/DHCP with
  canonical `<attachment_id>::<network_ref>` identity, calls the owning VMM
  adapter `add_net` with the exact new NIC id/tap/MAC against the reachable
  Running VMM, requires observed device presence, appends durable
  `attach.network_port_attached`/`attach.device_added` step events in existing
  Core `events` (no new migration), and atomically upserts `vm-config.json`
  (temp write, fsync, rename, directory sync, readback verify) with metadata
  sidecar/seed convergence. Online result reports observed device presence with
  guest visibility false. Proven pre-device failure rolls back only newly
  created port/tap/DHCP state with typed `NetworkAttachmentRollbackFailed`
  propagation; proven `add-net` not-applied rolls back the new port while
  preserving reused-tap ownership via nwd `DetachVmNicRequest.preserve_tap`;
  ambiguous/lost-reply preserves the port and enters `InspectRequired`;
  post-device/config-write failure preserves the live NIC/port and surfaces
  partial/inspect-required for idempotent config convergence. Replay is
  idempotent and never adds a duplicate NIC; no duplicate `add_net` retry, no
  stop/restart, no automatic stop/restart, and no legacy fallback. Detach and
  replace remain stopped-only and refuse live/online requests. Old peers and
  legacy non-Core attach fail closed on `online=true` (legacy non-Core attach
  returns typed in-band `InvalidArgument`).
- Scope truth: the O2c live NIC attach path is implemented only behind the
  default-false internal gate, its compatibility token is unadvertised, and no
  UI/CLI, live-KVM, or guest-network-configuration/online-proof qualification
  is claimed. Host port/device exposure is not guest-online proof. Stopped B1
  attach/detach/replace behavior and Core `0017`/CP `0107` migration pins are
  unchanged, no legacy handler or compatibility path was deleted, and Row 8
  remains **Open — stopped-VM attach/detach/replace Core-routed; live NIC
  attach default-off/unqualified**. `#1050` remains **OPEN/NO-GO**.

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
`row_8_9_effector_disposition_table_is_complete`. The table classifies 53
legacy `AgentServer`/Core-supported surfaces audited for Row 8/9 disposition
(including Core-routed compatibility handlers owned by other rows and explicit
gate/contract surfaces): 14 Core-gated legacy-only RPCs, 29 Core-routed
compatibility RPCs (including the three B1 stopped-VM network attachment RPCs,
the three #1213 stopped-VM ISO media/boot-order RPCs, and the journal-only
`inject_nmi_vm` diagnostic),
0 Core executor-only unsupported commands, and 10 explicit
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

#### Core-routed compatibility RPCs (29)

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
| `apply_vm_desired_state` | baseline/7 | Generation-1 creates (including desired `Paused`) are baseline VM lifecycle; generation ≥ 2 routes to Row 7 `UpdateVm` (compute resize and/or operator metadata) |
| `create_vm` | baseline | Core VM lifecycle |
| `create_volume` | 1 | Local-class standalone volume create only; non-local refused pre-journal |
| `delete_volume` | 2 | Core volume delete with provenance/lease/attachment/generation checks |
| `start_vm` | baseline | Core VM lifecycle |
| `stop_vm` | baseline | Core VM lifecycle |
| `reboot_vm` | baseline | Core VM lifecycle |
| `delete_vm` | baseline | Core VM lifecycle |
| `resize_vm` | 7 | Compute desired-definition update; metadata-only updates also use Row 7 `UpdateVm`; no live vCPU/memory resize |
| `pause_vm` | 9 | Core-journaled `PauseVm` (migration 0014); execution-acked replay; no `GetOperationStatus` kind mapping |
| `resume_vm` | 9 | Core-journaled `ResumeVm` (migration 0014) with non-clearing operation-scoped resume fence authorization; execution-acked replay; no `GetOperationStatus` kind mapping |
| `attach_volume` | E07 | Core durable attach path |
| `detach_volume` | E07 | Core durable detach path; #1213 coordinates ordinary storage detach with any existing media-state sidecar (`base_disk_order`/`boot_order` updated or refused fail-closed on stale/malformed/symlink state, legacy no-sidecar VMs gain none) and refuses detaching a storage attachment still referenced by `boot_order` before mutation at Core operations/store, CP admission (explicit online attachment id resolved from durable attach correlation; legacy volume-id fallback), runtime preflight, and process adapter removal, with `STORAGE_DETACH_REFERENCED_BY_BOOT_ORDER` / `StorageDetachReferencedByBootOrder`. Evidence: `ordinary_storage_disk_mutations_keep_existing_media_sidecar_in_sync`, `ordinary_storage_disk_mutations_do_not_create_sidecar_for_legacy_vm`, `ordinary_storage_disk_mutations_fail_closed_on_malformed_stale_or_symlink_sidecar`, `storage_detach_referenced_by_boot_order_is_refused_at_process_boundary`, `ordinary_storage_detach_keeps_media_sidecar_and_start_succeeds`, `ordinary_storage_detach_keeps_media_sidecar_and_respawn_succeeds`, `storage_detach_referenced_by_boot_order_refuses_without_side_effects`, `ordinary_storage_detach_updates_sidecar_and_start_succeeds`, `storage_detach_refuses_boot_order_reference_before_version_advance`, `detach_acceptance_refuses_boot_order_reference_and_keeps_legacy_requests`, and `storage_detach_refuses_boot_order_reference_with_correlated_and_legacy_ids` |
| `resize_volume` | 16 | Local raw detached and offline-attached (VM desired+observed Stopped) growth-only qualification; non-local/qcow2 refused by default. ADR-053 O2a online carrier/stord/runtime/gate path is implemented only behind a default-false internal gate (unqualified, agent token unadvertised, exact durable owning-node capability report required via CP migration `0107_node_feature_capabilities.sql`, no UI/CLI); default online requests refuse `FEATURE_UNAVAILABLE` before journaling and legacy fallback is refused |
| `snapshot_volume` | E04 | Core volume snapshot path |
| `restore_volume` | 3 | Detached local raw qualification; unqualified classes/cases refused before side effects |
| `delete_volume_snapshot` | 17 | Local-carrier-family standalone delete qualification |
| `clone_volume` | E04 | Core volume clone path |
| `snapshot_vm` | E04 | Core VM snapshot path |
| `restore_snapshot` | 4 | Narrow stopped-VM artifact qualification; unqualified cases refused before side effects |
| `inject_nmi_vm` | 9 | Core-journaled `InjectNmiVm` (additive Core migration `0019_inject_nmi_operation.sql`); journal-only diagnostic with strict durable desired+observed `Running` refusal codes (`INJECT_NMI_VM_NOT_FOUND`/`INJECT_NMI_VM_STATE_UNOBSERVED`/`INJECT_NMI_VM_NOT_RUNNING`), no desired-state/version mutation, `GetOperationStatus` kind/subject mapping, and durable Core-authority marking/replay plus fail-closed dispatch authority guard; legacy handler retained with per-VM serialized NodeCache power-evidence gate and typed non-retryable refusals. Evidence: `core_managed_inject_nmi_vm_routes_to_core_and_waits_for_terminal_outcome`, `core_operation_status_observes_inject_nmi_vm_kind_and_subject`, `legacy_inject_nmi_vm_requires_strict_running_evidence` |
| `migrate_vm` | 5 | P7-4 Core-routed shared-storage memory migration (additive migrations `0015_migration_operations.sql` and `0016_migration_cleanup_pending.sql`): source/destination Core submit/wait-ack, preflight refusal metadata, destination advertised-address bind, durable receiver-URL replay and receiver-ready-gated ACK (failed journaled code on refusal/rollback or active `NeedsAttention`, `UNAVAILABLE` on timeout), fail-closed missing authority/unknown mode/authority mismatch; explicit legacy retained. P7-5 adds the CP core-managed orchestration/observation lane on additive Core migration `0018_migration_destination_staging.sql` and CP migration `0108_core_managed_migration_orchestration.sql` (both pinned in `tests/fixtures/immutable-migrations.sha256`): persisted lane/authority selection with fail-closed mismatch and no silent legacy fallback, synchronous read-only `ObserveVmCoreState` preflight, atomic `Accepted`/immutable-fence admission without a Pending window, replay/restart reuse of persisted fences/tickets, uniform-epoch destination handoff tickets and staging dispatch with canonical destination definition validation, durable receiver-ready/`GetOperationStatus` observation and URL validation, `mark_core_send_invoked` before source dispatch, guarded `Cutover -> Activating` transition and destination activation/promotion proof, atomic placement completion with generation CAS, and owner-scoped pre-send cleanup/tombstone or `core_cleanup_pending`/`NeedsAttention`; post-send/receiver-ready ambiguity parks `NeedsAttention` without cleanup, rollback, retry, or legacy source resume. Legacy rows keep the unchanged shared state machine. No KVM/lab/release qualification, HA/auto-failover/self-healing/E09 claim, legacy authority deletion, or row closure is claimed; #1050 remains OPEN/NO-GO (see row 5). Evidence: `core_migration_admission_is_atomic_and_idempotent_replay_skips_live_observation`, `core_migration_synchronous_refusals_journal_nothing_and_never_use_legacy_lane`, `lane_selection_requires_explicit_matching_authority_and_never_falls_back`, `persisted_core_row_validates_all_fences_and_canonical_definition`, `source_and_destination_observations_enforce_identity_and_status_fences`, `strict_core_migration_observation_accepts_exact_identity_and_refuses_mutations`, `core_executor_happy_path_dispatches_once_and_completes_placement`, `core_executor_restart_reuses_persisted_fences_markers_and_never_redispatches_source`, `core_executor_destination_failure_pre_cutover_releases_tickets_and_confirms_cleanup`, `core_executor_source_send_failure_and_unknown_park_needs_attention_without_cleanup`, `core_executor_placement_conflict_stale_generation_parks_without_overwriting_placement`, `migrate_vm_core_authority_without_persisted_row_fails_closed_no_legacy_dispatch`, and `explicit_legacy_authority_keeps_legacy_shared_admission_unchanged` |
| `cancel_migration` | 9 | P7-4 Core-routed journaled cancellation control (additive migrations `0015_migration_operations.sql` and `0016_migration_cleanup_pending.sql`): durable marker, idempotent replay, `not_tracked` for absent/terminal targets, bounded stop-confirmed `cancelled` only pre-send, `UNAVAILABLE` without false confirmation post-boundary or on timeout, never signals the legacy task registry and performs no hypervisor effect itself; missing authority fails closed `FEATURE_UNAVAILABLE`; explicit legacy retained. P7-5 adds CP Core-lane cancellation and reaper/forward recovery handling on CP migration `0108_core_managed_migration_orchestration.sql`: cancel is persisted `requested` only before the durable send/receiver-ready boundary and confirmed only from durable destination observation, while post-boundary cancel parks `needs_attention` without false confirmation or a legacy agent-cancel queue; restart recovery defers Core rows to the forward executor instead of legacy reconcile; the reaper branches on persisted lane, drives Core pre-send cleanup/cancel drains with owner-scoped ticket/staging proofs, parks malformed Core fences or post-send/Cutover/Activating stalls `NeedsAttention` with blocked legacy resume, never queues Core/unknown rows for legacy source resume, and never calls legacy `resume_vm` for Core rows; the orphan handoff-ticket sweep releases only terminal legacy operation ids and excludes Core/unknown rows. Legacy rows keep the unchanged reaper/resume behavior. No KVM/lab/release qualification, HA/auto-failover/self-healing/E09 claim, legacy authority deletion, or row closure is claimed; #1050 remains OPEN/NO-GO (see row 5). Evidence: `core_cancel_is_requested_pre_send_and_parks_post_boundary_without_legacy_queue`, `core_pre_send_reap_cleans_up_and_confirms_cancel_from_observation`, `core_pre_send_cleanup_failure_parks_needs_attention_without_cancel_confirmation`, `core_post_send_or_cutover_stall_parks_needs_attention_without_cleanup`, `core_lane_never_enters_pending_resumes_or_legacy_resume`, `unknown_lane_fails_closed_without_any_mutation_and_never_resumes`, `core_cancel_drain_confirms_pre_send_only_from_observation_and_scopes_tickets`, `core_cancel_drain_parks_send_or_receiver_race_needs_attention_without_cleanup`, `core_cancel_cleanup_failure_parks_blocked_and_retry_clears_from_fresh_proof`, `core_cancel_fence_failure_parks_needs_attention_without_cleanup`, `legacy_pre_send_reap_behavior_is_unchanged`, and `lane_aware_orphan_sweep_releases_legacy_only` |
| `attach_network` | 8 | B1 step 1 explicit Core-routed stopped-VM attach (exact `core-managed` only; explicit `legacy` returns typed `Unsupported("attach_network requires core-managed mode")`; additive migration `0017_network_attachment_operations.sql`; durable desired/observed stopped proof; runtime config+nwd port with new-port tracking and compensating rollback; rollback failures typed `NetworkAttachmentRollbackFailed`; running/unproven refused typed `Unsupported` by default; legacy `AddNet` retained). ADR-053 O2c adds a distinct online live path only behind a default-false internal gate: `AttachNetworkRequest.online` + additive Core online correlation/authority preserving stopped B1 bytes when absent/default; exact durable owning-node `online-nic-attach` capability report (CP migration `0107_node_feature_capabilities.sql`, no new Core/CP migration); strict explicit attachment/MAC/complete IPv4 addressing/access-mode and desired+observed `Running` validation; BFF strict online ingress; nwd transactional port/tap/DHCP then exact VMM `add_net`, observed device, atomic `vm-config.json` convergence, durable events, metadata convergence; proven pre-device rollback with typed `NetworkAttachmentRollbackFailed`; ambiguity preserving port/device for `InspectRequired`; post-device/config failure preserving live NIC/port for idempotent convergence; no duplicate `add_net` retry/stop/restart/legacy fallback; detach/replace remain stopped-only/refused live; token unadvertised, no UI/CLI/live-KVM/guest-network qualification |
| `detach_network` | 8 | B1 step 1 explicit Core-routed stopped-VM detach: exact `core-managed` only (legacy typed `Unsupported("detach_network requires core-managed mode")`), additive migration `0017_network_attachment_operations.sql`, idempotent already-detached convergence, reverse compensating rollback (rollback failures typed `NetworkAttachmentRollbackFailed` preserving original failure code/context plus rollback details); stopped-only, and ADR-053 O2c online/live detach is refused; legacy `RemoveDevice` retained |
| `replace_network_attachment` | 8 | B1 step 1 explicit Core-routed stopped-VM replace: exact `core-managed` only (legacy typed `Unsupported("replace_network_attachment requires core-managed mode")`), additive migration `0017_network_attachment_operations.sql`, single atomic Core definition update with create-new-port-before-detach-old and compensating rollback (rollback failures typed `NetworkAttachmentRollbackFailed` preserving original failure code/context plus rollback details, not an unconditional multi-component transaction); stopped-only, and ADR-053 O2c online/live replace is refused; no legacy replace carrier |
| `attach_iso_media` | 1213 | #1213 stopped-VM ISO media attach as a read-only raw disk (no ATAPI/CD-ROM/eject claim): exact `core-managed` only (legacy path fails closed `unimplemented`); additive Core migration `0020_iso_media_boot_order_operations.sql` and CP migration `0116_vm_iso_media_boot_order.sql`; node-local path under the configured media-root allowlist, approved admin-registered media, stopped-only, strict ISO9660 PVD (standard ECMA-119 one-byte `0x00` root file identifier) + coherent UDF VRS/AVDP validation, read-only `"Raw"` disk, no legacy `AddDisk` fallback. Persisted media state is revalidated under the VM lifecycle lock immediately before start/respawn create/boot; validation independently rejects duplicate/unsafe order ids, requires all `boot_order`/`base_disk_order` ids to reference emitted disks, allows expected `boot_order`/`base_disk_order` overlap while preserving strict boot_order sequence and relative order of non-promoted baseline disks; create captures the pre-promotion emitted disk order as the initial sidecar baseline so clearing `boot_order` restores it; ordinary storage mutations coordinate any existing sidecar (add/update/remove/rename remap, fail-closed stale/malformed/symlink, no sidecar creation for legacy VMs) and detaching boot-order-referenced storage is refused with `STORAGE_DETACH_REFERENCED_BY_BOOT_ORDER`; delete/untracked/orphan cleanup removes the sidecar; initial sidecar creation refuses stale/symlink/non-regular files and atomically writes/verifies; post-materialization sidecar write/readback uncertainty maps to `Ambiguous`/inspect-required with retained teardown handles. Persisted state defects map to typed `ISO_MEDIA_INVALID`; boot-order invalid refs map to `INVALID_REQUEST`; only exact precondition codes map to `BOOT_ORDER_DIRECT_KERNEL_UNSUPPORTED`, `ISO_MEDIA_DETACH_REFERENCED_BY_BOOT_ORDER`, or `STORAGE_DETACH_REFERENCED_BY_BOOT_ORDER`, and storage-id detach collision stays `CONFLICT`. UI/CLI and CP admission are gated behind default-false/unadvertised `iso-media-attach` capability tokens; no qualification/enablement claim. Evidence: `iso_media_and_boot_order_runtime_persist_next_boot_across_restart_without_legacy_calls`, `iso_media_signature_accepts_valid_iso_udf_hybrid_and_rejects_fakes`, `iso_media_signature_accepts_real_generated_iso9660_and_iso_udf_hybrid`, `media_boot_error_codes_map_only_to_matching_typed_failures`, `persisted_media_validation_accepts_boot_order_overlap_and_rejects_order_duplicates_or_unknown_refs`, `persisted_media_validation_rejects_swapped_paths_symlinked_parents_replaced_files_malformed_sidecars_and_mismatches`, `start_vm_accepts_persisted_non_empty_boot_order_after_update`, `respawn_accepts_persisted_non_empty_boot_order_after_update`, `respawn_accepts_persisted_initial_media_state_with_non_empty_boot_order`, `create_media_with_non_empty_boot_order_persists_and_starts`, `create_storage_and_media_boot_order_restores_original_baseline_when_cleared`, `respawn_revalidates_persisted_media_before_vm_create_for_all_tamper_cases`, `start_vm_revalidates_persisted_media_before_vm_boot`, `create_media_initial_sidecar_failure_returns_ambiguous_with_retained_side_effects`, `persist_initial_media_state_rejects_stale_symlink_non_regular_and_verifies_atomic_readback`, `ordinary_storage_disk_mutations_keep_existing_media_sidecar_in_sync`, `ordinary_storage_disk_mutations_do_not_create_sidecar_for_legacy_vm`, `ordinary_storage_disk_mutations_fail_closed_on_malformed_stale_or_symlink_sidecar`, `storage_detach_referenced_by_boot_order_is_refused_at_process_boundary`, `ordinary_storage_detach_keeps_media_sidecar_and_start_succeeds`, `ordinary_storage_detach_keeps_media_sidecar_and_respawn_succeeds`, `storage_detach_referenced_by_boot_order_refuses_without_side_effects`, `ordinary_storage_detach_updates_sidecar_and_start_succeeds`, `storage_detach_refuses_boot_order_reference_before_version_advance`, `detach_acceptance_refuses_boot_order_reference_and_keeps_legacy_requests`, `storage_detach_refuses_boot_order_reference_with_correlated_and_legacy_ids`, `delete_vm_removes_runtime_artifacts`, `delete_untracked_vm_removes_media_state_sidecar`, `delete_after_force_stop_is_idempotent`, and `delete_after_force_stop_preserves_suspicious_orphan_artifacts` |
| `detach_iso_media` | 1213 | #1213 stopped-VM ISO media detach: exact `core-managed` only, additive Core migration `0020_iso_media_boot_order_operations.sql`; detaching never deletes the operator-owned host media file, refuses detach while a boot-order reference remains, rejects a fresh detach of a non-existent attachment typed-invalid before journaling/version advancement while preserving exact idempotency replay across Core/CP/BFF, and never falls back to legacy `RemoveDevice`; default-false/unadvertised `iso-media-attach` capability gate. Evidence: `iso_media_and_boot_order_runtime_persist_next_boot_across_restart_without_legacy_calls`, `iso_media_detach_refuses_boot_order_reference_and_preserves_other_media`, and `media_boot_error_codes_map_only_to_matching_typed_failures` |
| `update_boot_order` | 1213 | #1213 stopped-VM firmware boot-order hint update: exact `core-managed` only, additive Core migration `0020_iso_media_boot_order_operations.sql` and CP migration `0116_vm_iso_media_boot_order.sql`; ordered unique references limited to existing storage/media attachments (no network/PXE), using the explicit online storage `attachment_id` from durable attach correlation (legacy/offline attachments use `volume_id`; malformed/dangling correlation fails closed), non-empty boot order refused for direct-kernel boot, firmware-dependent next-boot hint only; clearing the order restores the create-time pre-promotion baseline and ordinary storage mutations keep existing sidecars consistent or refuse boot-referenced detach; default-false/unadvertised `boot-order-ordering` capability gate. Evidence: `boot_order_runtime_refuses_non_empty_direct_kernel_but_allows_clear`, `iso_media_and_boot_order_runtime_persist_next_boot_across_restart_without_legacy_calls`, `persisted_media_validation_accepts_boot_order_overlap_and_rejects_order_duplicates_or_unknown_refs`, `start_vm_accepts_persisted_non_empty_boot_order_after_update`, `respawn_accepts_persisted_non_empty_boot_order_after_update`, `respawn_accepts_persisted_initial_media_state_with_non_empty_boot_order`, `create_media_with_non_empty_boot_order_persists_and_starts`, `create_storage_and_media_boot_order_restores_original_baseline_when_cleared`, `ordinary_storage_disk_mutations_keep_existing_media_sidecar_in_sync`, `storage_detach_referenced_by_boot_order_refuses_without_side_effects`, `storage_detach_refuses_boot_order_reference_before_version_advance`, `detach_acceptance_refuses_boot_order_reference_and_keeps_legacy_requests`, `storage_detach_refuses_boot_order_reference_with_correlated_and_legacy_ids`, `media_boot_error_codes_map_only_to_matching_typed_failures`, `iso_media_boot_order_and_collision_use_explicit_online_storage_attachment_id`, and `boot_order_and_media_collision_use_explicit_online_storage_attachment_id` |

#### Explicit contract surfaces (10)

| Surface | Owner row | Class | Contract / evidence |
|---|---|---|---|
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
- **VM network attachment is externally reachable through BFF/UI (B1 step 1).**
  `POST /v1/vms/nics/attach|detach|replace` dispatch through CP explicit
  network operations for stopped VMs on core-managed nodes; the Hardware →
  Network UI uses the same routes. The legacy network lifecycle handlers
  (`start_network`/`stop_network`/`restart_network`) remain fail-closed at the
  agent in core-managed, and running-VM NIC hot-plug remains deferred.
- **E08 storage carrier is shared, not fail-closed.** `storage.nfs.enabled`
  is fenced on the legacy authority path, so the CP-journaled offline migration
  can only run on `core-managed` nodes. The six E08 agent RPCs therefore stay
  reachable in `core-managed` as shared storage-carrier contracts (the CP owns
  the operation/journal/lease; the agent relays stord and keeps legacy bodies
  retained). This does not close rows 8/9, remove a legacy handler, or claim a
  Core-native offline byte-copy operation; #1050 remains **NO-GO**.
- **CP admission-without-dispatch gap (P3-L1), narrowed for B1.** `add_disk`,
  `resize_disk`, and `send_gratuitous_arp` still fail closed in CP admission
  before journaling on exact `core-managed` request nodes or durable effective
  claim-target nodes resolved by the full claim `COALESCE` chain
  (`vm_desired_state.target_node_id`, then `volumes.node_id`, then
  `networks.node_id`); no BFF/UI/CLI caller was found, and the typed
  `Unsupported` maps to gRPC `UNIMPLEMENTED`/BFF 501. `add_net` and
  `remove_device` now follow the same stopped-only gate instead of blanket
  refusal: on core-managed nodes a durably stopped VM routes through the
  explicit Core `AttachNetwork`/`DetachNetwork` operations, while running,
  unreachable, or missing-state fails closed with the exact `Unsupported`
  message `stop the VM or wait for live NIC hot-plug` before journaling by
  default (the later ADR-053 O2c online path exists only behind its
  default-false internal gate and never routes through `AddNet`/`RemoveDevice`).
  Legacy and absent/NULL/other authority modes keep the historical
  accept/journal behavior, and the orchestrator still has no dispatch arm for
  `AddNet`/`RemoveDevice` themselves (core-managed stopped traffic dispatches
  the explicit network operation instead).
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
  attached; no silent legacy/pause-first downgrade occurs. The P7-5 CP
  core-managed orchestration/observation/reaper lane is implemented on the
  persisted Core lane (Core migration `0018_migration_destination_staging.sql`
  and CP migration `0108_core_managed_migration_orchestration.sql`, pinned in
  `tests/fixtures/immutable-migrations.sha256`): lane/authority-selected
  fail-closed admission, read-only `ObserveVmCoreState` preflight, atomic
  accepted/fence persistence, uniform-epoch destination tickets/staging
  dispatch, durable observation/receiver-ready/cutover/activation proof,
  guarded placement CAS, owner-scoped pre-send cleanup/tombstone, forward
  recovery with atomic requeue freshness and observation-wait liveness,
  lane-aware cancel/reaper handling, and lane-isolated orphan ticket
  sweep. Legacy rows keep the unchanged shared state machine, and legacy
  `resume_vm` is never called for Core rows. Row 5 remains open with no
  KVM/lab/release qualification, HA/auto-failover/self-healing/E09 claim,
  legacy authority deletion, or #1050 GO claim, and `migration.live` is fenced
  off for legacy config.
- **Legacy-only callers are best-effort/internal.** `apply_volume_desired_state`
  and `send_gratuitous_arp` are called by best-effort legacy post-migration
  cleanup; `update_overlay` is CP internal fan-out; `power_button_vm` and
  `coredump_vm` have orchestrator arms. No production CP→agent dispatcher was
  found for `apply_node_desired_state` or `apply_network_desired_state`.
- **No transfer or closure claim.** All evidence above is code/test support
  only; it is not KVM/lab/release qualification. Rows 5, 8, and 9 remain
  **Open** and issue #1050 remains **NO-GO**.

Not changed (intentionally, because removal is not yet safe):

- no legacy code path, reconciler arm, adapter, copy-replay lane, proto/schema
  field, or `AgentAuthorityMode` variant was deleted;
- no legacy-authority schema migration was added or modified; the only schema
  additions are the additive Core operation-kind/migration migrations
  (`0007_snapshot_clone_operations.sql` through
  `0018_migration_destination_staging.sql`) and CP migration
  `0108_core_managed_migration_orchestration.sql`, all pinned in
  `tests/fixtures/immutable-migrations.sha256`;
- no qualification or removal claim is made; the target stays `2027-06-30`
  and the gate remains **NO-GO** until the rows above close.
