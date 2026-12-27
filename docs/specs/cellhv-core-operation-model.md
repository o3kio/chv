# CellHV Core Operation Model

**Status:** Implemented and production-wired (core-managed and core-native authority modes)  
**Date:** 2026-07-21 (status updated 2026-09-28)  
**Authority:** ADR-016 and ADR-017  
**Phase:** B, slice 2 - transport-neutral mutation application service

## 1. Purpose and boundary

`cellhv-core-operations` is the single transport-neutral application service
for mutations accepted by the `chv-agent` CellHV Core authority. It depends on
the platform-neutral Core types and the one Core store. It has no dependency on
the control plane, a network protocol, Cloud Hypervisor, KVM, `chv-stord`,
`chv-nwd`, libvirt, or an OpenStack model.

This slice durably accepts desired state and manages operation journal state.
It does not execute a VM command, call a provider, inspect a process, prepare an
attachment, change observed state, or route any production API. A future
executor must consume its durable journal; it must not create another operation
authority.

## 2. Submission envelope

The internal `SubmitMutation` envelope contains:

- a caller-selected operation identifier;
- a non-empty idempotency scope and non-empty idempotency key;
- the expected VM resource version;
- durable request metadata (`OperationRequestMetadata`): the non-empty
  requester identity, the caller's non-empty external operation ID, a positive
  request timestamp in Unix milliseconds, and an optional legacy desired
  generation (required to be `>= 1` when present);
- exactly one closed `MutationCommand`: VM lifecycle (`CreateVm`, `UpdateVm`,
  `DeleteVm`, `StartVm`, `StopVm`, `RebootVm`, `PauseVm`, `ResumeVm`),
  volume/network attach-detach (`AttachVolume`, `DetachVolume`,
  `AttachNetwork`, `DetachNetwork`), volume operations (`SnapshotVolume`,
  `CloneVolume`, `DeleteVolume`, `DeleteVolumeSnapshot`, `CreateVolume`,
  `ResizeVolume`, `RestoreVolume`), or VM snapshot/restore (`SnapshotVm`,
  `RestoreSnapshot`).

The durable request is canonical JSON containing both the command and expected
resource version. Its fingerprint is the lowercase SHA-256 digest of that
canonical representation. The store retains the canonical request, fingerprint,
operation, accepted resource version, and `(scope, key)` mapping together.
Fingerprint identity therefore includes mutation content and concurrency
precondition, not the transport encoding or caller-proposed operation ID.

### Durable request metadata columns

`OperationRequestMetadata` is persisted on every operation row in the same
atomic transaction as acceptance (migration
`0004_operation_request_metadata.sql`), in four `operations` columns:

| Column | Nullable | Semantics |
|---|---|---|
| `requested_by` | nullable | Requester identity. Native submits journal the local surface (`core-native-v1`); legacy submits journal the control-plane caller. |
| `external_operation_id` | nullable | Caller's external operation ID (the legacy `operation_id`) or the native `request_id`. |
| `request_unix_ms` | nullable | Unix timestamp in milliseconds when Core received the request. |
| `legacy_generation` | nullable | Legacy desired generation; non-NULL only for legacy provenance rows. |

