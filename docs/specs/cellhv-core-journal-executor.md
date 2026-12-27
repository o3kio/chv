# CellHV Core Journal Executor

**Status:** Composed in production (Core M1). Real KVM evidence is T3; exercised on Linux without KVM or with fake adapters in tests.  
**Scope:** Runtime-neutral execution boundary after durable operation acceptance

`cellhv-core-executor` consumes the executor-only `ExecutionHandle` and composes `CoreVmRuntime`.

## Invariants

- Only `ClaimResult::Acquired` authorizes one external effect.
- `ClaimResult::Replay` never calls the runtime or finishes the operation. It
  is counted and never quarantines the VM: replay is the idempotent-success
  path for a re-sent claim, and restart-marker semantics keep marked `running`
  operations out of the queue, so a replay observed here is defensive.
- Restart schedules only `Ready` operations. `InspectRequired` is surfaced to
  recovery and cannot enter the execution queue.
- Operation IDs are deduplicated for the executor lifetime.
- The only ingress is a stable-order durable journal scan; callers cannot
  submit accepted operations or choose dispatch order.
- `queue_capacity` is the exact total admitted backlog, including running and
  pending work, enforced by admission permits.
- At most the configured number of effects execute concurrently.
- Effects for one VM never overlap; work for other VMs may proceed concurrently.
- Runtime failures are a closed public-safe code enum. Runtime result values
  must be JSON objects no larger than 64 KiB canonical form, depth 16, and
  4096 nodes; invalid results remain `Running` and quarantine the VM.
- Claim, finish, replay, and result-validation ambiguity quarantines the VM and
  prevents every later same-VM effect. Reports contain stable codes only and
  never authority errors, paths, tokens, or panic payloads.
- A runtime task panic closes ingress, discards pending work, aborts remaining
  tasks, and reports failure without launching another effect. The composition
  treats panic or task abandonment as fatal: the agent process exits non-zero
  so the supervisor restarts it, because the authority would otherwise keep
  acknowledging operations that are never executed.
- Graceful shutdown closes ingress, drains acquired work through fenced terminal
  persistence, and joins the scheduler. The authority actor must be shut down
  only after executor shutdown returns.
- Cancellation after claim leaves the operation `Running`; it becomes
  `InspectRequired` only via the durable abandonment marker or the next
  startup classification. It never authorizes an automatic retry.

## Pending

- ~~production composition in `chv-agent`~~ — done in M2.2a (core-managed
  mode) and the core-native mode;
- an ownership inspector and explicit attempt-supersede transition;
- T3 real-KVM qualification.

None of those pending items may be inferred from the side-effect-free executor
tests.

## Effector contract (M2.2a)

