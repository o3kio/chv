# E02 — Node lifecycle completion: implementation plan

Status: approved for implementation (2026-12-09)
Epic: [`docs/plans/epics/cluster-1.0/E02-node-lifecycle.md`](epics/cluster-1.0/E02-node-lifecycle.md)
Contract: [`docs/specs/contracts/chv-cluster-api-v1.md`](../specs/contracts/chv-cluster-api-v1.md) §3.4–§3.7, §4–§6
Canonical decisions: [`2026-12-08-cluster-canonical-decisions.md`](2026-12-08-cluster-canonical-decisions.md) (D-CL3, D-CL4, D-CL5, D-CL10)
Governing ADRs: 029 (multi-host dispatch), 030 (cluster topology/removal)

## 1. Goal

Close the remaining E02 gaps on top of the merged E05/E06 work:

1. durable node removal with a tombstone, in-flight-operation reconciliation,
   and late-report refusal;
2. removal safety (`NODE_REMOVAL_UNSAFE`), including the `allow_workload_stop`
   stop-and-confirm workflow;
3. typed lifecycle guards for drain, maintenance entry/exit, and resume;
4. removed nodes excluded from placement, health, totals, console, and every
   operator-visible node read;
5. BFF/CLI/WebUI surfaces and an evidence record.

## 2. Non-goals (explicit)

- Live migration/evacuation (E09). Drain either blocks or stops; it never
  "migrates off".
- BMC/PDU fencing / HA-lite takeover implementation (ADR-034/E12, superseded
  by ADR-051) — not an active deliverable. Every removal of an unreachable
  node is refused with `NODE_REMOVAL_UNSAFE`; no fence is fabricated, and
  passive control-plane replication (E14) does not change removal safety.
- `volume_leases` schema/ownership (E07). E02 calls a documented lease-release
  hook; today it is a no-op because no lease table exists. E07 MUST wire the
  real release into the same removal transaction.
- Full persisted `membership_state` liveness transitions. E02 stores the
  membership base (`enrolled`/`active`/`cordoned`/`maintenance`/`removed`);
  `suspect`/`unreachable` remain a read-time projection from the D-CL3
  heartbeat timeline; persisted liveness/membership transitions remain an
  ADR-030 obligation (E12 was superseded by E14/ADR-051 and does not own
  automatic host failover).
- E01 authenticated TCP/mTLS transport. This work stays on the existing
  Unix-socket dispatch.
- D-CL4 quorum gating for destructive lifecycle changes. E02 refuses an unsafe
  removal but does not consult or implement a quorum. D-CL4 membership quorum
  remains an ADR-030 obligation (the former E12 owner is superseded by
  ADR-051/E14); membership quorum gates destructive lifecycle changes but is
  **not** control-plane replication/promotion quorum and never elects a CP.

## 3. Removal execution model (decision)

**Synchronous stop-and-confirm**, not an operation+reaper.

`RemoveNode`:

1. validates the request and the node (removed → idempotent success; unknown →
   `NODE_NOT_FOUND`);
2. computes reachability from the D-CL3 heartbeat (`> 30 s` = unreachable,
   explicit `Unreachable` overlay also wins);
3. loads the node's live workloads (`live_vms`, desired power state + observed
   runtime status);
4. refuses with `NODE_REMOVAL_UNSAFE` when:
   - any workload may still run and `allow_workload_stop=false`;
   - the node is unreachable (**without exception**): no confirmed hard
     power-off exists (the former ADR-034/E12 fence path is superseded), so
     neither a VM stop nor an empty workload set can prove the host is off.
     Certificate revocation is not a fence;
5. with `allow_workload_stop=true` on a reachable node, journals a normal
   `StopVm` intent for every may-run VM, then polls observed
   `runtime_status == "Stopped"`. After the graceful window (`timeout / 2`, or
   an explicitly injected `graceful_timeout`) it journals `ForceStopVm`
   (`force=true`) for every VM still not observed `Stopped`, and keeps polling
   until the total removal wait expires;
