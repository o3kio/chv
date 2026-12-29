# ADR-053 — Online Volume Resize, Disk Attach, and NIC Attach

## Status

**Proposed — 2026-12-23; O2a/O2b/O2c implementation status update.** Decision
record for day-2 online disk and network attachment work. It extends the B3
row 16 volume-resize track and the B1 row 8 network-attachment track. The
original O1 design step implemented nothing; **O2a (2026-12-23)** implements
the online volume-resize carrier/stord/runtime path, **O2b (2026-12-24)**
implements online disk attach on the existing `AttachVolume` carrier, and
**O2c (2026-12-24)** implements live NIC attach on a distinct Core/runtime
path. All three paths exist only behind default-false internal CP/BFF gates,
with the agent not advertising the compatibility tokens, CP/BFF admission
requiring exact `core-managed` authority and an exact durable owning-node
capability report, no online UI/CLI control, and no live-KVM qualification.

This ADR defines the contract, authority, ordering, failure, and qualification
boundaries for three operations while a VM keeps running:

1. growing an attached volume without stopping or restarting the VM;
2. attaching an additional volume to a running VM without stopping or
   restarting the VM; and
3. attaching a new network device to a running VM without stopping or
   restarting the VM.

The O2a/O2b/O2c default-off internal implementations do not claim any
qualified live capability. The current capability truth is:

- core-managed `ResizeVolume` is qualified only for detached local raw `data`
  volumes and local raw `data` volumes attached to a VM proven `Stopped` in
  durable desired and observed state; online attached resize is refused
  `FEATURE_UNAVAILABLE` by default. Behind the O2a internal default-false
  gate it grows stord storage then calls `adapter.resize_disk` on the exact
  attachment/disk id with durable step evidence and partial/ambiguous handling
  (see [`row-16-volume-resize.md`](../../design/row-16-volume-resize.md));
  the agent does not advertise the compatibility token, CP/BFF require the
  owning node's exact durable `ServiceVersions` capability report (additive CP
  migration `0107_node_feature_capabilities.sql`; absent/empty/stale/malformed
  reports fail closed), no UI/CLI exists, and no nested-KVM qualification is
  claimed;
- `AttachVolume` has a dynamic Core/runtime path that opens an attachment
  session and calls Cloud Hypervisor `/vm.add-disk` for a reachable VMM, and
  stages `vm-config.json` when the VMM is absent. Behind the O2b internal
  default-false gate, explicit online intent carries an exact safe
  `attachment_id`, rejects stopped/next-boot staging, requires observed VMM
  device presence, and treats VMM `NotFound`/unreachable/non-running as typed
  failure with no stop/restart/recreate. That path is unit/fake-VMM covered
  historical behavior, not a live-KVM-qualified online-attach claim;
- Core `AttachNetwork`/`DetachNetwork`/`ReplaceNetworkAttachment` remain
  stopped-VM operations by default. Behind the O2c internal default-false gate,
  explicit online `AttachNetwork` uses a distinct Core/runtime live path
  (nwd transactional port/tap/DHCP then VMM `add_net`, observed device, atomic
  `vm-config.json` convergence) while detach/replace remain stopped-only; row 8
  stays Open and this is not a qualified live capability;
- no compatibility-matrix token for online volume resize, online volume
  attach, or live NIC attach is advertised by agents; all three admissions
  additionally require an exact durable owning-node capability report that
  fails closed when absent, stale, malformed, or withdrawn; and
- [legacy authority retirement](../ops/legacy-authority-retirement.md) rows 8
  and 16 remain **Open**, and `#1050` remains **OPEN/NO-GO**.

Relationship to existing decisions:

- **Uses** [ADR-016](016-evolve-chv-agent-into-cellhv-core.md): CellHV Core
  remains the sole desired-state, journal, and lifecycle authority. There is no
  second online-operation controller, direct browser-to-VMM path, or parallel
  legacy authority for these features.
- **Uses** [ADR-017](017-core-compatibility-invariants.md): Cloud Hypervisor
  v53.0 is the Core 1.0 VMM and support claims must be evidence-backed. This
  ADR names the nested-KVM gates but records no qualification.
- **Uses** [ADR-014](014-api-evolution.md): every proto or schema extension is
  additive, fields are never reused, and absent additive intent preserves the
  prior behavior.
- **Uses** [ADR-050](050-retire-legacy-authority.md): new capability is
  core-managed/core-native work and must be fenced off the deprecated legacy
  authority path. Online intent never falls back to the legacy lifecycle
  handlers.
- **Extends** [ADR-052](052-live-vm-cpu-memory-hotplug-reservations.md) style
  for truthful current-state versus target-state, explicit qualification
  gates, and guest-online wording, but does not change its compute reservation
  decision.
- **Amends no ADR and supersedes no ADR.**

## Context

### Current truthful state

#### Online volume resize