`CloudHypervisorCoreRuntime` (`crates/chv-agent-runtime-ch`) is the Core
executor's single full-side-effect effector: for an acquired `CreateVm` it is
responsible for the entire VM bring-up that the legacy reconcile path
(`prepare_vm_resources`) used to do — stord volume open/attach, nwd
topology/NIC setup, the VM runtime directory, and the Cloud Hypervisor
create. Start/reboot consult the durable lease fence before booting/rebooting,
stop/delete go straight to the adapter, `PauseVm` pauses through the adapter,
and `ResumeVm` consults the durable fence, admits only the matching
operation-scoped resume authorization, calls adapter resume, and clears only
that authorization while retaining the fence. `UpdateVm` covers compute,
optional operator metadata (`display_name`, `description`, `labels`), and the
non-live coherent hugepage policy pair. Core acceptance derives the
authoritative effect from the stored definition and journals
`MetadataOnly`/`ComputeChanged`/`HugepagePolicyChanged` in an operation-scoped
`events` row outside `operation.request` (legacy rows without classification
fall back to the compute path; malformed/inconsistent rows fail closed).
Every compute-unchanged update — metadata changed or a complete no-op — is
`MetadataOnly`; a change limited to
`memory_hugepages`/`memory_hugepage_size_bytes` is `HugepagePolicyChanged`;
only an actual compute change is `ComputeChanged`. Compute-unchanged metadata
updates converge without calling `update_vm_compute`, reading `vm.info`,
writing/removing `vm-config.json`, or tearing down a VMM.
`HugepagePolicyChanged` is accepted only for a non-live VM in
`Created`/`Stopped`/`Failed` with no live VMM and no in-flight
lifecycle/migration/restore/snapshot operation; live/`Paused`/`Unknown`/
transient states refuse `HUGE_PAGE_UPDATE_REQUIRES_STOPPED` before adapter
dispatch, while the adapter revalidates under the per-VM lifecycle lock and
atomically rewrites/reads back the persisted config without starting a VMM.
Before any VMM materialization (`CreateVm`, start/resume/reboot, restore, and
migration destination standby), the runtime enters its node-local serialized
materialization critical section, takes a fresh host hugepage probe, and
revalidates durable reservation and free-page admission in Core `BEGIN
IMMEDIATE`; refusal is typed `HUGE_PAGE_CAPACITY_EXHAUSTED` before the VMM
materialization call. The free-page requirement is based on actual live-VMM
probe/ownership evidence rather than durable `observed_power_state` alone, so
stale `Running`/`Paused` rows with dead or missing VMMs still require fresh
free pages for start respawn, fresh restore, and dead restore retries; only a
runtime-proven live VMM may reuse its reservation for start/reboot/resume.
`CreateVm`, migration destination standby, fresh restore, and dead restore
retries always require fresh free pages. Other tuning changes remain refused
before journaling.
Stopped/non-running
compute updates atomically persist verified next-boot compute config; running
VMs already at target converge without a VMM side effect; running VMs needing
a live compute change fail typed `Unsupported` before any config write or VMM
call, with no implicit restart. Post-side-effect
uncertainty (`OutcomeUnknown`/`Timeout`) maps to `RuntimeFailure::Ambiguous`,
which leaves the operation non-terminal for inspection/quarantine instead of
terminal `Failed` or automatic retry. Attach/detach are supported (M3): the
runtime opens under the lease, hot-plugs/removes the device, and persists the
disk for the next respawn. Row 4 `RestoreSnapshot` is a journal-only VM-subject
restore for a stopped VM: before any marker write or hypervisor effect it
re-validates the command/journal binding, safe VM id, confined snapshot
artifact under `{runtime_dir}/vms/{vm_id}/snapshots` (pinned no-follow
resolution, strict bounded `config.json`/`state.json` and regular
`memory-ranges`, no symlink ancestors/leaf), and a strict Cloud Hypervisor v53
allowlisted config cross-check against the persisted `vm-config.json`. It then
uses durable `restore-marker.json` phases (`restore_intent`, `restored_paused`,
`resuming`): fresh VMM restore validates persisted config/existing marker,
stages a private 0700/0400 artifact copy, spawns `--no-shutdown --api-socket`
with no `/vm.create`, proves no live VMM before stale-socket cleanup, issues
`PUT /api/v1/vm.restore` with `resume: false` against the staged copy, requires
exact `Paused` (not `Created`), acquires the console, records the
`restored_paused` marker before registration, and registers ownership; failure
or cancellation tears down the child/socket/pid/staging and rolls the marker
back, leaving `restore_intent` retryable. Retries re-restore dead
`restore_intent` after revalidation, accept live paused `restored_paused`
idempotently, revalidate and re-run the fresh restore for a dead/absent
`restored_paused`, and conflict on mismatch/wrong state/`resuming`; live
recovery revalidates the marker snapshot path/config before
resume/convergence. This is structural/config validation only, not snapshot-integrity,
memory, device, or firmware compatibility qualification, and it claims no
KVM/lab/release qualification.

- **Request envelope.** The journaled `operation.request` is the canonical
  envelope `{"command": {...}, "expected_vm_version": N}`. The effector
  de-envelopes it into the internally-tagged `MutationCommand`; it never
  deserializes the envelope directly into `VmDefinition` (which denies unknown
  fields).
- **Neutral controller.** The effector performs all stord/nwd side effects
  through `chv_hypervisor_api::HostResourceController` — runtime-ch depends on
  the low shared crate only. The production implementation
  (`chv_agent_core::resources::AgentResourceController`) connects a fresh
  stord/nwd client per call; a deterministic public mock lives in
  `chv-agent-runtime-ch` for cross-crate tests. A down stord/nwd surfaces as
  `RuntimeUnavailable` at execute time (create/delete), never at construction.
- **Unified socket convention.** The VM API socket is always
  `{runtime_dir}/vms/{vm_id}/vm.sock` (mode 0o775, tolerant `chv-stord` group
  chown) — the same convention legacy reconcile uses.
- **In-memory handle residual (documented).** Successful creates keep the
  stord/nwd handle map in the effector's memory only. M2.2a adds no durable
  handle persistence: after an agent restart a delete can no longer drain the
  map, logs the residual, and still returns success (the delete already
  happened; a leaked handle is not an infinite-retry failure). M2.2b adds the
  NodeCache projection after Core execution.
- **Delete drains REGARDLESS of the hypervisor delete result.** A failed
  hypervisor delete still triggers a best-effort detach+close of every tracked
  volume and detach of every tracked NIC, so a failed delete cannot strand open
  handles; the tracked entry is preserved so a later successful delete retry
  finishes the drain. This is in-process best-effort cleanup only — it is not
  crash-safe and does not persist the handle map.