6. on timeout/refusal, marks the `RemoveNode` operation `Failed` with the typed
   code and leaves the stop intents in place (operator retries);
7. on confirmation, runs one store transaction that:
   - sets `removed_at`, `removed_by`, `removed_reason`, clears the endpoint
     (`agent_ws_address = NULL`), and sets `membership_state = 'removed'`;
   - inserts a `node_certificate_revocations` row for the recorded
     `certificate_serial` (reason `node removed: <operator reason>`,
     `revoked_by` = actor), skipping when the serial is `NULL`; this is
     revocation hygiene, never the data-plane fence;
   - first refuses with `NODE_REMOVAL_UNSAFE` if any non-stop operation owned
     by the node/its VMs is still `Running` (it may be on the wire);
   - then fails every remaining queued operation owned by the node/its VMs
     with `error_code = "NODE_REMOVED"` (stop intents included, since the VM
     is confirmed stopped);
   - marks the `RemoveNode` operation `Succeeded`;
8. emits an audit event and returns accepted.

A repeated removal is an idempotent success: it does not rewrite the
authoritative revocation row, stop intents, or operation history, and it
returns the operation that actually removed the node (never a synthetic id).

Admission cannot race the tombstone: a non-cleanup operation's journal INSERT
carries an `EXISTS (nodes.removed_at IS NULL)` guard in the same SQL statement,
acceptance/retry transitions are status-guarded against `Failed/NODE_REMOVED`,
the orchestrator claim excludes operations resolved to a tombstone, dispatch and
network-policy fanout re-check it, and the BFF direct-insert paths (resize,
volume create/delete, import) run under `BEGIN IMMEDIATE` with the same
tombstone guard, and a node-scoped network update refuses before bumping its
generation when its anchor node is removed. VMs retained on the removed node
remain cleanable:
`start`/`reboot` are `NODE_NOT_FOUND`, while `stop`/`delete` complete in the
control plane (desired state, volume detach, observed tombstone) without an
agent dispatch; the BFF `/v1/vms/delete` route delegates the same case to that
cleanup path. Cleanup reads the tombstone after journaling and, if removal
commits between acceptance and the read, supersedes only the exact
`Failed/NODE_REMOVED` outcome with a truthful control-plane completion.
Cleanup admission always persists the requested stop/delete intent, even when
removal already terminalized the operation; a failed persistence is recorded as
`INTENT_PERSISTENCE_FAILED` without overwriting `NODE_REMOVED`, and a later
retry may supersede only that exact failure.

Rationale: E02 has no live migration and no lease table; a reaper adds durable
state and a new background component for a workflow whose stop set is small.
The request is operator-initiated and idempotent, and every stop intent is
durable, so a CP crash mid-call is recovered by retrying the idempotent removal.
If removal latency becomes operationally significant, a later change can move
the same store transaction behind a durable removal operation/reaper without
changing the contract.

The bounded wait is injectable for tests:
`LifecycleServiceImplementation::with_removal_wait(timeout, poll_interval)`.
Production default: 60 s timeout, 500 ms poll, graceful window 30 s
(`timeout / 2`).

D-CL4 quorum gating is explicitly out of scope: E02 makes removal safe against
workloads and stale observations, but it is not an HA quorum authority. The
D-CL4 membership-quorum decision must be placed in front of this store
transaction when membership work lands; the former E12 owner is superseded by
ADR-051/E14. Until then a single active control plane (ADR-011 as amended by
ADR-051 for one passive replica) is the authority.

## 4. Data model

Migration `cmd/chv-controlplane/migrations/0074_node_lifecycle_removal.sql`:

```sql
ALTER TABLE nodes ADD COLUMN removed_at TEXT;
ALTER TABLE nodes ADD COLUMN removed_by TEXT;
ALTER TABLE nodes ADD COLUMN removed_reason TEXT;
ALTER TABLE nodes ADD COLUMN membership_state TEXT NOT NULL DEFAULT 'enrolled';
```