Rows written before migration 0004 carry NULL in all four columns and are
reconstructed as `request_metadata: None`; these all-NULL (pre-0004) rows are
always accepted, regardless of operation ID prefix. The three non-generation
columns are all-or-nothing: any half-present combination is an integrity failure
on reopen, and a stored `legacy_generation` with none of those columns is a
stray-generation integrity failure. When metadata is present, a row whose
operation ID begins with the `legacy:` prefix MUST also carry a non-NULL
`legacy_generation`; otherwise reopening the store fails closed. Write paths
(`OperationService::submit` and the store's `accept_operation`) reject any
`legacy:` submission whose metadata lacks a legacy generation up front.

There is currently **no invariant forbidding a non-legacy row from carrying a
`legacy_generation`**. The native producer always journals `null` and the legacy
adapter always journals `Some`, but that pairing is a convention (already
encoded in the table's "non-NULL only for legacy provenance rows" semantics
above), not an enforced rule. A non-legacy row carrying a generation is not
rejected.

The all-NULL exemption also has a residual risk: a post-0004 row whose metadata
columns are set to NULL by external tooling reads back identically to a
pre-0004 row (`request_metadata: None`). No current write path can produce such
a row (migrations 0004+ and all submit paths write the columns atomically
together), and SQLite `PRAGMA integrity_check` detects only physical
corruption, never logical NULLing of a column, so this ambiguity is accepted and
documented here rather than hidden.

Replay is fail-closed with respect to metadata: `OperationRequestMetadata` is
validated before idempotency resolution, so a semantically-idempotent retry
carrying malformed metadata (empty requester, non-positive timestamp, or a
value over one of the input caps below) is rejected with `invalid_argument`
rather than replayed. `OperationRequestMetadata::validate()` enforces defensive
input caps: `requested_by` and `external_operation_id` are at most 1024
characters, `request_unix_ms` must not exceed the year-9999 millisecond ceiling
(`MAX_REQUEST_UNIX_MS`, the maximum representable `SystemTime` in most
runtimes), and a present `legacy_generation` must fit SQLite's signed 64-bit
storage range.

## 3. Replay before state inspection

Submission computes the canonical request and resolves `(scope, key)` before
reading current VM state. An exact replay returns the original operation and
accepted resource version even when the first acceptance changed the VM version
or a later accepted delete tombstoned the VM. Reuse of the same scoped key with
a different fingerprint or canonical request fails as an idempotency conflict.

Only a previously unseen key proceeds to desired-state validation and the
atomic store transaction. This ordering is required: reading current state
first would incorrectly reject a valid retry after the original mutation had
already committed.

## 4. Desired-state acceptance

Acceptance performs no external side effect. It atomically records the desired
VM definition or delete tombstone, resource-version reservation, accepted
operation, idempotency mapping, and `operation.accepted` event.

- Create requires expected version 1, definition version 1, and unknown
  observed power state.
- Update requires definition version `expected + 1`, preserves observed power
  state, cannot change requested power state, and mutates only `compute` plus
  optional operator metadata (`display_name`, `description`, `labels`).
  Hypervisor tuning is immutable except for the coherent hugepage policy pair
  described below; identity, boot, attachment topology, cloud-init, vsock, and
  all other tuning fields remain refused, and attachment topology changes use
  the dedicated attach/detach commands. Acceptance journals `metadata_only`
  for every compute-unchanged update (metadata changed or complete no-op) and
  `compute_changed` only when compute differs, outside `operation.request`.
  - **Hugepage tuning update contract (ADR-055 slice 2, implemented).**
    Accepted `UpdateVm` may change only the coherent hugepage pair
    (`hypervisor_tuning.memory_hugepages` and
    `hypervisor_tuning.memory_hugepage_size_bytes`) and only for a non-live VM
    whose observed state is `Created`, `Stopped`, or `Failed` with no live VMM
    ownership and no in-flight lifecycle, migration, restore, or snapshot
    operation. Every live-VMM state, including `Running` and `Paused`, plus
    `Unknown`/transient `Starting`/`Restarting`/`Reconcile`, is refused typed
    `HUGE_PAGE_UPDATE_REQUIRES_STOPPED` (`ChvError::Precondition`) before
    persistence or VMM mutation; all other hypervisor tuning fields remain
    immutable. Core acceptance validates the definition and transition, then
    writes the updated definition and the hugepage reservation delta in the
    same `BEGIN IMMEDIATE` transaction under the node-local serialized
    admission lock with a fresh host probe. Enabling or changing an effective
    hugepage policy requires fresh OK inventory, a supported size/default
    hstate, alignment (`memory_bytes` a positive exact multiple of the size),
    and free capacity; disabling/clearing to false clears the size and needs no
    probe. Missing/stale/non-OK inventory, unsupported size/default, and
    capacity exhaustion refuse before any desired-state or journal write with
    `HUGE_PAGE_INVENTORY_UNAVAILABLE`, `HUGE_PAGE_SIZE_UNSUPPORTED`, and
    `HUGE_PAGE_CAPACITY_EXHAUSTED` respectively. Every VMM-materializing path
    (`CreateVm`, start/resume/reboot, restore, and migration standby) also
    revalidates hugepage admission in the node-local serialized materialization
    critical section with a fresh host probe and Core `BEGIN IMMEDIATE`, refusing
    `HUGE_PAGE_CAPACITY_EXHAUSTED` before any VMM materialization even when
    concurrent stopped VMs passed acceptance earlier. Free-page admission is
    derived from runtime live-VMM ownership evidence, never from durable
    `observed_power_state` alone: stale `Running`/`Paused` rows with a
    dead/missing VMM (including start respawn, fresh restore, and
    `restored_paused`/`restore_intent` dead retries) must still prove fresh
    free pages, while a runtime-proven live VMM may reuse its start/reboot/
    resume allocation. The legacy adapter
    enforces the same observed-state and immutability boundary; direct legacy
    apply/create paths outside the Core admission authority refuse hugepage
    policy typed `FEATURE_UNAVAILABLE` before persistence or VMM effects.
    Acceptance classification journals `HugepagePolicyChanged` when only the
    hugepage pair changed.
- Start, stop, pause, and resume change only requested power state (start and
  resume set `running`, stop sets `stopped`, pause sets `paused`) and advance
  the resource version. Reboot sets requested state to running while reserving
  a new version.
- Delete records a tombstone and retains operation history.
- Stale-version and validation failures leave no operation, mapping, event, or
  version reservation.

### Online attachment/resize intent (ADR-053; O2a volume-resize, O2b disk-attach, and O2c live NIC attach default-off)

[ADR-053](adr/053-online-volume-and-network-attachment.md) defines online
extensions for running VMs: attached volume growth via `ResizeVolume`,
disk add/attach via the existing `AttachVolume`, and new NIC attach via
`AttachNetwork`. No new operation authority or parallel executor is
introduced. O2a implements the online `ResizeVolume` carrier and
execution path, O2b implements online disk attach on `AttachVolume`, and O2c
implements live NIC attach on a distinct `AttachNetwork` online branch, each
behind an internal default-false gate. For O2a, when online, the
canonical request binds `online`, `attached_vm_id`, and exact `attachment_id`
(absent/default offline requests stay byte-compatible), volume+VM lock
subjects apply, and durable step evidence reuses the existing operation-scoped
`events` table (no new Core migration; additive CP migration
`0107_node_feature_capabilities.sql` persists durable node capability reports).
Same-operation retry of typed
storage-grown/device-pending (`RESIZE_STORAGE_GROWN_DEVICE_PENDING`) revalidates
the exact carrier size/claim and retries only the device step; ambiguous/
outcome-unknown claims remain inspect-required; new different-size operations
are refused until resolved; restart classifies in-flight online resize for
inspection with no automatic retry loop. The agent does not advertise the
compatibility token; CP/BFF admission requires the owning node's exact durable
capability report (empty/stale/malformed fails closed), and no nested-KVM
qualification is claimed; default online requests remain refused. O2b adds
additive explicit online intent and exact safe `attachment_id` on the existing
`AttachVolume` carrier (no new Core/CP migration), strict local raw `data`/
clean detached/desired+observed `Running` validation, observed VMM device
presence, no stopped/next-boot staging under online intent, proven
`AttachDiskNotApplied` unwind vs ambiguous preservation, and fails closed
before journaling without an exact durable `online-volume-attach` capability
report. O2c adds additive explicit online intent on `AttachNetwork` (no new
Core/CP migration; reuses Core migration `0017` and CP
`0107_node_feature_capabilities.sql`), strict explicit
attachment/MAC/complete IPv4 addressing/access-mode and desired+observed
`Running` validation, nwd transactional port/tap/DHCP then VMM `add_net` with
observed device and atomic `vm-config.json` convergence, proven pre-device
rollback with typed `NetworkAttachmentRollbackFailed`, ambiguity preserving
port/device for `InspectRequired`, post-device/config-write failure preserving
the live NIC for idempotent config convergence, no duplicate `add_net` retry,
no stop/restart/legacy fallback, stopped-only detach/replace, and fails closed
before journaling without an exact durable `online-nic-attach` capability
report. None of these default-off slices advertises a token or claims UI/CLI,
live-KVM, guest-filesystem, or guest-network qualification. The target
contract for all three operations is:

- online intent is explicit (`ResizeVolumeRequest.online`/`attachment_id`,
  `AttachNetworkRequest.online`; `AttachVolume` is classified online when the
  target is strictly Running) and default false/absent preserves existing
  stopped/offline canonical requests and behavior;
- accepted online operations are Core-journaled with the VM (and volume, for
  resize) as lock subjects, existing claim/replay/`InspectRequired` behavior,
  durable step evidence, and strict capability-token gating before journaling;
- `AttachVolume` remains the single dynamic disk-attach command; online intent
  must reject VMM `NotFound` instead of staging next-boot config, while the
  stopped path keeps its staging behavior;
- `AttachNetwork` online intent must be a distinct branch from the stopped-only
  stopped-VM seam; live detach/replace are not introduced; and
- no online operation may stop/restart the VM or downgrade to legacy effectors.
  Partial and ambiguous outcomes are typed and require retry inspection; no
  automatic destructive rollback or false success is allowed.

The O2a/O2b/O2c paths above are implemented only behind default-off internal
gates; no online capability is advertised or qualified, and stopped/offline
command and journey semantics remain unchanged. Production enablement still
requires Phase O3 qualification and Phase O4 token/UI/CLI/documentation work.

## 5. State transitions and retry bound

The implemented operation transition graph is:

```text
accepted -> running(token T) -> succeeded (fenced by T)
                             -> failed (fenced by T)
                             -> unsupported (fenced by T)
```

An accepted operation starts with attempt count zero and a fixed maximum of
three attempts. `claim_attempt` commits `running`, increments the attempt count,
persists a caller-supplied attempt token, and emits `operation.running` before
any future executor may perform an external side effect. Replaying the same
token is idempotent and does not increment the attempt count. A different token
cannot claim a running operation. Success, failure, and post-claim unsupported
outcomes compare-and-set against the active token, so a stale worker cannot
finish another worker's attempt. Terminal operations reject every claim.

Success, failure, and unsupported require a prior running claim. Requests whose
capability is known to be unsupported must be rejected before durable
acceptance. A terminal write commits exactly one status and correlated event:
`operation.succeeded`, `operation.failed`, or `operation.unsupported`. Success
may have a canonical result and no error; failed and unsupported require a
canonical error and have no result. Terminal states are immutable.

## 6. Restart classification

On restart, the store returns only accepted and running operations in stable
`(accepted_at, operation_id)` order. The application service classifies them:

| Durable state | Classification | Meaning |
|---|---|---|
| accepted | `Ready` | no attempt was claimed |
| running without a recovery-assessment marker | *(excluded)* | in flight in the live process; claimed by this process's executor and never re-classified |
| running with a recovery-assessment marker | `InspectRequired` | the owning process is gone; operator inspection must resolve the operation |
| any terminal state | `Terminal` | classifier result for an explicitly supplied operation; terminal rows are omitted from the incomplete list |

The recovery-assessment marker is the durable boundary between "in flight
here" and "stuck". Composition writes it exactly once at process start
(`classify_restart_interrupted_operations`, before the executor can claim) and
when the executor abandons an ambiguous claim or finish; re-running startup
classification with identical evidence is idempotent across crash loops. The
journal entry surface (`/v1/operations`) carries the latest assessment, so
operators discover stuck operations as `running` **plus** a recovery
assessment, distinct from in-flight operations.

Classification does not itself retry, inspect runtime reality, mark failure,
or assume whether a prior side effect occurred. Resolution of an
`InspectRequired` operation is a destructive-recovery transition
(`resolve_inspect_required`): it terminal-persists the operation under the
stored attempt token, is replay-idempotent by evidence fingerprint, and is
exposed to operators through the agent's node-scoped gRPC surface.
Re-adoption and ambiguous-outcome retry policy belong to Phase C recovery and
must use ownership evidence.
The restart projection does not expose the opaque active token. The store uses
it only inside token-fenced execution and assessment transactions; transport
handles, restart records, events, and ordinary operation responses do not
expose it. No API
currently supersedes an active attempt token. Such an API may be added only
with the Phase C ownership-inspection proof in the same bounded change.

A claim result distinguishes `Acquired` from `Replay`. Only `Acquired`
authorizes the caller to cross the external side-effect boundary. `Replay`
resolves a previously ambiguous claim response and never authorizes another
effect. Terminal writes persist the completing token; replaying the exact token,
status, result, and error returns a completion replay, while every mismatch
conflicts.

## 7. Dependencies and authority guards

The crate may depend only on `cellhv-core-types`, `cellhv-core-store`, and
serialization/error utilities. The architecture guard rejects dependencies on
control-plane crates, cloud-platform models, runtime/provider crates, and a
second durable authority. Protocol adapters must construct the submission
envelope and call this service; they must not issue SQL or implement their own
journal.

## 8. Explicitly pending

Wired since this slice: production native and legacy API routing, production
executor composition, Cloud Hypervisor lifecycle calls, NodeCache import, and
storage/network provider execution (see `cellhv-core-journal-executor.md` and
`cellhv-core-legacy-grpc-adapter.md`). Still pending:

- request authorization on the native and legacy surfaces;
- durable execution-step population and observed-state updates;
- process recovery, ownership transitions, and automatic ambiguous-outcome
  retry (the operator `InspectRequired` resolution is shipped);
- backup/restore and T2 disposable-host evidence;
- libvirt, OpenStack, and O3K compatibility qualification.

The Phase B exit gate, T2 acceptance, and compatibility
claims remain open regardless of these T1 operation tests.