The control-plane/stord `ResizeVolume` carrier already carries durable
provenance and the B3 `attached_vm_id`. Core `ResizeVolume` is volume-subject
and, for an attached resize, also locks the VM subject. CP/BFF/UI admission
requires the attached VM to be `Stopped` in both desired and observed state.
The runtime re-checks durable attachment ownership and stopped state, refuses
active/resident handles or sessions, creates no VM-axis side effect, and never
calls the hypervisor resize endpoint. Stord's Core resize path holds the
per-volume mutation gate, writes durable `volume_mutation_claims` kind
`resize`, requires the exact old artifact size, and
`ensure_no_session_for_core_resize` refuses **any** open or ambiguous session;
the legacy session-first resize is only selected when the additive Core fields
are all absent.

Cloud Hypervisor v53.0 exposes `/vm.resize-disk` (added upstream v50.0) with
`VmResizeDisk { "id": "<disk_id>", "desired_size": <bytes> }` and the
prerequisite "VM created". The legacy `resize_disk` and attached-volume
`resize_volume` paths can call it, and it is fake-VMM unit tested, but it is
not live-KVM or guest-qualified. A disk's Cloud Hypervisor device id is the
attachment id (`StorageAttachmentRef.attachment_id`), which is not guaranteed
to equal the backing `volume_id`; stord session identity is
`(volume_id, attachment_handle)` and its active session carries `vm_id`,
`export_path`, `export_kind`, and `backend_class`.

Consequently, growing a running VM's attached volume requires more than
calling `/vm.resize-disk`: stord currently refuses the active session, the
Core runtime refuses the running attachment, and no ordered, recoverable
"grow backing storage, then resize the live device" operation exists.

#### Online disk add/attach

Core `AttachVolume` is already a dedicated dynamic attach command. Acceptance
journals the next VM definition with the validated storage attachment appended
(no external side effect). At execution the runtime opens/attaches the stord
session using the attachment identity, then calls `adapter.add_disk` when a VMM
is reachable. If the VMM returns an authoritative `NotFound`, it stages the
disk in the persisted `vm-config.json` for the next boot. A proven
`AttachDiskNotApplied` failure unwinds the stord detach/close; any ambiguous
failure preserves the stord session because the guest may already own the
device. This code is a useful hotplug substrate, but it is not a qualified
online-attach contract: it does not distinguish an explicit online intent from
stopped/next-boot staging, does not gate on a capability token, and does not
define the observed-device/partial-success rules or the qualification claim.

The legacy CP `AddDisk` carrier is not dispatched, and the legacy `add_disk`
and `resize_disk` agent handlers fail closed as `unimplemented` on core-managed
nodes. New online attach must not use those legacy paths.

#### Live NIC attach

Core `AttachNetwork` (B1 step 1, additive migration `0017`) mutates the durable
network attachment list and runs through the adapter's stopped-VM seam:
`apply_stopped_network_mutation` proves the VM durably stopped, retires any
stopped tracked VMM so its loaded config cannot go stale, then drives nwd
`AttachVmNic` and an atomic `vm-config.json` upsert. Running, paused,
unreachable, or unproven VMs return typed `Unsupported` with
`stop the VM or wait for live NIC hot-plug`. CP/BFF/UI stopped-only gates exist
at admission, and legacy `add_net`/`remove_device` handlers remain
`unimplemented` in core-managed mode. The runtime/process layer has an
`adapter.add_net` path, and Cloud Hypervisor `/vm.add-net` requires a booted
VM, but it is not wired to Core `AttachNetwork` and is not a live hotplug
claim. Detach and replace remain stopped-only by decision.

### Why a separate online design is required

An online operation cannot be implemented as a flag that skips the stopped
check:

1. **Storage and device are two authorities.** Stord owns the backing carrier
   size; Cloud Hypervisor owns the guest-visible device size. Both must be
   ordered, observed, and recoverable without truncating storage or restarting
   the guest.
2. **Attachment identity is not volume identity.** Online resize must prove
   the active stord session belongs to the same `(volume_id,
   attachment_handle)` and VM as the device targeted in Cloud Hypervisor.
   Accepting any volume-only session or deriving the disk id from `volume_id`
   would target the wrong device.
3. **Network and VMM state are two side effects.** A live NIC needs a
   transactional nwd port/tap/DHCP reservation and a Cloud Hypervisor
   `/vm.add-net` device plus persisted config convergence. A partial failure
   must neither orphan a port nor add a duplicate NIC nor stop the VM.
4. **Old peers must fail closed.** Adding fields that an old agent or stord
   ignores must never turn an online request into a stopped/offline degrade or
   a legacy best-effort mutate. Capability negotiation and explicit intent are
   both required.
5. **Host exposure is not guest consumption.** Cloud Hypervisor can expose a
   larger disk or a new device without the guest rescanning, partitioning,
   growing a filesystem, or configuring addressing. Host success must be
   described truthfully, never as guest online proof.

## Decision

### 1. Shared online-operation invariants

These invariants apply to all three operations:

- **Single Core authority.** Every accepted online mutation is a Core-journaled
  operation with a stable operation id, VM/volume lock subjects, and durable
  attempt/step evidence. Browser, CLI, and CP never talk to Cloud Hypervisor,
  stord, or nwd directly. There is no second online controller or legacy
  fallback path.