Notes:

- `removed_at IS NOT NULL` is the single tombstone predicate. All
  operator-visible reads and placement/dispatch gates use it.
- `membership_state` vocabulary: `enrolled | active | cordoned | maintenance |
  removed` (ADR-030 §3). It is a **base** state; read-time projections may
  present `suspect`/`unreachable` from the heartbeat without persisting that
  transition (persisted liveness membership remains an ADR-030 obligation;
  E12 is superseded by ADR-051/E14).
- No `volume_leases` change here (E07).
- The `live_vms` view is unchanged; removal must not use the VM-delete
  tombstone predicate.

## 5. Error codes

Add a typed service error that preserves the contract code across gRPC/BFF:

```rust
ControlPlaneServiceError::ClusterApi { status: u16, code: String, message: String }
```

Mapping:

| Code | HTTP | gRPC |
|---|---|---|
| `NODE_NOT_FOUND` | 404 | `NOT_FOUND` |
| `NODE_NOT_SCHEDULABLE` | 409 | `FAILED_PRECONDITION` |
| `DRAIN_BLOCKED` | 409 | `FAILED_PRECONDITION` |
| `NODE_REMOVAL_UNSAFE` | 409 | `FAILED_PRECONDITION` |
| `CONSOLE_ROUTE_UNAVAILABLE` | 503 | `UNAVAILABLE` |

The BFF maps the variant to `BffError::ClusterApi` so the JSON body carries
`{code, message}`. Existing `NotFound`/`Conflict` mappings stay for unrelated
paths.

## 6. File-by-file work

### 6.1 Store (`crates/chv-controlplane-store`)

`nodes.rs`

