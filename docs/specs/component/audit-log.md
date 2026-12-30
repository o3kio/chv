# Privileged-mutation audit log (#658)

The control plane keeps one durable, append-only record of every
privileged mutation that passes an audited request surface, written to
`audit_log` by two mutation emitters:

1. **HTTP (BFF)** — centralized in middleware wrapped around the whole
   HTTP surface; handlers do not call an audit function.
2. **gRPC (node-facing)** — centralized in the tonic server adapters in
   `crates/chv-controlplane-service/src/server.rs`; handlers do not call
   an audit function. Coverage and its explicit exclusions are below.

A third emitter,
`crates/chv-controlplane-service/src/denial_audit.rs`, appends anonymous
interceptor-rejection rows (`interceptor_denied`); those are denial
evidence, not privileged mutations, and are scoped separately in the
denial boundary below.

A fourth, route-specific emitter,
`crates/chv-webui-bff/src/console_observability.rs`, appends explicit console
relay rows for ticket issuance, WebSocket attach/close, and boot-log reads
(#1348). Those routes are GET/read-shaped-POST/WebSocket-upgrade surfaces the
generic mutating-request middleware does not classify, so the handler records
them at the console boundary, one row per operation outcome.

All four emitters share the schema, retention, and admin read surface,
but use different `action`/`method`/`path` vocabularies (documented in
the Row contract).

## Scope

### HTTP surfaces

Recorded: every non-safe HTTP method on an audited surface that is not
an explicitly read-shaped POST. Audited surfaces:

- `/v1/*` — the BFF surface, including the guest-agent browser routes
  (`/v1/monitoring/agents/*`, mounted by the control plane outside the
  BFF router) and the security-relevant self-service auth actions
  `/v1/auth/change-password` and `/v1/auth/logout` (a session thief's
  seizure step is evidence);
- `/admin/*` — control-plane admin mutations;
- `/api/v1/*` — the legacy cookie-authenticated surface (the hard-fenced
  backup routes, which currently answer 501);
- `/internal/*` — control-plane internal management.

Unknown future non-safe paths on any audited surface fail closed into a
row: probing an unrouted write path leaves a trace.

Excluded:

- `POST /v1/auth/login` and `POST /api/v1/auth/login` — credential
  entry: the body carries the password, the caller is anonymous by
  definition, and brute-force volume is accounted for by auth rate
  limiting, not by this trail;
- `/monitoring/v1/*` — the machine-to-machine guest ingest transport
  (TLS-certificate authenticated, high frequency, not a privileged
  human mutation). Its enroll, ingest, and rotate handlers are agent
  transport endpoints, not the browser-authenticated
  `/v1/monitoring/agents/*` operator routes;
- reads, including filter POSTs such as `POST /v1/vms`, `/v1/tasks`,
  `/v1/audit-log`, `/v1/audit-log/export`,
  `POST /v1/cloud-init-templates/:id/render` (pure substitution, no
  write), and the guest-agent inventory list
  `POST /v1/monitoring/agents`.

**Console relay exception (explicit rows, #1348).** The generic middleware
does not record `GET /v1/vms/:vm_id/console-url`, the read-shaped
`POST /v1/vms/console` boot-log read, or the ticket-authenticated
`/ws/vms/:node_id/:vm_id/console` WebSocket upgrade. Instead,
`crates/chv-webui-bff/src/console_observability.rs` emits dedicated rows from
the console handlers: `console.issue`, `console.attach`, `console.close`, and
`console.boot_log_read`. A denied or failed issuance/boot-log/attach attempt
still records one row with its typed actor (verified session claims, verified
ticket identity once the user lookup succeeds, or the explicit anonymous
marker before authentication), outcome/status, and bounded result category.

### gRPC surfaces

Recorded: every gRPC mutation on the three mutable node-facing services
below (listener `chv.controlplane.node.v1.*`). The wrapper is applied to
the server adapters, not the service traits, so in-process BFF calls into
`LifecycleService` are not double-audited: only the wire surface emits.

- `LifecycleService` — every served RPC, including the operator relay
  `ResolveInspectRequiredOperation` and the three `Unimplemented`
  shims (`CreateVolume`, `DeleteVolume`, `ApplyNetworkPolicy`) so
  probing an unsupported mutation leaves a trace;
- `EnrollmentService` — `EnrollNode`, `RotateNodeCertificate`, and
  `ReportBootstrapResult`;
- `ReconcileService` — `ApplyNodeDesiredState`, `ApplyVmDesiredState`,
  `ApplyVolumeDesiredState`, `ApplyNetworkDesiredState`, and
  `AcknowledgeDesiredStateVersion`. Desired-state convergence is a
  privileged node mutation: a compromised node changing its own desired
  state must be visible.

Excluded:

- `PingVmm`, `ProbeVolumeArtifact`, `GetOperationStatus`, and
  `ObserveVolumeGeneration` — read-only, not-served, or backfill-only
  probes that return `Unimplemented` without reading or mutating node
  state;
- the agent-side `LifecycleService` (a different process and trust
  boundary);
- the read-shaped `InventoryService` and `TelemetryService` (high-rate
  machine reporting, not privileged mutations);
- `MonitoringService` (`IngestNodeMetricBatch`) — machine-to-machine
  metric ingest on the same listener, high-rate and not a privileged
  mutation;
- `VolumeLeaseServer` (`VolumeLeaseService`) — the agent's high-frequency
  lease authority path; it has no operator-audit wrapper by design, and
  every acquire/renew/release/violation decision is durably recorded in
  the control-plane lease table (`volume_leases`), which is the sole
  write authority. The operator-facing override
  `POST /admin/volumes/:id/lease/force-release` is audited and
  outbox-adopted.

Those services remain excluded at the **handler** level only:
interceptor-level rejections on the excluded node-facing services still
write durable denial rows (see the denial boundary below).

**Denial boundary.** The steady-state mTLS interceptor rejects requests
*before* the handler runs. Those rejections now produce a durable
`audit_log` row with the anonymous actor: `action=interceptor_denied`,
`method=gRPC`, `path=<fully-qualified gRPC service>`, `outcome=denied`,
`status_code=401`. `metadata` records `reason` (`missing_certificate`,
`unusable_serial`, or `revoked_serial`) and, when present, the
certificate serial (never the certificate itself, tokens, or bodies).
`source_ip` is recorded when the transport exposes it. A revoked serial
still increments `chv_revoked_peer_rejected_total`.

**Method-level fidelity limit.** Server-side tonic does not expose the
RPC method: `tonic::extensions::GrpcMethod` is inserted only by generated
client code, and `tonic::Request` drops the HTTP URI. Interceptor rows
therefore record the gRPC **service** as `path`; method-level path
fidelity is a follow-up. Handler-level denials continue to carry
`<service>/<RpcName>` and are inside the audited block, so peer/node
mismatch and revoked-peer rejections on `RotateNodeCertificate` and
`ReportBootstrapResult` are recorded as before.

**Flood control.** Rejections are queued on a bounded (1024) channel and
written off the request path. A full or closed channel increments
`chv_grpc_denial_audit_dropped_total{cause="full"|"closed"}`; it never
blocks or changes request handling. Identical `(service, reason, peer)`
rejections are recorded at most once per 60 seconds (peer = certificate
serial when usable, else source IP, else the literal `unknown`), and
suppressed duplicates increment
`chv_grpc_denial_audit_suppressed_total{reason="..."}` while still
incrementing the rejection metrics — a quiet audit trail is not proof of
a quiet boundary. The window is an operational default and may be tuned
later. Successful and failed writes are counted by
`chv_grpc_denial_audit_written_total{reason="..."}` and
`chv_grpc_denial_audit_write_failures_total{reason="..."}`.

At a clean shutdown the writer closes its receiver and drains **every**
already-queued event until the channel is empty, logging the `drained`
count; there is no fixed 64-row cap. Events that race with shutdown
after the receiver closes are rejected by `emit` and counted in
`chv_grpc_denial_audit_dropped_total{cause="closed"}`. Write failures
during the flush are counted and logged without panicking. The
control-plane container waits up to 5 s for this drain on a clean
shutdown and aborts the writer if the budget is exceeded or the
listener failed. A hard process kill, or that aborted 5 s drain, still
loses the queued events **uncounted** — bounded at ≤1024 plus at most one
in-flight row. Denials are not mutation evidence and have no mutation
transaction to couple to; this bounded loss is separate from the mutation
outbox guarantee.

Every audited **state-mutating** request route/RPC is coupled to the
audit outbox: its evidence row commits in the mutation transaction. A
path that changes no state is normally recorded by one direct row
(no-op/idempotent branches, failed-before-commit requests, and denials),
**except** `POST /admin/migrations/:id/cancel`, which commits a
pre-stamped outbox row for every outcome (including `NotFound`,
`AlreadyRequested`, and `AlreadyTerminal`), and `POST
/admin/volumes/:id/lease/force-release`, whose idempotent replay commits
a fresh pending outbox row (see the CP admin/internal/legacy row in the
table below). The remaining direct inserts are denials, failed requests
that rolled back, read-shaped/unknown/fenced/stub paths that perform no
local state mutation, and the inferential relay/unimplemented gRPC
paths. See
[Adoption and residual status](#adoption-and-residual-status-706-1056) for the
complete path→transaction classification. No claim is made for automatic
failover/HA or qualified multi-host operation. Under ADR-051 (design-only) a
passive non-serving replica may receive replicated `audit_log`/`audit_outbox`
rows, but only the active control plane writes or dispatches them; promotion is
manual and fenced, and no second dispatcher may run.

## Mounting

Standalone callers (tests, embedders) get the audited surface from
`chv_webui_bff::bff_router`, which wraps its routes with
correlation → metrics → audit (outermost first). The production
control plane instead mounts the doc-hidden
`chv_webui_bff::bff_router_unaudited` (routes, role middleware, and
CSRF only) inside `admin_router_with_guest_agents` and applies the
same three layers **at the outermost production router, after fallback
registration**, so they also wrap the CP's extra privileged surfaces
and the router fallback — exactly once, never twice.

Layer order (outermost first) and why:

1. **correlation** — the id is already in request extensions when the
   audit row is built, and every response (including audit's 500
   replacement) carries `x-correlation-id`;
2. **metrics** — outside the audit layer so the status it counts is the
   final one on the wire, including the 500 `AUDIT_LOG_WRITE_FAILED`
   replacement. The `path` label is the matched route template from
   axum's `MatchedPath` (bounded by the route table), never the raw
   URI; API-prefixed requests that match no route (`/v1/`, `/api/`,
   `/admin/`, `/internal/` probes) collapse to the single constant
   label `__unmatched__`, so attacker-chosen 404 segments cannot
   balloon histogram cardinality. Non-API paths (the static tree,
   health probes, scrapes) are skipped;
3. **audit** — wraps every route and the fallback.

## Row contract

`audit_log` (control-plane SQLite database, migration `0064`) stores:

| Column | Meaning |
|---|---|
| `audit_id` | Server-minted 128-bit id (primary key). |
| `occurred_at_ms` | Epoch-millisecond completion timestamp; for an adopted mutation it is stamped at enqueue (the commit attempt) and replayed verbatim by the dispatcher. |
| `actor_id`, `actor_username`, `actor_role` | Verified claims, or the explicit anonymous marker. |
| `action` | Stable action. HTTP: dotted, derived from method/path, e.g. `vm.create`. gRPC: the protobuf RPC name, e.g. `StartVm`; interceptor rejections use the fixed literal `interceptor_denied` (not an RPC name). |
| `method`, `path` | Request shape; never the query string. HTTP: verb + matched route. gRPC: `gRPC` + `<fully-qualified service>/<RpcName>`. The only gRPC rows without an RPC suffix are interceptor rejections, whose `path` is `<fully-qualified gRPC service>`: server-side tonic does not expose `GrpcMethod` (it is inserted only by generated client code) and `tonic::Request` drops the HTTP URI. |
| `resource_kind`, `resource_id` | Best-effort resource. HTTP: path-derived; bodies are intentionally not read. gRPC: request fields (capped), with `EnrollNode` using the issued node id on success. |
| `outcome` | `success` (2xx/3xx), `denied` (401/403), `failed` (other 4xx/5xx). gRPC status codes are mapped to the HTTP equivalents (200/400/401/403/404/409/412/429/499/500/501/503/504). |
| `status_code` | Final HTTP status, or the gRPC code's HTTP equivalent. |
| `correlation_id` | Correlation id assigned by the correlation middleware (HTTP), capped at 128 chars. gRPC rows leave it NULL; `operation_id` is the join key for agent traffic. |
| `operation_id` | Inbound `x-operation-id` when supplied (HTTP or gRPC metadata), capped at 128 chars. |
| `source_ip` | Transport peer address (see below), or a validated forwarding hop. On gRPC this is always the direct TCP peer, never a metadata header. |
| `metadata` | Allowlisted redacted JSON object. HTTP: `auth_source`. BFF console relay: `transport` (`bff-http` or `bff-websocket`), `result` (bounded category or close reason), optional safe `node_id`, optional non-credential `ticket_jti`, and optional `mode` (`proxied` or `legacy_direct`) for issuance. gRPC: `transport: "grpc"` and `auth_source` ∈ `mtls` \| `insecure` \| `bootstrap_token`, plus non-secret binding evidence when present: `peer_node_id` (verified mTLS identity), `certificate_serial`, and per-node credential `node_credential_id`, `node_credential_node`, `node_credential_audience`, `node_credential_epoch` derived server-side from the node's active `node_agent_credentials` row keyed by the transport-verified `PeerNodeId` (never copied from client `x-chv-node-credential-*` headers and never including the secret). Interceptor denials use `auth_source: "mtls_rejected"`, `reason` ∈ `missing_certificate` \| `unusable_serial` \| `revoked_serial`, and — only when the serial matched the operator-controlled revocation denylist, so the value is bounded by operator data rather than arbitrary client bytes — `certificate_serial` (capped at 256 chars). |

Client-controlled identifier strings (`operation_id`,
`correlation_id`) are capped at 128 characters so a hostile or buggy
client cannot balloon row size with megabyte header values. Path-derived
fields (`path`, `action`, `resource_kind`, `resource_id`) are capped at
256 characters before insert: unknown-path fallbacks and dynamic URL
segments are attacker-chosen, and a row must not become a payload.

`source_ip` prefers the transport peer address when the server
provides connect info — both serve paths (plain HTTP via
`into_make_service_with_connect_info`, TLS via the peer-inject
service) inject `ConnectInfo`. Only when connect info is absent does
the row fall back to the first valid `x-forwarded-for` / `x-real-ip`
hop, a value only a **trusted reverse proxy** can be expected to set
correctly; deployments not behind such a proxy must treat `source_ip`
as unverified. Invalid values are dropped.

The audit middleware decodes the credential once and shares the result
with the `BearerToken` extractor through request extensions
(server-side only — a client cannot forge extensions), so the audit
row's actor and the authorizer's identity cannot drift and an API
token is decoded (and its `last_used_at` touched) once per mutating
request instead of twice.

**Console relay vocabulary (#1348).** Explicit console rows use the route
templates as `path` (`/v1/vms/:vm_id/console-url`, `/v1/vms/console`,
`/ws/vms/:node_id/:vm_id/console`), never the raw URI or query string;
`method` is `GET` for issuance and the WebSocket routes and `POST` for
boot-log reads. `action` is one of `console.issue`, `console.attach`,
`console.close`, or `console.boot_log_read`; `resource_kind` is `vm` and
`resource_id` is the validated VM id when available. Attach success uses
status `101` with outcome `success`; close uses the bounded close-reason
category as `metadata.result` with status `101`. The closed vocabulary is:
`browser_closed` (browser close frame), `browser_disconnected` (browser read
EOF/error), `browser_error` (bridge browser-channel failure),
`input_idle_timeout` (browser input idle timeout), `output_idle_timeout`
(agent output idle timeout), `frame_limit` (browser frame over 64 KiB or agent
`FRAME_TOO_LARGE`), `agent_stream_closed` (agent stream ended without a close
frame), `agent_stream_error` (agent transport error or typed gRPC stream error;
a managed-relay invalid resize rejected by the agent with
`CONSOLE_INVALID_ARGUMENT` closes here), `agent_closed` (other agent
`Closed`-frame code, including `CONSOLE_INVALID_ARGUMENT` if delivered as a
close frame, or any unlisted code), `client_closed` (`CLIENT_CLOSED`),
`vm_stopped` (`VM_STOPPED`),
`idle_timeout` (agent `IDLE_TIMEOUT`), and `pty_unavailable`
(`PTY_UNAVAILABLE`). Ticket JWT bytes, console frames, boot-log content, raw
handler error messages, and raw query strings never enter the row.

There is no foreign key to `users`: an audit row must outlive the
account it names, otherwise deleting a user would erase evidence of
that user's privileged actions.

## Exactly-once semantics

A request is classified once, executed once, and then the middleware
attempts one insert. Under a healthy database this is exactly one row
per mutating request, including failed and denied attempts. Adopted BFF
routes and the adopted gRPC RPCs (enrollment, reconcile, and every
non-shim Lifecycle RPC) keep the same exactly-one-row guarantee through
a different emitter: the handler commits the row into `audit_outbox`
with the mutation and the emitter's check-or-insert skips the direct
insert (see the transactional-outbox section below).

For the direct (post-hoc) path, the insert happens **after** the handler
returns. If the insert fails:

- the `chv_bff_audit_write_failures_total` counter is incremented — a
  systemic audit-store outage is visible on dashboards, not only in
  logs;
- the failure is logged loudly at `error` level with target `audit`
  and the action/path/status;
- if the mutation response was 2xx/3xx, the BFF replaces it with HTTP
  500 `AUDIT_LOG_WRITE_FAILED` (including the correlation id as
  `request_id`, so the operator can find what the mutation actually
  did) rather than claiming success without a trail;
- if the response was already a 4xx/5xx (including 401/403), the
  original response is preserved and the missing row is logged.

**gRPC emitter.** The same contract applies at the handler boundary:

- one row per RPC, including validation denials, peer mismatch, revoked
  peers rejected inside a handler, handler errors, and the
  `Unimplemented` shims;
- the insert happens after the handler returns. On insert failure the
  `chv_grpc_audit_write_failures_total` counter is incremented and an
  `error` log is emitted under target `audit`;
- a successful mutation whose row cannot be written returns gRPC
  `INTERNAL` with a greppable `AUDIT_LOG_WRITE_FAILED` message; a
  handler failure keeps its original status;
- `EnrollNode` is outbox-adopted: token consumption, node/inventory/
  version writes, optional VTEP/fabric registration, and the outbox
  enqueue commit in one transaction. If the evidence enqueue fails,
  that whole transaction rolls back (including token consumption), so
  the adapter records the failed request once on the direct path and
  the operator can retry with the same token unless the token itself
  was refused.

**Adopted gRPC RPCs.** All 35 non-shim `LifecycleService` RPCs, the
three enrollment RPCs, and the five reconcile RPCs (43 total) commit
their evidence row with the mutation's coupled transaction (see the
transactional-outbox section), so the post-hoc insert above is skipped
on success. The failure modes are narrower but not gone: an enqueue
failure fails the mutation transaction (the adapter then records the
failed request once on the direct path), and earlier/later commits
outside the coupled transaction keep the multi-commit residuals
documented below. `EnrollNode` is atomic across its database writes; a
concurrent token loser or a rolled-back commit can still leave
minted-but-uncommitted certificate material because issuance happens
before the transaction. The reconcile residual is smaller: only the
convergence-event append (and, for `AcknowledgeDesiredStateVersion`,
the operation-status update) follows the coupled write.

Residual risk for direct-insert requests (denials, failed-before-commit,
and non-mutating direct-evidence paths; excludes the migration-cancel
outcomes and force-release idempotent replay, which commit outbox rows):
the direct insert happens after
the response is known, so a live insert failure cannot retract a
mutation (there normally is none on those paths); a 500
`AUDIT_LOG_WRITE_FAILED` tells the caller the trail is incomplete. For an
adopted mutation, enqueue failure rolls the mutation back before commit.

**Console relay explicit rows (#1348).** Issuance, attach, and boot-log
reads fail closed: if their audit row cannot be persisted, the caller gets
500 `AUDIT_LOG_WRITE_FAILED` and no ticket, boot-log content, or console
stream is returned; the counter is incremented and the failure logged under
target `audit`. A failed/denied console operation preserves its original
typed error even if the denial row cannot be written. A `console.close` row
is written after the browser socket terminates; there is nothing left to
fail closed on the wire, so a write failure is counted/logged and the
already-closed session is not resurrected. Console rows are direct evidence
for non-mutating operations, not outbox-adopted state mutations.

### Adoption and residual status (#706, #1056)

The outbox is adopted **per mutation transaction**, not per surface. This
section is the authoritative status; the runbook
([`docs/runbooks/audit-outbox.md`](../../runbooks/audit-outbox.md#adoption-and-residual-status-706))
carries the operational view. The table and its indexes are
`cmd/chv-controlplane/migrations/0071_audit_outbox.sql`; the dispatcher is
`AuditOutboxDispatcher` in
`crates/chv-controlplane-service/src/audit_outbox_dispatcher.rs`.

**Adopted today (outbox-backed).** Every audited state-mutating route/RPC
enqueues the pre-minted evidence row inside the transaction that commits
the mutation, so the mutation and its evidence commit together or not at
all. The transaction is the first durable mutation that changes state. A
request that turns out to be a pure no-op/replay normally writes no state,
enqueues nothing, and is recorded by one direct row instead (no state
change to lose). **Exceptions:** `POST /admin/migrations/:id/cancel`
commits a pre-stamped outbox row for every outcome (including `NotFound`,
`AlreadyRequested`, and `AlreadyTerminal`), and `POST
/admin/volumes/:id/lease/force-release` commits a fresh pending outbox row
on its idempotent replay/no-live-lease path; see the CP
admin/internal/legacy row in the table below. The complete route/RPC
groups are:

| Surface | Adopted path(s) | Coupled write / enqueue anchor |
|---|---|---|
| HTTP/BFF | `POST /v1/users/create`, `/v1/users/update`, `/v1/users/delete`, `/v1/tokens/create`, `/v1/tokens/revoke` | `create_user`/`update_user`/`delete_user` (`handlers/users.rs`) and `create_token`/`revoke_token` (`handlers/tokens.rs`) call `commit_adopted_mutation`; body-derived/minted subject ids are stamped on the ticket |
| HTTP/BFF | `POST /v1/networks/create`, `/v1/networks/update`, `/v1/networks/delete`, `/v1/networks/mutate` (`start`, `stop`, `restart`) | `handlers/networks.rs` couples the network row change via `commit_adopted_mutation`; `mutate` threads the ticket into `ControlPlaneMutationService::mutate_network_with_audit` and sets subject `network`/`network_id` |
| HTTP/BFF | `POST /v1/vms/create`, `/v1/vms/delete`, `/v1/vms/resize`, `/v1/vms/metadata`, `/v1/vms/mutate` (all actions, including `migrate`), `/v1/vms/import` | `handlers/vms.rs` and `handlers/imports.rs` commit the VM/volume/desired-state/operation rows with `commit_adopted_mutation`; `metadata` couples the operator metadata projection, desired generation, `UpdateVmMetadata` operation, and `vm.update_metadata` audit evidence in one transaction; `mutate` threads the ticket into lifecycle methods or `migrate_vm_with_mode_and_audit`; `import` couples its final database transaction after filesystem work |
| HTTP/BFF | `POST /v1/vms/snapshots/create`, `/v1/vms/snapshots/restore`, `/v1/vms/snapshots/delete` | create inserts the `vm_snapshots` tracking row and evidence together before dispatch (then calls the lifecycle method with no second ticket); restore threads the ticket into `accept_if_pending_adopted`; delete couples the `vm_snapshots` DELETE and evidence in one `BEGIN IMMEDIATE` transaction (artifact removal precedes it) |
| HTTP/BFF | `POST /v1/vms/:vm_id/export` | `handlers/exports.rs` performs filesystem copy/tar first, then inserts the `vm_exports` row and evidence in one `BEGIN IMMEDIATE` transaction; a transaction/enqueue failure removes the export directory |
| HTTP/BFF | `POST /v1/volumes/create`, `/v1/volumes/delete`, `/v1/volumes/mutate` (`attach`, `detach`, `resize`), `/v1/volumes/clone`, `/v1/volumes/snapshot`, `/v1/volumes/restore-snapshot`, `/v1/volumes/delete-snapshot`, `/v1/volumes/reclaim-clone-target` | `handlers/volumes.rs` couples create/delete with `commit_adopted_mutation`; mutate/clone/snapshot/restore/delete thread the ticket into the lifecycle methods (`set_volume_*`, `materialize_clone_target`, `set_volume_snapshot`); reclaim threads the ticket into `reclaim_clone_target_with_audit`, which enqueues inside the reclaim transaction and stamps the operation id |
| HTTP/BFF | `POST /v1/nodes/mutate` (`pause`, `resume`, `drain`, `enter_maintenance`, `exit_maintenance`, `remove` and other node transitions), `POST /v1/nodes/enroll`, `POST /v1/nodes/revoke-certificate` | mutate threads the ticket into node lifecycle methods; enroll commits the request evidence in its `BEGIN IMMEDIATE` transaction before the filesystem cache step; revoke couples the revocation/identity updates and evidence in one transaction (auxiliary `events` append is best-effort) |
| HTTP/BFF | `POST /v1/monitoring/agents/claim`, `/revoke`, `/rotate`, `/reset` | `crates/chv-controlplane-service/src/api/agent_admin.rs` passes the ticket into `MonitoringAgentService` (`issue_claim_with_audit`, `revoke_agent_with_audit`, `set_rotation_pending_with_audit`, `clear_conflict_with_audit`); the store methods commit the mutation and enqueue in one `BEGIN IMMEDIATE` transaction; the claim sets `monitoring_agent`/`vm_id` and pre-stamps `success`/`201` before enqueue |
| HTTP/BFF | `POST /v1/auth/change-password`, `/v1/auth/logout` | handlers commit the credential/session change with `commit_adopted_mutation`; logout of an existing user bumps `token_version` and commits evidence in one transaction; absent/deleted-user or invalid-token logout changes no state and uses the direct row |
| HTTP/BFF | `POST /v1/images/import`, `/v1/images/delete` | `handlers/images.rs` commits the database mutation and evidence together (filesystem/worker setup outside the final transaction as noted below) |
| HTTP/BFF | `POST /v1/vm-templates`, `DELETE /v1/vm-templates/:id`, `POST /v1/vm-templates/:id/clone`, `POST /v1/cloud-init-templates`, `DELETE /v1/cloud-init-templates/:id` | `handlers/templates.rs` calls `commit_adopted_mutation`; clone mints the VM id and stamps subject `vm`/`vm_id` plus `operation_id`; render is read-shaped and unrecorded |
| HTTP/BFF | `POST /v1/quotas/create`, `PATCH /v1/quotas/:user_id`, `DELETE /v1/quotas/:user_id`, `PATCH /v1/settings/hypervisor`, `POST /v1/settings/hypervisor/update`, `POST /v1/settings/hypervisor/apply-profile`, `POST /v1/settings/hypervisor/apply-profile/:id` | `handlers/quotas.rs` and `handlers/hypervisor_settings.rs` commit the row update and evidence together; subjects are `quota`/`user_id` and `hypervisor_settings`/`"1"` or applied profile id |
| HTTP/BFF | `POST /v1/monitoring/alert-rules/create`, `/update`, `/delete`, `POST /v1/monitoring/alerts/acknowledge`, `/silence`, `POST /v1/monitoring/notifications/test` | `handlers/alerts.rs` commits the rule/incident/notification-outbox change and evidence in one transaction; rule update/delete fold active-incident retirement/notification side effects into that same transaction; notification enqueue uses `enqueue_with_audit`. Separate `EventType::Audit` journal rows are best-effort and not `audit_log` evidence |
| HTTP/BFF | `POST /v1/architectures/create`, `/update`, `/archive`, `/validate`, `/check-fleet`, `/import-yaml`, `/plan`, `/destroy-plan`, `/discard-plan`, `/apply`, `/destroy`, `/drift` | audited wrappers (`*_audited`) commit the architecture snapshot/version/plan/validation/topology/drift/run write and evidence in one `BEGIN IMMEDIATE` transaction (or the apply-run transaction for apply/destroy); cached/no-change branches write no state and use the direct row with the real subject stamped |
| HTTP/BFF | `POST /v1/architectures/netbox/config/upsert`, `/config/delete`, `/export/dry-run`, `/export`, `/runs/retry` | audited wrappers commit config/dry-run/run/event rows and evidence together via `*_in_tx` store methods; `emit_netbox_event_on_tx` is best-effort on the same transaction and never drops the outbox evidence |
| CP admin/internal/legacy | `POST /admin/volumes/:id/lease/force-release`, `POST /admin/migrations/:id/cancel`, `POST /internal/bootstrap-token`, `POST /api/v1/auth/logout`, `POST/PUT/PATCH /admin/storage/exports`, `DELETE /admin/storage/exports/:export_id` | handlers use `commit_adopted_mutation` or an adopted store transaction: force-release couples lease clear/replay and enqueue (`volume`/id, success 200 pre-stamped; the idempotent replay commits a fresh pending outbox row); migration cancel couples phase lookup/cancel flag/agent-cancel marker/enqueue with deterministic outcome/status pre-stamped for every outcome (including `NotFound`, `AlreadyRequested`, and `AlreadyTerminal`); bootstrap-token seed couples the token row and evidence (subject is the token hash, never plaintext, success 200); valid-token legacy logout couples `token_version` bump and evidence (subject `user`/sub, success 200); storage-export registry mutations pass the ticket to `StorageExportRepository::{create,replace,delete}_with_audit`, which commit the registry change and outbox row in one `BEGIN IMMEDIATE` transaction (subject `export`/export_id, create success 201 pre-stamped, replace/delete success 200; identity-change conflicts, live-reference delete conflicts, and not-found no-ops enqueue nothing and use the direct failed-row path; tombstone-only retirement commits the cleared `export_ref`, registry delete, and outbox row together) |
| gRPC `EnrollmentService` | `EnrollNode`, `RotateNodeCertificate`, `ReportBootstrapResult` (3) | `commit_enrollment` (`crates/chv-controlplane-store/src/enrollment.rs`) runs one `BEGIN IMMEDIATE` transaction consuming the bootstrap token, upserting node/inventory/version, writing optional legacy VTEP (best-effort, failure logged) and fabric identity, and enqueuing the outbox row last; rotate/upsert couple their compare-and-swap/upsert with enqueue |
| gRPC `ReconcileService` | `ApplyNodeDesiredState`, `ApplyVmDesiredState`, `ApplyVolumeDesiredState`, `ApplyNetworkDesiredState`, `AcknowledgeDesiredStateVersion` (5) | `set_state_preserving_policy` (`nodes.rs`); `upsert_vm`, `upsert_volume`, `upsert_network_with_exposures` (`desired_state.rs`); `acknowledge_{node,vm,volume,network}_generation` (`observed_state.rs`) |
| gRPC `LifecycleService` | All 35 non-shim RPCs: `CreateVm`, `ResizeVm`, `PowerButtonVm`, `StartVm`/`StopVm`/`RebootVm`/`PauseVm`/`ResumeVm`/`DeleteVm`, `PauseNodeScheduling`/`ResumeNodeScheduling`/`DrainNode`/`EnterMaintenance`/`ExitMaintenance`/`RemoveNode`, `AttachVolume`/`DetachVolume`/`ResizeVolume`/`CloneVolume`, `SnapshotVolume`/`RestoreVolume`/`DeleteVolumeSnapshot`, `SnapshotVm`/`RestoreSnapshot`/`MigrateVm`, `AddDisk`/`RemoveDevice`/`AddNet`/`ResizeDisk`/`CoredumpVm`, `StartNetwork`/`StopNetwork`/`RestartNetwork`, `UpdateOverlay`/`SendGratuitousArp` | Intent-anchored RPCs couple the desired-state write (`persist_intent_and_accept_adopted` / `set_vm_power_state` / `set_volume_attachment` / `set_volume_resize` / `set_volume_snapshot` / `set_network_status`); acceptance-anchored RPCs use `accept_operation_adopted` or `accept_if_pending_adopted` (guarded `Pending`→`Accepted` transition plus enqueue in one `BEGIN IMMEDIATE` transaction; `MigrateVm` replay uses the same helper, and an already-`Accepted` replay is a no-state-change no-enqueue direct row); clone uses `materialize_clone_target` |

For the intent-anchored lifecycle RPCs (`CreateVm`, `ResizeVm`,
`PowerButtonVm`, network start/stop/restart, VM power, volume intent,
node transitions, snapshot transitions), the operation row and
`OperationStarted` event commit before the intent; after the intent +
outbox commit the later `Accepted` transition is a separate commit with
the audit-correct/journal-incomplete residual described below. A
non-crash failure of that later transition patches the committed row to
`failed` and terminalises the active operation. For the
acceptance-anchored RPCs (`AddDisk`, `RemoveDevice`, `AddNet`,
`ResizeDisk`, `CoredumpVm`, `UpdateOverlay`, `SendGratuitousArp`,
`SnapshotVm`, `RestoreSnapshot`, `MigrateVm`), the journal INSERT and
`OperationStarted` event commit before the guarded acceptance; an
already-accepted replay enqueues nothing and is recorded by the direct
path. `CoredumpVm` may backfill its dispatch payload before acceptance,
the same pre-existing shape as snapshots. On `MigrateVm`, a `Pending`
replay now runs the same transactional `accept_if_pending_adopted`
guarded transition and enqueues evidence in that transaction; a crash
after commit cannot lose evidence, and enqueue failure rolls the status
back. A pure already-`Accepted` replay transitions nothing, enqueues
nothing, and is recorded once on the direct path.

For monitoring-agent routes, the four operator mutations set explicit
subject `monitoring_agent`/`vm_id` (claim) or alert/agent ids, commit the
mutation and outbox row together; a `NotFound`/validation refusal rolls
back and leaves one direct failed row. The service's separate
`EventType::Audit` journal rows (`monitoring_agent.claim_issued` etc.)
are appended after the commit on a best-effort basis and are **not**
`audit_log` evidence or part of the transaction; a failure there does not
undo or fail the adopted route. The claim response is `201 Created`; the
claim handler pre-stamps `success`/`201` on the ticket before enqueue so a
dispatcher that runs immediately after commit writes the correct status,
and the middleware still patches any later outcome/status mismatch on a
pending row. The inventory list `POST /v1/monitoring/agents` remains
read-shaped and unrecorded, and `/monitoring/v1/*` guest
enroll/ingest/rotate remains the machine-to-machine transport outside the
browser audit surface.

For the E07 storage-export registry routes
(`/admin/storage/exports` create/update/delete), the handler stamps the
`export`/`export_id` subject and deterministic `success` outcome/status
(`201` create, `200` replace/delete), then passes the outbox row into the
store method's `BEGIN IMMEDIATE` transaction. The registry change and
evidence commit together; an enqueue or commit failure rolls both back
and the middleware records one direct `failed` row. Creating a duplicate
export identity, changing the immutable canonical `(server,
export_path)` of an existing `export_id`, deleting an export still referenced
by a live volume, or updating/deleting an absent export commits no mutation
and enqueues nothing; those refusals/no-ops stay on the direct failed-row
path. When only terminal `Succeeded` `DeleteVolume` tombstones remain, the
successful retirement clears their `export_ref`, deletes the registry row,
and enqueues the outbox evidence in one `BEGIN IMMEDIATE` transaction.

For `EnrollNode`, `commit_enrollment` performs the authoritative
single-use token validation and consumption inside the same
`BEGIN IMMEDIATE` transaction as the node/inventory/version writes,
optional VTEP/fabric registration, and outbox enqueue (enqueue last). A
token refusal rolls back before any state change; an outbox enqueue or
commit failure rolls back the token consumption and all enrollment
state, so the adapter records one direct failed row and the operator may
retry with the same token (unless it was refused). Certificate minting
and per-node credential preparation (`prepare_node_credential`) still
happen before the transaction: a concurrent token loser or rolled-back
commit can leave minted-but-uncommitted certificate material or
prepared-but-uncommitted credential material that is discarded and is
never trusted, which is a disclosed residual.

For the BFF `POST /v1/nodes/enroll` manual-recovery route, the request's
database evidence commits in its `BEGIN IMMEDIATE` transaction before the
cache-file removal outside SQLite; if that removal fails, the middleware
patches the pending row to `failed`/500 while the route fails closed.
For `nodes/revoke-certificate`, the core revocation/identity updates and
outbox row commit together; the legacy `events` journal append is a
best-effort post-commit boundary. For `POST /v1/vms/snapshots/create`,
the handler inserts the `vm_snapshots` tracking row and the outbox row
together before dispatch; a definite dispatch rejection deletes the row
and patches the committed pending row to `failed`/500, while an
ambiguous dispatch failure keeps the failed tracking row as a retryable
pointer (never a committed tracking row without durable evidence).

For `POST /v1/vms/:vm_id/export`, the filesystem copy/tar runs before the
final database transaction; a crash during that pre-commit work can
leave an unreferenced export directory, but never a committed `vm_exports`
row without durable evidence. A transaction/enqueue failure removes the
directory.

For architecture apply/destroy, the apply-run row and its outbox row
commit together in `create_with_audit`; plan status/topology/operation
enqueues follow as later commits with the same audit-correct/journal-
incomplete residual as the lifecycle intent paths. Architecture
plan/check-fleet/drift/validation mutations are consolidated with their
evidence in one transaction. NetBox config/dry-run/export/retry mutations
commit their state and evidence together; the optional `EventType::Audit`
journal append on the same transaction is best-effort and logged if it
fails. Alert rule update/delete fold incident retirement and notification
outbox side effects into the same transaction as the rule change and
evidence. `test_notification` commits the notification outbox row and
audit evidence together. Auxiliary `EventType::Audit` rows in `events`
(alerting, certificate revocation, NetBox projection, notification
delivery, monitoring-agent paths) are **not** `audit_log` rows and are
best-effort/outside this contract.

**Direct-evidence-only classification (no local state mutation).** These
audited request paths do not change durable local state, so there is no
mutation transaction to couple to; the middleware/adapter writes one
direct row (or the path is read-shaped and unrecorded). They are not an
"unclosed audited mutation" residual:

- **Read-shaped requests (not recorded at all):** HTTP reads and
  read-shaped POSTs including `/v1/vms`, `/v1/tasks`, `/v1/audit-log`,
  `/v1/audit-log/export`, `/v1/vms/console`, `/v1/cloud-init-templates/:id/render`,
  `/v1/quotas/check`, `/v1/quotas/:id/usage`,
  `/v1/architectures/validate-yaml`, `/v1/architectures/generate-yaml`,
  `/v1/architectures/list|get|versions/list|runs/list`, NetBox
  `config/get`/`runs/list`/`runs/get`, and the guest-agent inventory list
  `POST /v1/monitoring/agents`. The classifier's read-shaped list is
  authoritative; these paths write no local state.
- **BFF/CP hard fences and stubs:** `/v1/backups/*` and legacy
  `/api/v1/backup-jobs*` return 501 without mutating state; legacy
  `/api/v1/backup-jobs*`/`/api/v1/install/bootstrap`/
  `/api/v1/install/repair` stubs return status-only responses with no
  state write. Their direct audit row is best-effort probe/failure
  evidence.
- **Unknown non-safe fallback:** an unmatched non-safe path on `/v1/*`,
  `/api/v1/*`, `/admin/*`, or `/internal/*` fails closed into a direct
  row (404) so probing leaves a trace; no route or state mutation ran.
- **gRPC `LifecycleService` shims/relay:** `CreateVolume`,
  `DeleteVolume`, and `ApplyNetworkPolicy` are unconditional
  `Unimplemented` no-mutation shims; `ResolveInspectRequiredOperation`
  is an operator relay through `node_egress` with no local CP database
  mutation. The adapter writes one direct row for each call.
- **gRPC excluded/read-only services:** `InventoryService`,
  `TelemetryService`, `MonitoringService` (`IngestNodeMetricBatch`),
  `VolumeLeaseServer` (durable lease table), `PingVmm`,
  `ProbeVolumeArtifact`, `GetOperationStatus`, and
  `ObserveVolumeGeneration` are outside the audited mutation surface;
  `/monitoring/v1/*` guest enroll/ingest/rotate is excluded in the HTTP
  classifier and is machine-to-machine transport, not a browser audit
  mutation.
- **Login:** `POST /v1/auth/login` and `POST /api/v1/auth/login` are
  excluded by design (credential entry/anonymous brute-force accounting).
- **No-op/idempotent branches of adopted routes:** a pure no-op clone
  replay, an already-`Accepted` snapshot/migrate replay, a no-field-change
  architecture update, an idempotent discarded-plan call, a cached drift
  response with no write, and the absent/deleted-user logout branch write
  no state and therefore use one direct row (with the handler-stamped
  subject where applicable) instead of an outbox row. **Exceptions:**
  migration cancel (all outcomes, including `NotFound`/`AlreadyRequested`/
  `AlreadyTerminal`) and force-release idempotent replay still commit a
  pre-stamped/new pending outbox row despite making no state change (see
  the CP admin/internal/legacy table row).
- **Denials and failed-before-commit requests:** auth/interceptor denials
  and requests that fail or roll back before commit leave no state change
  and use one direct row; the denial writer's hard-kill/aborted-drain loss
  bound is ≤1024 queued events plus one in-flight row and is documented
  in the denial boundary above. Handler-level migration-cancel outcomes
  (including `NotFound`, `AlreadyRequested`, and `AlreadyTerminal`) are
  **not** direct-row cases: they commit a pre-stamped outbox row for every
  outcome.

`log_mutation` in `crates/chv-webui-bff/src/audit.rs` is a tracing-only
legacy shim with no database access and is not durable evidence.

**Crash consequence, by class.**

| Class | Crash after the mutation commits, before evidence | Crash at/before the commit |
|---|---|---|
| Outbox-backed mutation | the evidence row is already in `audit_outbox`; the dispatcher replays it exactly once after restart | neither the mutation nor the row exists |
| Direct no-op/failed/denial/non-mutating evidence (except the migration-cancel and force-release replay exceptions, which are outbox-backed) | no state mutation exists to lose; at worst the direct row is missing after a hard crash | no mutation; no row (a returned failure writes one failed row) |
| No-emitter writer | the mutation is durable and **no row exists at any point** | no mutation; no row in either case |

A live insert failure (process still running) is not silent: a successful
BFF direct-insert mutation is replaced with 500
`AUDIT_LOG_WRITE_FAILED`, a successful gRPC direct-insert mutation
returns `INTERNAL`, and both increment their
`*_audit_write_failures_total` counter. For adopted paths an enqueue
failure rolls the mutation back and the failed request gets one direct
row; a post-commit final-status patch failure (or dispatch winning the
patch race) keeps the commit-time prediction and logs the mismatch.

**Not covered.**

- **No automatic HA / no second dispatcher.** `audit_outbox` and `audit_log`
  live in the active control-plane SQLite database; only one active writer and
  dispatcher may run. ADR-051 (design-only) permits one passive, non-serving
  replica to store encrypted replicated database artifacts, including audit
  rows, but that replica never dispatches and cannot serve or write without a
  manual fenced promotion (`cluster_epoch` increment + new `cp_instance_id` +
  signed trust update). No replication implementation exists today; the 60 s
  claim lease only recovers rows across a process restart on the active host.
  Until ADR-051/E14 ships, disk loss or database corruption loses the mutation
  and its evidence together and no code path can replay it. Multi-host
  control-plane automatic HA remains unsupported; ADR-029 P1 transport is
  implemented and lab-exercised but unqualified.
- **Multi-commit residuals.** A path can be adopted and still have
  earlier or later commits outside the coupled transaction: the
  lifecycle `operations` + `OperationStarted` commits (and the
  post-intent operation acceptance for intent-anchored RPCs), the
  reconcile convergence-event / operation-status commits, architecture
  apply/destroy plan-status/topology/operation commits after the run+outbox
  transaction, auxiliary `events` journal appends, `EnrollNode`'s
  pre-transaction certificate issuance and per-node credential preparation,
  the BFF node-enroll cache-file
  step, and the pre-transaction filesystem work of import/export/images.
  A crash between those commits and the coupled one leaves a partial
  mutation with no row (or a stale journal with the correct row), never a
  committed coupled mutation without its outbox row. The per-slice detail
  below enumerates each shape.
- **No-emitter writers.** The migration reaper and node-local daemons
  (`chv-stord`, `chv-nwd`) perform privileged mutations with no
  `audit_log`/`audit_outbox` reference at all. Their only record is the
  journal, session table, or daemon logs. See
  [Background and node-local writes](#background-and-node-local-writes).
- **Login is excluded by design.** `POST /v1/auth/login` and
  `POST /api/v1/auth/login` write no row (see Scope); that is a scoping
  decision, not an outbox gap.
- **A stuck outbox delays, never loses.** There is no dead-letter and no
  attempt ceiling; a wedged dispatcher leaves rows `pending` forever.
  Pending rows are never pruned.

### Transactional outbox (BFF and gRPC adopted)

The control plane ships an `audit_outbox` table (migration `0071`) and a
bounded dispatcher for it (#706). The contract below holds for every
state-mutating path listed as adopted above; direct inserts remain only
for denied/failed-before-commit/no-op/non-mutating paths where no state
change exists to lose, **except** migration cancel (all outcomes) and
force-release idempotent replay, which commit outbox rows even when no
state changes. The per-PR sections below are the adoption detail behind the
status table — they record how each surface was migrated, not a claim
that only those PRs are done.

**Adopted in PR 2 (HTTP/BFF).** These are pure-database,
single-transaction mutations:

| Route | Action | Shape |
|---|---|---|
| `POST /v1/users/create` | `user.create` | INSERT + outbox row in one transaction (was autocommit) |
| `POST /v1/users/update` | `user.update` | UPDATE + outbox row in one transaction |
| `POST /v1/users/delete` | `user.delete` | DELETE + outbox row in one transaction |
| `POST /v1/tokens/create` | `api_token.create` | INSERT + outbox row in one transaction (was autocommit) |
| `POST /v1/tokens/revoke` | `api_token.revoke` | DELETE + outbox row in one transaction |
| `POST /v1/networks/create` | `network.create` | the existing transaction now also enqueues |
| `POST /v1/networks/update` | `network.update` | the existing transaction now also enqueues |
| `POST /v1/networks/delete` | `network.delete` | the existing transaction now also enqueues |
| `POST /v1/vms/import` | `vm.import` | the **final** transaction couples the VM/volume/operation rows; the filesystem work happens before it |

**Adopted in PR 3a (gRPC enrollment).** The adapter mints the ticket and
passes the outbox row into the service, which enqueues it inside its
final mutation transaction:

| RPC | Action | Shape |
|---|---|---|
| `EnrollNode` | `EnrollNode` | originally the **final** fail-closed write carried the row; #1056 moved token consumption, node/inventory/version writes, optional VTEP/fabric registration, and the enqueue into one `commit_enrollment` transaction (see the #1056 slice below) |
| `RotateNodeCertificate` | `RotateNodeCertificate` | the compare-and-swap that records the new serial and the outbox row are one transaction; a lost race enqueues neither and the adapter records the conflict on the direct path |
| `ReportBootstrapResult` | `ReportBootstrapResult` | the bootstrap-result upsert and the outbox row are one transaction |

**Adopted in PR 3b (gRPC reconcile).** Same adapter shape; the service
enqueues inside the desired-state write it already runs in a
transaction:

| RPC | Action | Shape |
|---|---|---|
| `ApplyNodeDesiredState` | `ApplyNodeDesiredState` | `set_state_preserving_policy` and the outbox row are one transaction (the single mutation statement plus the outbox INSERT on the adopted path) |
| `ApplyVmDesiredState` | `ApplyVmDesiredState` | the existing desired-state upsert transaction now also enqueues; a stale generation rolls both back |
| `ApplyVolumeDesiredState` | `ApplyVolumeDesiredState` | as above |
| `ApplyNetworkDesiredState` | `ApplyNetworkDesiredState` | as above, including the exposure rows; a `Deleting` tombstone or stale generation rolls everything back |
| `AcknowledgeDesiredStateVersion` | `AcknowledgeDesiredStateVersion` | the observed-state acknowledgement and the outbox row are one transaction (the single mutation statement plus the outbox INSERT on the adopted path); a missing observed-state row enqueues neither |

**Adopted in PR 3c (gRPC lifecycle — node transitions).** Same adapter
shape, but the coupling is **intent-anchored**: the privileged state
change and its outbox row share one commit, and nothing else is folded
in. A later #706 slice extends the same coupling to the BFF's
`POST /v1/nodes/mutate` (`node.mutate`), which now passes the request's
ticket to the same five service methods. The operation row and its
`OperationStarted` event are earlier, separate commits (residual below).

| RPC | Action | Coupled intent write |
|---|---|---|
| `PauseNodeScheduling` | `PauseNodeScheduling` | `set_scheduling_paused` (`scheduling_paused = true`) and the outbox row are one transaction |
| `ResumeNodeScheduling` | `ResumeNodeScheduling` | `set_scheduling_paused` (`scheduling_paused = false`) and the outbox row are one transaction |
| `DrainNode` | `DrainNode` | `set_drain_intent` (upsert `desired_state = Draining`) and the outbox row are one transaction |
| `EnterMaintenance` | `EnterMaintenance` | `set_state_preserving_policy` (upsert `desired_state = Maintenance` plus `state_reason`) and the outbox row are one transaction |
| `ExitMaintenance` | `ExitMaintenance` | `set_state_preserving_policy` (upsert `desired_state = TenantReady`) and the outbox row are one transaction |

The `EnterMaintenance` reason is recorded in
`node_desired_state.state_reason` and the operations journal, not in the
audit row's `metadata`.

These five controls are synchronous control-plane-only mutations with no
agent action to dispatch (P5-L1). Their operation row is journaled
`Pending` and is not claimed by the orchestrator or reaper; after the
coupled intent commit (and the required membership projection
write for pause/resume/maintenance) succeeds, the handler terminalizes it
`Succeeded` synchronously with `dispatch_attempts = 0`. No `Accepted` row
is created for async dispatch. A retry of a caller-supplied
`meta.operation_id` reuses the recorded row, and a legacy `Accepted` or
retryable `Failed` row from the old accept-for-dispatch model (including
`Failed/DISPATCH_FAILED`) is terminalized `Succeeded` only after the
control's state is applied; `Failed/NODE_REMOVED` remains terminal. A
fresh-id BFF/WebUI retry (empty `meta.operation_id` plus the
auto-generation handoff) atomically reuses the newest retryable row for
the same node/control instead of minting a duplicate, and a caller-supplied
`meta.operation_id` with the auto handoff resolves its exact
`request:<id>` key instead; a legacy row with no recorded generation
reserves and records one in that same reuse transaction while the key
stays resolvable, and reuse reads the node's durable
`node_desired_state.desired_generation` in the transaction and allocates a
strictly newer generation for a retried retryable row whose recorded
generation is missing or not newer (and refreshes an older recorded
generation on a fixed-key replay while keeping strict terminal status and
failure fields immutable; node desired-state patches also refuse lower
generations and tombstoned nodes). Reuse revalidates node liveness in
that transaction and reactivates a legacy retryable `Failed` row to active
`Pending` so a concurrent removal terminalizes it `Failed/NODE_REMOVED`
instead of skipping it as already `Failed`. After the state writes and
audit commit succeed, any remaining stale retryable sibling rows for that
node/control are reconciled to `Succeeded`; fresh-id auto retries never
reuse or rewrite strict terminal rows (`Succeeded`, `Rejected`, `Cancelled`,
`Stale`, `Conflict`, `Failed/NODE_REMOVED`) (an explicit fixed-key replay may
backfill or refresh only its recorded generation while status and failure
fields stay immutable). An
already-applied retry (`DrainNode` on Draining, `EnterMaintenance` on
Maintenance) applies/verifies the required membership write when
applicable and returns the newest recorded operation id — including a
strict terminal history row — over a synthetic id (synthetic only when no
row exists). The five handlers serialize on a process-wide lock across
service clones so an in-process retry cannot complete another handler's
in-flight `Pending` row before its required writes are known committed;
this lock is not cross-process, so a second control-plane process writing
the same database remains outside the guarantee (single-writer
control-plane deployment assumption). A `DrainNode` request or
already-draining retry with `allow_workload_stop=true` whose `StopVm` journal
write fails reconciles every retryable row for that node/control under a
single store transaction fenced on durable node liveness. When the node is
live, each transitioned row gets a guarded `Failed/DRAIN_BLOCKED` update
with one `OperationFailed` event (strict terminal rows left unchanged, zero
claimable rows) and the call returns 409. When removal is observed — before
the scan, with an empty scan, or between the scan and a row update —
`Failed/NODE_REMOVED` wins: retryable rows including legacy `Failed` rows
are terminalized `Failed/NODE_REMOVED` rather than `DRAIN_BLOCKED`, no
`DRAIN_BLOCKED` event is emitted, and the call returns 404 `NODE_NOT_FOUND`;
that removal-failed outcome and the live-node failure each leave the audit
shape as one direct failed row (no state changed).

Journal-anchoring these five (putting the outbox row in the operation
INSERT) was **rejected** for this slice: that row commits before the
intent, so a crash in between would leave a `success` audit row for a
scheduling change that never happened — false evidence, which is worse
for incident response than missing evidence. The cost of the chosen
shape is that the operation journal is not covered by the same commit;
see the residual paragraph below. An intent failure (for pause/resume, a
missing `node_desired_state` row) still runs the existing `Failed`
operation journal and `OperationFailed` event and writes exactly one
direct failed audit row; no outbox row exists because the intent
transaction rolled back.

**Residual window (lifecycle node transitions, PR 3c).** The coupled
unit is exactly one statement pair: the intent write plus the outbox
INSERT. Everything else in these five handlers is outside it, by design:

- The `operations` INSERT and the `OperationStarted` event are **earlier,
  separate commits**. A crash between them and the intent commit leaves
  **no state change and no audit row** — the pre-existing window,
  unchanged by this PR, not a covered case.
- A crash after the intent + outbox commit but before the synchronous
  `Succeeded` completion leaves the **applied state plus a `success`
  audit row** (the commit-time prediction) and a possibly **stale
  operation status** (`Pending`, which neither the dispatcher nor the
  reaper claims as an async node-control operation). The audit evidence
  is correct; a retry of the control completes the journal truthfully
  (including legacy `Accepted`/`Failed/DISPATCH_FAILED` rows and fresh
  BFF/WebUI auto-shape retries that reconcile stale retryable siblings
  for all five controls). No `Accepted` row is left for the orchestrator
  to dispatch.
- An **intent failure** keeps the existing `Failed` operation journal and
  `OperationFailed` event and produces **exactly one direct failed audit
  row**; the intent transaction (including the enqueue) rolled back, so
  no outbox row exists.
- A **non-crash failure of the required follow-up state write** (for
  example the membership projection after the intent commit, or the
  re-applied membership projection on an already-Maintenance
  `EnterMaintenance` retry) returns an error and fails the active or
  requested recorded operation truthfully
  (`Failed/INTENT_PERSISTENCE_FAILED`, or preserves a terminal
  `Failed/NODE_REMOVED`). When the intent committed it patches the
  already-committed outbox row to `failed` with the error's non-2xx
  status; the applied intent state and its evidence stay (evidence is not
  retracted). The already-Maintenance branch changes no intent and so
  writes one direct failed row when it has no adopted outbox row.
- Adoption is **per-RPC**. At the time of PR 3c, the other lifecycle
  RPCs (for example `PowerButtonVm` and `MigrateVm`) remained post-hoc
  with their original crash window; later slices adopt `MigrateVm`,
  the volume attach/resize/clone/snapshot family, and (in #1056)
  `PowerButtonVm`, the disk/device/network lifecycle RPCs, the
  remaining VM mutations, and the overlay/ARP actions.

**Adopted in PR 4 (gRPC lifecycle — volume snapshots).** Same
intent-anchored shape as PR 3c: the snapshot-family intent write and its
outbox row share one commit, and nothing else is folded in. A later #706
slice extends the same coupling to the BFF's
`POST /v1/volumes/snapshot`, `POST /v1/volumes/restore-snapshot`, and
`POST /v1/volumes/delete-snapshot` (`volume.snapshot`,
`volume.restore_snapshot`, `volume.delete_snapshot`), which now pass the
request's ticket to the same three service methods. The operation row
and its `OperationStarted` event are earlier, separate commits (residual
below).

| RPC | Action | Coupled intent write |
|---|---|---|
| `SnapshotVolume` | `SnapshotVolume` | `set_volume_snapshot` (`snapshot_op = create`, `snapshot_name`, and owning `snapshot_operation_id`) and the outbox row are one transaction |
| `RestoreVolume` | `RestoreVolume` | `set_volume_snapshot` (`snapshot_op = restore`, `snapshot_name`, and owning `snapshot_operation_id`) and the outbox row are one transaction |
| `DeleteVolumeSnapshot` | `DeleteVolumeSnapshot` | `set_volume_snapshot` (`snapshot_op = delete`, `snapshot_name`, and owning `snapshot_operation_id`) and the outbox row are one transaction |

The accept-time `ensure_volume_snapshot_family_supported` capability
read runs **before** journaling, exactly as before: a core-managed
volume is rejected with no operation row, no intent, and no outbox
row. The rejection itself is still recorded once on the direct path
(a failed 400 row on both surfaces), per the one-row-per-RPC contract
above.

Journal-anchoring these three was **rejected** for the same reason as
the node transitions: the `operations` INSERT commits before the intent,
so a crash in between would leave a `success` audit row for a snapshot
operation that never applied. False evidence is worse for incident
response than missing evidence.

**Residual window (volume snapshot family, PR 4).** The coupled unit is
exactly one statement pair: the intent upsert (with its
`'Deleting'`-tombstone refusal) and the outbox INSERT.

- The `operations` INSERT and the `OperationStarted` event are **earlier,
  separate commits**. A crash between them and the intent commit leaves
  **no state change and no audit row** — the pre-existing window,
  unchanged by this PR, not a covered case.
- The tombstone refusal runs **inside** the adopted transaction on the
  same connection. A **non-crash conflict after the journal** produces
  exactly **one direct failed row** (`status_code = 409`, gRPC
  `ALREADY_EXISTS`), a `Failed` operation journal with its
  `OperationFailed` event, **no outbox row**, and the volume row
  byte-for-byte unchanged. Replaying a caller-supplied operation id (set by
  direct gRPC callers; the BFF and `chvctl` do not set it) with a different
  snapshot-family RPC, volume id, or canonical `snapshot_name` is also
  refused with 409/`ALREADY_EXISTS` before any marker write, naming the
  journaled operation type, volume id, and recorded vs requested
  `snapshot_name`; the original operation row is unchanged and no outbox row
  is enqueued. Independently of that snapshot-family name check, every accept
  enforces the type/resource floor: a caller-supplied `meta.operation_id` is
  scoped to one operation type and resource id, so replaying it for a
  different RPC or resource is refused with 409/`ALREADY_EXISTS` before any
  backfill, intent, marker, or accept write, naming the journaled vs requested
  RPC and resource. The marker write itself binds `snapshot_name` to the owning
  operation's recorded `correlation_id` inside the same `BEGIN IMMEDIATE`
  transaction, so the marker name can never diverge from
  `operations.correlation_id` (a concurrent NULL-correlation replay loser is
  refused there). That store-binding refusal returns the same 409 and
  likewise leaves the operation row and marker untouched: it writes no
  terminal status and produces no failed audit row. Both the fast guard's
  early refusal and this store-binding refusal are non-terminalising; only
  the per-volume live-owner refusal terminalises the refused operation as
  `Failed/INTENT_PERSISTENCE_FAILED`. A **non-retryable terminal** accept replay
  (`Succeeded`/`Rejected`/`Cancelled`/`Stale`/`Conflict`, or
  `Failed/NODE_REMOVED`) is a pure no-op that writes no marker and enqueues no
  evidence, whereas a retryable `Failed` (e.g.
  `INTENT_PERSISTENCE_FAILED`) is re-accepted only when its operation
  type/volume/name match and persists its intent, re-conflicting while
  another live owner holds the marker. A legacy NULL `correlation_id` row is
  backfilled only when the requested name matches the volume marker's
  recorded name for that operation (or the marker records no name).
- A crash after the intent + outbox commit but before the operation's
  `Accepted` status update leaves the **applied snapshot intent plus a
  `success` audit row** and a possibly **stale operation status** — the
  same audit-correct/journal-incomplete shape as PR 3c.
- A **non-crash failure of the later `Accepted` status update** returns
  an error and patches the already-committed row to `failed`/500; the
  applied intent and its evidence stay (evidence is not retracted). The
  operation row is terminalised by `fail_operation_if_active` as
  `Failed/INTENT_PERSISTENCE_FAILED`, with the failure reason in
  `error_message` (for an in-flight owner conflict, the
  409/`ALREADY_EXISTS` reason), not left `Pending`.
- Adoption is **per-RPC**. At the time of PR 4, the BFF twin routes and
  every other lifecycle RPC (including `CloneVolume`) remained post-hoc;
  later slices adopt both, and #1056 adopts `PowerButtonVm` and the
  disk/device/network lifecycle RPCs. The three `Unimplemented` shims
  and the `ResolveInspectRequiredOperation` relay remain direct-evidence
  only because they perform no local state mutation.

**Adopted in PR 5 (HTTP/BFF — VM and volume lifecycle).** These
handlers already ran the whole mutation in one `BEGIN IMMEDIATE`
transaction; the enqueue joins that transaction, so the VM/volume rows,
their desired state, the operation row, and the evidence commit together
or not at all:

| Route | Action | Shape |
|---|---|---|
| `POST /v1/vms/create` | `vm.create` | the existing transaction now also enqueues. It already carries the VM, boot volume, `vm_desired_state`, `operations`, and `vm_nic_desired_state` rows (the NIC row is written unconditionally; `network_id` defaults to `default`), plus the `networks`/`network_desired_state` writes that path performs |
| `POST /v1/vms/delete` | `vm.delete` | the existing delete/tombstone transaction now also enqueues (nic-row removal, tombstone, and operation stay in it; volume detach/retain happens later, in the orchestrator's succeeded-delete completion transaction) |
| `POST /v1/vms/resize` | `vm.resize` | the existing desired-state + operation transaction now also enqueues |
| `POST /v1/vms/metadata` | `vm.update_metadata` | the #1202 metadata projection + desired-generation + `UpdateVmMetadata` operation transaction enqueues the audit evidence in the same commit (idempotent replay returns the recorded live/succeeded operation without a second row; a terminal-failure retry retires the old key and commits a fresh operation and audit row) |
| `POST /v1/volumes/create` | `volume.create` | the existing volume + desired-state + operation transaction now also enqueues |
| `POST /v1/volumes/delete` | `volume.delete` | the existing delete/tombstone transaction now also enqueues (the DP6 in-transaction gate included) |

The `create_vm` transaction is the largest coupled unit in the outbox
today: the filesystem image/disk resolution reads happen before it, but
every row the request creates commits with its evidence. An enqueue
failure rolls the whole unit back (fail-closed), so no VM or volume is
created without a durable audit intent.

At the time of PR 5, `POST /v1/vms/mutate` (the
start/stop/reboot/snapshot dispatcher) and `POST /v1/vms/:vm_id/export`
remained post-hoc. PR 6 adopts the route's power actions (`start`,
`stop`, `poweroff`, `restart`), a later #706 slice adopts `pause`,
`resume`, and `delete`, and the final lifecycle slice adopts `migrate`
on the same route. `export` still performs its filesystem copy and
`vm_exports` writes in the handler, outside one pure-database
transaction.

**Adopted in PR 6 and its follow-up (gRPC + BFF — VM power lifecycle).**
The power family now commits its evidence with the power-state intent on
both surfaces: `start`/`stop`/`reboot` in PR 6, then
`pause`/`resume`/`delete` (gRPC `PauseVm`/`ResumeVm`/`DeleteVm` and the
matching BFF actions). The lifecycle service writes the intent through
`set_vm_power_state(input, audit)`: the `vm_desired_state` upsert and the
outbox enqueue share one `BEGIN IMMEDIATE` transaction. The operation row
and its `OperationStarted` event are earlier, separate commits (the same
residual shape as PR 3c and PR 4).

| Surface | Action(s) | Coupled intent write |
|---|---|---|
| gRPC `StartVm` | `StartVm` | `set_vm_power_state` (`desired_power_state = Running`) and the outbox row are one transaction |
| gRPC `StopVm` (operation type `ForceStopVm` when `force`) | `StopVm` | `set_vm_power_state` (`desired_power_state = Stopped`) and the outbox row are one transaction |
| gRPC `RebootVm` | `RebootVm` | `set_vm_power_state` (`desired_power_state = Running`) and the outbox row are one transaction |
| gRPC `PauseVm` | `PauseVm` | `set_vm_power_state` (`desired_power_state = Paused`) and the outbox row are one transaction |
| gRPC `ResumeVm` | `ResumeVm` | `set_vm_power_state` (`desired_power_state = Running`) and the outbox row are one transaction |
| gRPC `DeleteVm` | `DeleteVm` | `set_vm_power_state` (`desired_power_state = Deleted`) and the outbox row are one transaction |
| BFF `POST /v1/vms/mutate` (`start`, `stop`, `poweroff`, `restart`, `pause`, `resume`, `delete`) | `vm.mutate` | the same six service methods, called in-process with the request's ticket; the adapter builds the coupling from the BFF ticket (`outbox_insert` plus the committed flag), so the middleware's check-or-insert reads the flag the service flips |

- An **intent failure** leaves the existing `Failed` operation journal and
  `OperationFailed` event, **no outbox row**, and `vm_desired_state`
  byte-for-byte unchanged.
- A crash after the intent + outbox commit but before the operation's
  `Accepted` status update leaves the **applied power state plus a
  `success` audit row** and a possibly **stale operation status** — the
  same audit-correct/journal-incomplete shape as PR 3c/PR 4.
- A **non-crash failure of the later `Accepted` status update** returns an
  error and patches the already-committed row to `failed`/500; the applied
  intent and its evidence stay; the operation row is left `Pending`.
- Adoption is **per-action and per-RPC**. A later slice adopts the
  `migrate` action of the BFF `mutate` route and the `MigrateVm` RPC;
  #1056 also adopts `CreateVm`, `ResizeVm`, `PowerButtonVm`, the
  disk/device/network lifecycle RPCs, and the BFF export route (whose
  filesystem work runs before the final `vm_exports` + evidence
  transaction).

**Adopted in PR 7 (remaining BFF lifecycle and the last volume/VM
gRPC RPCs).** This slice closes the BFF in-process gaps and the
volume/VM gRPC paths that were still post-hoc. Coupling is
intent-anchored for volume attach/detach/resize and clone, and
operation-acceptance-anchored for VM snapshot/restore and migrate:

| Surface | Action(s) | Coupled write |
|---|---|---|
| gRPC + BFF | `AttachVolume`, `DetachVolume` | `set_volume_attachment`: the `volume_desired_state` attachment intent and the outbox row are one `BEGIN IMMEDIATE` transaction |
| gRPC + BFF | `ResizeVolume` | `set_volume_resize`: the resize intent and the outbox row are one `BEGIN IMMEDIATE` transaction |
| gRPC + BFF | `CloneVolume` | `materialize_clone_target`: a fresh target's `volumes` row, source re-read, `volume_desired_state` intent, and the outbox row are one transaction. A pure no-op replay writes no state and enqueues nothing, so the direct path records that request; a replay that finds the target absent (crash between journal INSERT and materialization) writes it and enqueues inside the same transaction |
| gRPC + BFF | `SnapshotVm`, `RestoreSnapshot` | `accept_if_pending_adopted`: the guarded `operations` acceptance and the outbox row are one transaction. The `operations` INSERT and `OperationStarted` event are earlier commits |
| gRPC + BFF | `MigrateVm` (including the BFF `migrate` action) | `accept_if_pending_adopted`: both fresh acceptance and a `Pending` replay perform the guarded `operations` acceptance and enqueue in one `BEGIN IMMEDIATE` transaction. A pure already-`Accepted` replay writes no state/enqueues nothing and is recorded once on the direct path (no state changed) |
| BFF | node `mutate` (all five transitions) | the same node intent writes listed under PR 3c, now called in-process with the request's ticket |
| BFF | volume snapshot create/restore/delete | the same `set_volume_snapshot` writes listed under PR 4, now called in-process with the request's ticket |
| BFF | VM snapshot delete | `delete_snapshot` deletes the `vm_snapshots` row and enqueues the outbox row in one `BEGIN IMMEDIATE` transaction; artifact removal runs first |

The volume-patch methods run their `'Deleting'`-tombstone check on the
same connection that holds the adopted transaction (the existing
`refuse_volume_patch_if_deleting_on` helper), so the adopted branch
never opens a second connection while holding the write lock. An
intent failure or tombstone refusal rolls the enqueue back and writes
exactly one direct failed row. A *pure no-op* clone replay is the
deliberate exception: it produces no outbox row and exactly one direct
success row, which is correct because no state changed on that call. A
crash replay that finds the target absent materializes it and enqueues
the evidence in the same transaction.

For VM snapshot/restore, an already-accepted operation replay performs
no guarded UPDATE, so `accept_if_pending_adopted` does not enqueue and
the direct path records the replay. Row 4 Core-managed `RestoreSnapshot`
keeps this acceptance coupling (including a `Succeeded` replay returning the
original operation without probes/writes); runtime `restore-marker.json`
phases are agent-local recovery state and create no extra outbox rows. For
`MigrateVm`, a `Pending` replay
uses the same `accept_if_pending_adopted` transaction (guarded
`Pending`→`Accepted` transition plus enqueue), so its state change and
evidence commit together; only a pure already-`Accepted` replay is a
no-state-change direct row. A fresh operation acceptance commits the
state transition and the evidence together.

**Residual window (PR 7).** The coupled unit is exactly the intent or
acceptance write plus the outbox INSERT. The `operations` INSERT and
`OperationStarted` event for the snapshot/migrate paths are earlier
commits; a crash between them and the coupled acceptance leaves the
original journal-without-evidence window (no state change and no audit
row). The BFF `create_snapshot` handler now inserts the `vm_snapshots`
tracking row and its outbox row in one transaction before dispatch, so
there is no committed `creating` row without durable evidence; a
definite dispatch rejection deletes the row and patches the pending row
to failed/500, while an ambiguous dispatch failure keeps the failed row
as a retryable pointer. After the coupled commit, the evidence is durable
and replays exactly once. Denied and pre-commit failed snapshot/migrate
requests still write one direct row and no outbox row.

**Adopted in #1056 (remaining lifecycle, network, monitoring-agent,
enrollment, and denial-flush slices).** This slice closes the remaining
listed mutation paths on both surfaces:

| Surface | Action(s) | Coupled write / anchor |
|---|---|---|
| gRPC `CreateVm` | `CreateVm` | `upsert_vm` via `persist_intent_and_accept_adopted`: the `vm_desired_state` row (`desired_power_state = Created`) and the outbox row share one transaction |
| gRPC `ResizeVm` | `ResizeVm` | `set_vm_resources` via the same helper: the CPU/memory intent and outbox row share one transaction |
| gRPC `PowerButtonVm` | `PowerButtonVm` | `set_vm_power_state` via the same helper: the power intent and outbox row share one transaction |
| gRPC `StartNetwork`, `StopNetwork`, `RestartNetwork` | same names / `ForceStopNetwork` | `set_network_status` via the same helper: the `network_desired_state` status intent and outbox row share one transaction |
| BFF `POST /v1/networks/mutate` (`start`, `stop`, `restart`) | `network.mutate` | `mutate_network_with_audit` passes the request ticket in-process to the same three lifecycle methods |
| gRPC `AddDisk`, `RemoveDevice`, `AddNet`, `ResizeDisk`, `CoredumpVm`, `UpdateOverlay`, `SendGratuitousArp` | same names | `accept_operation_adopted`: the guarded `operations` acceptance transition (`Pending`→`Accepted`) and outbox row share one `BEGIN IMMEDIATE` transaction |
| BFF `POST /v1/monitoring/agents/claim` | `agent.issue_claim` | `MonitoringAgentService::issue_claim_with_audit` → `MonitoringAgentRepository::issue_claim`: the claim insert and outbox row share one `BEGIN IMMEDIATE` transaction; the plaintext claim is returned only after commit |
| BFF `POST /v1/monitoring/agents/revoke` | `agent.revoke` | `revoke_agent` / `revoke_agent_with_audit`: the agent status update and outbox row share one `BEGIN IMMEDIATE` transaction |
| BFF `POST /v1/monitoring/agents/rotate` | `agent.rotate` | `set_rotation_pending` / `set_rotation_pending_with_audit`: the `rotation_pending` flag update and outbox row share one `BEGIN IMMEDIATE` transaction |
| BFF `POST /v1/monitoring/agents/reset` | `agent.reset` | `clear_conflict` / `clear_conflict_with_audit`: the conflict clear and outbox row share one `BEGIN IMMEDIATE` transaction |
| gRPC `EnrollNode` | `EnrollNode` | `commit_enrollment` (`crates/chv-controlplane-store/src/enrollment.rs`): one `BEGIN IMMEDIATE` transaction consumes the bootstrap token, upserts node/inventory/version, writes the optional legacy VTEP (best-effort) and fabric identity, and enqueues the outbox row last |

In addition, #1056 adopts every remaining audited mutating route that is
transactional in the control-plane SQLite database: BFF users/tokens,
networks create/update/delete/mutate, VM/volume lifecycle and
snapshots/exports/import final transactions, images, VM/cloud-init
templates, quotas, hypervisor settings, auth change-password/logout,
node mutate/enroll/revoke-certificate, alert rules/alerts/notification
test, architectures CRUD/validate/check-fleet/import/plan/discard/apply/
destroy/drift, NetBox config/dry-run/export/retry, and the CP admin
force-release and migration-cancel, internal bootstrap-token seed, and
legacy logout handlers. Each is listed with its transaction/ticket anchor
in the authoritative table above. Remaining direct-insert paths are only
read-shaped, fenced/stub, unknown-fallback, unimplemented-shim/relay,
machine-transport, denied/failed-before-commit, and no-op/idempotent
branches that change no local state; migration cancel (all outcomes) and
force-release idempotent replay are deliberate outbox-committing
exceptions that still enqueue evidence without a state change. See
[Adoption and residual status](#adoption-and-residual-status-706-1056).

For the intent-anchored lifecycle RPCs (`CreateVm`, `ResizeVm`,
`PowerButtonVm`, network start/stop/restart), the operation row and
`OperationStarted` event commit before the intent; after the intent +
outbox commit the later `Accepted` transition is a separate commit with
the same audit-correct/journal-incomplete residual as PR 3c/PR 4. A
non-crash failure of that later transition patches the committed row to
`failed` and terminalises the active operation. For the
acceptance-anchored RPCs (`AddDisk`, `RemoveDevice`, `AddNet`,
`ResizeDisk`, `CoredumpVm`, `UpdateOverlay`, `SendGratuitousArp`), the
journal INSERT and `OperationStarted` event commit before the guarded
acceptance; an already-accepted replay enqueues nothing and is recorded
by the direct path. `CoredumpVm` may backfill its dispatch payload
before acceptance, the same pre-existing shape as snapshots.

For monitoring-agent routes, the four operator mutations set their
explicit subject (`monitoring_agent`/`vm_id` for claim, agent/alert ids
otherwise), commit their mutation and outbox row together; a
`NotFound`/validation refusal rolls back and leaves one direct failed
row. The service's separate `EventType::Audit` journal rows
(`monitoring_agent.claim_issued` etc.) are appended after the commit on
a best-effort basis and are **not** `audit_log` evidence or part of the
transaction; a failure there does not undo or fail the adopted route.
The claim response is `201 Created`; the handler pre-stamps the ticket's
`success`/`201` before enqueue so the pending row already carries the
correct status before dispatch, and the middleware still patches any
later mismatch on a pending row. The inventory list
`POST /v1/monitoring/agents` remains read-shaped and unrecorded, and
`/monitoring/v1/*` guest enroll/ingest/rotate remains the
machine-to-machine transport outside the browser audit surface.

For `EnrollNode`, `commit_enrollment` performs the authoritative
single-use token validation and consumption inside the same
`BEGIN IMMEDIATE` transaction as the node/inventory/version writes,
optional VTEP/fabric registration, and outbox enqueue (enqueue last). A
token refusal rolls back before any state change; an outbox enqueue or
commit failure rolls back the token consumption and all enrollment
state, so the adapter records one direct failed row and the operator
may retry with the same token (unless it was refused). Certificate
minting still happens before the transaction: a concurrent token loser
or rolled-back commit can leave minted-but-uncommitted certificate
material that is discarded and never trusted, which is a disclosed
residual.

**Residual window (#1056).** The coupled unit is exactly the listed
intent, guarded acceptance, agent mutation, or enrollment transaction
plus the outbox INSERT. The pre-existing operation journal commits
before the intent/acceptance remain outside it (no state change and no
audit row on a crash between; stale `Pending` operation status on a
crash after the coupled commit but before the later `Accepted` update).
The monitoring-agent and certification/NetBox/alert `events` rows are
best-effort journal commits outside the durable audit contract. Denied,
failed-before-commit, and no-op replay/no-change requests still write one
direct row and no outbox row, **except** `POST
/admin/migrations/:id/cancel` (pre-stamped outbox row for every outcome,
including `NotFound`/`AlreadyRequested`/`AlreadyTerminal`) and the `POST
/admin/volumes/:id/lease/force-release` idempotent replay (fresh pending
outbox row). `EnrollNode` is atomic across its database
writes; only pre-transaction certificate issuance and per-node credential
preparation are outside it. The
denial writer shutdown drains all queued events losslessly on a clean
shutdown; the hard-kill/aborted-drain window below remains.

**Denial writer loss window (#762).** Interceptor denials have no
mutation transaction to couple to and intentionally stay on the direct
writer. The bounded channel accepts at most 1024 queued events; a full
channel drops new events and increments
`chv_grpc_denial_audit_dropped_total{cause="full"}`. On a clean
shutdown the writer closes its receiver and drains **every** already-
queued event until empty, logging the `drained` count (no fixed
64-event cap); a write failure during the drain is counted and logged
without panicking. Events racing with shutdown after the receiver closes
are rejected by `emit` with
`chv_grpc_denial_audit_dropped_total{cause="closed"}`. The
control-plane container waits up to 5 s for this drain on a clean
shutdown and aborts the writer if the budget is exceeded or the
listener failed. A hard kill, or that aborted 5 s drain, loses the
queued events **uncounted**, bounded at ≤1024 plus at most one
in-flight row. This residual is accepted: making denials durable would
require a second outbox/spool on the pre-authentication listener path,
while the request was already refused and no mutation occurred.
Operators must treat `chv_grpc_denial_audit_dropped_total` and
`chv_grpc_denial_audit_write_failures_total` as evidence gaps, not as
proof of a quiet boundary.

**Non-mutating direct-only paths (excluding the two admin exceptions
below).** The direct insert is preserved where
it is exact: auth/interceptor denials and requests that fail or roll back
before commit (no state changed), no-op/idempotent branches (no state
changed), read-shaped requests (not recorded), hard-fenced backup routes,
install stubs, unknown-path fallbacks, the three `Unimplemented`
lifecycle shims (`CreateVolume`, `DeleteVolume`,
`ApplyNetworkPolicy`), and the `ResolveInspectRequiredOperation` relay,
which performs no local CP state write. The two admin exceptions —
migration cancel (all outcomes, including `NotFound`/`AlreadyRequested`/
`AlreadyTerminal`) and force-release idempotent replay — commit outbox rows
despite no state change and are listed in the authoritative table above.
`vm.export`, reclaim-clone-target, images/templates, alerting,
auth, architectures, NetBox, certificate revocation, quotas/hypervisor
settings, and the `/admin/*`, `/api/v1/*`, `/internal/*` mutation routes
are all outbox-coupled (see the authoritative table above); there is no
remaining audited state-mutating route/RPC on a post-hoc direct insert.
On gRPC, all 35 non-shim `LifecycleService` RPCs, all five reconcile
RPCs, and all three enrollment RPCs are adopted; only the non-mutating
shims and relay are direct-evidence-only. `/monitoring/v1/*` guest
ingest (`enroll`, `ingest`, `rotate`) is machine-to-machine transport
outside the browser audit middleware, and the excluded read-only/machine
gRPC services listed in Scope have no operator audit wrapper.
`log_mutation` is tracing-only, not durable evidence.

**Check-or-insert (HTTP).** For every classified HTTP mutation the
middleware mints (server-side, UUIDv4, never read from a request header
or body) an `outbox_id` and a pre-minted `audit_id`, and puts them on the
request as an `AuditOutboxTicket`. An adopted handler passes its mutation
transaction to `commit_adopted_mutation`, which calls `enqueue_on_tx`
immediately before the commit. After the handler returns the middleware
checks the outbox by primary key:

- **row present** → the evidence row is durable; no second row is
  written. If the final outcome/status differs from the commit-time
  prediction (for example `201 Created`, or a post-commit non-2xx),
  `finalize_pending` patches the pending row via
  `patch_final_outcome`. Deterministic outcomes are pre-stamped on the
  ticket handler-side before enqueue where known (monitoring-agent claim
  `success`/201, force-release `success`/200, migration-cancel outcomes,
  bootstrap-token/logout `success`/200). If the dispatcher already won
  the race, the mismatch is logged with the `outbox_id` and the
  evidence row keeps its commit-time prediction.
- **row absent** → denied, failed before commit/rolled back, or a
  direct-recorded no-state-change/no-op branch. The migration-cancel and
  force-release idempotent-replay exceptions always commit an outbox row,
  so they do not take this branch. The middleware inserts directly,
  exactly as before.
- **check fails** → never a double write: when the ticket was committed
  (the handler enqueued and committed), the middleware trusts the
  durable outbox row and skips the direct insert; otherwise it falls back
  to the direct insert.

**Check-or-insert (gRPC).** All 43 adopted gRPC RPCs (all 35 non-shim
`LifecycleService` RPCs, the five reconcile RPCs, and the three
enrollment RPCs) use the same composition in
`finish_audited`: the adapter mints an `outbox_id`/`audit_id` pair
(UUIDv4, never from the wire), hands the `AuditOutboxInsert` to the
service, and after the RPC returns:

- **row present** → the evidence committed with the mutation's final
  transaction; the direct insert is skipped. A non-success final status
  patches the pending row via `finalize_pending` (the mutation and its
  evidence stay; only the recorded outcome changes).
- **row absent** → denied, failed before commit, rolled back, or the
  service did not adopt. The adapter inserts directly, exactly as the
  unadopted path always has.
- **check fails** → the service records that its enqueue committed in a
  per-request committed flag; a set flag means the evidence is durable in
  the outbox even though the check failed, so the adapter skips the
  direct insert (no duplicate) and logs loudly. Without the flag nothing
  was enqueued and the adapter falls back to the direct insert. If the RPC
  also reported failure, the retained row keeps its commit-time `success`
  prediction, because the patch cannot read a row the check could not —
  the same disclosed limit as the patch-failure arms of
  `patch_final_outcome`.

Both transports stamp `occurred_at_ms` (and the outbox row's
`created_at_ms`, its initial due time) at **enqueue**, not request
start: the BFF ticket does it when it builds the insert, and the adopted
`chv-controlplane-store` methods clone the pre-minted row and re-stamp it
immediately before `enqueue_on_tx`. The direct no-state-change path keeps
its post-handler stamp.

The composition assumes **enqueue is the last fallible operation** of an
adopted mutation; that is true for every current adopted site. The
committed flag makes the check-error fallback duplicate-free even if a
future service ever enqueues and then fails. Patching a committed row's
final outcome is evidence-preserving either way: the mutation and its
row stay, only the recorded `outcome`/`status_code` changes.

No path produces two rows for one request, and no adopted success path
produces zero rows: the outbox row and the mutation are one commit. The
verification evidence is `crates/chv-webui-bff/tests/audit_log.rs`
(adopted success, rollback after the `BEGIN IMMEDIATE` mutation
transaction, crash between commit and middleware return, injected
post-commit non-2xx, unadopted route, oversized actor, distinct ids) and
the `server_audit_*` adoption tests in
`crates/chv-controlplane-service/src/server_audit_tests.rs` (one
dispatched row per adopted RPC, the post-commit-failure patch path — a
service that enqueues and then fails keeps exactly one row whose
outcome/status are patched; removing `finalize_pending` fails that test —
rollback/denial with no outbox row, crash replay, a mock service that
ignores the ticket writing one direct row and no outbox row, oversized
payload rolls back).

The contract adoption relies on:

- **Enqueue is transactional.** An adopted mutation calls
  `enqueue_on_tx` inside the transaction it already holds, so the
  `audit_outbox` row commits with the mutation or not at all. The row
  carries a pre-minted `audit_id` and the already-redacted
  `AuditLogInsert` as JSON; the dispatcher never re-derives content.
- **Enqueue is at-least-once; dispatch is exactly-once.** The emitter
  mints one `outbox_id` per request. A duplicate enqueue is a loud
  store error (there is no `INSERT OR IGNORE` against the outbox key),
  while a replayed *dispatch* is safe: `complete` inserts the
  `audit_log` row and flips the outbox row to `dispatched` in one
  transaction, reusing the pre-minted `audit_id`. There is no dedupe
  scan and no duplicate evidence row.
- **No dead-letter and no attempt ceiling.** Audit evidence is never
  droppable, so failed dispatches retry forever with 1 s → 60 s capped
  exponential backoff (±20 % jitter). The claim lease is 60 s; a
  dispatcher crash simply lets the lease expire and the rows return.
- **Bounded staleness.** An adopted path's row becomes visible to the
  admin API at most one dispatch interval plus one backoff step after
  commit (default ≈ 2 s), including a replay pass immediately after
  restart. Direct no-op/denied/failed rows keep the immediate visibility
  above.
- **Adopted success paths fail closed at commit.** If the enqueue
  itself fails, the mutation transaction fails, so the post-hoc 500
  `AUDIT_LOG_WRITE_FAILED` cannot happen for an adopted route. The
  caller instead gets a 500 saying the mutation was not performed, and
  the middleware records that failed request once on the direct path.
  Denied/failed-before-commit/no-op/no-state-change paths (other than the
  migration-cancel and force-release replay exceptions) keep the direct
  post-hoc insert above.
- **The crash window closes only where mutation and outbox share a
  commit.** Every adopted store method enqueues inside the transaction
  that already commits the mutation, so a crash after that commit and
  before the adapter's post-hoc insert loses nothing: the dispatcher
  replays the row. Coverage is per-write, not per-RPC, where an RPC
  performs more than one commit:
  - `RotateNodeCertificate` and `ReportBootstrapResult` carry the row
    on their single mutation transaction. `EnrollNode` commits token
    consumption, node/inventory/version writes, optional VTEP/fabric
    registration, and the outbox row in one `BEGIN IMMEDIATE`
    transaction via `commit_enrollment`; a token refusal or enqueue
    failure rolls everything back. Only certificate issuance and per-node
    credential preparation precede the transaction (minted/prepared-but-
    uncommitted material can be discarded on a refusal or rollback).
    `vms/import` still has its temporary-directory setup and file move before
    the final transaction.
  - the four reconcile `Apply*DesiredState` RPCs couple their **primary**
    desired-state write (the one that changes the resource). The
    convergence event appended afterwards is a separate commit: a crash
    between the two leaves the desired-state change and its audit row
    durable with no `events` row (the same partial-mutation shape that
    exists today, now with the evidence present rather than missing), and
    a late event-append failure patches the already-committed row to
    `failed` — the mutation and evidence stay, only the recorded outcome
    changes. Coupling the *later* event append instead was rejected: it
    would leave the earlier state change unaudited on crash.
  - `AcknowledgeDesiredStateVersion` couples the observed-state
    acknowledgement; the operation-status update and the convergence
    event that follow are separate commits with the same residual shape.
  - the five node-lifecycle transitions (`PauseNodeScheduling`,
    `ResumeNodeScheduling`, `DrainNode`, `EnterMaintenance`,
    `ExitMaintenance`) couple the **intent** write only. Their operation
    row and `OperationStarted` event are earlier commits, so a crash
    between journal and intent leaves no state change and no audit row
    (the pre-existing window); a crash after the intent commit leaves the
    applied state and its `success` row with a possibly stale `Pending`
    operation that a retry completes synchronously (fresh auto-shape
    retries reconcile stale retryable siblings for all five controls).
    They never leave an `Accepted` row for agent dispatch (P5-L1).
    Coupling the journal
    instead was rejected: it would record a `success` audit row for a
    scheduling change a later crash prevented (false evidence), not merely
    missing evidence.
  - the three volume snapshot-family RPCs (`SnapshotVolume`,
    `RestoreVolume`, `DeleteVolumeSnapshot`) couple the **intent** write
    only. Their operation row and `OperationStarted` event are earlier
    commits with the same residual shape as the node transitions, and
    journal-anchoring was rejected for the same false-evidence reason.
  - `StartVm`, `StopVm`, `RebootVm`, `PauseVm`, `ResumeVm`, and `DeleteVm`
    (and the BFF `mutate` power actions through the same service methods)
    couple the **intent** write
    only. Their operation row and `OperationStarted` event are earlier
    commits with the same residual shape, and journal-anchoring was
    rejected for the same false-evidence reason.
  - `AttachVolume`, `DetachVolume`, and `ResizeVolume` (and the BFF
    `volume.mutate` actions through the same service methods) couple the
    **volume intent** write only. Their operation row and
    `OperationStarted` event are earlier commits with the same residual
    shape.
  - `CloneVolume` and the BFF `volume.clone` action couple the **target
    materialization** transaction. Because that transaction writes the
    target rows, the source re-read, and the intent together, a crash
    before it leaves no target and no row; a *pure no-op* replay
    deliberately enqueues nothing and is recorded by the direct path. A
    replay that finds the target absent after a crash materializes it and
    enqueues the evidence in the same transaction.
  - `SnapshotVm` and `RestoreSnapshot` (and the BFF `POST
    /v1/vms/snapshots/create` and `/v1/vms/snapshots/restore` routes) couple
    the **operation acceptance** only. Their journal INSERT and
    `OperationStarted` event are earlier commits; a crash between them and
    acceptance leaves the original journal-without-evidence window. An
    already-accepted replay performs no guarded UPDATE and is recorded by
    the direct path. The BFF `create_snapshot` handler instead inserts the
    `vm_snapshots` tracking row and its outbox row in one transaction
    before dispatch (then calls the lifecycle method without a second
    ticket); a definite dispatch rejection deletes the row and the
    middleware patches the pending evidence to failed/500, while an
    ambiguous dispatch failure keeps the failed row as a retryable pointer.
  - `MigrateVm` (and the BFF `vm.mutate` `migrate` action) couples the
    **operation acceptance** via `accept_if_pending_adopted`. Both a fresh
    acceptance and a `Pending` replay run the guarded transition and
    enqueue in one `BEGIN IMMEDIATE` transaction; a pure already-`Accepted`
    replay performs no state write and no enqueue, and is recorded by the
    direct path. The journal INSERT and `OperationStarted` event remain
    earlier commits.
  - `CreateVm`, `ResizeVm`, `PowerButtonVm`, `StartNetwork`,
    `StopNetwork`, `RestartNetwork`, and the BFF `POST
    /v1/networks/mutate` twins couple the **desired-state intent** write
    (`upsert_vm`, `set_vm_resources`, `set_vm_power_state`,
    `set_network_status`) via `persist_intent_and_accept_adopted`. Their
    operation row and `OperationStarted` event are earlier commits; the
    later `Accepted` update is a separate commit with the same
    audit-correct/journal-incomplete residual.
  - `AddDisk`, `RemoveDevice`, `AddNet`, `ResizeDisk`, `CoredumpVm`,
    `UpdateOverlay`, and `SendGratuitousArp` couple the **guarded
    operation acceptance** via `accept_operation_adopted`; their journal
    INSERT and `OperationStarted` event are earlier commits, and
    `CoredumpVm` may backfill its dispatch payload before acceptance.
    An already-accepted replay enqueues nothing and is recorded by the
    direct path.
  - The four BFF monitoring-agent operator routes
    (`/v1/monitoring/agents/{claim,revoke,rotate,reset}`) couple the
    claim insert / agent update / rotation flag / conflict clear with
    the outbox row in one `BEGIN IMMEDIATE` transaction; the service's
    separate `events` journal rows are best-effort commits after the
    mutation.
  - The BFF `vms/snapshots/delete` handler couples the `vm_snapshots`
    row DELETE; artifact removal precedes the transaction, so a crash
    between them leaves the row (and its pointer) intact and retryable.
  - The BFF `vms/export` handler couples the final `vm_exports` insert
    and evidence; filesystem copy/tar precedes it, so a crash before the
    transaction can leave an unreferenced export directory but never a
    committed export row without evidence.
  - The BFF `volumes/reclaim-clone-target` handler passes its ticket into
    `reclaim_clone_target_with_audit`, which enqueues inside the reclaim
    transaction; a refusal that changes no state writes one direct row.
  - BFF images/templates/quotas/hypervisor/auth/nodes-enroll/revoke,
    alerting, architectures, NetBox, and the CP admin/internal/legacy
    mutation routes couple their database mutation and evidence in one
    transaction (see the authoritative table above); auxiliary `events`
    appends, node-enroll cache-file removal, and architecture apply/destroy
    later plan/topology/operation commits are outside the coupled unit
    and documented above.
  - `RotateNodeCertificate`, `ReportBootstrapResult`, and the reconcile
    RPCs have no earlier mutation commit on their adopted path.

  This is a per-path guarantee only. It does not cover no-emitter
  writers, and it assumes the single active control-plane database survives a
  crash — there is no automatic HA/failover or implemented replication today
  (ADR-051/E14 is design-only; a passive non-serving replica would not
  dispatch or serve without fenced promotion). See
  [Adoption and residual status](#adoption-and-residual-status-706-1056).

**Lock scope.** Wrapping the formerly autocommit `users`/`tokens`
statements in a transaction extends the SQLite write lock by one INSERT
(the outbox row) per adopted mutation; it introduces no new lock
ordering. Those transactions, and `networks/create`, use
`BEGIN IMMEDIATE`, because their first statement is a write; a
deferred `BEGIN` would only defer the same lock and risk a
`SQLITE_BUSY` at that first write statement (the mutation) instead of
at `BEGIN`. The BFF outbox paths converted for #706 (all but
`vms/import`, which keeps its pre-existing transaction) and the PR 3c
and PR 4 intent methods follow the same discipline — not a repo-wide
rule. The **other** PR 3a/3b adopted methods still open a deferred
`begin()`: identical atomicity, but the first statement performs the
lock upgrade (busier under contention). `networks/update`,
`networks/delete`, and `vms/import` already held a transaction, so only
the extra INSERT is new there.

On gRPC the adopted store methods take an optional outbox row; many open
a transaction only when one is present (otherwise they keep the original
autocommit statement), while `register_fabric_identity` and the desired-
state upserts already held one unconditionally. #1056 enrollment uses
`commit_enrollment` with an unconditional `BEGIN IMMEDIATE` covering
token consumption, node/inventory/version writes, optional VTEP/fabric
registration, and the enqueue last; `set_vm_resources` and
`set_network_status` wrap the intent plus outbox INSERT in
`BEGIN IMMEDIATE` on the adopted branch; the monitoring-agent
`issue_claim`/`revoke_agent`/`set_rotation_pending`/`clear_conflict`
methods use `BEGIN IMMEDIATE` when a row is present; and the guarded
`accept_if_pending_adopted` acceptance plus enqueue is one transaction.
The rotation compare-and-swap and bootstrap-result upsert gain a
transaction around the mutation statement plus the outbox INSERT on the
adopted path. On the reconcile path
`set_state_preserving_policy` and the four observed-state
acknowledgements gain a transaction around the mutation statement plus
the outbox INSERT on the adopted path. For the PR 3c node transitions
`set_scheduling_paused`, `set_drain_intent`, and
`set_state_preserving_policy` wrap the single intent statement plus the
outbox INSERT in `BEGIN IMMEDIATE` when a row is present (the `None`
branch keeps the original autocommit statement). Because
`set_state_preserving_policy` is shared with `ApplyNodeDesiredState`
(PR 3b), that adopted branch's move from a deferred `begin()` to
`BEGIN IMMEDIATE` applies to that reconcile RPC too: it stays a
single-statement mutation in one transaction under WAL with the 5s
`busy_timeout`, with identical atomicity and no lock-ordering change.
For the PR 4 volume snapshots `set_volume_snapshot` always wraps the
single intent UPSERT in `BEGIN IMMEDIATE`, and enqueues the outbox INSERT
inside the same transaction when a row is present; the `None` branch uses
the same transaction with no enqueue so the owner/status checks, the
marker read, and the patch stay atomic. Its `'Deleting'` tombstone check
now runs on the **same connection inside that transaction**: the pool-level helper would acquire a **second**
connection while the first still holds the `BEGIN IMMEDIATE` write
lock. That costs a connection per in-flight adopted mutation — the
shipped configs allow four, so concurrent mutations can stall waiting
for one — and on SQLite's shared-cache in-memory test database the
second connection's read blocks on the held write lock. Running the
check on the held connection needs no extra connection and observes
exactly the row state the patch saw. The check is a
connection-taking helper shared by both branches, so the conflict
semantics are identical.
Every transaction is held for the store call only — never across
certificate minting, the convergence event append, the operation-status
update, or transport work — so no new lock ordering is introduced.

**Actor-field cap (NIT 5 decision).** The store caps the serialized
payload at 16 KiB; the direct path has no explicit bound on `actor_id` /
`actor_username` / `actor_role`. Adopted sites **fail closed**: the row
is never silently truncated. An oversized payload makes enqueue fail, the
mutation transaction rolls back (no mutation without durable evidence),
and the middleware records the failed request once on the direct path
(which does not truncate the actor either). Covered by
`oversized_actor_fails_closed_and_rolls_back` in the BFF audit tests.

**Username bound (review S2).** To keep that fail-closed path
unreachable for API-created users, `POST /v1/users/create` rejects a
`username` longer than 256 characters with the existing validation shape
(400 `BAD_REQUEST`, no truncation). `users/update` has no rename field,
so there is nothing else to bound. Residual risk, stated honestly: the
bound is enforced only on this creation path. A username longer than 256
characters that already exists in the database (created before this
change, written out-of-band, or seeded/managed outside the BFF) still
works for login and still yields an oversized `actor_username`; that
user's adopted mutations would fail closed until the row is corrected.
The login/JWT path itself performs no username-length validation beyond
the request body limit — it does not need one to be correct, but it does
not close the legacy-row case.

Dispatched outbox rows are kept for 7 days (`[audit]
outbox_retention_days`, validated 1..=365) and pruned in bounded
batches; pending rows are never pruned. This cleanup is plumbing, not
evidence deletion — `audit_log` retention is separate.

**Verification scope.** The crash window and the tx coupling are proven
deterministically by `crates/chv-webui-bff/tests/audit_log.rs` and the
gRPC adoption tests in
`crates/chv-controlplane-service/src/server_audit_tests.rs` (the
`SIGKILL` end-to-end test from the design is a follow-up, not
implemented): an adopted mutation that commits with the emitter never
running is replayed exactly once by the dispatcher, and a **commit
failure after a successful enqueue** (the
`commit_failure_after_a_successful_enqueue_rolls_back_mutation_and_outbox`
test, using a deferred foreign key that SQLite only checks at `COMMIT`)
leaves neither the mutation nor the outbox row — which a pool/autocommit
enqueue could not satisfy. The gRPC tests additionally cover each
adopted RPC's dispatched row, the failed/denied direct row with no
outbox row, crash replay, a mock service that ignores the ticket and
writes one direct row/no outbox row, and the oversized payload rollback
(`oversized_audit_payload_rolls_back_the_adopted_rotation`
in `enrollment.rs`, and
`server_audit_reconcile_oversized_payload_rolls_back_the_adopted_write`
for reconcile). The reconcile slice adds, per adopted RPC, one
dispatched row reusing the pre-minted `audit_id` with a second pass
proven to be a no-op; a stale-generation rollback (no outbox row, no
desired-state change, one direct failed row); a missing observed-state
row on `AcknowledgeDesiredStateVersion` (one direct 404 row, no outbox
row); crash replay; the post-commit-failure patch path (a reconcile
service that enqueues and then fails keeps exactly one row whose
outcome/status are patched); the unadopted shape (a service that
ignores the ticket writes one direct row and no outbox row); and both
check-error branches of the gRPC composition (a committed enqueue whose
lookup fails must not direct-insert and is replayed from the durable
row; an uncommitted one falls back to exactly one direct failed row).
The PR 3c lifecycle slice adds, per adopted RPC, an applied-intent
read-back from `node_desired_state` (state, reason, and
`scheduling_paused`/`allow_workload_stop` as applicable) plus the same
one-dispatched-row proof (pre-minted `audit_id` reused, second pass a
no-op), an intent failure (missing `node_desired_state` row: no outbox
row, the `Failed` operation journal and `OperationFailed` event intact,
exactly one direct 404 row), crash replay, the `EnqueueThenFail` patch
path on `PauseNodeScheduling`, and an oversized payload that rolls the
intent back (state unchanged, zero outbox rows).
The PR 4 volume-snapshot slice adds, per adopted RPC, an applied-intent
read-back from `volume_desired_state` (`snapshot_op` =
`create`/`restore`/`delete`, the request's `snapshot_name`, and the
owning `snapshot_operation_id`) plus
the same one-dispatched-row proof (pre-minted `audit_id` reused, second
pass a no-op); a `Deleting` tombstone (one direct 409 row, no outbox
row, tombstone byte-for-byte unchanged, `Failed` journal with
`INTENT_PERSISTENCE_FAILED`); crash replay for all three RPCs; the
`EnqueueThenFail` patch path on `SnapshotVolume`; an oversized payload
that rolls the intent back (state unchanged, zero outbox rows).
The PR 7 lifecycle RPCs (`AttachVolume`, `DetachVolume`,
`ResizeVolume`, `CloneVolume`, `SnapshotVm`, `RestoreSnapshot`,
`MigrateVm`) are adopted by the same wire macro; their enqueue atomicity
is pinned at the store tier (section above) and their BFF wiring by the
routed test. The #1056 slice adds per-RPC success/outbox/dispatch/no-replay
coverage for all fourteen newly exercised lifecycle RPCs
(`server_audit_adopted_lifecycle_rpcs_adopt_outbox_per_rpc`), a
deterministic crash-replay exactly-one-row test
(`server_audit_adopted_lifecycle_crash_replay_writes_exactly_one_row`),
and an enqueue-failure rollback test for each
(`server_audit_adopted_lifecycle_rpc_rolls_back_mutation_when_outbox_enqueue_fails`);
the three `Unimplemented` shims and the `ResolveInspectRequiredOperation`
relay are pinned to write one direct row with no outbox row
(`server_audit_unadopted_shims_and_relays_write_direct_rows_without_outbox`).
Enrollment adds atomic commit/crash-survival, outbox-failure rollback of
token and state, reused/invalid/expired token refusal before issuance,
and best-effort legacy VTEP coverage (`server_audit_enroll_node_*` in
`server_audit_tests.rs` plus store `validate` tests). The monitoring-agent
operator routes add pending-outbox commit, crash survival before
dispatch, no replay, `201 Created` status patching, direct `404` failure,
enqueue-failure rollback for all four routes, best-effort `events`
failure, and no plaintext claim before commit
(`monitoring_agent_operator_*` in `tests.rs`). The denial writer adds
lossless drain of 200 queued events (>64), post-close rejection, dedupe
preservation, and write-failure logging
(`denial_audit::tests`), plus the container clean-shutdown 5 s
wait/abort path. BFF routed delete and lifecycle tests cover
`/v1/vms/delete` (`vm.delete`), `/v1/volumes/delete` (`volume.delete`),
and the remaining lifecycle routes including `/v1/networks/mutate`; the
BFF audit unit test pins non-200 success/failed final-status patch
selection (`final_response_differs`). The #1056 review additions cover:
BFF template/cloud-init create-delete-clone (minted/path subjects,
rollback), hypervisor settings update/apply-profile and quota
create/update/delete (exact methods/subjects, rollback), node
enroll/revoke-certificate (subject, rollback, cache step boundary),
`vm.export` (success + rollback removing the export directory), fenced
backup and read-shaped architecture POSTs (no outbox row), direct-SQL
rollback for users/tokens/images, body-derived/minted resource id
assertions, architecture CRUD/validate/check-fleet/import/plan/discard/
apply/destroy/drift (fresh + cached), NetBox config/dry-run/export/retry,
alerting rule/incident/notification mutations with in-transaction
incident retirement and rollback, and the exact
`monitoring_agent`/`network` subjects. CP route tests pin force-release
(replay/dispatch once/rollback), migration-cancel deterministic
outcome/status pre-stamping and rollback, bootstrap seed rollback, legacy
logout success/rollback, non-mutating CP surfaces direct-only, and
monitoring-agent operator route pending/crash/no-replay/201-prestamp/
404/rollback/events-failure behavior. gRPC tests pin `MigrateVm`
`Pending` replay commit/crash/rollback and already-`Accepted` no-op
direct row (`server_audit_migrate_vm_*`).
The store suite pins the rotation transaction's atomicity directly
(`test_rotate_certificate_serial_audit_is_atomic_with_the_compare_and_swap`:
a lost compare-and-swap commits neither the serial nor the outbox row)
and the reconcile upsert's
(`test_upsert_vm_audit_is_atomic_with_the_desired_state_write`: a stale
generation commits neither the fragment nor the outbox row, an accepted
one commits both with the pre-minted ids;
`test_upsert_vm_audit_commit_failure_rolls_back_the_desired_state_write`:
a successful enqueue whose COMMIT fails rolls the desired-state write
back too. The PR 3c intent methods have the same pair:
`test_set_scheduling_paused_audit_commit_failure_rolls_back_the_intent`
(and `..._is_atomic_with_the_intent`, which also pins the `NotFound`
rollback),
`test_set_drain_intent_audit_commit_failure_rolls_back_the_intent`
(and `..._is_atomic_with_the_intent`, which pins the applied `Draining`
state and the pre-minted ids), and
`test_set_state_preserving_policy_audit_commit_failure_rolls_back_the_state`
(and `..._is_atomic_with_the_state`, which pins `Maintenance` plus
`state_reason`). The PR 4 snapshot-family intent method has the same
pair:
`test_set_volume_snapshot_audit_commit_failure_rolls_back_the_intent`
(a successful enqueue whose COMMIT fails rolls the intent back too) and
`test_set_volume_snapshot_audit_is_atomic_with_the_intent` (the `Some`
branch commits the intent plus the pre-minted ids, the `None` branch
still commits with no outbox row, and a `Deleting` tombstone is refused
from inside the transaction with the row left unchanged).

The PR 7 slice adds:
- store tests pinning each new adopted method's two branches: the adopted
  branch commits the intent and the pre-minted outbox ids together, an
  in-transaction rejection enqueues nothing, the `None` branch commits
  with no outbox row, and a *pure no-op* clone replay writes no state and
  enqueues nothing (an `Accepted` accept replay also enqueues nothing)
  (`crates/chv-controlplane-store/src/tests.rs`). The `MigrateVm`
  `Pending` replay transaction and already-`Accepted` no-op are pinned by
  `server_audit_migrate_vm_pending_replay_commits_outbox_and_survives_crash`,
  `server_audit_migrate_vm_pending_replay_rolls_back_status_when_enqueue_fails`,
  and `server_audit_migrate_vm_accepted_replay_records_direct_row_only` in
  `server_audit_tests.rs`;
- routed BFF coverage in `crates/chv-webui-bff/tests/audit_log.rs` for
  volume attach/detach/resize, clone, the volume snapshot twins, VM
  snapshot create/restore/delete, all five node transitions, and the
  `migrate` action, each asserting one pending outbox row, no direct row,
  and one dispatched evidence row (the stand-in adapter commits the
  ticket; the store coupling above is what proves the transaction);
- `committed_state_and_outbox_replay_exactly_once_after_restart` in
  `crates/chv-controlplane-service/src/audit_outbox_dispatcher.rs`,
  which commits a state row and an outbox row in one transaction,
  models the crash by never dispatching, then starts a fresh dispatcher
  and asserts the startup pass replays exactly one row and a second
  pass is a no-op. This is the deterministic commit/restart boundary
  the design's SIGKILL test would model; no process signal is needed
  because the contract is about the commit returning before any dispatch
  runs, not about which instruction was executing.

A stuck outbox (dispatcher wedged, database errors) delays evidence
rather than losing it; see
[`docs/runbooks/audit-outbox.md`](../../runbooks/audit-outbox.md) for
the metrics and triage. The interceptor-denial writer (#762) still
inserts directly into `audit_log` because denial events have no mutation
transaction to couple to; #1056 makes its clean shutdown flush every
queued event losslessly instead of capping the drain at 64, while a hard
kill or aborted 5 s drain remains an accepted uncounted residual.

### Background and node-local writes

Three privileged-write classes are outside both request-path emitters
and the outbox above. They are **no-emitter** — not post-hoc, because no
row is ever attempted — are tracked under #706, and this branch changes
no behavior for any of them. A crash consequence for this class is
therefore "mutation durable, evidence absent forever" (see
[Adoption and residual status](#adoption-and-residual-status-706-1056)).

**Migration reaper (background, no audit emitter).**
`MigrationReaper` in
`crates/chv-controlplane-service/src/migration_reaper.rs` writes with no
request to hang a row on and has no `audit_log`/`audit_outbox`
reference; its only durable record is the `migrations`/`operations`
journal it mutates:

| Write | Function (line) | Effect |
|---|---|---|
| Terminalize a stalled migration | `fail_migration` (821) | `migrations.phase = 'Failed'`, `agent_cancel_pending = 1`, resume intent |
| Fail the parent operation | `fail_operation` (870) | `operations.status = 'Failed'`, `error_code = MIGRATION_STALLED` |
| Drain agent-side cancels | `drain_pending_agent_cancels` (266) | confirmation/parking writes on `migrations` plus `CancelMigration` to the source and destination agents |
| Auto-resume the source VM | `drain_pending_resumes` (641), `resume_source_vm` (916) | resume-state writes on `migrations` plus `ResumeVm` to the source agent |

These are system-actor mutations: there is no authenticated user or node
principal to attribute them to, so an operator reading `audit_log`
cannot see that the reaper failed a migration, cancelled a detached
agent task, or resumed a source VM.

**Node-local storage (`chv-stord`, no audit emitter).**
`cmd/chv-stord`, `crates/chv-stord-core`, and
`crates/chv-stord-backends` mutate host storage directly: open/close,
attach/detach, resize, snapshot/clone preparation, restore/delete
snapshot, destroy, device policy, and disk-migration state. None of
these references `audit_log` or `audit_outbox`; stord persists only its
own session table and emits logs and metrics. When such a mutation is
driven by a control-plane dispatch, the only control-plane record is the
dispatch's `operations` row (for example the `Accepted` `DeleteVolume`
operation behind `POST /v1/volumes/delete`), which is journal state, not
audit evidence.

**Node-local networking (`chv-nwd`, no audit emitter).**
`cmd/chv-nwd` and `crates/chv-nwd-core` apply host network topology
(bridges, VXLAN/VTEP, the WireGuard fabric, dnsmasq) and keep their own
topology/ownership journal. Neither crate references `audit_log` or
`audit_outbox`. A control-plane-driven network change reaches nwd via the
node agent, so the control-plane record is the dispatch's journal
(`operations`) and desired-state rows, not audit evidence; nwd's journal
is host-local state.

All three classes need a deliberate system actor and a transaction (or a
dedicated producer) to couple an evidence row to; that adoption remains
#706 work.

## Denials and anonymous actors

The audit middleware wraps the role middlewares, so a 403 from
`viewer_middleware`/`operator_middleware`/`admin_middleware` is
recorded with the verified credential's actor and role. A request with
no valid credential (401) is recorded with the literal actor
`anonymous` / `anonymous` / `anonymous`; the BFF never infers an actor
from an unverified body or header.

On gRPC the actor comes only from the mTLS `PeerNodeId` extension
inserted by the interceptor; a wire-asserted `node_id` is never used
for attribution. `EnrollNode` is token-authenticated rather than
certificate-authenticated, so it forces the anonymous actor and labels
`auth_source: "bootstrap_token"`. When the interceptor ran in insecure
dev mode (`CHV_ALLOW_INSECURE=1`), the handler sees `InsecurePeer`, the
row is anonymous, and `auth_source` is `insecure`. Interceptor-level
certificate rejections **do** write a durable anonymous row, even though
they happen outside the handler: `action=interceptor_denied`,
`method=gRPC`, `path=<fully-qualified gRPC service>`, `outcome=denied`,
`status_code=401`, with the reason and serial in `metadata` (see the
denial boundary above).

## Redaction contract

The audit row never stores:

- `Authorization` or `Cookie` headers, or any token/JWT/API token;
- passwords or password hashes;
- S3 access keys, secret keys, or session tokens;
- request bodies or query strings;
- arbitrary handler payloads.

`metadata` is constructed from an explicit allowlist:

| Emitter | Allowlisted `metadata` keys |
|---|---|
| HTTP (`crates/chv-webui-bff/src/audit.rs`) | `auth_source` |
| BFF console relay (`crates/chv-webui-bff/src/console_observability.rs`) | `transport`, `result`, optional `node_id`, optional `ticket_jti`, optional `mode` |
| gRPC handlers (`crates/chv-controlplane-service/src/server.rs`) | `transport`, `auth_source`, optional `peer_node_id`, optional `certificate_serial`, optional `node_credential_id`, `node_credential_node`, `node_credential_audience`, `node_credential_epoch` |
| gRPC interceptor denials (`crates/chv-controlplane-service/src/denial_audit.rs`) | `transport`, `auth_source`, `reason`, optional `certificate_serial` |

`peer_node_id` and `certificate_serial` come from the transport-verified peer
extensions. The `node_credential_*` fields are derived server-side from the
active, non-revoked `node_agent_credentials` row for that verified peer node
(metadata only; the secret is never read or decrypted for audit) for
certificate-authenticated mTLS handlers (`auth_source: "mtls"`). Client-supplied
`x-chv-node-credential-*` headers are not an audit source and cannot fabricate
credential evidence; `EnrollNode` (anonymous bootstrap-token auth) and insecure
dev requests emit no credential evidence. The credential secret is never on the
allowlist and is never recorded. BFF certificate revocation also records the
credential ids retired by that request in its durable audit event details as
`revoked_node_credential_ids` (and returns `revoked_credential_ids`), never the
secret: whole-node containment retires the active credential, while an
explicit-serial revocation retires it only when the serial equals the node's
current client or server serial.

A future field must be added deliberately to the relevant allowlist and
must be safe to retain for the full retention period. No repository path
exposes free-form metadata from request data. The gRPC emitters also cap
every request-derived string before insert and never record a bootstrap
token, credential secret, certificate, or handler error detail. The console
emitter records only the server-minted non-credential `jti`, never the signed
ticket itself, and never boots-log content or console frame bytes; its
metrics (`chv_bff_console_operations_total`,
`chv_bff_console_sessions_closed_total`, `chv_bff_console_frames_total`,
`chv_bff_console_bytes_total`) carry only fixed operation/result/direction/
reason labels and numeric counts.

## Admin API

Both endpoints require the `admin` role (and repeat `require_admin` in
the handler as defense in depth).

`POST /v1/audit-log` — filtered page:

```json
{
  "actor": "alice",
  "resource_kind": "vm",
  "resource_id": "vm-123",
  "action": "vm.delete",
  "outcome": "denied",
  "from_ms": 1700000000000,
  "to_ms": 1700003600000,
  "limit": 100,
  "offset": 0
}
```

`actor` matches either the stable actor id or the username. Time bounds
are inclusive. `limit` is clamped to 1..=500 and defaults to 100.
Response: `{ items, count, total, limit, offset }`, newest first with a
stable `(occurred_at_ms DESC, audit_id DESC)` order.

`POST /v1/audit-log/export` — same filters plus `format: "csv"|"json"`
(default `csv`). Exports are bounded to 1..=10,000 rows (default
1,000), chronological and stable. JSON includes
`{ items, count, total, truncated }`; CSV sends
`x-audit-export-total` and, when bounded, `x-audit-export-truncated:
true`. CSV fields are RFC 4180 quoted and spreadsheet-formula
neutralized (a field whose first non-whitespace character is a formula
trigger `=`/`+`/`-`/`@`, or that begins with a tab/CR, is prefixed with
a single quote — covering importers that trim the field before
evaluating it). Both query and export responses carry
`Cache-Control: no-store`: the trail holds actor identities and source
addresses and must never be cached by a shared browser or
intermediary.

## Retention

`[audit] retention_days` defaults to **365**; `sweep_interval_secs`
defaults to **86400** and is floored at 60. The control-plane startup
runs an immediate sweep and then a bounded periodic sweep. Only rows
strictly older than `now - retention_days` are deleted; a row exactly
at the cutoff is retained. Sweep failures are logged and leave the
previous rows in place — retention never blocks startup or requests.

Deletion is **batched**: each statement removes at most 5,000 rows
(oldest first) and the sweep loops to completion, so a large backlog
cannot hold the SQLite write lock in one transaction and turn
successful mutations into 500 `AUDIT_LOG_WRITE_FAILED` responses.

`[audit] max_rows` (default **1,000,000**) is a hard ceiling on table
size: after every age sweep the worker prunes the table down to its
`max_rows` newest rows, oldest first, in the same bounded batches.
Age retention alone cannot bound the table when rows arrive faster
than they age out — an anonymous-denial flood, for example, is always
recorded (denials are evidence) and could otherwise grow the database
without limit. Hitting the cap logs a `warn`: evidence is being
discarded ahead of schedule and the operator should investigate the
flood or raise the cap.

Configuration validation rejects `retention_days = 0`,
`retention_days > 36500` (overflow guard on the millisecond cutoff),
`sweep_interval_secs < 60`, `max_rows < 1000`,
`max_rows > 1000000000000`, `outbox_dispatch_interval_secs < 1`, and
`outbox_retention_days` outside `1..=365`. Outbox retention applies only
to **dispatched** plumbing rows; pending rows are never pruned and the
evidence table's own retention above is unchanged.