- **Explicit online intent.** A running-VM request must carry or resolve the
  explicit online intent described below. Absence of the additive field or
  flag preserves the existing stopped/offline behavior byte-for-byte. CP/BFF
  admission resolves durable desired and observed VM power state and refuses a
  live mutation whose target is not provably `Running` or whose node lacks the
  required capability; an unobserved, stopped, paused, failed, transitioning,
  or ambiguous state fails closed before journaling or side effects.
- **Capability negotiation before admission.** Three new additive
  compatibility-matrix feature tokens are defined with default `false` and
  are **not advertised today**:
  - `online-volume-resize` — Core-managed online growth of an attached volume
    on a running VM;
  - `online-volume-attach` — Core-managed addition of a disk to a running VM;
  - `online-nic-attach` — Core-managed addition of a NIC to a running VM.

  Effective enablement is the intersection of what the Core agent advertises,
  what the CP is allowed to use at its version, and what the operator enabled.
  The CP MUST refuse with `FEATURE_UNAVAILABLE` before journaling when the
  token is absent, and MUST NOT send an online request to an older/unqualified
  node. A token is never inferred from the presence of a binary field, a
  configured feature, or a historical legacy endpoint.
- **No shutdown, restart, pause, or implicit stop.** An online operation MUST
  NOT stop, reboot, restart, or recreate the VMM to make the change visible.
  Paused VMs are not initially qualified. If a live prerequisite cannot be
  satisfied, the operation fails typed and leaves the VM running (or surfaces
  an `InspectRequired` state); the operator may explicitly stop the VM and use
  the existing stopped path.
- **No silent downgrade.** An online request MUST NOT fall back to the legacy
  session-first resize, legacy `AddDisk`/`ResizeDisk`, legacy `AddNet`, or
  stopped-only lifecycle mutation. If a peer ignores the additive online field
  it must refuse on its existing safety checks: old stord refuses any active
  session for Core resize; old agent network attach refuses a non-stopped VM;
  and CP capability negotiation prevents dispatch to an old/unqualified agent.
- **Durable progress and truthful outcomes.** Success is reported only after
  the new state is observed at each authority boundary. Proven-not-applied
  failure, partial success, and ambiguous/lost-reply outcomes are distinct
  typed outcomes. A partial or ambiguous outcome is never presented as plain
  success or plain no-effect failure; it requires idempotent retry or operator
  inspection. There is no automatic destructive rollback (truncate storage,
  remove a live guest device, or remove a guest NIC) after an ambiguous side
  effect.
- **Legacy isolation.** The new capability is core-managed/core-native only.
  Explicit legacy mode retains only its historical behavior and advertises no
  online feature token. The new online intent is not added to legacy
  authority for parity.

### 2. Online volume resize

#### 2.1 Qualification scope

The initial qualified scope is deliberately narrow:

- a standalone `volume_kind = "data"` volume on backend class `local` with raw
  image format and no NFS export linkage;
- attached to exactly one VM on its owning node, with durable attachment
  ownership matching the explicit `attached_vm_id` and `attachment_id`;
- VM desired and observed power state strictly `Running`, and the VMM
  reachable and owning the referenced disk device;
- growth-only (`new_size_bytes > current capacity_bytes`) within existing
  bounded size limits;
- positive caller-observed `expected_generation`, exact current artifact size
  evidence, and no conflicting volume/VM operation;
- delivery to a node advertising `online-volume-resize` and a stord/agent
  build carrying this online contract.

Detached `online = true`, non-local classes (`lvm`, `ceph`, `iscsi`, `nfs`),
qcow2/unknown images, shrink/equal requests, paused/stopped/unobserved VMs,
missing or mismatched attachment ids, NFS sessions/copy sessions, and
unqualified nodes fail closed before any side effect. Existing detached and
stopped-attached growth behavior is unchanged.

#### 2.2 Carrier and explicit intent

The existing operation-scoped `ResizeVolume` carrier is extended additively;
no new RPC kind and no standalone volume table are required for the carrier:

- control-plane `ResizeVolumeRequest`:
  - `attachment_id = 12` (string; the Cloud Hypervisor disk / stord attachment
    handle);
  - `online = 13` (bool; explicit online growth intent).
- stord `ResizeVolumeRequest`:
  - `attachment_id = 11` (string);
  - `online = 12` (bool).

`online` absent/false preserves the existing detached/offline-attached paths
and their byte-compatible idempotency digests. When `online` is true,
`attached_vm_id` and `attachment_id` are both required, safe, and non-empty;
`attachment_id` is never derived from `volume_id`. The Core journal request
binds the same online intent and attachment identity so replay can distinguish
an online operation from an offline one and reject parameter drift. Any
required additive Core command/model fields follow ADR-014 and must omit or
skip default values when absent so pre-existing detached/offline canonical
requests and fingerprints remain unchanged. Generated Rust is produced by the
workspace build, never hand-edited.

#### 2.3 Ordered execution and serialization

When implemented behind the gates in §7, the flow is:

1. **Admission.** CP/BFF resolves durable volume, attachment, VM, and
   node/authority facts, requires explicit online intent, the
   `online-volume-resize` token, positive generation, growth-only bounds, and
   strict desired+observed `Running` state. Refusal happens before journaling.
2. **Journal and locks.** Core records a volume-subject `ResizeVolume`
   operation with the VM as an additional lock subject (the same VM lock used
   by start/stop/reboot and other attachment changes). Replay resolves the
   exact operation without a second side effect; conflicting parameter drift
   is refused. No side effect occurs without an acquired claim.
3. **Storage growth step (stord).** Under the per-volume `mutation_guard` and
   an operation-scoped durable resize claim, stord verifies:
   - online intent, safe `attached_vm_id`/`attachment_id`, local raw `data`
     provenance, canonical no-follow `{volume_id}.img` carrier, exact old size,
     and absence of an in-flight `.part` sibling;
   - **exactly one active session** keyed by
     `(volume_id, attachment_handle = attachment_id)`, bound to
     `vm_id == attached_vm_id`, with ordinary disk export kind, matching
     canonical local export path, and matching backend class;
   - no extra, unbound (`vm_id` absent), wrong-owner, wrong-path,
     copy/volume-copy, or ambiguous session, and no conflicting resize claim.

   Stord grows the carrier only to exactly `new_size_bytes` with file and
   parent-directory sync, keeps the matching session open, and commits the
   durable claim with parameter digest binding volume id + backend class +
   locator + expected old size + new size + canonical options + **online flag,
   attached VM id, and attachment id**. The matching active session is allowed
   only for the exact online claim; the offline path's session-free rule is
   unchanged. Recovery of a pending online claim commits only when the
   artifact has exactly the requested new size with no `.part` sibling; it
   makes no claim about the Cloud Hypervisor device and never closes a live
   session.
4. **Device resize step (Core runtime).** Only after storage growth is
   durably confirmed does the runtime call the owning VMM adapter's
   `resize_disk` for the exact disk `attachment_id` and `desired_size =
   new_size_bytes` against the reachable `Running` VMM. The runtime verifies
   the VM/attachment subject still matches the durable authority before the
   call. It does not call `/vm.resize-disk` through the legacy CP path, does
   not stop/restart the VM, and does not recreate the VMM.
5. **Observation and truth.** The runtime records both durable steps and
   confirms the VMM accepted the device resize and the stord claim shows the
   exact grown carrier. Only then is the operation terminal `Succeeded`; CP
   owner-guarded completion updates the volume capacity/marker and projection
   preserves the VM-axis attachment/device truth without inventing a stopped
   state. If the guest has not yet detected/rescanned the device, the host
   still reports the capacity as exposed, not guest-grown.

#### 2.4 Failure, partial success, and recovery

- **Pre-dispatch refusal** (`FEATURE_UNAVAILABLE`, not running, wrong
  attachment, non-local/qcow2/NFS, stale generation, active conflicting
  operation): no journal side effect or host change.
- **Stord refusal before mutation** (missing/mismatched/extra session, wrong
  carrier/size, `.part` present): terminal failure with no VMM call and no
  storage change.
- **Storage grown, device resize proven not applied:** record a typed partial
  state (storage grown, device resize pending) with durable step evidence;
  the operation is not reported as fully successful and does not truncate the
  carrier. Retrying the same operation id revalidates the exact new carrier
  size/claim and retries only the device step. A new operation for a different
  size is refused until the existing operation is resolved or inspected.
- **Ambiguous storage or VMM outcome** (lost reply, unreachable after send,
  indeterminate VMM error): enter `InspectRequired`/`OutcomeUnknown` with the
  operation claim retained; do not blindly resend, terminalize success, or
  truncate storage. Operator inspection verifies exact carrier size, session
  binding, and Cloud Hypervisor device/attachment state and resolves the
  operation through the existing Core inspection path. A VMM-side ambiguous
  outcome never closes/takes over the live stord session.
- **Success ack lost to CP:** Core `GetOperationStatus`/replay observes the
  terminal operation; CP does not mint a second resize or repeat growth.
- **Restart/crash:** startup classifies an in-flight online resize as
  `InspectRequired` per the Core operation model, while stord's pending claim
  recovery only promotes exact-size evidence. No automatic retry loop, no
  implicit restart, and no false success promotion.

### 3. Online disk add/attach

#### 3.1 Scope and carrier

Online disk attach uses the existing dedicated Core `AttachVolume` operation
and its validated `StorageAttachmentRef`; no new RPC or operation kind is
required because attach is already a distinct dynamic operation rather than a
stopped-only mutation. The online intent is explicit at the admission
boundary: when the target VM is desired+observed `Running`, the CP/BFF MUST
classify the operation as online attach, require the `online-volume-attach`
token, and never dispatch it to a node/agent lacking that token or to a
stopped/legacy path. If the token is absent, the running-VM attach is refused
with `FEATURE_UNAVAILABLE` before journaling; an operator may explicitly stop
the VM and use the existing stopped/next-boot attach path instead.