- **Crash/restart remediation drill (manual, documented).** After a daemon
  crash leaves volumes open on chv-stord, a running→InspectRequired operation
  is never auto-cleaned. An operator enumerates leaked sessions and closes each
  leaky session via the chv-stord gRPC RPCs `ListVolumeSessions`/`CloseVolume`
  (invoked through the storage/service client surface — e.g. a helper script or
  control-plane admin tooling on the chv-stord socket, not a shell CLI; stord
  open is idempotent on `(volume, locator)`); NICs are detached via the nwd
  equivalent. This is the documented manual path until M2.2b/M3 persists
  handles.
- **Response-lost-after-commit window.** If chv-stord commits an open
  server-side but the RPC response is dropped (e.g. `RuntimeUnavailable`), the
  runtime never learns the handle and unwinds nothing for it — only the manual
  drill above covers that residual.
- **Path-safety boundary.** `vm_id`, `storage_ref`, and `network_ref` reject
  path separators (`/`, `\`), NUL, and the `.`/`..` dot components, both at the
  Core definition-validate authority gate
  (`VmDefinition`/`StorageAttachmentRef`/`NetworkAttachmentRef::validate` in
  cellhv-core-types — the submit path journals nothing unsafe) and again at the
  runtime boundary (`is_safe_resource_id`), so even a pre-journaled row with an
  unsafe id cannot become an fs-mutation primitive. The VM runtime dir is also
  canonicalized and required to be a strict descendant of
  `{runtime_dir}/vms`.
- **Network topology is not torn down on failure.** `ensure_network_topology`
  (bridge/rules) is NOT undone on create failure or in delete cleanup — it has
  shared per-network "ensure" semantics (matching legacy reconcile); only the
  per-VM NIC attach is detached.
- **Request-modeling residuals.** The Core create request does not yet carry
  disk size/seed options, cloud-init userdata, hypervisor overrides, or
  per-NIC addressing — the effector passes empty open options, `None`
  userdata/overrides, and the shared `DEFAULT_NIC_CIDR` with an empty gateway,
  rather than inventing values. Legacy reconcile's cache-coupled
  prepare/cleanup remains active as **legacy mode's provider-mutation surface**
  (kept fully functional under M2.3 — not deleted; core-managed is structurally
  observe-only, so these bodies cannot run there).

## NodeCache projection (M2.2b)

In core-managed mode, NodeCache (the legacy compatibility store consumed by
`agent_server` list/get handlers, `VmSpec`, and cache helpers) is a **projection
derived from Core execution** — never an independent authority.

- **Only after a terminal Succeeded outcome.** `ProjectingCoreRuntime`
  (`chv-agent-core/src/projection.rs`) wraps the single effector and implements
  `CoreVmRuntime`. It forwards `execute` unchanged, and on exactly the
  executor's Succeeded path (`Ok(None)`) projects the outcome into NodeCache:
  `CreateVm` writes the legacy VmSpec fragment + generation + VM attachments;
  `DeleteVm` removes the VM axis state; `StartVm`/`RebootVm` set desired state
  `Running`; `StopVm` sets `Stopped`; `PauseVm`/`ResumeVm` set desired state
  `Paused`/`Running`; `AttachVolume`/`DetachVolume` project the
  disk/attachment axis changes (E07); `CreateVolume` records the observed
  volume generation and removes any cached handle without projecting onto the
  VM axis; `RestoreVolume` records the observed volume generation and never
  projects onto the VM axis; `ResizeVolume` records the observed volume
  generation while preserving any cached handle/fragment and never projects
  onto the VM axis;
  `RestoreSnapshot` is a journal-only VM no-op (it saves no cache fragment,
  handle, or generation);
  `UpdateVm` projects compute, operator metadata, and the coherent hugepage
  policy pair into the existing VmSpec fragment and generation while
  preserving per-disk attachment generations and never regressing the observed
  generation; network attach/detach remain
  no-ops because the executor fails them closed as `Unsupported`. Projection is **best-effort**:
  any request-parse, projection, or cache-save failure warns and skips; it never
  changes the `Result` the executor sees. The cache is persisted only when a
  projection actually mutated it (a no-op arm or a skipped projection leaves no
  trace and no extra snapshot write).
- **Rebuild-on-startup crash model.** At startup (core-managed only) the VM axis
  of NodeCache is rebuilt from the Core store's authoritative VM list
  (`NodeCache::rebuild_from_core`), then persisted — **inside `start_core_managed`
  and strictly BEFORE `CoreRuntimeOwner::start` spawns the executor poller**, so a
  crash-recovery operation can never race (and be clobbered by) the rebuild. A
  crash that loses the projection (or its save) is repaired by the next startup
  rebuild; a stale compatibility cache cannot act as a second authority because
  the legacy Reconciler's provider mutation is impossible in this mode
  (observe-only construction, below).
- **Single-writer precondition (structural, M2.3).** The Reconciler's provider
  mutation is impossible in core-managed: the mutation-only state (the VM
  `runtime_dir`) lives in `Reconciler::mutation: Option<LegacyMutation>`, set by
  the explicit `Reconciler::new_legacy` (legacy mode only) and left `None` by
  `Reconciler::new_observe_only` (core-managed). There is **no setter** — legacy
  vs observe-only is fixed at construction — and the observe-only Reconciler's
  `reconcile_networks/volumes/vms` methods fail closed at their first
  statement. The core-managed composition (`cmd/chv-agent::main`) selects
  `new_observe_only` via an exhaustive `AgentAuthorityMode` match, so a future
  mode variant is a compile error rather than a silent fallback to mutation.
  *(Historical note: the enumeration below is dated 2026-10-08 and predates
  later Core routing. As of 2026-12-18, `AttachVolume`/`DetachVolume`,
  `pause_vm`/`resume_vm` (row 9), `snapshot_volume`/`clone_volume`/`snapshot_vm`,
  standalone `delete_volume`
  (#1080), standalone data-volume snapshot delete `delete_volume_snapshot`
  (#1103, local carrier family only; non-local classes refused), local-qualified
  standalone `create_volume` (row 1), detached local raw `restore_volume`
  (row 3; non-local classes, qcow2/unknown images, attached volumes, and
  live/ambiguous leases refused), local raw growth-only `resize_volume`
  (row 16; B3 step 1 allows detached or offline-attached volumes whose VM is
  proven `Stopped` in desired and observed state with explicit matching
  `attached_vm_id`; non-local classes, qcow2/unknown images, and online/
  non-stopped attached volumes refused), `restore_snapshot` (row 4 narrow stopped-VM artifact
  qualification; on `main` after the rc.23 cut, not in rc.22/rc.23), and
  `UpdateVm` (compute and/or operator metadata) via `resize_vm` and
  `apply_vm_desired_state` generation ≥ 2 are also core-routed; the current
  parity-gap inventory is
  [`legacy-authority-retirement.md`](ops/legacy-authority-retirement.md).)*
  As of 2026-12-18, **16 Core-gated legacy-only mutation handlers** still fail
  closed in core-managed mode with `unimplemented`:
  the three remaining `apply_*_desired_state` handlers
  (`apply_node_desired_state`, `apply_volume_desired_state`,
  `apply_network_desired_state` — direct second writers incl.
  `observed_generation`; `apply_vm_desired_state` is now core-routed),
  `power_button_vm` / `add_disk` / `remove_device` / `add_net` /
  `resize_disk` / `coredump_vm` / `migrate_vm` (CH live-VM),
  `start_network` / `stop_network` / `restart_network` / `update_overlay` /
  `send_gratuitous_arp` (nwd), and `cancel_migration`. The Core-routed handlers
  are `create_vm`, `start_vm`, `stop_vm`, `reboot_vm`, `delete_vm`,
  `resize_vm`, `apply_vm_desired_state` (generation 1 creates and generation ≥ 2
  `UpdateVm` for compute and/or operator metadata), `attach_volume`, `detach_volume`, `create_volume`
  (backend class `local` only; non-local classes remain refused pre-journal),
  `delete_volume`, `resize_volume`, `restore_volume`, `delete_volume_snapshot`,
  `snapshot_volume`, `clone_volume`, `snapshot_vm`, `restore_snapshot`,
  `pause_vm`, and `resume_vm`. `remove_node` is also gRPC `unimplemented` in
  every authority mode because node removal is a control-plane lifecycle
  action, not a Core-gated legacy effector. `apply_network_policy` remains the
  explicit accepted carve-out (see the 2026-10-08 note below). Read-only/
  handshake handlers (`acknowledge_desired_state_version`, `ping_vmm`) remain;
  operator node-state transitions (`pause/resume_node_scheduling`,
  `drain_node`, `enter/exit_maintenance`) remain available because they manage
  node-level operational state, not VM/volume/network lifecycle — they do not
  drive any provider side effect.
  *(Historical baseline note, 2026-10-08: the earlier M2.2b enforcement gated 28
  legacy effector/desired-state mutators, including the four `apply_*`
  handlers and handlers that have since become Core-routed;
  snapshot/restore, migration, live device hot-plug, and storage
  snapshot/clone were NOT available in core-managed until Core modeled them;
  an unimplemented call fails loudly (`unimplemented`) instead of running
  behind the single authority. Dated notes below record each routing change.)*
  *(Dated note, 2026-10-08 — #355 PR 1, the one exception to the enumeration
  above: the network firewall-policy carrier `apply_network_policy` is a live
  nwd-side-effect handler that is deliberately ACCEPTED in core-managed mode,
  per the ruled design [`docs/design/issue-355-network-policy-dispatch.md`](../design/issue-355-network-policy-dispatch.md)
  §3 DP3 — policy application already runs behind the Core authority at VM
  attach (the core executor's `set_firewall_policy` call), the Core store
  models no network state to journal into, and the CP `operations` row is the
  journal; the handler writes no cache and does no unprompted topology ensure,
  which are the two behaviors this gate exists to refuse. Pinned by the
  agent-side test `apply_network_policy_accepted_in_core_managed_mode`.)*
  *(Dated note, 2026-12-16 — #1080: standalone `delete_volume` is core-routed
  in core-managed mode as a volume-subject Core operation (`delete_volume`,
  additive migration 0008) with provenance/path/attachment/lease fail-closed
  checks; standalone create remained refused at that baseline (later
  superseded for backend class `local` by the 2026-12-18 Row 1 note below).
  See
  [`docs/design/issue-522-volume-delete-api.md`](../design/issue-522-volume-delete-api.md)
  §5.1.1.)*
  *(Dated note, 2026-12-18 — Row 7: `resize_vm` and `apply_vm_desired_state`
  generations ≥ 2 are core-routed as `UpdateVm`. Stopped/non-running updates
  persist next-boot config; metadata-only updates skip all adapter/VMM/config
  paths and do not require a stopped VM; running VMs already at target
  converge; running live compute changes are refused typed before side effects
  and live resize is not advertised. The older 28-mutator enumeration above is
  kept as historical context; those two surfaces are no longer in the current
  fail-closed set.)*
  *(Dated note, 2026-12-18 — Row 1 local-only qualification: standalone
  `create_volume` is core-routed in core-managed mode as a volume-subject Core
  operation (`CreateVolume`, additive migration `0010_create_volume_operation`)
  for backend class `local` raw `data` volumes with no NFS export linkage. The
  adapter/runtime reject non-local classes, qcow2, NFS fields, unsafe
  IDs/owner, non-`data` kind, and zero/oversized sizes before journaling or
  side effects. Execution calls the provision-only stord RPC through
  `HostResourceController::provision_volume` with the operation ID; stord
  serializes on the per-volume mutation gate and keeps durable
  `Started`/`Pending`/`Committed` claims with parameter binding and
  absence/exact-size probes, returning without an open session or lease. The
  projection records the observed volume generation and clears any cached
  handle, never the VM axis. **Non-local classes remain unsupported on
  core-managed nodes and legacy-only** — this is not all-class retirement. See
  [`legacy-authority-retirement.md`](ops/legacy-authority-retirement.md) row
  1 and [`issue-513-volume-create-api.md`](../design/issue-513-volume-create-api.md)
  addendum.)*
  *(Dated note, 2026-12-18 — Row 16 local detached raw growth-only
  qualification: standalone `resize_volume` is core-routed in core-managed
  mode as a volume-subject Core operation (`ResizeVolume`, additive migration
  `0011_resize_volume_operation`) **only** for detached local raw `data`
  standalone volumes with no NFS export linkage, safe IDs/owner, positive
  bounded growth-only sizes, and a positive caller `expected_generation`.
  Non-local classes (`lvm`, `ceph`, `iscsi`, `nfs`), qcow2/unknown images, and
  attached volumes remain refused on core-managed nodes and legacy-only; this
  is not all-class/all-case retirement. The BFF/CP resolve missing/NULL
  authority fail-open as `legacy` (pre-#378 compatibility), recognize explicit
  `legacy`/`core-managed`, and refuse explicit unknown/`core-native` authority
  or a replay after a mode change before journaling; provenance is derived only
  from durable rows (CP migration `0102_volume_resize_operation_identity.sql` adds
  the owner-guarded `resize_operation_id` marker), persist and revalidate
  `expected_generation`, and refuse stale/other-operation acks before any
  marker/capacity change. The adapter validates and translates before
  journaling; the runtime re-checks subject/provenance/class/size/growth/
  generation oracles/durable attachment and calls
  `HostResourceController::resize_volume` without creating a session or VM
  projection. Stord reuses durable `volume_mutation_claims` kind `resize` with
  a per-volume gate and an operation-keyed parameter digest (volume + backend
  class + locator + expected old size + new size + canonical options), rejects
  open/ambiguous
  sessions, canonicalizes the local `{volume_id}.img` no-follow locator,
  probes exact old size on first attempt, grows only to exactly the requested
  size with file+parent sync/durability, commits pending recovery only on an
  exact new-size artifact with no `.part` sibling (else fails closed), and
  aborts the pending claim on reported backend failure. No standalone Core
  volume table is introduced. Status:
  **Open — local detached raw growth-only qualification**; see
  [`legacy-authority-retirement.md`](ops/legacy-authority-retirement.md) row
  16 and [`row-16-volume-resize.md`](../design/row-16-volume-resize.md).)*
  *(Dated note, 2026-12-23 — Row 16 B3 step 1 offline attached local raw
  growth-only qualification: Core-managed `resize_volume` now also accepts a
  local raw `data` volume attached to a VM proven `Stopped` in durable desired
  and observed state with explicit matching `attached_vm_id`. The additive
  optional `attached_vm_id` is validated by the Core store and CP/BFF against
  durable attachment evidence (typed `RESIZE_*` refusals for missing/
  mismatched/required/ambiguous/unobserved/non-stopped VMs), included in
  `OperationSubject::Vm` lock subjects for attached resize to serialize against
  `StartVm`, and forwarded through orchestrator/runtime/stord and digest only
  when non-empty (detached fingerprints/digests unchanged). The runtime adds a
  distinct `VolumeInUseOracle::resize_attachment` oracle exposing ownership and
  power-state evidence while delete/snapshot `any_attachment` remains
  fail-closed; active/resident handles and sessions still refuse, and no
  hot-plug or `vm.resize-disk` occurs. Stord remains session-free with durable
  claims. Status remains **Open — local raw detached and offline-attached
  growth-only qualification**; non-local classes and online attached resize
  remain legacy-only, and the merged C1b stopped/offline-only
  `chvctl vm disk resize` CLI exists for the B3 path but sends no online intent
  and exposes no online capability. See
  [`row-16-volume-resize.md`](../design/row-16-volume-resize.md).)*
  *(Dated note, 2026-12-23 — ADR-053 design-only online disk/NIC extension:
  [`ADR-053`](adr/053-online-volume-and-network-attachment.md) defines the
  proposed contract for online attached volume resize (storage growth under
  matching active-session stord claim then `adapter.resize_disk` with exact
  attachment/disk id), online disk attach via existing `AttachVolume`
  (explicit online classification, no stopped staging, proven-not-applied
  unwind only, ambiguity preserves session), and live NIC attach via a
  distinct Core/runtime path (nwd transactional port then `add_net`, config
  convergence, partial/ambiguous handling). Additive proto fields
  (`online`/`attachment_id`) and default-off/unadvertised compatibility tokens
  (`online-volume-resize`, `online-volume-attach`, `online-nic-attach`) are
  specified. At the time of that design note nothing was implemented: Core
  still refused online attached resize, `AttachNetwork` remained stopped-only,
  executor/projection capability claims were unchanged, and rows 8/16 remain
  Open. See ADR-053 Phases O1–O4.)*
  *(Dated note, 2026-12-23 — ADR-053 O2a online volume-resize default-off
  implementation: the additive online `ResizeVolume` carrier (online intent,
  `attached_vm_id`, exact `attachment_id`; omitted/default fields preserve
  offline canonical bytes/fingerprints), volume+VM lock subjects, durable
  attachment-ownership/strict-running validation, durable operation-scoped
  step evidence in the existing Core `events` table (no new Core migration;
  additive CP migration `0107_node_feature_capabilities.sql` persists durable
  node capability reports), and
  runtime storage-then-device execution (`adapter.resize_disk` only after
  durable stord growth and authority recheck, no VM stop/restart/pause/
  recreate, no legacy fallback) are implemented only behind a default-false
  internal CP/BFF gate. Proven-not-applied device failure surfaces typed
  partial storage-grown/device-pending with same-operation rearm retrying only
  the device step; ambiguous/lost replies retain the claim/outcome-unknown for
  inspection without rollback/blind resend; restart classifies in-flight
  online resize for inspection; success-ack loss replays via
  `GetOperationStatus`/replay without second growth; success reports capacity
  exposed, not guest-grown. The agent does not advertise the compatibility
  token; CP/BFF admission requires the owning node's exact durable capability
  report (empty/stale/malformed fails closed), no online UI/CLI control exists, online
  disk attach/live NIC attach were design-only at that O2a point (later O2b/O2c
  default-off implementation notes below), and no nested-KVM
  qualification is claimed. Default online resize remains refused; rows 8/16
  remain Open. See
  *(Dated note, 2026-12-24 — ADR-053 O2b online disk-attach default-off
  implementation: the existing `AttachVolume` carrier is extended additively
  with explicit `online` intent and exact safe `attachment_id` (omitted/default
  fields preserve stopped/offline canonical bytes/digests), plus additive stord
  `OpenVolumeRequest.attachment_id`. Core validates strict desired+observed
  `Running`, local raw `data`/no NFS/copy/lease conflict, clean detached
  ownership, safe `attachment_id != volume_id`, malformed/partial online fields
  fail closed, and binds online classification into the canonical request/digest
  and desired attachment separate from observed device/session truth; durable
  step evidence reuses existing Core `events` with no new Core/CP migration. CP/BFF
  ingress adds a default-false internal gate and requires exact `core-managed`
  authority plus the owning node's exact durable `online-volume-attach`
  capability report (reusing CP migration `0107_node_feature_capabilities.sql`;
  absent/empty/stale/malformed reports, legacy/NULL/unknown/`core-native`
  authority, unqualified state/class/ownership, duplicate/conflicting
  attachment, or malformed/partial/unknown fields fail closed
  `FEATURE_UNAVAILABLE`/typed validation before journaling; dispatch rechecks
  withdrawal and never advertises the token). Legacy/non-Core attach refuses
  online intent and attachment_id-without-online as typed in-band refusals
  before stord/lease fallback. Runtime proves strict Running under durable
  authority/lock, opens/attaches stord with the exact attachment identity
  (protocol attachment handle distinct from backend-derived handle), calls
  `adapter.add_disk` with the exact disk id/declared image type on a reachable
  Running VMM, and requires observed device presence (`AddedDiskObservation::
  Present`) rather than RPC acceptance alone; VMM `NotFound`/unreachable/
  non-running is typed failure with no `vm-config.json` staging, stop/restart/
  recreate, or legacy `AddDisk`/`add_disk` fallback. Proven
  `AttachDiskNotApplied` unwinds the new session via detach/close; all other/
  ambiguous outcomes preserve the session for `InspectRequired`/typed ambiguity
  with no destructive rollback or blind resend. Stopped/next-boot attach remains
  only for explicit stopped/offline intent; online disk attach remains
  default-off/unqualified with no UI/CLI control or live-KVM qualification
  claim, and rows 8/9/16 remain Open.)*
  *(Dated note, 2026-12-24 — ADR-053 O2c live NIC attach default-off
  implementation: `AttachNetworkRequest.online` and the Core `AttachNetwork`
  command/model carry additive explicit online intent that preserves stopped B1
  canonical requests/fingerprints/digests when absent/default and binds exact
  VM/node/attachment online correlation and authority so replay cannot switch
  to the stopped seam. CP/BFF ingress adds a default-false internal gate and
  requires exact `core-managed` authority plus the owning node's exact durable
  `online-nic-attach` capability report (reusing CP migration
  `0107_node_feature_capabilities.sql`, Core migration `0017`; no new Core/CP
  migration); absent/empty/stale/malformed reports, legacy/NULL/unknown/
  `core-native` authority, malformed/partial/unknown online fields,
  paused/stopped/unobserved/non-Running target, unsupported network mode,
  invalid/duplicate/derived attachment identity, missing canonical MAC or
  incomplete IPv4 addressing fail closed `FEATURE_UNAVAILABLE`/typed validation
  before journaling, and dispatch rechecks withdrawal, authority, owning node,
  desired NIC row, and Running desired+observed state without legacy fallback.
  Runtime uses a distinct live path (never `apply_stopped_network_mutation` or
  legacy `AddNet`/`add_net`): ensure topology/firewall and transactionally
  attach the nwd port/tap/DHCP with canonical `<attachment_id>::<network_ref>`
  identity, then call the owning VMM adapter `add_net` with the exact new NIC
  id/tap/MAC against the reachable Running VMM, observe device presence, record
  durable step events in existing Core `events` (no new migration), and
  atomically upsert `vm-config.json` (temp write, fsync, rename, directory
  sync, readback verify) with metadata sidecar/seed convergence. Proven
  pre-device failure rolls back only newly created port/tap/DHCP state with
  typed `NetworkAttachmentRollbackFailed` propagation; proven `add-net`
  not-applied rolls back the new port while preserving reused-tap ownership via
  additive nwd `DetachVmNicRequest.preserve_tap`; ambiguous/lost-reply preserves
  the port and enters `InspectRequired`; post-device/config-write failure
  preserves the live NIC/port and surfaces partial/inspect-required for
  idempotent config convergence. It never removes a live NIC, retries a
  duplicate `add_net`, stops/restarts the VM, or falls back to stopped/legacy
  mutation; replay is idempotent and never adds a duplicate NIC; detach/replace
  remain stopped-only/refused live; old peers/legacy attach fail closed on
  `online=true`. The token remains unadvertised/default-off with no UI/CLI, no
  live-KVM qualification, and no guest-network/online proof claim; row 8 and
  `#1050` remain Open/NO-GO.)*
  *(Dated note, 2026-12-18 — Row 4 narrow stopped-VM artifact qualification:
  `restore_snapshot` is core-routed in core-managed mode as a VM-subject
  journal-only Core operation (`RestoreSnapshot`, additive migration
  `0013_restore_snapshot_operation.sql`, `CORE_OPERATION_KIND_RESTORE_SNAPSHOT
  = 10`) **only** for a stopped VM (desired `Stopped`/`Created`, observed
  runtime absent/`Stopped`/`Created`/`Shutdown`) with a positive matching
  `expected_generation` (≤`i64::MAX`), strict safe VM id/path, and a confined
  structural snapshot artifact/config cross-check. Exact `legacy` authorizes
  via durable VM authority, preserves historical request-node acceptance, and
  dispatches to the effective VM placement node (`dispatch_node_id` NULL falls
  back to `vm_desired_state.target_node_id`, then `live_vms.node_id`) on the
  unchanged direct-CH path
  while journaling `expected_generation = NULL`; missing/NULL/`core-native`/
  unknown authority fails closed. The BFF
  route reads `snapshot_id` and optional `expected_generation` (not `vm_id`),
  rejects malformed/out-of-range values and final artifact symlinks; P5-L4
  exposes read-only VM `desired_generation` on `/v1/vms`/`/v1/vms/get`,
  `chvctl vm get`, and UI detail, and the **Web UI sends the observed positive
  safe-integer value as `expected_generation` or fails closed when it is
  missing/zero/invalid**. The runtime uses durable
  `restore_intent`/`restored_paused`/`resuming` markers around a fresh VMM
  restore (`--no-shutdown`, no `/vm.create`, private staging copy,
  `vm.restore` `resume: false`, exact `Paused`) and controlled resume; failure
  or cancellation rolls the marker back, live recovery revalidates the marker
  snapshot path/config, process start recovery re-validates/re-restores dead
  phases and refuses dead `resuming` without cold-booting; stop/delete clear
  the marker. Projection treats it as a journal-only VM no-op. This is
  structural/config validation only — no snapshot-integrity, memory, device,
  or firmware compatibility claim and no KVM/lab/release qualification; it is
  on `main` after the rc.23 cut and not in rc.22/rc.23. Status:
  **Open — narrow stopped-VM artifact qualification**; see
  [`legacy-authority-retirement.md`](ops/legacy-authority-retirement.md) row
  4 and
  [`row-4-vm-snapshot-restore.md`](../design/row-4-vm-snapshot-restore.md).)*
  *(Dated note, 2026-12-18 — Row 9 pause/resume slice: `pause_vm` and
  `resume_vm` are core-routed in core-managed mode as VM-subject Core
  operations (`PauseVm`/`ResumeVm`, additive migration
  `0014_pause_resume_operations.sql`), extending `RequestedPowerState` with
  `Paused` and the migration fixture pin. The legacy handlers submit and wait
  for the terminal outcome through re-dispatch replay; CP execution-ack
  handling includes both kinds while ambiguous dispatch errors keep the
  lifecycle bounded-retry semantics (no Core observation/durable CP marker,
  no `CoreOperationKind`/`GetOperationStatus` mapping). `resume_vm` keeps the
  D-CL1 rule 8 current-epoch authority check in the handler, persists an
  operation-scoped non-clearing resume authorization on the existing fence
  under the derived Core operation id before submission, mints no start
  authorization, and does not lift the lease fence; the executor consults the
  durable fence before adapter resume, admits only the matching resume
  authorization, and clears only that authorization after success while
  retaining the fence. Projection maps `PauseVm`/`ResumeVm` to desired
  `Paused`/`Running`, the legacy NodeCache import accepts desired `Paused`,
  and the live-disk copy gate treats a desired `Paused` VM as still holding
  its disk (blocking snapshot/clone like a running VM). The legacy
  implementations remain for exact `legacy`; no KVM/lab/release qualification
  or legacy-removal closure is claimed by this slice. See
  [`legacy-authority-retirement.md`](ops/legacy-authority-retirement.md) row
  9.)*
- **Power-op generation staleness residual.** `StartVm`/`StopVm`/`RebootVm`/
  `PauseVm`/`ResumeVm`
  project only the desired-state patch (`update_vm_desired_state`); the VM's
  fragment `generation` and attachments are NOT re-projected by these power
  ops — generation stays at the last create/rebuild value until the next
  `CreateVm`/`UpdateVm` or startup rebuild. This is a deliberate residual: the
  compatibility cache's generation faithfulness is bounded by what the
  projection writes.
- **Requested MAC projection.** Core M1 does not model a requested MAC (the
  effector lets the hypervisor assign one at runtime), but the legacy `VmSpec`
  requires a non-empty `mac_address` (`VmSpec::validate` rejects empty). A
  `NetworkAttachmentRef` with `mac_address: None` therefore projects a
  deterministic locally-administered unicast placeholder
  (`02:00:00:HH:HH:HH`, FNV-1a over
  `{vm_id}\0{network_ref}\0{attachment_id}`) so the
  compatibility surface stays valid and stable across restarts (and distinct
  even for two NICs sharing a network_ref); the actual
  runtime NIC MAC is observable independently, not via this projected `VmSpec`.
- **Executor-to-NodeCache projection not wired in core-native; legacy
  unchanged.** CoreNative mode has no NodeCache today (documented, not
  wired), so the executor projects nothing there. This is a statement about
  the projection only — core-native mode itself is wired and composes the
  executor. Legacy mode keeps the legacy reconciler and its direct NodeCache
  mutations exactly as before.
