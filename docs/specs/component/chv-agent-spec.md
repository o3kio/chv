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
  - *core-managed VM telemetry:* the agent reports the Core/desired
    projection as `runtime_status` with `health_status: "Unknown"` and sends
    a separate additive `observed_power_state` only from a real hypervisor
    observation (`vm.info`): `Running`, `Paused`, `Stopped` for `Shutdown`,
    and `Created` for other non-running states. The field is left empty when
    the probe is unavailable or the VM has a `Failed`/`Pending` create
    authority; health stays honestly `Unknown` when unmeasured. Successful
    Core-managed lifecycle effects and periodic adapter observations persist
    the observed power state to Core's `vms.observed_power_state` through
    `AuthorityHandle::persist_observed_vm_state` (log-and-continue when
    persistence fails; a failed probe never overwrites persisted state). The
    control plane stores empty/`unknown` as SQL NULL, and BFF/control-plane
    network-attachment admission plus UI network editability also treat legacy
    stored blank or case-insensitive explicit `unknown` observed power as
    absent. Consumers qualify authority `Failed`/`Pending` first, then explicit
    observed power, then legacy health-based observation, then the desired
    projection; the BFF surfaces desired versus observed VM power state
    separately and never labels the Core projection as observed (#799). A
    Core-journal `runtime_status="Failed"` remains a real authority signal and
    fails closed for stopped-VM network attachment admission even when a stale
    explicit observed power state says `Stopped`/`Created`/`Shutdown`.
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

Stable guest platform identity (#1250): the agent carries the optional
`platform` identity (`uuid`, default-empty `oem_strings`) from the control
plane `AgentVmSpec` through agent `VmSpec`, Core `VmDefinition`, cache
projection, and `VmConfig` into the persisted `vm-config.json` create payload.
The payload uses one canonical Cloud Hypervisor v53 `platform` object with
`system_uuid`, `system_serial_number` set to the durable CHV VM id, optional
`oem_strings`, and any existing `kvm_hyperv` preserved in the same object.
Legacy aliases `uuid`/`serial_number` are never emitted. When no identity is
configured, the pre-change payload shape (only optional `kvm_hyperv`) is
preserved byte-for-byte. Identity is validated before payload mutation;
once Core has a platform identity, only the same value is accepted on later
updates (one-time `None -> Some`, never change or removal). Assigning identity
to an existing VM is metadata-only: the adapter atomically rewrites only the
persisted next-boot `vm-config.json` (retiring a tracked non-running VMM so the
next start respawns with the canonical identity) and takes effect on the next
cold boot/respawn; live VMM configs and pre-existing no-identity snapshots are
never silently rewritten. Older agents ignore the additive `VmSpec.platform` field,
so agents must be upgraded with the control plane for new VMs to receive
identity; this document claims no agent rollout or live guest qualification.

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

Reservation (#972): the control plane does not mint a generation for a
mutation by reading the highest committed value. The durable floor is a
*reserved sequence* — the single-row `generation_sequence` table — and every
acceptance of a mutation to an existing resource reserves from it with
`last = max(max(last, durable floor) + 1, now_ms)` inside the same
`BEGIN IMMEDIATE` transaction as the operation INSERT that consumes the number.
Every mutation-acceptance mint shares the allocator — the control-plane accept
path, BFF VM delete and resize, BFF volume delete, BFF network delete and
update, and the VM-delete detach completion (one reservation per retained
volume); no mutation-acceptance path mints a row-local `+ 1`.

Initial resource creation is outside the sequence: VM create, volume create,
template-created VM, import-created VM, and network create write generation `1`
directly inside the creating transaction. The resource id is newly generated
and has no prior intent to order against, and generations are scoped per
resource, so two concurrent creations of *different* resources may both use
`1` safely. Every later mutation of either resource reserves above the durable
floor.

The control-plane accept path defers to the allocator by carrying the `auto`
sentinel in `RequestMeta.desired_state_version`: the `auto` value is replaced
by the reserved decimal generation before the operation is journaled, so the
agent never observes a non-numeric generation. `auto` is an internal
BFF→lifecycle handoff, not a wire value: the gRPC lifecycle adapter rejects it
with `INVALID_ARGUMENT` before the service runs. An idempotent replay returns
the recorded generation without reserving, and a failed admission rolls the
reservation back with its transaction. A crash between reservation and commit
can therefore burn a generation; that is acceptable, because the fence only
requires that generations never repeat or move backwards.

The operation INSERT and its desired-state persist may be separate
transactions (for example an attach or start-network accept). If a later
acceptance commits in between, it reserves the higher number and wins; the
earlier persist then carries the lower generation and is refused against the
newer row (or its `Deleting` tombstone) rather than rewinding it. This is the
intended #801 arrival-order semantics: the later acceptance is authoritative,
and the earlier intent is the one that loses.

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

Core operation status observation (#947): `LifecycleService/GetOperationStatus`
is a read-only, node-scoped view of one Core journal row for the mapped
`CoreOperationKind` values 1–10: volume kinds `SnapshotVolume`, `CloneVolume`,
`DeleteVolume`, `DeleteVolumeSnapshot`, `CreateVolume`, `ResizeVolume`
  (detached local raw and, for B3 step 1, offline-attached local raw with a VM
  proven `Stopped` in desired+observed state; no hot-plug; the ADR-053 O2a
  online path is implemented only behind a default-off internal gate with no
  advertised token or live-KVM qualification), and
`RestoreVolume`; and VM kinds `SnapshotVm`, `UpdateVm`, and `RestoreSnapshot`.
`PauseVm`/`ResumeVm` have no `CoreOperationKind`/`GetOperationStatus` mapping.
The control plane's execution poll uses it to terminalise an operation whose
terminal ack was lost. The caller passes the persisted dispatch identity
(control-plane operation id, kind, journal subject, desired generation); the
agent derives the
Core operation id with the same helpers the dispatch uses (the clone subject is
the TARGET volume) and never accepts a caller-supplied Core id. The journal row
must match the derived id, external operation id, kind, subject, and legacy
generation, otherwise the answer is `IDENTITY_MISMATCH` even for a terminal row.

The RPC is strictly read-only — no completion, resolution, requeue, or event
append. Terminal Core outcomes are `SUCCEEDED`, `FAILED`, and `UNSUPPORTED`;
`ACCEPTED`, `RUNNING`, and `INSPECT_REQUIRED` are non-terminal, and
`INSPECT_REQUIRED` (running plus the durable restart marker) can only be
resolved by the operator inspection flow. `NOT_FOUND`, `IDENTITY_MISMATCH`, and
`OBSERVATION_UNSUPPORTED` are successful responses; a failed read is gRPC
`UNAVAILABLE` and an agent that predates the RPC answers gRPC `UNIMPLEMENTED`.
`OBSERVATION_UNSUPPORTED` is the typed answer when the agent has no Core
journal (legacy-only mode); this deliberately differs from the core-only
`ResolveInspectRequiredOperation` mutation, which fails closed with
`UNIMPLEMENTED`, because for a read "not observable here" is a first-class
answer. All non-terminal and error answers keep the control plane's fail-closed
poll unchanged.

## Core-managed network attachment operations (B1 step 1)

For Core-managed VMs, `MutationCommand::AttachNetwork`,
`DetachNetwork`, and `ReplaceNetworkAttachment` (additive Core migration
`0017_network_attachment_operations.sql`) mutate the durable network
attachment list and are executed by the Core runtime through an adapter-owned
whole-mutation seam: the adapter acquires the per-VM `vm_op_lock`, proves the
VM durably stopped (`Stopped`/`Created`/`Shutdown`), tears down any tracked
VMM reporting that stopped vocabulary before running the mutation callback so
its loaded config cannot go stale, and holds that lock across the entire
proof, teardown, config/nwd side-effect, persistence, rollback, and callback.
A teardown failure restores the tracked runtime entry and fails typed without
running the callback or writing network state; a callback failure after
successful teardown leaves the VMM truthfully retired so a retry converges.
A tracked VMM that liveness probing proves already exited (`Liveness::Exited`)
is retired before the callback as well: the stale runtime entry is removed,
removed-VMM teardown is finalized, console log rotation runs, the vsock relay
is stopped, boot-liveness pending state is cleared, and lifecycle completion is
released before `mutation.apply()` runs, so even a callback failure leaves no
stale dead-VMM runtime state behind while still returning the typed failure. A
running, paused, unreachable, or otherwise unproven VM returns typed
`Unsupported` with the exact message
`stop the VM or wait for live NIC hot-plug`; the distinct live NIC attach path
exists only behind the ADR-053 O2c default-off/unadvertised internal gate (see
below).

Attachment identity is the caller-supplied `attachment_id`, unique per VM;
multiple NICs may share one network, so the persisted/nwd port identity is
derived from the attachment id and network ref rather than the network id
alone. Core, control-plane, agent compatibility/runtime, BFF, and UI share the
canonical safe-id contract from `chv_common::validate_safe_id` (mirrored
exactly in `ui/src/lib/webui/vm-network.ts`): non-empty, at most 128 ASCII
bytes/characters, characters limited to `[A-Za-z0-9._-]`, never `.` alone, and
never any `..` substring. This rejects `:`, `/`, `\`, whitespace, control
characters, commas, and non-ASCII input; network attachment/network ids
additionally reject `:` explicitly (`require_safe_network_attachment_id`) so
they cannot be ambiguous inside `<attachment_id>::<network_ref>`. Core,
control-plane/proto, agent adapter/runtime, and BFF validate attachment,
network, and VM ids with this shared contract before journaling or side
effects; the agent compatibility adapter validates `DetachNetwork`'s bare
`attachment_id` before journaling, and the runtime rejects invalid ids in
attach/detach/replace with typed `InvalidRequest`. The agent explicit-RPC MAC
converter matches the control-plane converter exactly: `None` and empty string
mean absent, any other value is validated verbatim with `canonical_mac_address`
(uppercase normalizes to lowercase; surrounding whitespace, whitespace-only,
and malformed MACs fail closed with no trimming). The canonical port id is the exact colon-free
`<attachment_id>::<network_ref>`; decoding accepts only two colon-free
components and matching is exact on the decoded attachment id (never a prefix
or substring match). Legacy migrated entries without an explicit id remain
readable and are matched by MAC fallback, and colon-free legacy bare ids or
colon-free `<attachment_id>::<network_ref>` ids remain compatible. Persisted
definitions or port ids carrying colon-containing components (for example
`a::net::x`, which is ambiguous between attachment `a` + network `net::x` and
attachment `a::net` + network `x`) are no longer accepted: Core validation
fails, and the runtime fails closed with typed `Conflict` before side effects
rather than guessing a match. Default attachment-id derivation is deterministic
and bounded: the legacy `{vm_id}-{network_id}` base is used while it is a safe
id of at most 128 characters, then `-2` through `-10000`
(`chv_common::MAX_DERIVED_ATTACHMENT_SUFFIX`); bases that would exceed 128
characters use a deterministic safe truncated prefix plus a 16-hex FNV-1a hash
with the numeric suffix, keeping every candidate safe, <=128 characters, and
distinct per suffix. The UI mirrors the same candidate function and bound; on
exhaustion the BFF returns a typed error prompting an explicit `attachment_id`
and the Add NIC dialog exposes an optional explicit NIC-id field for recovery.

- **Attach:** ensure the network topology/firewall, then create the port through
  nwd `AttachVmNic`, then atomically upsert the `net` entry in the stored
  `vm-config.json` (temp-file write, fsync, rename, directory sync, and
  post-write verification). nwd holds its per-network `network_op_lock` across
  topology read/apply/upsert, policy record/journal, overlay update, delete,
  and DHCP/DNS scope coordination (lock order `network_op_lock` ->
  `fabric_ops` -> `policy_persist`/executor/DHCP/nft locks) and serializes
  NIC operations per network. `refresh_policy_scope` snapshots firewall and NAT
  halves atomically under that lock and applies both without releasing, so a
  concurrent policy save cannot be overwritten by a stale guard reversion and a
  queued save behind delete cannot resurrect a policy journal entry. nwd
  validates any non-empty MAC/IP/replace-MAC with the shared canonical MAC/IPv4
  helpers before topology/tap/DHCP mutation, failing typed `InvalidArgument`;
  empty values remain the legacy no-op. Each attach is transactional: it tracks
  whether it created the tap or reused an existing same-port tap (returned as
  `tap_created`), snapshots prior reused-tap link state and the DHCP hosts
  file, and deletes only a newly created tap (never a pre-existing tap) while
  restoring prior bridge/MTU/up state and reverting the DHCP reservation when
  tap setup, DHCP persistence, mandatory eBPF policy/ingress load, or
  policy-guard refresh fails. Reused-tap restoration re-reads `ip link` detail
  before every conditional master/MTU/up restore action so changes made by an
  earlier restore step are observed. DHCP failures propagate and abort the attach;
  malformed MAC/IP values or DHCP host delimiters fail typed `InvalidArgument`,
  while empty reservations remain a no-op. Attach/replace policy refresh is
  sequential and network-scoped (firewall then NAT): if firewall apply succeeds
  and NAT refresh fails, attach fails closed and rolls back the NIC/DHCP state,
  while the successful network-scoped firewall policy update intentionally
  remains persisted (it is not reverted by attach rollback). If nwd
  compensation itself fails, nwd returns one typed error preserving the
  original failure code and appending `; rollback also failed: <rollback>` so
  both causes are reported and the attach remains failed. A runtime config
  write failure calls nwd detach only when nwd reported `tap_created=true`
  (newly created port), preserving a reused pre-existing tap and its DHCP
  reservation; if rollback detach fails the mutation returns typed
  `NetworkAttachmentRollbackFailed` preserving the original failure
  code/context and rollback failure rather than claiming the port was
  restored.
- **Detach:** nwd validates encoded `<attachment_id>::<network_ref>` port
  network against `req.network_id` and rejects malformed encoded values before
  locking/executor, and when the process has resolved attachment metadata also
  validates VM/network and any non-empty MAC canonically against it, rejecting
  mismatches typed `InvalidArgument`; legacy bare/MAC ids without `::` and
  genuine idempotent already-gone detach remain accepted. The runtime preflights
  durable rollback addressing and refuses with typed `Conflict` before any
  nwd/config side effect when it is malformed or unavailable: the network id
  must satisfy the canonical safe-id contract (`chv_common::validate_safe_id`),
  the MAC and guest IPv4 must be canonical, and when forwarded CIDR/gateway are
  present both must form a usable addressing tuple with the guest IP (already
  empty legacy forwarded fields remain accepted with a valid IP); otherwise
  delete the nwd port, then atomically remove the config entry. nwd deletes the tap first and then
  removes the DHCP reservation; a reservation rewrite failure fails the RPC
  with the tap already gone, and retry converges idempotently (tap-absent and
  missing/already-removed reservation are no-ops). A runtime config failure
  re-creates the previous port through nwd; a pre-nwd/preflight failure does not
  enter rollback, while a post-mutation rollback failure is combined with the
  original failure in typed `NetworkAttachmentRollbackFailed` rather than
  claiming rollback completed.
- **Replace:** require the existing attachment and config entry, preflight the
  same canonical durable rollback addressing (safe network id, canonical
  MAC/IPv4, and valid forwarded CIDR/gateway when present) before any side
  effect (typed `Conflict` when unavailable/malformed, after
  `SideEffectsPoisoned` checks and before nwd attach/detach or config writes),
  create the new port before deleting the old one, and atomically replace the
  config entry. Attach/replace DHCP hosts-file updates and DHCP/DNS scope
  updates are serialized per network with all other shared-conf/hosts mutations
  under an in-process async mutex plus an OS file lock, use atomic
  temp/fsync/rename plus directory fsync, preserve the other scope's lines in
  the shared `dnsmasq-<network>.conf`, reload dnsmasq with SIGHUP, and roll back
  to exact prior reservation/file bytes (removing newly created files) on any
  write or dnsmasq start failure, preserving the original typed error and
  appending `; rollback also failed: <rollback>` when compensation fails.
  Executor `start_dnsmasq` uses the same staged atomic path. Same-port replacement reuses
  the tap and passes the previous MAC so nwd updates/replaces the reservation in
  place; if the replacement nwd attach phase fails, the runtime defensively
  re-attaches the previous port (including the previous MAC/addressing) only
  when the failure occurred after the nwd attach phase began, not for
  pre-mutation validation/topology failures that never touched the old port.
  Failures compensate in reverse and attempt every applicable compensation: a
  new-port failure leaves the old port/config; an old-port detach failure rolls
  back a newly created (`tap_created=true`) new port while preserving a reused
  pre-existing replacement tap; a config persistence failure re-attaches the
  old port (releasing a changed same-port reservation when needed) and also
  attempts to detach the new port if distinct even when old reattach fails.
  Cloud-init seed rebuild compensation attempts every seed file and `seed.iso`
  restore, collects all failures (including open/write/remove errors), and
  folds them into the typed persistence error with
  `; cloud-init seed rollback also failed: <details>` while truthfully leaving
  files whose compensation failed in their new state. All rollback failures are
  collected; if any compensating call fails, the mutation returns typed
  `NetworkAttachmentRollbackFailed` preserving the original failure
  code/context plus rollback details rather than claiming the previous
  topology was restored. On the success path replace updates the port/config as
  one Core operation and never leaves the VM without a NIC.

The explicit gRPC RPCs `attach_network`, `detach_network`, and
`replace_network_attachment` require exact `core-managed` authority and
persist the terminal Core outcome; explicit `legacy` returns typed
`Unsupported("<snake_case> requires core-managed mode")`. The legacy
`add_net` and `remove_device` RPCs remain `unimplemented` at the agent in
`core-managed`; the control plane routes stopped-VM core-managed requests
through the explicit Core network operations instead. `apply_network_policy`
remains the shared firewall-policy carrier.

## Online volume resize, disk attach, and NIC attach (ADR-053; O2a volume resize, O2b disk attach, and O2c live NIC attach default-off)

[ADR-053](../adr/053-online-volume-and-network-attachment.md) defines the
contract for growing an attached volume, attaching a disk, and attaching a NIC
to a running VM without shutdown. O2a implements the online volume-resize
carrier/stord/runtime path, O2b implements the online disk-attach
carrier/stord/runtime path, and O2c implements the live NIC attach distinct
Core/runtime path, each behind a default-false internal gate; the agent does
not advertise `online-volume-resize`, `online-volume-attach`, or
`online-nic-attach`, while CP/BFF admission requires exact `core-managed`
authority and an exact durable owning-node capability report (reusing additive
CP migration `0107_node_feature_capabilities.sql`; absent/empty/stale/malformed
reports and malformed/partial online fields fail closed before journaling and
dispatch rechecks withdrawal), no UI/CLI online control, and no live-KVM or
guest-network qualification; default online requests are refused and existing
stopped/offline behavior and row 8/16 boundaries remain unchanged.

The agent/Core responsibilities are:

- **Explicit online intent and capability gate.** Running-VM resize/disk attach/
  NIC attach uses additive online intent (`ResizeVolumeRequest.online`/
  `attachment_id`, `AttachVolumeRequest.online`/`attachment_id`, stord
  `OpenVolumeRequest.attachment_id`, `AttachNetworkRequest.online`). The
  agent/runtime must require the corresponding default-off token
  (`online-volume-resize`, `online-volume-attach`, `online-nic-attach`) before
  journaling or side effects and must fail closed rather than downgrade to
  stopped staging, legacy `add_disk`/`resize_disk`/`add_net`, or stopped
  network mutation. Legacy/non-Core attach refuses online intent and
  attachment_id-without-online as a typed in-band refusal before stord open or
  lease fallback. Offline/absent-default canonical requests/digests stay
  byte-compatible.
- **Serialization and durable evidence.** Each online operation is a
  Core-journaled operation with VM/volume lock subjects and durable step
  evidence. It must not stop/restart/recreate the VMM. Replay must not repeat a
  side effect; partial (storage grown/device pending, port created/device
  pending) and ambiguous/lost-reply outcomes surface typed partial or
  `InspectRequired` states, never false success or destructive rollback.
- **Resize path.** For online resize, only after stord reports the exact grown
  carrier with the matching bound active session does the runtime call
  `adapter.resize_disk` for the exact attachment/disk id and desired size
  against the reachable running VMM. The runtime never derives the disk id
  from `volume_id`, never closes the live session on ambiguity, and never
  calls legacy `vm.resize-disk` paths.
- **Disk attach path.** Online `AttachVolume` requires local raw `data`, clean
  detached ownership, strict desired+observed `Running` under durable
  authority/lock, and a safe exact `attachment_id != volume_id` (never derived
  from `volume_id`). Core validates malformed/partial online fields and binds
  online classification into canonical requests/digests. Runtime opens/attaches
  the stord session with the exact attachment identity (stord keeps the
  protocol attachment handle distinct from the backend-derived handle), then
  calls `adapter.add_disk` with the exact disk id/declared image type on the
  reachable Running VMM. Success requires observed VMM device presence, not RPC
  acceptance alone, and durable step evidence is stored in the existing Core
  events table (no new Core migration). Online intent rejects VMM `NotFound`/
  unreachable/non-running as a typed failure instead of staging
  `vm-config.json`, never stops/restarts/recreates the VM or falls back to
  legacy `add_disk`, unwinds only the new session on proven
  `AttachDiskNotApplied`, and preserves it for `InspectRequired` on other/
  ambiguous outcomes. Stopped/next-boot behavior remains only for explicit
  stopped/offline intent. No guest filesystem automation is claimed.
- **NIC attach path.** O2c implements live NIC attach on a distinct
  Core/runtime path that keeps nwd's transactional port/tap/DHCP attach and
  serialization with canonical `<attachment_id>::<network_ref>` identity,
  presents the new NIC through `adapter.add_net`/Cloud Hypervisor `/vm.add-net`
  with the exact NIC id/tap/MAC on the reachable Running VMM, observes the
  device, and atomically upserts `vm-config.json` (temp write, fsync, rename,
  directory sync, readback verify) plus metadata sidecar/seed convergence.
  The entire live mutation — under-lock Running proof, nwd port
  attach/rollback, `vm.add-net`, device observation, and persisted config
  convergence — runs under the adapter's per-VM lifecycle lock, so a
  pause/stop that wins the lock prevents every side effect. Lock order is
  `agent per-VM lifecycle lock -> nwd per-network network_op_lock ->
  fabric_ops -> policy_persist/executor/DHCP/nft locks`; nwd never calls back
  into the agent adapter, so the order cannot invert.
  Online admission requires explicit safe `attachment_id` distinct from the
  network ref/VM id and not derived from `<vm_id>-<network_ref>`, a canonical
  MAC, complete explicit IPv4 addressing, access-mode network, strict
  desired+observed `Running`, and no duplicate/conflicting attachment. Proven
  pre-device failure rolls back only newly created port/tap/DHCP state with
  typed `NetworkAttachmentRollbackFailed` propagation; proven `add-net`
  not-applied rolls back the new port while preserving any reused tap via nwd
  `DetachVmNicRequest.preserve_tap`; `AttachNetLiveSpecUnresolved` (malformed
  or conflicting live `config.net`) preserves the port/device state without
  rollback and enters `InspectRequired`; other ambiguous/lost-reply outcomes
  preserve the port and enter `InspectRequired`; post-device/config-write
  failure preserves the live NIC/port and surfaces partial/inspect-required
  for idempotent config convergence. It never removes a live NIC, retries a duplicate `add_net`,
  stops/restarts the VM, or falls back to the stopped seam/legacy `add_net`.
  Legacy/non-Core attach refuses `online=true` with a typed in-band
  `InvalidArgument` before side effects. Existing stopped-only
  `apply_stopped_network_mutation` and
  `DetachNetwork`/`ReplaceNetworkAttachment` are not changed or reused as a
  live path; the existing `running/paused/unproven -> Unsupported("stop the VM
  or wait for live NIC hot-plug")` behavior stays truthful when the internal
  gate is off. Guest NIC discovery/configuration is not automated or claimed.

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