For online attach the CP/BFF mints or resolves the exact safe `attachment_id`
at admission (never defaulting it from `volume_id` for online intent) and
carries the online classification and attachment identity into the Core
`AttachVolume` command/journal. Any additive request field, validated spec key,
or Core model field needed to carry them follows ADR-014 and preserves the
pre-existing stopped/offline attach canonical request and fingerprint when
absent/default. Execution and replay use the journaled online classification:
if the VM is no longer provably `Running`, the operation fails closed typed
and never stages next-boot config or falls back to stopped attach.

Initial qualification scope is local raw `data` volume attach to a strictly
`Running` VM on its owning node, with safe `attachment_id`/`volume_id`/`vm_id`
and a clean, detached volume. NFS, copy/lease-recovery, qcow2/unknown image,
non-local class, paused/stopped/unobserved target, duplicate attachment id,
and legacy `AddDisk`/`add_disk` use fail closed for the online claim.

#### 3.2 Execution and failure boundaries

1. **Admission and journal.** CP resolves durable VM/volume placement,
   ownership, class, authority, and strict running state; requires the
   capability token and positive generation/idempotency identity; mints or
   resolves the exact attachment id; and journals the Core `AttachVolume`
   operation with the VM lock subject, desired attachment definition, online
   classification, and attachment identity. Replay returns the recorded
   operation without a second attach.
2. **Session and device step.** The runtime opens/attaches the stord session
   with the exact attachment identity (never deriving the disk id merely from
   the volume id), then calls `adapter.add_disk` against the reachable
   `Running` VMM with that id and declared image type. The device must be
   observed as added; acceptance of the RPC alone that is not provably applied
   is ambiguous, not success.
3. **No stopped fallback under online intent.** A VMM `NotFound`, unreachable
   probe, or non-running observed state for an online-intent attach is a typed
   failure: the runtime MUST NOT stage `vm-config.json` as a stopped/next-boot
   disk and MUST NOT stop/restart the VM to make the attach succeed. Stopped
   attach keeps its existing staging path only when the stopped intent is
   explicit and the stopped/offline path applies.
4. **Rollback and preservation.** A proven `AttachDiskNotApplied` failure may
   unwind the stord detach/close (and any staged device/config entry) so the
   lease is not held by a disk the guest never saw. Any other/ambiguous add
   failure preserves the session because the guest may already own the live
   disk; the operation surfaces the typed failure or `InspectRequired` rather
   than revoking storage under a live device. A cleanup failure is escalated,
   never logged as success.
5. **Desired versus observed.** The journaled desired definition records the
   intent; UI/projection must not report the disk as attached until the device
   and session are observed. A failed/proven-not-applied attempt leaves the
   desired intent and observed absence clearly distinguishable, with explicit
   retry or detach/operator reconciliation; no silent loss of the journaled
   intent and no claimed success from journal acceptance alone.
6. **Guest truth.** A successful hotplug exposes a new PCI disk to the guest;
   the guest must detect/rescan/enumerate it and create or grow filesystems
   itself. No guest partition/filesystem automation is claimed.

### 4. Live NIC attach

#### 4.1 Scope and carrier

Online NIC scope is **adding/attaching a new network device to a running VM**.
Existing Core `DetachNetwork` and `ReplaceNetworkAttachment` remain stopped-only
B1 step 1 operations unless separately designed and qualified; this ADR makes
no live detach/replace claim.

Control-plane `AttachNetworkRequest` is extended additively with `online = 5`
(bool). Absent/false preserves the stopped-VM B1 step 1 path. `online = true`
requires the `online-nic-attach` token and selects a distinct Core/runtime live
path; it must not route through `apply_stopped_network_mutation` or the legacy
`AddNet`/`add_net` handler. The validated `NetworkAttachmentSpec` remains the
source of attachment id, network ref, MAC/IP/L2/firewall addressing. Core
must carry an explicit online branch distinct from the stopped-only command
path (additive Core contract/model change only if required, per ADR-014), with
the VM as lock subject.

Initial qualification scope is a Core-managed attachment request for a strictly
`Running` VM with canonical safe `attachment_id`/network/VM ids and valid MAC/
addressing on an access-mode network. Unsupported network modes/classes,
missing/duplicate attachments, paused/stopped/unobserved VMs, unqualified
nodes, and legacy network handlers fail closed.

#### 4.2 Ordered execution

O2c implements this ordering only behind the default-off internal gate, with
the token unadvertised and no qualification claim; the live path preserves the
nwd transactional invariants and adds an explicit VMM step:

1. **Admission and journal.** CP/BFF validates the input and durable VM/network
   facts, requires strict `Running` desired+observed state and the
   `online-nic-attach` token, and journals the Core network-attachment
   operation with the VM lock subject and explicit online classification so
   execution/replay cannot fall back to the stopped seam if the VM state
   changes. Refusal occurs before journaling or side effects.
