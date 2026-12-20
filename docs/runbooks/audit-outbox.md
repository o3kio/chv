# Runbook: Audit Outbox

**Scenario:** the transactional audit outbox is not draining. A
privileged mutation that adopted the outbox has committed, but its
`audit_log` row is still `pending`, so the admin audit API does not show
it yet.

**Severity:** **SEV-3** by default — evidence is **delayed, not lost**.
Escalate when an active security investigation needs the missing
window, or when the same database problem is affecting the request path.

**Automation level:** dispatch, retry, lease reclamation, and pruning of
old dispatched rows are automatic. There is **no dead-letter and no
attempt ceiling**: the dispatcher retries forever. This runbook covers
detection, triage, and safe restart. It promises no manual data-loss
recovery path we cannot honour.

## Adoption and residual status (#706)

The transactional outbox is adopted **per write**, not per surface. The
normative classification with code anchors is
[`docs/specs/component/audit-log.md` § Adoption and residual
status](../specs/component/audit-log.md#adoption-and-residual-status-706-1056);
this section is the operator-facing view and states the same set.

**Outbox-backed today: every audited state-mutating BFF/operator/control-plane HTTP route and all 43 adopted gRPC RPCs (all 35 non-shim
`LifecycleService` RPCs, the 5 reconcile RPCs, and the 3 enrollment
RPCs).** On these paths a pending row means the mutation **committed**
and its evidence row is waiting for the dispatcher. The response was
normally 2xx, but a committed mutation whose final response was later
patched to a non-2xx (e.g. a downstream failure) keeps its pending row
too — with `outcome`/`status_code` rewritten to match; see the patch
note below. Deterministic outcomes are pre-stamped on the ticket before
enqueue where known: monitoring-agent claim `success`/`201`,
force-release `success`/200, migration-cancel outcomes
(`Requested`/`AlreadyRequested` 202, `AlreadyTerminal` 200, `NotFound`
404), bootstrap-token seed `success`/200, legacy logout `success`/200,
and storage-export registry mutations (`success`/`201` create,
`success`/200 replace/delete). The middleware still patches any later
mismatch on a pending row and logs a warning if dispatch already won.

Adopted BFF/operator/CP routes: `POST /v1/users/{create,update,delete}`,
`/v1/tokens/{create,revoke}`, `/v1/networks/{create,update,delete,mutate}`
(network lifecycle start/stop/restart), `/v1/vms/{create,delete,resize,mutate}`
(all actions, including `migrate`), `/v1/vms/import` (final transaction),
`/v1/vms/:vm_id/export`, `/v1/vms/snapshots/{create,restore,delete}`,
`/v1/volumes/{create,delete,mutate,clone,snapshot,restore-snapshot,delete-snapshot,reclaim-clone-target}`,
`/v1/nodes/{mutate,enroll,revoke-certificate}`,
`/v1/monitoring/agents/{claim,revoke,rotate,reset}`,
`/v1/auth/{change-password,logout}`,
`/v1/images/{import,delete}`,
`/v1/vm-templates` (create, delete, clone),
`/v1/cloud-init-templates` (create, delete),
`/v1/quotas/{create,:user_id}` (create/update/delete),
`/v1/settings/hypervisor` / `/update` / `/apply-profile` (and
`/apply-profile/:id`),
`/v1/monitoring/alert-rules/{create,update,delete}`,
`/v1/monitoring/alerts/{acknowledge,silence}`,
`/v1/monitoring/notifications/test`,
all `/v1/architectures/{create,update,archive,validate,check-fleet,import-yaml,plan,destroy-plan,discard-plan,apply,destroy,drift}`
mutations, and NetBox `config/{upsert,delete}`, `export/dry-run`,
`export`, and `runs/retry`; plus control-plane
`POST /admin/volumes/:id/lease/force-release`,
`POST /admin/migrations/:id/cancel`, `POST /internal/bootstrap-token`,
`POST /api/v1/auth/logout`, `POST`/`PUT`/`PATCH /admin/storage/exports`,
and `DELETE /admin/storage/exports/:export_id`. For the storage-export
registry, the successful registry write and its outbox row commit in one
`BEGIN IMMEDIATE` transaction; conflicting identity changes, deletes refused
for live volume references, and not-found no-ops commit neither and appear only
as direct failed rows. Tombstone-only export retirement commits the cleared
tombstone `export_ref` and registry delete with its outbox row in that same
transaction.

Adopted gRPC RPCs: `EnrollNode`, `RotateNodeCertificate`, and
`ReportBootstrapResult`; `ApplyNodeDesiredState`, `ApplyVmDesiredState`,
`ApplyVolumeDesiredState`, `ApplyNetworkDesiredState`, and
`AcknowledgeDesiredStateVersion`; and all 35 non-shim `LifecycleService`
RPCs (`CreateVm`, `ResizeVm`, `PowerButtonVm`,
`StartVm`/`StopVm`/`RebootVm`/`PauseVm`/`ResumeVm`/`DeleteVm`,
`PauseNodeScheduling`/`ResumeNodeScheduling`/`DrainNode`/`EnterMaintenance`/`ExitMaintenance`/`RemoveNode`,
`AttachVolume`/`DetachVolume`/`ResizeVolume`/`CloneVolume`,
`SnapshotVolume`/`RestoreVolume`/`DeleteVolumeSnapshot`,
`SnapshotVm`/`RestoreSnapshot`/`MigrateVm`,
`AddDisk`/`RemoveDevice`/`AddNet`/`ResizeDisk`/`CoredumpVm`,
`StartNetwork`/`StopNetwork`/`RestartNetwork`,
`UpdateOverlay`/`SendGratuitousArp`).

**Enrollment specifics.** For `RotateNodeCertificate` and
`ReportBootstrapResult` the outbox row commits with the single mutation
transaction. For `EnrollNode`, `commit_enrollment` runs one
`BEGIN IMMEDIATE` transaction that consumes the one-time bootstrap token,
upserts the node, inventory, and version, performs optional legacy VTEP
registration (best-effort, failure logged) and optional fabric-identity
registration, and enqueues the outbox row last. A pending row therefore
means the **entire enrollment commit** (token consumption, state, and
evidence) committed. An outbox enqueue/commit failure rolls the token
consumption and all state back, so the token remains retryable unless it
was independently refused. Certificate issuance still happens before the
transaction: a concurrent token loser or rolled-back commit can leave
minted-but-uncommitted certificate material discarded and never trusted;
there is no token-consumed-without-a-row gap for a clean rollback. A
crash during certificate issuance before the transaction leaves no
enrollment state and no row, and the token remains unused.

**Reconcile specifics.** Each `Apply*DesiredState` RPC commits the row
with its **desired-state write** (the fragment upsert). The convergence
event appended afterwards is a separate commit: a crash between the two
leaves the desired-state change and its evidence row durable with no
`events` row, and a late event-append failure patches the
already-committed row to a non-2xx outcome.
`AcknowledgeDesiredStateVersion` commits the row with the observed-state
acknowledgement; the operation-status update and the event that follow
are separate commits with the same residual shape. A missing
observed-state row fails the acknowledgement before the commit, so no
outbox row exists and the failed request appears only in `audit_log`.

**Lifecycle specifics (node transitions).** `PauseNodeScheduling`,
`ResumeNodeScheduling`, `DrainNode`, `EnterMaintenance`, and
`ExitMaintenance` commit the row with the **intent write**
(`set_scheduling_paused`, `set_drain_intent`, or
`set_state_preserving_policy`). A pending row here means: the node's
scheduling/drain/maintenance state change **committed**, and its evidence
is queued. These are synchronous control-plane-only controls: the
operation stays `Pending` through the intent and required membership
write, then terminalizes `Succeeded` synchronously with no agent dispatch
and no `Accepted` row (P5-L1). Their `operations` row and
`OperationStarted` event commit **earlier** and are not coupled: a crash
between them and the intent leaves no state change and **no row**
(pre-existing window), and a crash after the intent commit but before
synchronous completion leaves the applied state and a
`success` row with a possibly stale `Pending` operation that a retry
completes truthfully (including legacy `Accepted` or
`Failed/DISPATCH_FAILED` rows). Fresh-id retries from the BFF/WebUI
(empty `meta.operation_id` with the auto-generation handoff) atomically
reuse the newest retryable `Pending`/legacy `Accepted`/`Failed` row for
the same node and control instead of minting a duplicate; an explicit
`meta.operation_id` with the auto-generation handoff resolves its exact
`request:<id>` key instead. A legacy row with no generation gets one
reserved and recorded in the same reuse transaction while the key stays
resolvable, and reuse checks the node's durable desired generation in the
transaction and allocates a strictly newer generation for a reused
retryable row whose recorded generation is missing or not newer (and
refreshes an older recorded generation on a fixed-key replay while keeping
strict terminal status and failure fields immutable) so
`node_desired_state.desired_generation` never regresses. Reuse also
revalidates node liveness in the transaction and reactivates a legacy
retryable `Failed` row to active `Pending` so a concurrent removal
terminalizes it `Failed/NODE_REMOVED`. After the state writes and audit
commit succeed every remaining stale retryable sibling row for that
node/control is reconciled `Succeeded`; fresh-id auto retries never reuse
or rewrite strict terminal rows (`Succeeded`, `Rejected`, `Cancelled`,
`Stale`, `Conflict`, `Failed/NODE_REMOVED`), while an explicit fixed-key
replay may only backfill or refresh the recorded generation (status and
failure fields stay immutable). The five handlers serialize on a
process-wide lock across service clones so an in-process retry cannot
complete another handler's in-flight `Pending` row before its required
writes are known committed (this lock is not cross-process; single-writer
control-plane deployment is assumed). An already-applied retry (`DrainNode`
on an already-Draining node or `EnterMaintenance` on an already-Maintenance
node) re-applies/verifies its required membership write when applicable,
reconciles stale retryable rows, and returns the newest recorded operation
id (including a strict terminal history row) instead of a synthetic id; a
synthetic id is returned only when no row exists.

An intent failure (e.g. pause/resume on a node with no
`node_desired_state` row) rolls the enqueue back and writes exactly one
direct failed row; no pending row appears. A required follow-up
membership write failure fails an active/requested operation truthfully
(`Failed/INTENT_PERSISTENCE_FAILED`) and patches the committed outbox row
to `failed` with the error's non-2xx status; the applied intent state and
its evidence remain. A `DrainNode` request or already-draining retry whose
`allow_workload_stop=true` path fails to journal a `StopVm` reconciles every
retryable row for that node/control under one store transaction fenced on
durable node liveness. On a live node each transitioned row gets a guarded
`Failed/DRAIN_BLOCKED` update with its own `OperationFailed` event (strict
terminal rows unchanged, no claimable row left behind) and the call returns
409. If removal is observed before the scan, for an empty scan, or between
the scan and a row update, `Failed/NODE_REMOVED` wins: retryable rows
including legacy `Failed` rows become `Failed/NODE_REMOVED`, no
`DRAIN_BLOCKED` event is emitted, no claimable row is left behind, and the
call returns 404 `NODE_NOT_FOUND`. Either failure branch changes no node
state, so it enqueues no outbox row and the adapter records the one direct
failed audit row (live-node `DRAIN_BLOCKED` gRPC FailedPrecondition maps to
412; removed-node `NODE_NOT_FOUND` maps to 404).

**Volume snapshot specifics.** `SnapshotVolume`, `RestoreVolume`, and
`DeleteVolumeSnapshot` commit the row with the **intent write**
(`set_volume_snapshot`: `snapshot_op = create`/`restore`/`delete` plus
`snapshot_name` and the owning `snapshot_operation_id`). Snapshot-family
accepts are serialised per volume: a second accept while another
operation's marker is live is refused (409/ALREADY_EXISTS) and writes
nothing, and a replay of a non-retryable terminal operation
(`Succeeded`/`Rejected`/`Cancelled`/`Stale`/`Conflict`, or
`Failed/NODE_REMOVED`) writes no marker state; a retryable `Failed` (e.g.
`INTENT_PERSISTENCE_FAILED`) is re-accepted only when the operation type,
volume, and canonical `snapshot_name` match, and must persist its intent,
re-conflicting while another live owner holds the marker. Replaying a
caller-supplied `meta.operation_id` (set by direct gRPC callers; the BFF and
`chvctl` do not set it) with a different RPC, volume id, or canonical
`snapshot_name` is refused before any marker, outbox, operation-status, or
correlation write (the journaled `OperationStarted` event and the adapter's
direct failed 409 audit row still happen), naming the journaled operation
type, volume, and recorded vs requested name; a legacy NULL `correlation_id`
row is backfilled only when the requested name matches the volume marker's
recorded name for that operation (or no name is recorded). A NULL-correlation
replay with no marker name or another owner's marker still falls through to
that backfill; only a marker-proven different name is refused. The marker
write itself binds `snapshot_name` to the operation's recorded
`correlation_id` in the same transaction, so a concurrent NULL-correlation
replay loser cannot diverge the marker from the operation. That store-binding
refusal returns the same 409 and likewise leaves the operation row and marker
untouched: no terminal status and no failed audit row. Both the fast guard's
early refusal and this store-binding refusal are non-terminalising; only the
per-volume live-owner refusal terminalises the refused operation as
`Failed/INTENT_PERSISTENCE_FAILED`. A pending row here
means the snapshot intent
**committed** and its evidence is queued. Their `operations` row and
`OperationStarted` event commit **earlier** and are not coupled: a crash
between them and the intent leaves no state change and **no row**
(pre-existing window), and a crash after the intent commit but before the
operation status update leaves the applied intent and a `success` row
with a possibly stale operation status. A `Deleting` tombstone refuses
the patch inside the write transaction, so a non-crash conflict after the
journal produces exactly one direct failed row (409) and **no pending
row**, with the volume row unchanged.

**VM power specifics.** `StartVm`, `StopVm`, `RebootVm`, `PauseVm`,
`ResumeVm`, and `DeleteVm` commit the
row with the **intent write** (`set_vm_power_state`). A pending row here
means the VM's desired power state **committed** and its evidence is
queued. Their `operations` row and `OperationStarted` event commit
**earlier** and are not coupled: a crash between them and the intent
leaves no state change and **no row** (pre-existing window), and a crash
after the intent commit but before the operation status update leaves the
applied power state and a `success` row with a possibly stale operation
status. An intent failure (e.g. a start for a VM that does not exist)
rolls the enqueue back and writes exactly one direct failed row; no
pending row appears. The BFF's `POST /v1/vms/mutate` gets the same
guarantee for its `start`, `stop`, `poweroff`, `restart`, `pause`, `resume`,
and `delete` actions (the in-process adapter passes the request ticket into
the same service methods); its `migrate` action is adopted too (see below).

**Volume intent specifics.** `AttachVolume`, `DetachVolume`,
`ResizeVolume`, and the BFF `POST /v1/volumes/mutate` actions commit the
row with the **volume intent write** (`set_volume_attachment` or
`set_volume_resize`). A pending row means the attachment or resize
intent **committed**. A `'Deleting'` tombstone refuses the patch inside
the same transaction (one direct 409 row, no pending row). The operation
row and `OperationStarted` are earlier, separate commits, so a crash
between them and the intent leaves no state change and no row.

**Clone specifics.** `CloneVolume` and the BFF `POST /v1/volumes/clone`
commit the row with `materialize_clone_target`: a fresh target's
`volumes` row, source re-read, `volume_desired_state` intent, and the
outbox row are one transaction. A pending row means the target
**materialized** and its evidence is queued. A pure idempotent replay
(the operation was already created and the target already matches)
writes no state and enqueues nothing; that replay request appears as one
direct row instead, which is correct because no state changed. A replay
whose earlier attempt crashed between the operation journal INSERT and
the target transaction finds the target absent, materializes it, and
enqueues inside that same transaction — so even that recovery write is
coupled.

**VM snapshot/migrate specifics.** `SnapshotVm`, `RestoreSnapshot`,
`MigrateVm`, and the BFF `POST /v1/vms/mutate` `migrate` action commit
the row with the **operation acceptance**
(`accept_if_pending_adopted` / `accept_operation_adopted`). A pending row
means the operation transitioned to `Accepted` and its evidence is
queued. The `operations` INSERT and `OperationStarted` event are
**earlier**, separate commits: a crash between them and acceptance
leaves the original journal-without-evidence window. A `MigrateVm`
`Pending` replay runs the same guarded `Pending`→`Accepted` transition
and enqueue in one `BEGIN IMMEDIATE` transaction (enqueue failure rolls
the status back; crash after commit leaves the pending evidence row). A
pure already-`Accepted` snapshot/restore/migrate replay performs no
guarded update, enqueues nothing, and is recorded once on the direct
path because no state changed. The BFF `vms/snapshots/create` handler
inserts the `vm_snapshots` tracking row and evidence in one transaction
before dispatch; a definite dispatch rejection deletes the row and the
middleware patches the pending evidence to failed/500, while an ambiguous
dispatch failure keeps the failed row as a retryable pointer. The BFF
`vms/snapshots/delete` handler couples the `vm_snapshots` row DELETE
(artifact removal runs first, so a crash in between leaves the row and
its cleanup pointer intact).

**Row 4 Core-managed VM snapshot restore specifics.** For a Core-managed
node (exact `core-managed` authority resolved from durable VM placement),
the BFF `/v1/vms/snapshots/restore` route parses `snapshot_id` and optional
`expected_generation` before dispatch, rejecting malformed/out-of-range
generations as `BadRequest` and resolving the VM from the stored snapshot
row (it does not read `vm_id`). The control plane still commits the operation
acceptance with `accept_if_pending_adopted`/`accept_operation_adopted`: the
operation row and `OperationStarted` commit earlier, and acceptance/enqueue is
one `BEGIN IMMEDIATE` transaction. A pure already-`Accepted` Core restore
replay writes no acceptance update and enqueues no evidence (recorded once on
the direct path), and a terminal `Succeeded` replay returns the original
operation without probes or writes. Core restores journal
`expected_generation`, `desired_generation`, and `dispatch_node_id`, store the
bare source dispatch payload in `operations.correlation_id`, and use the
generation-derived idempotency key (`source=<source>` discriminator) with the
operation-id/natural-observation replay keys, and are excluded from the legacy
copy lane. The runtime's durable
`restore-marker.json` phases are agent-local recovery state and do not create
extra outbox rows. A definite dispatch rejection follows the existing
failed-row behavior; an ambiguous/lost Core dispatch response reconciles via
the Core journal/`GetOperationStatus` without redispatch and preserves
evidence. Legacy-authority restore keeps the unchanged direct-CH path
(`expected_generation = NULL`).

**Remaining lifecycle and network specifics (#1056).** `CreateVm`,
`ResizeVm`, `PowerButtonVm`, `StartNetwork`, `StopNetwork`, and
`RestartNetwork` commit the outbox row with the **desired-state intent**
write (`upsert_vm`, `set_vm_resources`, `set_vm_power_state`, or
`set_network_status`) via `persist_intent_and_accept_adopted`. The BFF
`POST /v1/networks/mutate` `start`/`stop`/`restart` actions pass the
request ticket in-process to the same three network methods. A pending
row means the intent **committed**. The operation row and
`OperationStarted` event commit earlier; the later `Accepted` status
update is separate, so a crash after the intent commit but before that
update leaves the applied intent and a `success` row with a possibly
stale operation status. An intent failure rolls the outbox row back and
writes one direct failed row.

`AddDisk`, `RemoveDevice`, `AddNet`, `ResizeDisk`, `CoredumpVm`,
`UpdateOverlay`, and `SendGratuitousArp` commit the outbox row with the
**guarded operation acceptance** (`accept_operation_adopted`). Their
journal INSERT and `OperationStarted` event commit earlier; an
already-accepted replay performs no guarded update, enqueues nothing,
and is recorded on the direct path. `CoredumpVm` may backfill its
dispatch payload before acceptance.

**Monitoring-agent specifics (#1056).** The four operator browser routes
`POST /v1/monitoring/agents/claim`, `/revoke`, `/rotate`, and `/reset`
commit the outbox row with the **claim insert, agent status update,
rotation-pending flag, or conflict clear** in one `BEGIN IMMEDIATE`
transaction (`MonitoringAgentRepository::issue_claim`, `revoke_agent`,
`set_rotation_pending`, `clear_conflict`). The plaintext claim token is
returned only after that commit, so an outbox failure rolls the claim
back and never exposes a token. The claim handler pre-stamps the ticket
with `success`/`201` before enqueue, so a dispatcher that runs
immediately after commit writes the correct status; the middleware still
patches any later mismatch on a pending row (or logs that dispatch
already won). The
service's separate `events` journal rows (`monitoring_agent.claim_issued`
etc.) are best-effort appends after the commit and are **not**
`audit_log` evidence; their failure does not fail the adopted route.
`POST /v1/monitoring/agents` remains read-shaped and unrecorded; the
`/monitoring/v1/*` guest enroll/ingest/rotate endpoints are
machine-to-machine transport outside the browser audit surface.

**Direct-evidence-only / non-mutating paths (no outbox row by design,
except the two admin exceptions below).**
These paths do not change durable local state, so there is no mutation
transaction to couple to. They are not an "unclosed audited mutation"
residual. Two no-change admin routes are deliberate outbox-committing
exceptions rather than direct-evidence-only: `POST
/admin/migrations/:id/cancel` commits a pre-stamped outbox row for every
outcome (including `NotFound`, `AlreadyRequested`, and `AlreadyTerminal`),
and `POST /admin/volumes/:id/lease/force-release` commits a fresh pending
outbox row on its idempotent replay/no-live-lease path:

- **Read-shaped requests (not recorded):** HTTP reads and read-shaped
  POSTs including `/v1/vms`, `/v1/tasks`, `/v1/audit-log`,
  `/v1/audit-log/export`, `/v1/cloud-init-templates/:id/render`,
  `/v1/quotas/check`, `/v1/quotas/:id/usage`,
  `/v1/architectures/{validate-yaml,generate-yaml,list,get,versions/list,runs/list}`,
  NetBox `config/get`/`runs/list`/`runs/get`, and `POST
  /v1/monitoring/agents`.
- **Fences/stubs:** BFF `/v1/backups/*` and control-plane legacy
  `/api/v1/backup-jobs*` answer 501 without mutating state; legacy
  `/api/v1/install/bootstrap` and `/api/v1/install/repair` are
  status-only stubs. Their direct row is probe/failure evidence.
- **Unknown non-safe fallback:** unmatched `/v1/*`, `/api/v1/*`,
  `/admin/*`, or `/internal/*` writes fail closed into a direct 404 row
  so probing leaves a trace; no route or state mutation ran.
- **gRPC `LifecycleService` shims/relay:** `CreateVolume`, `DeleteVolume`,
  and `ApplyNetworkPolicy` are unconditional `Unimplemented` no-mutation
  shims; `ResolveInspectRequiredOperation` is an operator relay through
  `node_egress` with no local CP database mutation. One direct row each.
- **Excluded/read-only gRPC services and `/monitoring/v1/*`:**
  `InventoryService`, `TelemetryService`, `MonitoringService`
  (`IngestNodeMetricBatch`), `VolumeLeaseServer` (durable lease table),
  `PingVmm`, `ProbeVolumeArtifact`, `GetOperationStatus`, and
  `ObserveVolumeGeneration` are outside the audited mutation surface;
  `/monitoring/v1/*` guest enroll/ingest/rotate is machine-to-machine
  transport outside the browser audit middleware.
- **Login:** `POST /v1/auth/login` and `POST /api/v1/auth/login` are
  excluded by design.
- **No-op/idempotent branches:** pure clone replay, already-`Accepted`
  snapshot/migrate replay, no-field-change architecture update, idempotent
  discard, cached drift with no write, and absent/deleted-user logout
  write no state and use one direct row (no state to lose). **Exceptions:**
  migration cancel (all outcomes) and force-release idempotent replay
  commit a pre-stamped/new pending outbox row even though no state
  changes.
- **Denials and failed-before-commit requests:** auth/interceptor denials
  and requests that fail or roll back before commit leave no state changed
  and use one direct row. Handler-level migration-cancel outcomes
  (including `NotFound`, `AlreadyRequested`, and `AlreadyTerminal`) are not
  direct-row cases: they commit a pre-stamped outbox row for every
  outcome.
- **Interceptor-denial rows (`denial_audit.rs`):** direct writer on a
  bounded (1024) queue; a full channel drops new events and increments
  `chv_grpc_denial_audit_dropped_total{cause="full"}`. A clean shutdown
  closes the receiver and drains **all** queued events losslessly,
  logging `drained` (no fixed 64-event cap). Events racing after close
  are rejected with `cause="closed"`; write failures during the flush
  are counted/logged without panicking. The control plane waits up to 5 s
  on clean shutdown; a hard kill or aborted 5 s drain loses at most the
  queued remainder uncounted (≤1024 plus one in-flight row). Treat these
  counters as evidence gaps, not proof of a quiet boundary.

`EventType::Audit` rows in the `events` journal (alerting, certificate
revocation, NetBox projection, notification delivery, monitoring agent)
are not `audit_log` rows and are best-effort/outside this runbook's
recovery surface. `log_mutation` in the BFF is tracing-only, not durable
evidence.

**Additional #1056 slice specifics.** BFF auth change-password/logout,
image/template/cloud-init/quota/hypervisor mutations, alerting
rule/incident/notification mutations, architecture and NetBox mutations,
node enroll/revoke, export, reclaim, and the CP admin/internal/legacy
mutations all commit their local database mutation and evidence in one
transaction; migration cancel commits a pre-stamped outbox row for every
outcome (including `NotFound`/`AlreadyRequested`/`AlreadyTerminal`) and
force-release commits a fresh pending row on idempotent replay. Alert rule update/delete fold active-incident retirement
and notification outbox writes into that transaction. Architecture
plan/check-fleet/drift/validate and NetBox config/dry-run/export/retry
are single transactions; apply/destroy commit the apply-run row and
evidence together, with later plan-status/topology/operation commits as
audit-correct/journal-incomplete residuals. Export performs filesystem
copy/tar before its final `vm_exports` + evidence transaction (a crash
before commit can leave an unreferenced export directory, never a
committed row without evidence; transaction failure removes it). Node
enroll commits DB evidence before the non-SQLite cache-file removal;
revocation's auxiliary `events` append is best-effort. BFF
`POST /v1/nodes/revoke-certificate` sets subject `node`/`node_id`;
`/v1/networks/mutate` sets `network`/`network_id`; monitoring-agent
claim sets `monitoring_agent`/`vm_id`.

**Crash consequence, by class.**

| Class | Crash after the mutation commits, before evidence | Crash at/before the commit |
|---|---|---|
| Outbox-backed mutation | the row is in `audit_outbox`; replayed exactly once after restart | neither the mutation nor the row exists |
| Direct no-op/failed/denial/non-mutating (except migration cancel and force-release replay, which are outbox-backed) | no state mutation exists to lose; at worst the direct row is missing after a hard crash | no mutation; a returned failure writes one failed row |
| No emitter | the mutation is durable and **no row exists at any point** | no mutation; no row in either case |

A live insert failure (process still running) is not silent: a successful
BFF mutation is replaced with 500 `AUDIT_LOG_WRITE_FAILED`, a successful
gRPC mutation returns `INTERNAL`, and both increment their
`*_audit_write_failures_total` counter. That converts "lost row" into a
visible failure, but it does not retract or replay anything.

**Not covered by the outbox.**

- **No automatic HA / no second dispatcher.** `audit_outbox` and `audit_log`
  live in the active control-plane SQLite database. Only one active writer and
  dispatcher may run. ADR-051/E14 active-passive replication with manual
  fenced promotion is design-only: it may eventually replicate the audit
  tables into a passive, non-serving store, but that replica never dispatches
  or serves without promotion, and no replication is implemented or claimable
  today. Until it ships, disk loss or database corruption loses the mutation
  and its evidence together with no replay path, and the 60 s lease only
  recovers rows across a process restart on the active host. Multi-host
  control-plane automatic HA remains unsupported; ADR-029 P1 transport is
  implemented and lab-exercised, but unqualified and unsupported.
- **Multi-commit residuals.** The lifecycle `operations`/
  `OperationStarted` commits precede the coupled intent or guarded
  acceptance; the later `Accepted` status update and the reconcile event
  append/operation-status update follow the coupled write; monitoring-
  agent `events` journal rows are best-effort appends after the
  committed mutation. A crash between those commits leaves a partial
  mutation with no row, or a correct row with a stale/incomplete
  journal. `EnrollNode` itself is atomic across token consumption, state,
  and outbox; only certificate issuance and per-node credential preparation
  precede its transaction (a refused/rolled-back enrollment can leave
  minted/prepared-but-uncommitted material, discarded and never trusted).
- **No-emitter writers.** The migration reaper and the node-local
  daemons (`chv-stord`, `chv-nwd`) have no `audit_log`/`audit_outbox`
  reference. Their only record is the journal, session table, or daemon
  logs; a crash changes nothing because no row was ever attempted.
- **Login is excluded by design.** `POST /v1/auth/login` and
  `POST /api/v1/auth/login` write no row; that is a scoping decision,
  not an outbox gap.
- **A stuck outbox delays, never loses.** No dead-letter and no attempt
  ceiling: a wedged dispatcher leaves rows `pending` forever (SEV-3,
  see §1). Pending rows are never pruned.

A non-zero `chv_audit_outbox_pending` on a build without this adoption
(or with no adopted traffic) means something wrote the table out of
band — investigate before assuming adoption.

## What exists where

| Piece | Location |
|---|---|
| `audit_outbox` (plumbing: pending/dispatched rows) | operational database (`[database] url`, default `sqlite:///var/lib/chv/controlplane.db`) |
| `audit_log` (the evidence table) | same database |
| Dispatcher worker | inside `chv-controlplane`, spawned at boot next to the audit retention worker |
| Configuration | `/etc/chv/controlplane.toml`, `[audit]` (`outbox_dispatch_interval_secs`, `outbox_retention_days`) |
| Admin read surface | `POST /v1/audit-log`, `POST /v1/audit-log/export` — reads `audit_log` only; pending outbox rows are never exposed |

Both tables live in the **active** control-plane database. Only one active
writer/dispatcher exists; ADR-051/E14 active-passive replication is
design-only and would store encrypted artifacts on a passive, non-serving
peer that never dispatches. No replication, automatic failover, or second
dispatcher exists today; the 60 s lease recovers rows across a process restart
only, and until replication ships disk loss loses the mutation and its
evidence together (see [Adoption and residual status](#adoption-and-residual-status-706)).

A pending outbox row is **not** evidence that the mutation failed. On an
adopted route it means the mutation committed — the caller normally
already got its 2xx — and the evidence row has not been written to
`audit_log` yet.
Evidence is delayed, not lost. A non-2xx final response on an adopted
route is patched into the pending row (`outcome`/`status_code`) before
dispatch; if the dispatcher wins that race the row keeps its commit-time
`success` prediction and the control plane logs the mismatch with the
`outbox_id`.

## 1. Signals

| Metric | Type | Meaning | Alert |
|---|---|---|---|
| `chv_audit_outbox_pending` | gauge | rows currently `pending` | page if `> 0` for 10 minutes |
| `chv_audit_outbox_oldest_pending_ms` | gauge | age of the oldest pending row | page if `> 600000` (10 min) |
| `chv_audit_outbox_dispatched_total` | counter | pending rows converted into `audit_log` rows | rate should track adopted mutation volume |
| `chv_audit_outbox_dispatch_failures_total` | counter | failed claim/complete attempts (retried forever) | investigate a sustained increase |

The gauges are refreshed by the dispatch pass (default every second).
`chv_bff_audit_write_failures_total` and
`chv_grpc_audit_write_failures_total` still cover the **direct** insert
fallback and are not outbox signals.

Dispatcher logs use `target: "audit"`:

```sh
journalctl -u chv-controlplane | grep -E 'audit outbox|SQLITE_BUSY'
```

A pass that dispatches rows logs `audit outbox dispatch pass completed`;
per-row failures log the `outbox_id`, `attempts`, `next_attempt_ms`, and
`last_error`. There is no per-pass log line otherwise. A healthy or empty
outbox emits no outbox log lines at any level **except** routine prune
notices when retention-aged dispatched rows are removed (and the
debug-level pending summary, which requires `pending > 0`), so silence —
or only occasional prune notices — is normal.

## 2. Triage

**Step 1 — is anything actually pending, and how old?**

```sh
sqlite3 /var/lib/chv/controlplane.db \
  "SELECT status, COUNT(*), MAX(attempts) FROM audit_outbox GROUP BY status;"

sqlite3 /var/lib/chv/controlplane.db \
  "SELECT outbox_id, attempts, created_at_ms, next_attempt_at_ms, \
          substr(last_error,1,200) \
   FROM audit_outbox WHERE status = 'pending' \
   ORDER BY next_attempt_at_ms ASC LIMIT 20;"
```

`created_at_ms` is epoch milliseconds. A pending row is delayed
evidence; do not delete it.

**Step 2 — is the dispatcher running?**

Check the service and the logs:

```sh
systemctl status chv-controlplane
journalctl -u chv-controlplane --since '15 min ago' | grep 'audit outbox'
```

No dispatch or error lines is normal when nothing is pending; the only
routine line is the occasional prune notice. A repeating
`SQLITE_BUSY` warning means another writer is holding the database; the
worker backs off 250 ms → 5 s per pass and keeps retrying.

**Step 3 — why did dispatch fail?**

`last_error` shows the head of the queue. Typical causes:

| `last_error` | What it means | Action |
|---|---|---|
| contains `database is locked` / code 5 / 517 | SQLite write contention (`SQLITE_BUSY`) | find the long-running writer; dispatch resumes on its own |
| `database or disk is full` | disk full | free space; the row stays pending and retries |
| `UNIQUE constraint failed: audit_log.audit_id` | an `audit_log` row already owns the pre-minted id | **do not delete evidence rows**; escalate to the incident lead and check for a duplicate/manual replay |
| `unparseable payload` | outbox row corrupt (should be impossible; payload is validated at enqueue) | preserve the row and escalate; it will retry forever |
| no row errors, but `pending` never drops | worker not mounted, process unhealthy, or clock skew | restart safely (step 4) |

**Step 4 — restart safely.**

```sh
sudo systemctl restart chv-controlplane
```

A restart is safe and self-healing:

- the dispatcher runs an immediate pass at startup (tokio's interval
  fires once immediately), so post-crash replay starts within a second;
- in-flight claims carry a **60 s lease**; rows claimed by the old
  process become due again when the lease expires, with no reaper and
  no manual unstick;
- dispatch is **exactly-once per outbox row** (one transaction inserts
  the `audit_log` row and marks the outbox row `dispatched`), so a
  restart cannot double-write or strand a half-completed row.

**Step 5 — confirm recovery.**

```sh
sqlite3 /var/lib/chv/controlplane.db \
  "SELECT status, COUNT(*) FROM audit_outbox GROUP BY status;"

# Every dispatched outbox row must have exactly one evidence row.
sqlite3 /var/lib/chv/controlplane.db \
  "SELECT COUNT(*) FROM audit_outbox o \
   LEFT JOIN audit_log a ON a.audit_id = o.audit_id \
   WHERE o.status = 'dispatched' AND a.audit_id IS NULL;"
# expected: 0
```

`chv_audit_outbox_pending` should fall to 0 and
`chv_audit_outbox_dispatched_total` should increase.

## 3. Gap in the trail

If an investigation needs a specific mutation's row **now**:

1. Find the pending row by timestamp/actor/resource. The actor, action,
   path, and outcome are inside the row's already-redacted `payload`;
   the row is the same content the dispatcher will insert.
2. Treat that payload as evidence for the investigation, but state that
   it is **not yet in the admin audit API** until dispatch succeeds.
3. Do not copy pending rows into `audit_log` by hand. A manual insert
   with the same pre-minted `audit_id` makes the dispatcher's retry
   fail with a UNIQUE conflict forever; use the dispatcher.
4. Record the outbox `outbox_id` and `audit_id` in the incident notes so
   the eventual `audit_log` row can be correlated.

Direct-evidence paths (denials, failed-before-commit, and no-state-change
no-op/non-mutating paths — excluding migration cancel, whose every
outcome commits a pre-stamped outbox row, and force-release idempotent
replay, which commits a fresh pending outbox row; the complete
classification is in
[Adoption and residual status](#adoption-and-residual-status-706)) insert
their row after the handler returns with no retry. No state mutation is
lost on those paths; a hard crash can drop only the evidence row for a
no-op/denial. The outbox cannot detect or recover rows that were never
enqueued, but every audited state-mutating path enqueues inside its
mutation transaction.

For `EnrollNode` specifically: if the trail has no row for an enrollment
attempt at all, check whether the bootstrap token was consumed (the
`bootstrap_tokens.used_at` column) and whether a node/inventory row
exists. With #1056 those commits and the outbox row are one transaction,
so a consumed token with node/inventory rows but no audit row should
mean an out-of-band/external database edit or pre-#1056 data — check
`chv_grpc_audit_write_failures_total` and the failed-request row; a
consumed token with no node row is not expected and should be escalated
(possible out-of-band write or pre-#1056 crash). Certificate issuance
before the transaction can leave minted material that was never
committed; that material is not trusted and does not consume the token.

For the node transitions specifically: a **denied** request always
leaves a direct `denied` row — a missing row is never a denial. Both the
WebUI/chvctl path (`POST /v1/nodes/mutate`) and the gRPC path are
outbox-coupled on #1056 builds. Check `operations` for a still-`Pending`
`PauseNodeScheduling`-style row with its `OperationStarted` event and no
matching `node_desired_state` change (the journal-only crash window), and
remember that a crash after the intent leaves a `Pending` row that a
retry completes synchronously to `Succeeded` (legacy `Accepted` or
`Failed/DISPATCH_FAILED` rows also complete on retry; no agent dispatch
is involved). Also check `chv_grpc_audit_write_failures_total` / the
`AUDIT LOG WRITE FAILED` error log for a failed direct insert. If the
state change *is* present but the row missing, check `audit_outbox` for
a pending row before concluding evidence was lost.

For the volume snapshot family specifically: a **denied** request
always leaves a direct `denied` row — a missing row is never a denial.
Both the WebUI/chvctl paths (`POST /v1/volumes/snapshot`,
`/v1/volumes/restore-snapshot`, `/v1/volumes/delete-snapshot`) and the
gRPC path are outbox-coupled on #1056 builds. Check `operations` for a
still-`Pending` `SnapshotVolume`-style row with its `OperationStarted`
event and no matching `volume_desired_state` snapshot-op change (the
journal-only crash window), and `chv_grpc_audit_write_failures_total` /
the `AUDIT LOG WRITE FAILED` error log for a failed direct insert. If
the intent *is* present but the row missing, check `audit_outbox` for a
pending row before concluding evidence was lost. A direct failed 409
row has three causes: a `Deleting` tombstone refused the patch (the volume
row is unchanged); another snapshot-family operation still owns the
volume's in-flight marker (the accept is refused with ALREADY_EXISTS and
writes nothing); or a caller-supplied `meta.operation_id` replay whose
snapshot-family RPC, volume id, or canonical `snapshot_name` does not match
the journaled operation (also ALREADY_EXISTS, nothing written, original
operation unchanged). A legacy NULL `correlation_id` row is backfilled and
re-accepted only when the requested name matches the volume marker's
recorded name for that operation (or no name is recorded).

A dispatched row is indistinguishable from a direct one in `audit_log`;
for `outbox_retention_days` (default 7) you can join
`audit_outbox.audit_id` to prove a row was outbox-coupled.

## 4. Configuration

```toml
[audit]
outbox_dispatch_interval_secs = 1   # >= 1; staleness bound (default 1 s)
outbox_retention_days = 7           # 1..=365; dispatched rows only
```

Defaults are safe and inert for non-mutating/direct-evidence paths. The
worker is always mounted; there is no enable switch, because an empty
outbox is a valid steady state. Changing either value requires a restart.

Retention prunes up to 5,000 **dispatched** rows per pass. Pending rows
are never pruned, regardless of age.

## 5. Change-risk notes (PR 1 plumbing + PR 2 BFF + PR 3a/3b/3c/4 gRPC)

- **Audit loss / double-write (BFF):** the check-or-insert composition is
  what keeps this safe on adopted routes: a present outbox row suppresses
  the direct insert, an absent one takes the direct path, and a failed
  check after a committed enqueue skips the direct insert rather than
  risk a duplicate. The BFF integration suite covers adopted success,
  rollback, crash-before-middleware, injected post-commit 500, unadopted
  routes, and the oversized-actor fail-closed case.
- **Audit loss / double-write (gRPC enrollment, reconcile, and
  lifecycle):** the adapter mints a per-request
  `outbox_id`/`audit_id` (UUIDv4, never from the wire) and applies the
  same check-or-insert in `finish_audited`. A
  committed outbox row suppresses the direct insert; a missing row takes
  the direct path (denied, rolled back, or unadopted); a failed check
  consults the request's committed flag, set by the service once its
  final transaction committed the enqueue, and skips the insert rather
  than risk a duplicate. The adoption tests cover one dispatched row per
  adopted RPC, a service that enqueues and then fails (exactly one row,
  `finalize_pending` rewrites its outcome/status — removing the patch
  fails the test), the failed/denied direct row with no outbox row,
  crash replay, an unadopted lifecycle RPC, and the oversized-payload
  rollback. Rows are stamped at enqueue (not request start), so a
  pending row's timestamp is the commit attempt. The reconcile tests
  additionally pin a stale-generation rollback (no outbox row, no
  desired-state change, one direct failed row) and a missing
  observed-state row on `AcknowledgeDesiredStateVersion` (one direct
  404 row, no outbox row).
- **`EnrollNode` atomicity (#1056, supersedes PR 3a):**
  `commit_enrollment` puts token consumption, node/inventory/version
  upserts, optional legacy VTEP/fabric registration, and the outbox
  enqueue in one `BEGIN IMMEDIATE` transaction (enqueue last). A token
  refusal or enqueue/commit failure rolls all of it back, including the
  token consumption, so there is no token-consumed-without-a-row gap.
  Certificate issuance still precedes the transaction; minted-but-
  uncommitted material can be discarded on refusal/rollback but is never
  trusted. The service does a read-only token preflight before issuance
  to avoid minting for obviously invalid/reused/expired tokens; the
  authoritative consume remains inside the transaction.
- **Reconcile multi-commit risk (PR 3b):** each `Apply*DesiredState`
  couples only its desired-state write. The convergence event append (and
  for `AcknowledgeDesiredStateVersion` the operation-status update) is a
  later, independent commit. A crash in between leaves the state change
  and its evidence durable but the journal incomplete — the same partial
  mutation that existed before, now with the audit row present rather
  than lost. A late journal failure returns an error and patches the
  already-committed row to `failed`/500; the evidence is not retracted.
  This is per-write coverage, not a claim that the whole RPC is atomic.
- **Lifecycle multi-commit risk (PR 3c):** the five node transitions
  couple only the intent write. Their `operations` INSERT and
  `OperationStarted` event are earlier, independent commits: a crash
  between journal and intent leaves **no state change and no audit row**
  (the pre-existing window, unchanged); a crash after the intent commit
  but before the synchronous `Succeeded` completion leaves the applied
  state and its `success` row with a possibly stale `Pending` operation
  that a retry completes truthfully (P5-L1; no `Accepted` row is created
  for agent dispatch). An intent failure keeps the existing `Failed`
  journal and writes exactly one direct failed row; the intent
  transaction and its enqueue roll back. Journal-anchoring these RPCs
  was rejected because it would produce a false `success` row for a state
  change a later crash prevented. The same residual applies
  to the #1056 intent-anchored `CreateVm`, `ResizeVm`, `PowerButtonVm`,
  and network start/stop/restart RPCs; the #1056 acceptance-anchored
  disk/device/network/overlay/ARP RPCs have their journal INSERT and
  `OperationStarted` event before the coupled acceptance.
- **Lock scope (PR 3a):** the PR 3a adopted store methods take an
  optional outbox row and open a transaction only when one is present;
  `register_fabric_identity` already had a transaction, and the rotation
  compare-and-swap / bootstrap-result upsert gain a transaction around
  the mutation statement plus the outbox INSERT. The transaction is held
  for the store call only (never across certificate minting or transport
  work), so no new lock ordering is introduced.
- **Lock scope (PR 3b):** `upsert_vm`, `upsert_volume`, and
  `upsert_network_with_exposures` already held their desired-state
  transaction, so only the extra INSERT is new.
  `set_state_preserving_policy` and the four observed-state
  acknowledgements gain a transaction around the mutation statement plus
  the outbox INSERT on the adopted path. The transaction never spans the
  convergence event append or the operation-status update.
- **Lock scope (PR 3c):** `set_scheduling_paused` and `set_drain_intent`
  take an optional outbox row. `set_state_preserving_policy` already took
  one in PR 3b (it also serves `ApplyNodeDesiredState`); PR 3c changed
  only that adopted branch's transaction mode, from a deferred `begin()`
  to `BEGIN IMMEDIATE`, so the reconcile RPC gets the same mode. With a
  row these methods wrap the single intent statement plus the outbox
  INSERT in `begin_with("BEGIN IMMEDIATE;")`; without one they keep the
  original autocommit statement byte-for-byte. The lock is held for one
  extra INSERT and never across the operation-status update or any
  transport work. The **other** PR 3a/3b adopted store methods still open a
  deferred `begin()` (same atomicity, busier first statement under
  contention): `BEGIN IMMEDIATE` is the discipline of the BFF outbox paths
  converted for #706 (all but `vms/import`, which keeps its pre-existing
  transaction) and these intent methods, not a repo-wide rule.
- **Lock scope (PR 4):** `set_volume_snapshot` takes an optional outbox
  row. It always wraps the single intent UPSERT in
  `begin_with("BEGIN IMMEDIATE;")`, and enqueues the outbox INSERT inside
  that transaction when a row is present; the no-audit path uses the same
  transaction with no enqueue. Its `'Deleting'`-tombstone check runs on the
  **same connection inside that transaction** (a connection-taking
  helper shared with the pool-level form, so the conflict semantics are
  identical). The pool-level helper would acquire a *second* connection
  while the first still holds the `BEGIN IMMEDIATE` write lock. That
  costs a connection per in-flight adopted mutation — the shipped
  configs allow four, so concurrent mutations can stall waiting for one
  — and on SQLite's shared-cache in-memory test database the second
  connection's read blocks on the held write lock. Running the check on
  the held connection needs no extra connection and observes exactly
  the row state the patch saw.
- **#1056 lifecycle/network/monitoring-agent slice:** the remaining
  listed lifecycle RPCs (`CreateVm`, `ResizeVm`, `PowerButtonVm`,
  `AddDisk`, `RemoveDevice`, `AddNet`, `ResizeDisk`, `CoredumpVm`,
  `StartNetwork`, `StopNetwork`, `RestartNetwork`, `UpdateOverlay`,
  `SendGratuitousArp`), the BFF `/v1/networks/mutate` twins, and the four
  monitoring-agent operator routes are outbox-coupled as summarized
  above. Monitoring-agent `events` journal rows stay best-effort after
  the commit and are not audit evidence. The BFF middleware now checks
  both outcome and status code (`final_response_differs`), so a
  committed route whose final status differs from the ticket's
  prediction (for example `201 Created` on claim or a failed final
  middleware status) patches the pending row's records; if dispatch
  already won the race the mismatch is logged and the commit-time
  prediction remains.
- **Non-mutating direct paths:** read-shaped POSTs, the backup fence,
  install stubs, unknown-path fallbacks, the three `Unimplemented`
  lifecycle shims, and the `ResolveInspectRequiredOperation` relay
  perform no local CP state mutation and insert one direct row (or are
  unrecorded/read-shaped). The `/monitoring/v1/*` guest
  enroll/ingest/rotate transport and the excluded machine/read-only gRPC
  services are outside the operator audit surface. Denied and
  failed-before-commit requests stay direct by design because no state
  changed, except migration cancel (all outcomes, including
  `NotFound`/`AlreadyRequested`/`AlreadyTerminal`, commit a pre-stamped
  outbox row) and force-release idempotent replay (commits a fresh pending
  outbox row). All audited state-mutating routes/RPCs (including reclaim,
  export, images, templates, alerting, auth, architectures, NetBox,
  certificate revocation, and `/admin/*`, `/api/v1/*`, `/internal/*`
  mutations) are outbox-coupled.
- **Lock scope (PR 2):** `users`/`tokens` mutations that were autocommit
  single statements are now wrapped in
  `begin_with("BEGIN IMMEDIATE;")` so the mutation and the outbox INSERT
  commit together. The write lock is held for one extra INSERT; no new
  lock ordering is introduced. `networks/update` and `networks/delete`
  already held a transaction, so only the INSERT is new there;
  `networks/create`'s transaction pre-existed but its mode was converted
  from a deferred `begin()` to `BEGIN IMMEDIATE` in PR 2, so it now takes
  the write lock at `BEGIN`; `vms/import` likewise keeps its existing
  transaction.
- **Oversized actor (PR 2, NIT 5):** adopted sites fail closed. A payload
  over the store's 16 KiB bound is not truncated; enqueue fails, the
  mutation transaction rolls back (the caller sees a 500 and no state
  change), and the middleware records the failed attempt once on the
  direct path. Only a pathologically long `actor_username` can reach the
  bound.
- **Verification scope:** the crash window is proven deterministically by
  integration tests, not by a real process kill: an adopted handler that
  commits with the middleware never running (the crash made static) is
  replayed exactly once by the dispatcher, and a commit failure after a
  successful enqueue leaves neither the mutation nor the outbox row. The
  gRPC adoption suite does the same for the enrollment and reconcile
  RPCs and also pins the post-commit-failure patch path (one row,
  rewritten outcome/status; removing `finalize_pending` fails it). The
  PR 3c lifecycle tests add per-RPC dispatch reuse, intent-failure
  journal preservation with one direct failed row, crash replay, the
  patch path, and the oversized-payload rollback, plus a store-level
  deferred-FK commit-failure test for the scheduling intent. The PR 7
  wiring tests assert per family (volume resize, clone, node pause,
  migrate) that the BFF adapter actually threads the request's coupling
  into the service, so dropping it cannot pass as a green test, and an
  acceptance-enqueue failure is proven to roll the status back. The
  #1056 suite adds per-RPC success/outbox/dispatch/no-replay coverage for
  the fourteen newly exercised lifecycle RPCs, deterministic crash replay
  and enqueue-failure rollback for each, shim/relay direct-row coverage,
  atomic `EnrollNode` commit/crash/rollback/refusal tests, monitoring-
  agent pending/crash/no-replay/`201`-patch/`404`/rollback/best-effort-
  event/plaintext-before-commit tests, BFF delete/remaining-lifecycle
  route tests, and denial-writer lossless drain (>64 queued), post-close
  rejection, dedupe, and write-failure tests. The design's `SIGKILL`
  end-to-end test (long dispatch interval, kill, restart) is **not
  implemented yet** and is a follow-up; this runbook does not claim one.
- **Migration:** `0071_audit_outbox.sql` is additive (one table, two
  indexes). No backfill, no change to `audit_log`. It runs through the
  normal startup migrator; disk-full remains the only new startup
  failure class, identical to every other migration.
- **Throughput:** at most 128 rows/pass at 1 pass/s, far below SQLite
  write throughput. Dispatched rows are pruned after
  `outbox_retention_days` (default 7); outbox size is bounded by mutation
  volume × dispatch lag.
- **Interaction with #762 (#1056 shutdown change):** the interceptor-
  denial writer still inserts directly into `audit_log` (no mutation
  transaction to couple to). A clean shutdown now closes the receiver and
  drains every queued event losslessly, logging `drained`, instead of
  flushing at most 64 and counting the rest as `cause="shutdown"`.
  Events racing after close are rejected with `cause="closed"`; drain
  write failures are counted/logged without panicking. The container
  waits up to 5 s on clean shutdown and aborts the writer after the
  budget (or on listener failure); a hard kill or aborted drain still
  loses the queued remainder uncounted (≤1024 plus one in-flight row),
  which remains an accepted evidence gap.