- `UPSERT_NODE_SQL` and `ENSURE_NODE_RECORD_SQL`: add
  `WHERE nodes.removed_at IS NULL` to the `ON CONFLICT DO UPDATE` clause.
  - `upsert_node` (explicit enrollment): if `rows_affected == 0` and the row
    exists with `removed_at`, return `StoreError::Conflict` with an
    operator-actionable reason ("node id is a tombstone; re-enroll with a new
    node_id"). Never resurrect a tombstone (ADR-030 §3 rule 4).
  - `ensure_node_record` (periodic heartbeat/inventory/telemetry): if
    `rows_affected == 0` and the row exists with `removed_at`, return
    `StoreError::NotFound { entity: "node", id }` so late reports are rejected
    as `NOT_FOUND` (the lifecycle node actions additionally carry the typed
    `NODE_NOT_FOUND` code).
- New `NodeLifecycleRow` + `get_node_lifecycle`: `node_id`, `removed_at`,
  `membership_state`, `desired_state`, `observed_state`, `health_status`,
  `heartbeat_age_seconds`, `has_observation`.
- New `NodeWorkloadRow` + `list_node_workloads`: live VMs associated with the
  node by desired target, observed placement, or historical `vms.node_id` when
  no desired target is recorded; with `runtime_status`,
  `desired_power_state`, `has_observation`. The union is deliberately
  conservative: a VM that may still run on the node is visible to removal even
  while a desired target elsewhere is being processed.
- New `NodeRemovalInput` + `tombstone_node` (one `BEGIN IMMEDIATE`
  transaction):
  - conditional `UPDATE nodes ... WHERE node_id = ? AND removed_at IS NULL`;
  - `UPDATE node_desired_state SET scheduling_paused = 1, updated_at = ...`
    (do not invent a `Removed` `NodeState`);
  - fail non-terminal operations owned by the node, its VMs, its volumes, or
    its node-scoped networks (`resource_kind='node' AND resource_id=?`;
    VMs via `vm_desired_state.target_node_id` or `vms.node_id`; volumes via
    `volumes.node_id`; networks via `networks.node_id`), excluding the current
    removal operation, with `error_code='NODE_REMOVED'`; the in-flight check
    uses the same ownership predicate so a running volume/network operation
    blocks removal instead of racing certificate revocation;
  - set the removal operation `Succeeded` in the same transaction;
  - lease-release hook: documented no-op until E07 (do not invent the E07
    schema).
  - return `false` when the node was already tombstoned (idempotent).
- Update membership base:
  - `ensure_node_record` sets `membership_state='active'` when the current
    value is `enrolled`/`active` (never overwrite `cordoned`, `maintenance`,
    `removed`);
  - `set_scheduling_paused` sets `cordoned` when pausing and `active` when
    resuming (only for non-removed nodes);
  - state patch for `Maintenance` sets `maintenance`; `TenantReady` sets
    `active` (only for non-removed nodes).

`placement.rs`

- `load_candidates`: add `WHERE n.removed_at IS NULL` (or an equivalent
  predicate) so a tombstone is never a candidate.
- Do not change the shared schedulability predicate in
  `chv-controlplane-types::cluster`; removal is a store-level exclusion.

Tests (`crates/chv-controlplane-store/src/tests.rs`):

- tombstone is durable and idempotent; `upsert_node`/`ensure_node_record`
  refuse a removed id;
- `tombstone_node` fails owned operations and leaves the removal op Succeeded;
- workload query includes desired-Running and observed-Running/Paused/Created
  VMs and excludes stopped ones;
- placement ignores a removed node.

### 6.2 Service (`crates/chv-controlplane-service`)

`error.rs`

- Add `ClusterApi { status, code, message }`.
- `From<ControlPlaneServiceError> for tonic::Status`: 404 → `NotFound`, 409 →
  `FailedPrecondition`, 503 → `Unavailable`, else `Internal`.
- `From<StoreError>`: keep existing mappings.

`lifecycle.rs`

- Add `remove_node` to the `LifecycleService` trait and implementation.
- Change `require_node_exists` to exclude `removed_at IS NOT NULL` and return
  the typed `NODE_NOT_FOUND` code for node lifecycle paths (or leave the
  generic `NotFound` and let `remove_node`/drain/etc. pre-check).
- `drain_node`:
  - validate not removed;
  - if already `Draining`, idempotent accept;
  - if desired state is `Maintenance`, `NODE_NOT_SCHEDULABLE`;
  - load workloads; if any may run and `!allow_workload_stop`, return
    `DRAIN_BLOCKED` (terminal until the request or workload set changes);
  - with `allow_workload_stop`, journal `StopVm` for every may-run VM (unique
    operation id per VM), then persist the drain intent and accept.
- `enter_maintenance`:
  - validate not removed;
  - idempotent if already `Maintenance`;
  - if any workload may run and `!force`, return `DRAIN_BLOCKED` with an
    actionable message;
  - `force` requires a non-empty reason and audits it;
  - persist `Maintenance`.
- `exit_maintenance`:
  - validate not removed;
  - require fresh heartbeat (`<= 15 s`, strict D-CL3) and fresh inventory
    (`<= 45 s`); otherwise `NODE_NOT_SCHEDULABLE`;
  - persist `TenantReady`; membership is `cordoned` if the independent
    scheduling pause is still set, otherwise `active`.
- `resume_node_scheduling`:
  - validate not removed;
  - require desired lifecycle `TenantReady`; otherwise
    `NODE_NOT_SCHEDULABLE`;
  - clear pause (idempotent), membership `active`.
- `pause_node_scheduling`: validate not removed; idempotent; membership is
  `maintenance` if the lifecycle is maintenance, otherwise `cordoned`.
- `drain_node`: a retry on an already-Draining node is level-triggered — it
  re-reads workloads, re-journals any missing/failed stop intent when
  `allow_workload_stop` is set, and returns the recorded drain operation.
- Add helper `workload_may_run(row)` (fail closed on missing evidence).
- On removal refusal/timeout, mark the `RemoveNode` operation `Failed` with the
  typed code (add `fail_operation_with_code`; do not reuse
  `INTENT_PERSISTENCE_FAILED`).

`inventory.rs`

- `report_node_inventory`/`report_service_versions` already call
  `ensure_node_record`; the store tombstone guard is the enforcement. Ensure
  `StoreError::NotFound` surfaces as `NODE_NOT_FOUND` at the API boundary.

`telemetry.rs`

- `ensure_node_record` already gates reports; verify a removed node's state
  report is refused and does not update observations.

`orchestrator.rs`

- `require_node_schedulable`: add `AND n.removed_at IS NULL` to its node query.
- Any other node selection query in dispatch must exclude tombstones.

`cluster_metrics.rs`

- `load_samples`: `FROM nodes n ... WHERE n.removed_at IS NULL`. The existing
  `ClusterMetricTracker` then retires the presence series to 0.

`server.rs`

- Add the `RemoveNode` gRPC handler next to the other lifecycle node RPCs.

`proto/controlplane/control-plane-node.proto`

- Add `RemoveNodeRequest { RequestMeta meta = 1; string node_id = 2; bool
  allow_workload_stop = 3; string reason = 4; }`.
- Add `rpc RemoveNode(RemoveNodeRequest) returns (AckResponse);`.
- Add `bool force = 4;` to `EnterMaintenanceRequest`.
- Rebuild generated code via `cargo build` (do not hand-edit `gen/rust`).

`bff_mutations.rs`

- Add trait-level methods with defaults so the ~40 test `MutationService`
  impls do not need edits:
  - `remove_node(node_id, allow_workload_stop, reason, requested_by)`;
  - `drain_node(node_id, allow_workload_stop, requested_by)`;
  - `enter_maintenance(node_id, reason, force, requested_by)`.
  Defaults may delegate to `mutate_node` with the old behavior.
- Implement the methods on `ControlPlaneMutationService` and `map_ack` the
  typed `ClusterApi` error.
- Keep `mutate_node` for pause/resume/exit and backward compatibility.

### 6.3 BFF (`crates/chv-webui-bff`)

`src/handlers/nodes.rs`

- `mutate_node` parses optional `allow_workload_stop`, `force`, `reason`.
- `action == "remove"` calls `remove_node`; `drain` calls `drain_node`;
  `enter_maintenance` calls `enter_maintenance`.
- Require admin for `remove` (destructive node identity change), operator or
  admin for the rest (document the choice in the evidence).
- Invalidate `nodes:` and `overview` as today.
- Add `n.removed_at IS NULL` to:
  - list count and list rows;
  - get row (removed → 404);
  - node health handler;
  - any node totals used by the response.

Other BFF reads (mechanical, use `grep "FROM nodes"`):

- `handlers/health.rs` cluster health query;
- `handlers/clusters.rs` cluster summary;
- `handlers/overview.rs` totals/degraded/maintenance counts;
- `handlers/metrics.rs` node total;
- `handlers/maintenance.rs` maintenance list;
- `handlers/imports.rs` healthy-node pick;
- `handlers/vms.rs` console URL lookup (a tombstoned node is an
  address-unknown route → typed `CONSOLE_ROUTE_UNAVAILABLE` 503; never hand
  out a URL for a tombstone);
- `handlers/vms.rs` console log read: keep local behavior, but do not read a
  removed node's path;
- `api/nodes.rs` admin list/get: exclude removed unless an explicit
  `include_removed` audit flag is added (not required by E02).

`src/mutations.rs`

- Add the three trait methods with defaults.

UI types (`ui/src/lib/bff/types.ts`)

- Extend `MutateNodeRequest` with optional `allow_workload_stop?: boolean`,
  `force?: boolean`, `reason?: string`.

### 6.4 CLI (`cmd/chvctl/src/commands/node.rs`)

- `Drain`: add `--allow-workload-stop` (a drain reason is not part of the
  v1 contract, so the CLI does not accept one).
- `Maintenance`: add `--force` and `--reason`.
- Add `Pause` and `Resume` subcommands.
- Add `Remove`: `node_id`, `--allow-workload-stop`, `--reason`; send
  `action: "remove"`.
- Print the typed error code/message from the BFF. The existing client already
  surfaces the JSON body; verify the message is readable.

### 6.5 WebUI (`ui/src/routes/nodes/[id]/+page.svelte`)

- Add `Pause` / `Resume` actions.
- Add `Remove` with a confirmation dialog that requires typing the node id and
  exposes `allow_workload_stop` and `reason` (admin-only UI gate if the page
  knows the role).
- Drain/maintenance dialogs expose `allow_workload_stop`/`force`/`reason`.
- Use `mutateWithRefresh()` only; no direct `refreshAll()`.
- Keep the component under ~300 lines; extract a small action dialog component
  if needed.

## 7. Tests and evidence

### Unit/store

- `chv-controlplane-store`: tombstone, late-report refusal, idempotency,
  workload selection, placement exclusion, operation reconciliation.
- `chv-controlplane-service`: drain blocked → allow → stop intents journaled;
  maintenance guard/force; exit-maintenance freshness; resume guard; removal
  refusal (running, no allow; any unreachable node); removal success after
  observed Stopped; removed node's inventory/versions/state refused;
  `ClusterApi` gRPC mapping.
- `chv-webui-bff`: route tests for `mutate` options, typed 409/404 bodies,
  removed node absent from list/get/health/totals, console URL refusal.
- `chvctl`: contract tests for the new subcommands and JSON bodies.

### Integration / lab-dependent (disclosed, not runnable here)

- 3-node explicit placement, drain one, remove one, schedulable counts/audit.
- 5-node two concurrent drains and CP restart mid-drain.
- Real BMC/PDU fence path (former E12/ADR-034; superseded by ADR-051, not
  pursued).
These remain deferred and must be listed in the evidence as lab-dependent.

### Evidence

`docs/evidence/cluster-1.0/E02-node-lifecycle.md`:

- commands run, results, and the exact local limitations;
- removal decision (sync stop-and-confirm) and its safety argument;
- explicit deferrals: E01 transport, E07 lease release, superseded E12 fencing,
  E14 passive replication (no change to removal safety),
  3/5-node lanes;
- note that certificate revocation is not a data-plane fence and removal
  requires a new `node_id` to re-enroll.

## 8. Acceptance commands

Run from the worktree (`/tmp/opencode/chv-e02`) with
`CARGO_TARGET_DIR=/root/git/chv/target`:

```bash
cargo fmt --all --check
cargo check -p chv-controlplane-store -p chv-controlplane-service \
  -p chv-webui-bff -p chvctl
cargo test -p chv-controlplane-store
cargo test -p chv-controlplane-service
cargo test -p chv-webui-bff
cargo test -p chvctl
cargo clippy -p chv-controlplane-store -p chv-controlplane-service \
  -p chv-webui-bff -p chvctl --all-targets -- -D warnings
cd ui && npm install && npm run build
```

Do not run the full workspace nextest as the first gate; the repository has 13
pre-existing `chv-agent-runtime-ch` failures unrelated to this change. Run the
workspace gates once the targeted gates pass, and disclose any pre-existing
failures.

## 9. Risks

- Removal blocks on VMs that never stop. Mitigation: bounded wait, typed
  `NODE_REMOVAL_UNSAFE`, idempotent retry, stop intents remain durable.
- A tombstone hides a still-running agent. Mitigation: refuse every
  unreachable node; require confirmed `Stopped`; never treat certificate
  revocation as a fence. Real host fencing was ADR-034/E12 and is superseded
  by ADR-051; no automatic fence/takeover exists.
- Lease release is not wired. Mitigation: explicit E07 dependency; no lease
  table exists today, so no lease can leak in this release.
- Removing a node with VMs that were never observed. Mitigation: fail closed
  (`workload_may_run` treats missing evidence as running) and require
  `allow_workload_stop`.