2. **Topology and port.** Under nwd's per-network serialization and lock
   ordering, ensure the network topology/firewall and transactionally attach
   the port through `AttachVmNic` with the same canonical
   `<attachment_id>::<network_ref>` identity, tap/MAC/IP/DHCP reservation, and
   per-call rollback/compensation rules already specified for B1. The live
   path may reuse a pre-existing same-port tap only under the existing
   `tap_created` rules and must never delete a pre-existing tap it did not
   create.
3. **Live device step.** The Core runtime calls the owning VMM adapter's
   `add_net` for the exact new NIC id/tap/MAC on the reachable `Running` VMM.
   It must present the device without stopping/restarting the VM, must not
   duplicate an already-present NIC id/MAC, and must observe the resulting
   device state. The stopped-only adapter seam and legacy `add_net` are not
   used.
4. **Config convergence.** After the device is applied, atomically upsert the
   `net` entry into persisted `vm-config.json` (temp write, fsync, rename,
   directory sync, readback verify) so a later respawn preserves the NIC. A
   crash between VMM add-net and config write is recoverable through durable
   operation step evidence: inspection/retry observes the existing VMM device
   and completes the config write idempotently rather than adding a duplicate
   or silently removing a live NIC.
5. **Failure and ambiguity.** Proven pre-device failures roll back the nwd port
   (and any newly reused tap state/DHCP reservation) using the existing
   transactional compensation and typed
   `NetworkAttachmentRollbackFailed` propagation when rollback itself fails.
   A proven `add-net` not-applied failure rolls back the newly created port;
   an ambiguous/lost-reply add-net outcome preserves the port and enters
   `InspectRequired` because the guest may already see the NIC. A failure
   after the device is applied (including a config-write failure) preserves
   the live port and device and surfaces a partial/inspect-required outcome
   for idempotent config convergence; it must not roll back or remove a live
   NIC. No automatic stop/restart, no fallback to stopped mutation, and no
   blind duplicate add-net retry. The durable desired attachment and observed
   device/port truth remain separate until both are proven.
6. **Guest truth.** A successful hotplug exposes the NIC to the guest; the
   guest kernel/network stack must discover and configure it (DHCP or static
   addressing as applicable). Host nwd port existence is not guest-online
   proof. No live detach/replace or guest address configuration automation is
   claimed.

### 5. API, proto, and contract directions

- **Additive wire fields only.** Add the fields in §2.2 and §4.1 with new
  field numbers and comments stating absent-default behavior, required
  companion fields, token names, fail-closed old-peer behavior, and
  design-only/qualification state. Do not reuse or renumber existing fields;
  do not hand-edit generated Rust. Absent `online` retains existing
  stopped/offline semantics. For online resize, absent/empty
  `attachment_id` with `online=true` is invalid; for old peers the field is
  ignored and must fail closed through existing checks. Online disk attach
  needs no new request field for online intent; if implementation needs to
  carry a freshly minted attachment id or the admission classification, use
  an additive ADR-014 field/spec key/Core model field that stays
  absent/default for stopped/offline attach.
- **Explicit capability tokens.** Add the three tokens to the cluster
  compatibility matrix and negotiation/refusal rules, default `false`, not
  advertised by any current build. A token's absence is authoritative and
  refuses before journaling (`FEATURE_UNAVAILABLE`). No support-matrix row may
  claim yes until Phase O4 evidence exists.
- **Core journal and operation model.** Record online intent/attachment
  identity in the canonical request/digest; keep pre-existing
  detached/offline canonical requests byte-compatible; use VM/volume lock
  subjects and existing claim/replay/`InspectRequired`/`GetOperationStatus`
  machinery. If implementation requires new additive Core model fields,
  migrations, or operation observation kinds, they follow ADR-014 and the
  immutable-migration hash pin process.
- **Backend and network contracts.** Update the volume backend contract so
  online grow/attach requires an explicit online binding to the matching active
  attachment, exact size/observation, and no implicit close/unwind of a live
  attachment. Update the network model/dispatch contract for explicit live NIC
  attach intent, nwd transactional port semantics, VMM device observation, and
  stopped-only detach/replace preservation.
- **Control-plane/BFF/UI/CLI admission.** CP/BFF enforce authority, token,
  generation, ownership, class/format, and strict running-state gates before
  journaling. UI/CLI must send explicit online intent only for qualified
  running-VM operations, preserve server refusal codes verbatim, use
  `mutateWithRefresh()` for Web UI mutations, and never offer a control when
  the token/evidence is absent. `chvctl` adds no online verb in this design;
  future online flags must fail closed locally/server-side when the token or
  qualification is absent.

### 6. UX wording and truthfulness

Until qualification and token enablement, existing truthful behavior and
messages stay unchanged:

- running-VM NIC changes remain disabled with
  `stop the VM to change network attachments` / CP
  `stop the VM or wait for live NIC hot-plug`;
- stopped-attached resize keeps its existing stopped-only control and truthful
  notes; online/running/paused/unobserved attached resize is not offered; and
- no UI/CLI claim may say "online resize", "hotplugged", "attached live", or
  "NIC added" merely because a request was accepted or an old binary has a
  dormant field.

Once a token is qualified and enabled:

- running-VM controls show the specific operation and target only when token,
  authority, attachment/device evidence, and positive generation are present;
- pending notes must state that the disk/NIC is **exposed to the instance**
  and that the guest must rescan/detect, grow filesystems, or configure
  addressing; they must not claim guest online/utilization/filesystem growth
  from host state alone;
- partial outcomes show storage-grown/device-pending (or port-created/
  device-pending) distinctly from success; ambiguous outcomes show
  inspect-required and require the existing operator inspection path, not
  automatic retry loops; and
- stale generation conflicts surface as conflicts requiring refresh, not
  silent retry. Server typed refusals and rollback failures are preserved
  verbatim.

### 7. Qualification and rollout gates

This ADR requires separate reviewed implementation changes with their own
evidence. The original O1 design step authorized no implementation; the O2a
online volume-resize, O2b online disk-attach, and O2c live NIC attach subsets
described under Phase O2 are implemented only behind default-false internal
gates without token advertisement or qualification.

- **Phase O1 — contract and schema substrate (this change).** Additive proto
  fields/comments, compatibility tokens documented default-off/unadvertised,
  and contract/spec/ADR updates. No runtime behavior, capability flag, legacy
  handler, release tag, or service/config/data mutation changes. Existing
  stopped/offline/legacy behavior and tests remain pinned.
- **Phase O2 — Core/runtime/stord/nwd implementation behind default-off
  internal/feature gates.** Implement online resize matching-session stord
  claims and `resize_disk`, explicit online disk attach admission/failure
  separation, and live NIC attach path distinct from the stopped seam; add
  durable step/observation and `InspectRequired` behavior; ensure capability
  tokens remain unadvertised/default-off (with online-volume-resize admission
  requiring an exact durable owning-node capability report once O2a lands) and
  old request semantics are unchanged.
  Fake-adapter/unit/integration tests prove no implicit stop/restart, no
  duplicate side effect on replay, correct rollback only on proven-not-applied
  outcomes, session preservation on ambiguity, active-session matching
  failures fail closed, and no legacy fallback. **O2a (2026-12-23)** implements
  only the online volume-resize subset in this phase behind a default-false
  internal CP/BFF gate: additive online carrier/canonical binding,
  stord exact matching-session growth/claim/recovery, runtime storage-then-
  device ordering with durable step events in the existing Core `events` table
  (no new Core migration; additive CP migration
  `0107_node_feature_capabilities.sql` persists durable node capability
  reports), typed storage-grown/device-pending partial with same-operation
  rearm, ambiguous/outcome-unknown inspection, restart inspection, CP partial
  non-terminal handling, and strict BFF/CP ingress/admission capability and
  state refusals without legacy fallback. **O2b (2026-12-24)** implements only
  the online disk-attach subset on the existing `AttachVolume` carrier behind a
  default-false internal CP/BFF gate with explicit `online` + exact safe
  `attachment_id` (no new Core/CP migration; no stopped/next-boot staging under
  online intent; observed device presence; proven-not-applied unwind vs
  ambiguous `InspectRequired`; unadvertised token; no UI/CLI; no qualification).
  **O2c (2026-12-24)** implements only the live NIC attach subset behind a
  default-false internal CP/BFF gate with additive explicit online
  `AttachNetwork` intent (no new Core/CP migration; reuses Core `0017` and CP
  `0107`, plus additive nwd `DetachVmNicRequest.preserve_tap` for reused-tap
  rollback), strict explicit attachment/MAC/complete IPv4 addressing/access-mode
  and desired+observed `Running` validation, nwd transactional port/tap/DHCP
  then VMM `add_net` with observed device and atomic `vm-config.json`
  convergence, proven pre-device rollback with typed
  `NetworkAttachmentRollbackFailed`, ambiguity preserving port/device for
  `InspectRequired`, post-device/config-write failure preserving the live NIC
  for idempotent config convergence, no duplicate `add_net` retry, no
  stop/restart/legacy fallback, stopped-only detach/replace, unadvertised
  `online-nic-attach`, no UI/CLI, and no guest-network or live-KVM qualification
  claim. Online disk attach and live NIC attach remain default-off/unqualified
  pending O3/O4.
- **Phase O3 — bounded nested-KVM lab qualification.** Record evidence against
  pinned Cloud Hypervisor v53.0 with an explicit guest matrix covering:
  - online `/vm.resize-disk` on a running VM with matching virtio disk id,
    exact old/new sizes, guest rescan/capacity observation and filesystem
    growth operator procedure; no-op/retry idempotence; storage-grown/
    device-pending failure; lost-reply/restart inspection; no VM downtime;
  - online `/vm.add-disk` device presentation and guest enumeration; proven
    not-applied unwind; ambiguous preservation; no stopped staging under
    running intent; no VM downtime;
  - online `/vm.add-net` device presentation, MAC/tap/DHCP association, guest
    discovery/configuration, config convergence, rollback on pre-device
    failure, ambiguity inspection, no duplicate NIC/port, no VM downtime; and
  - interaction checks with lifecycle races, stord/nwd/agent restart, and the
    documented limits for snapshot/migration/stopped paths. No qualification
    claim transfers across releases, guests, classes, or storage/network
    variants.
