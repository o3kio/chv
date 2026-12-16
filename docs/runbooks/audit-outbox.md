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
status](../specs/component/audit-log.md#adoption-and-residual-status-706);
this section is the operator-facing view and states the same set.

**Outbox-backed today: 24 BFF routes and 30 gRPC RPCs.** On these paths a
pending row means the mutation **committed** and its evidence row is
waiting for the dispatcher. The response was normally 2xx, but a
committed mutation whose final response was later patched to a non-2xx
(e.g. a downstream middleware failure) keeps its pending row too — with
`outcome` and `status_code` rewritten to match; see the patch note below.

Adopted BFF routes: `POST /v1/users/create`, `/v1/users/update`,
`/v1/users/delete`, `/v1/tokens/create`, `/v1/tokens/revoke`,
`/v1/networks/create`, `/v1/networks/update`, `/v1/networks/delete`,
`/v1/vms/create`, `/v1/vms/delete`, `/v1/vms/resize`,
`/v1/vms/mutate` (all actions, including `migrate`),
`/v1/vms/snapshots/create`, `/v1/vms/snapshots/restore`,
`/v1/vms/snapshots/delete`, `/v1/volumes/create`, `/v1/volumes/delete`,
`/v1/volumes/mutate`, `/v1/volumes/clone`, `/v1/volumes/snapshot`,
`/v1/volumes/restore-snapshot`, `/v1/volumes/delete-snapshot`,
`/v1/nodes/mutate`, and the final transaction of `POST /v1/vms/import`.

Adopted gRPC RPCs: `EnrollNode`, `RotateNodeCertificate`, and
`ReportBootstrapResult`; `ApplyNodeDesiredState`, `ApplyVmDesiredState`,
`ApplyVolumeDesiredState`, `ApplyNetworkDesiredState`, and
`AcknowledgeDesiredStateVersion`; `PauseNodeScheduling`,
`ResumeNodeScheduling`, `DrainNode`, `EnterMaintenance`,
`ExitMaintenance`, and `RemoveNode`; `SnapshotVolume`, `RestoreVolume`, and
`DeleteVolumeSnapshot`; `AttachVolume`, `DetachVolume`, `ResizeVolume`,
and `CloneVolume`; `SnapshotVm`, `RestoreSnapshot`, and `MigrateVm`; and
`StartVm`, `StopVm`, `RebootVm`, `PauseVm`, `ResumeVm`, and `DeleteVm`.

**Enrollment specifics.** For `RotateNodeCertificate` and
`ReportBootstrapResult` the outbox row commits with the single mutation
transaction. For `EnrollNode` it commits with the **final** fail-closed
write of the sequence (fabric-identity registration when the node
reports a key, otherwise the version-history append): the one-time
bootstrap-token consumption, the node row, and the inventory row commit
earlier. A pending row therefore means "the enrollment's final write
committed, evidence is queued". The inverse is **not** true: the token
can be consumed and a crash can leave a pending-less, partially applied
enrollment with no row at all. That gap is a documented residual risk,
not something the outbox table can show.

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
is queued. Their `operations` row and `OperationStarted` event commit
**earlier** and are not coupled: a crash between them and the intent
leaves no state change and **no row** (pre-existing window), and a crash
after the intent commit but before the operation status update leaves the
applied state and a `success` row with a possibly stale operation status.
An intent failure (e.g. pause/resume on a node with no
`node_desired_state` row) rolls the enqueue back and writes exactly one
direct failed row; no pending row appears.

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
(`accept_if_pending_adopted`). A pending row means the operation
transitioned to `Accepted` and its evidence is queued. The `operations`
INSERT and `OperationStarted` event are **earlier**, separate commits: a
crash between them and acceptance leaves the original journal-without-
evidence window. An already-accepted snapshot/restore replay performs no
guarded update, so it enqueues nothing and is recorded on the direct
path. The `MigrateVm` replay branch performs its own guarded re-accept
directly (not through the adopted enqueue), so it is also recorded on
the direct path. The BFF
`vms/snapshots/delete` handler couples the `vm_snapshots` row DELETE
(artifact removal runs first, so a crash in between leaves the row and
its cleanup pointer intact).

**Still direct-write (crash window open).** These paths insert the
`audit_log` row after the handler/RPC returns, with no retry. They never
appear in `audit_outbox`. The outbox-backed BFF routes are the 24 listed
above; every other audited BFF mutation is direct-write. Notable groups:

- BFF VM lifecycle: `/v1/vms/:vm_id/export` (the filesystem copy and
  `vm_exports` writes are not one pure-database transaction).
- BFF images/templates: `POST /v1/images/import`, `/v1/images/delete`,
  template create/delete/clone (`/v1/vm-templates*`), and cloud-init
  template create/delete (`/v1/cloud-init-templates*`; `.../render` is
  read-shaped and unrecorded).
- BFF alerting: `POST /v1/monitoring/alert-rules/{create,update,delete}`,
  `/v1/monitoring/alerts/{acknowledge,silence}`. Their `events` rows are
  journal entries, not `audit_log` rows.
- BFF auth: `POST /v1/auth/change-password`, `/v1/auth/logout`.
- BFF guest-agent browser routes: `/v1/monitoring/agents/*`.
- BFF backup fence: `/v1/backups/*` (answers 501).
- All remaining `/v1/*` mutations, for example `/v1/networks/mutate`,
  `/v1/architectures/*`, and `/v1/nodes/revoke-certificate` (the last also
  appends an `events` row).
- Every other audited HTTP mutation: `/admin/*`, `/api/v1/*`,
  `/internal/*`, and the unknown-path fail-closed arm.
- gRPC `LifecycleService` RPCs not listed as adopted: `CreateVm`,
  `ResizeVm`, `PowerButtonVm`, `AddDisk`, `RemoveDevice`, `AddNet`,
  `ResizeDisk`, `CoredumpVm`, the network lifecycle RPCs,
  `UpdateOverlay`, `SendGratuitousArp`,
  `ResolveInspectRequiredOperation`, and the `CreateVolume`,
  `DeleteVolume`, `ApplyNetworkPolicy` `Unimplemented` shims.
- Interceptor-denial rows (`crates/chv-controlplane-service/src/denial_audit.rs`):
  direct writer on a bounded (1024) queue. There is no mutation
  transaction to couple to. Queued denials are lost on a hard kill, and
  a full/closed channel drops new events; both are counted by
  `chv_grpc_denial_audit_dropped_total{cause=...}`. A clean shutdown
  flushes 64 and counts the rest as `cause="shutdown"`; an aborted
  writer loses at most the queued remainder uncounted. Treat these
  counters as evidence gaps, not proof of a quiet boundary.

`EventType::Audit` rows in the `events` journal (alerting, certificate
revocation, NetBox projection, notification delivery, monitoring agent)
are not `audit_log` rows and are outside this runbook's recovery surface.

**Crash consequence, by class.**

| Class | Crash after the mutation commits, before evidence | Crash at/before the commit |
|---|---|---|
| Outbox-backed | the row is in `audit_outbox`; replayed exactly once after restart | neither the mutation nor the row exists |
| Direct-write | the mutation is durable and the row is **never written**; no retry, no replay source | no mutation; a real crash leaves no row, a returned failure writes one failed row |
| No emitter | the mutation is durable and **no row exists at any point** | no mutation; no row in either case |

A live insert failure (process still running) is not silent: a successful
BFF mutation is replaced with 500 `AUDIT_LOG_WRITE_FAILED`, a successful
gRPC mutation returns `INTERNAL`, and both increment their
`*_audit_write_failures_total` counter. That converts "lost row" into a
visible failure, but it does not retract or replay anything.

**Not covered by the outbox.**

- **No HA, single host.** `audit_outbox` and `audit_log` live in the
  same control-plane SQLite database on one host. There is no
  replication, failover, or second dispatcher; the 60 s lease only
  recovers rows across a process restart on that host. Disk loss or
  database corruption loses the mutation and its evidence together, and
  no code path can replay it. Multi-host control-plane HA/replication
  remains unsupported. ADR-029 P1 transport is implemented and
  lab-exercised, but unqualified and unsupported.
- **Multi-commit residuals.** `EnrollNode` consumes the token before its
  coupled write; the lifecycle `operations`/`OperationStarted` commits
  precede the intent; the reconcile event append and operation-status
  update follow the coupled write. A crash between those commits leaves
  a partial mutation with no row, or a correct row with a stale journal.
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

Both tables live on **one** control-plane host in the same database
file. There is no replication, failover, or second dispatcher; the 60 s
lease recovers rows across a process restart only. Disk loss loses the
mutation and its evidence together (see
[Adoption and residual status](#adoption-and-residual-status-706)).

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

Direct-write paths (the complete list is in
[Adoption and residual status](#adoption-and-residual-status-706)) keep
their old window: the audit row is inserted after the handler returns,
with no retry. A crash in that narrow window can still yield an
unrecorded mutation until adoption lands. The outbox cannot detect or
recover rows that were never enqueued.

For `EnrollNode` specifically: if the trail has no row for an enrollment
attempt at all, check whether the bootstrap token was consumed (the
`bootstrap_tokens.used_at` column) and whether a node/inventory row
exists. A consumed token with no node row means the process died after
the token commit and before the final write — there is no outbox row to
replay, and the operator must issue a fresh token.

For the node transitions specifically: a **denied** request always
leaves a direct `denied` row — a missing row is never a denial. If the
trail has no row, first check how the change was made: the WebUI/chvctl
path (`POST /v1/nodes/mutate`) is not outbox-coupled and keeps the
post-hoc crash window. On the gRPC path, check `operations` for a
still-`Pending` `PauseNodeScheduling`-style row with its
`OperationStarted` event and no matching `node_desired_state` change
(the journal-only crash window), and `chv_grpc_audit_write_failures_total`
/ the `AUDIT LOG WRITE FAILED` error log for a failed direct insert. If
the state change *is* present but the row missing, check `audit_outbox`
for a pending row before concluding evidence was lost.

For the volume snapshot family specifically: a **denied** request
always leaves a direct `denied` row — a missing row is never a denial.
If the trail has no row, first check how the change was made: the
WebUI/chvctl paths (`POST /v1/volumes/snapshot`,
`/v1/volumes/restore-snapshot`, `/v1/volumes/delete-snapshot`) are not
outbox-coupled and keep the post-hoc crash window. On the gRPC path,
check `operations` for a still-`Pending` `SnapshotVolume`-style row
with its `OperationStarted` event and no matching
`volume_desired_state` snapshot-op change (the journal-only crash
window), and `chv_grpc_audit_write_failures_total` / the
`AUDIT LOG WRITE FAILED` error log for a failed direct insert. If the
intent *is* present but the row missing, check `audit_outbox` for a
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

Defaults are safe and inert for unadopted paths. The worker is always
mounted; there is no enable switch, because an empty outbox is a valid
steady state. Changing either value requires a restart.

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
- **`EnrollNode` multi-commit risk (PR 3a):** the outbox row rides the
  final fail-closed write only. Token consumption is a separate, earlier
  commit; a crash between it and the final write leaves a
  partially-applied enrollment **and no outbox row**, and the consumed
  one-time token means the operator must issue a new token (or remove
  the half-enrolled node). This PR does not claim to close that window;
  folding enrollment into one transaction is follow-up work.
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
  but before the `Accepted` status update leaves the applied state and
  its `success` row with a possibly stale operation status (`Pending` is
  neither dispatched nor reaped today). An intent failure keeps the
  existing `Failed` journal and writes exactly one direct failed row;
  the intent transaction and its enqueue roll back. Journal-anchoring
  these RPCs was rejected because it would produce a false `success` row
  for a state change a later crash prevented. Per-RPC adoption only: the
  rest of the lifecycle surface is not covered.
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
- **Remaining surfaces stay post-hoc:** the rest of the gRPC lifecycle
  service (for example `PowerButtonVm`, volume attach/resize/clone,
  networks, migrate, overlay, ARP, resolve inspect) and every unadopted
  BFF route still
  insert after the handler returns, with the original narrow crash
  window. Denied and failed requests stay post-hoc by design.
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
  design's `SIGKILL` end-to-end test (long dispatch interval, kill,
  restart) is **not implemented yet** and is a follow-up; this runbook
  does not claim one.
- **Migration:** `0071_audit_outbox.sql` is additive (one table, two
  indexes). No backfill, no change to `audit_log`. It runs through the
  normal startup migrator; disk-full remains the only new startup
  failure class, identical to every other migration.
- **Throughput:** at most 128 rows/pass at 1 pass/s, far below SQLite
  write throughput. Dispatched rows are pruned after
  `outbox_retention_days` (default 7); outbox size is bounded by mutation
  volume × dispatch lag.
- **Interaction with #762:** the interceptor-denial writer inserts
  directly into `audit_log` and is unaffected.