- **Phase O4 — tokens, default-off enablement, UI, CLI, and docs.** The
  2026-12-29 maintainer decision
  ([decision record](../../plans/2026-12-29-wave9-maintainer-decisions.md) §3.3)
  stages enablement per capability after the remaining O3 live evidence;
  `online-volume-resize` is considered first, while `online-volume-attach` and
  `online-nic-attach` remain default-off/unadvertised until their own evidence.
  Only after capability-specific evidence: advertise each token on qualified
  Core agent builds, wire operator enablement/CP allowance/UI/CLI controls per
  qualified capability, ship truthful wording, and update the compatibility
  matrix, mode matrix, cluster API/native/volume/network contracts, runtime
  sequences, OPERATIONS, Cloud Hypervisor reference, and legacy retirement rows
  8/9/16 only with linked evidence (and row 16 only for eventually qualified
  scope). Rows 8 and 16 stay
  Open until their remaining non-local classes, stopped-only/live detach/
  replace gaps, and removal criteria are implemented/qualified or explicitly
  dispositioned. Row 9 stays Open while its remaining legacy effectors
  (including legacy `add_disk`/`resize_disk`/`add_net`) await disposition.
  `#1050` stays OPEN/NO-GO; no stable tag or release-branch/release-asset
  mutation is authorized.

### 8. Open questions and risks

- Cloud Hypervisor `/vm.resize-disk` behavior for guest block-device capacity
  refresh varies by guest/virtio driver and may require guest `rescan`/uevent
  handling; the qualification lane must pin exact v53.0 semantics and
  representative guests rather than claiming universal online growth.
- Whether a paused VM should eventually support device resize/attach is not
  decided; initially only strictly `Running` is qualified and paused fails
  closed.
- Online attach to NFS/qcow2/non-local classes and online detach/replace are
  intentionally out of scope; they need separate backend/network qualifications
  and may require additional sub-tokens.
- Durable step persistence for the storage/device and port/device two-phase
  boundaries may require an additive Core operation step/evidence schema and
  migration; O2a/O2b/O2c currently reuse the existing operation-scoped Core
  `events` table with no new Core migration, and any future schema change still
  needs review against the operation model and the immutable-migration process.
- Recovery/operator inspection evidence must prove whether an ambiguous VMM
  call applied the device without duplicating it; if the VMM cannot prove
  state, the operation remains inspect-required and the guest/filesystem state
  is operator-owned.
- Host capacity/scheduling and long-running guest filesystem growth remain
  operator responsibilities; no overcommit or guest utilization guarantee is
  implied.

## Consequences

### Positive

- Online disk growth, disk attach, and NIC attach get one Core authority,
  explicit additive intent, capability-gated fail-closed behavior, and clear
  storage/device and port/device ordering.
- Matching active-session safety prevents volume-id/disk-id confusion and
  avoids closing or mutating the wrong attachment.
- Existing stopped/offline/legacy behavior remains pinned and truthful until
  implementation and nested-KVM qualification pass.

### Negative and risks

- Implementation requires careful two-step durability/recovery and additive
  Core step evidence; naive retries could duplicate devices or falsely claim
  success.
- Qualification across guests for device exposure/filesystem rescan is costly
  and may limit rollout to a documented guest matrix.
- Until Phase O3/O4 pass, all three features remain unadvertised/unqualified;
  online volume resize, online disk attach, and live NIC attach exist only
  behind default-off internal O2a/O2b/O2c gates and are refused by default, and
  no timeline-derived support claim is made.

## Related documents

- [Legacy authority retirement inventory and rows 8/9/16](../ops/legacy-authority-retirement.md)
- [ADR-050: Retire the Legacy Lifecycle Authority Mode](050-retire-legacy-authority.md)
- [ADR-052: Live VM CPU and Memory Hotplug Reservations and Update Model](052-live-vm-cpu-memory-hotplug-reservations.md)
- [Row 16 volume resize design writeup](../../design/row-16-volume-resize.md)
- [CellHV Core operation model](../cellhv-core-operation-model.md)
- [CellHV Core journal executor](../cellhv-core-journal-executor.md)
- [CHV volume backend contract v1](../contracts/chv-volume-backend-v1.md)
- [CHV network model v1](../contracts/chv-network-model-v1.md)
- [Cluster compatibility matrix v1](../contracts/chv-cluster-compatibility-matrix-v1.md)
- [Cluster API v1](../contracts/chv-cluster-api-v1.md)
- [Mode feature matrix](../ops/mode-feature-matrix.md)
- [Runtime sequences](../ops/runtime-sequences.md)
- [Cloud Hypervisor reference](../ops/cloud-hypervisor-reference.md)
- [ADR-016: Evolve chv-agent into CellHV Core](016-evolve-chv-agent-into-cellhv-core.md)
- [ADR-017: Core Compatibility Invariants](017-core-compatibility-invariants.md)
- [ADR-014: API Evolution and Compatibility](014-api-evolution.md)
