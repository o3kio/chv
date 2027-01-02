# CHV Operations Guide

Day-2 operations for CHV deployments: monitoring, troubleshooting, backups, and scaling.

---

## Monitoring

### Health Endpoints

| Endpoint | Purpose | Expected |
|----------|---------|----------|
| `curl http://127.0.0.1:8080/health` | Control plane liveness (loopback HTTP, install.sh shape; quick-install binary TLS uses `https://127.0.0.1:443/health` with `--cacert /etc/chv/certs/ca.crt`) | `200 OK` |
| `curl http://127.0.0.1:8080/ready` | Control plane readiness | `200 OK` after migrations |
| `curl http://127.0.0.1:8080/health/deep` | Component-level deep health | `200 OK` (degraded) or `503` (unhealthy) |
| `curl http://127.0.0.1:9901/metrics` | Agent Prometheus metrics | Prometheus text format |
| `curl --cacert /etc/chv/certs/ca.crt https://127.0.0.1/health` | Edge/binary HTTPS health through the default TLS listener (multi-host `--role=control-plane` trust CA is `/etc/chv/pki/cp-server-ca.crt`) | `200 OK` |

#### Deep Health Check

The `/health/deep` endpoint reports per-component health:

```bash
curl -s http://127.0.0.1:8080/health/deep | jq .
```

Example response (`healthy`):
```json
{
  "status": "healthy",
  "components": {
    "database": { "status": "healthy", "latency_ms": 2 },
    "agent_socket_dir": { "status": "healthy" },
    "agent_connectivity": { "status": "healthy" }
  }
}
```

- **`database`**: SQLite connectivity with latency measurement.
- **`agent_socket_dir`**: Agent runtime directory exists and is readable.
- **`agent_connectivity`**: Can establish a Unix socket connection to at least one agent.

Status semantics:
- `healthy` — all components pass (HTTP 200)
- `degraded` — database passes but agent issues (HTTP 200, still serving)
- `unhealthy` — database fails (HTTP 503)

### Key Prometheus Metrics

```
chv_vms_total{status="running"}
chv_nodes_ready
chv_operations_completed_total{status="succeeded"}
chv_operations_latency_seconds_bucket
```

#### Audit Outbox

The transactional audit outbox (`#706`) delays evidence rather than losing it
on the paths that adopt it (15 BFF routes and 22 gRPC RPCs — see the
[audit outbox runbook](runbooks/audit-outbox.md#adoption-and-residual-status-706)).
Every other audited mutation still writes its row directly after the fact and
can lose it in a crash. Pending rows are not yet visible in the admin audit
API.

| Metric | Type | Meaning |
|---|---|---|
| `chv_audit_outbox_pending` | gauge | rows currently `pending` |
| `chv_audit_outbox_oldest_pending_ms` | gauge | age of the oldest pending row |
| `chv_audit_outbox_dispatched_total` | counter | rows converted into `audit_log` rows |
| `chv_audit_outbox_dispatch_failures_total` | counter | failed dispatch attempts (retried forever) |

Alert condition: page if `chv_audit_outbox_pending > 0` for 10 minutes,
or `chv_audit_outbox_oldest_pending_ms > 600000` (10 minutes). Pending
rows are delayed evidence, never lost evidence, but a security
investigation must not wait on them. Triage in the
[audit outbox runbook](runbooks/audit-outbox.md).

The BFF/gRPC `chv_*_audit_write_failures_total` counters still cover the
direct post-hoc insert fallback and are unchanged.

#### Circuit Breaker Behavior

Node communication from the control plane is protected by a circuit breaker (`Closed` → `Open` → `HalfOpen`). When open, RPCs to that node are rejected immediately with `BackendUnavailable` without attempting the call. The breaker probes with single requests every 30s (default) in `HalfOpen` state and closes after 3 consecutive successes.

Agent connectivity metrics on `:9901/metrics` complement this:

```
# 1 = connected, 0 = disconnected
curl -s http://127.0.0.1:9901/metrics | grep chv_agent_cp_connected

# Duration of current disconnect in ms
curl -s http://127.0.0.1:9901/metrics | grep chv_agent_cp_disconnected_duration_ms
```

Core journal health (core-managed authority mode only — the metrics
endpoint is part of the legacy/core-managed startup; core-native does not
serve it, and the families are absent in legacy mode):

```
# Current count of InspectRequired operations awaiting operator resolution
curl -s http://127.0.0.1:9901/metrics | grep chv_agent_journal_inspect_required

# 1 = the journal scanner is healthy, 0 = wedged/failing
curl -s http://127.0.0.1:9901/metrics | grep chv_agent_journal_healthy

# Cumulative failed journal scans since agent start
curl -s http://127.0.0.1:9901/metrics | grep chv_agent_journal_scan_failures_total
```

#### Partition / Autonomy Metrics

When an agent loses control-plane connectivity, it enters autonomous mode:

```
# 1 = connected, 0 = disconnected
curl -s http://127.0.0.1:9901/metrics | grep chv_agent_cp_connected

# Duration of current disconnect in ms
curl -s http://127.0.0.1:9901/metrics | grep chv_agent_cp_disconnected_duration_ms
```

During a partition:
- Existing VMs continue running.
- `CreateVm` and `MigrateVm` RPCs are rejected with `FAILED_PRECONDITION`.
- `StopVm` and `RebootVm` for existing VMs are allowed.
- Upon reconnection, pending messages are flushed in order.

### systemd Service Status

```bash
# All services
systemctl status chv-controlplane chv-agent chv-stord chv-nwd nginx

# Watch logs
journalctl -u chv-controlplane -f
journalctl -u chv-agent -f
journalctl -u chv-stord -f
journalctl -u chv-nwd -f
```

---

## CLI Reference (`chvctl`)

`chvctl` is the operator CLI for the CHV platform. It communicates with the backend-for-frontend (BFF) HTTP API.

### Global Flags

| Flag | Default | Description |
|------|---------|-------------|
| `--server` | `http://localhost:8080` | BFF server URL (env: `CHVCTL_SERVER`) |
| `--token` | stored credentials | Auth token override (env: `CHVCTL_TOKEN`) |
| `--profile` | — | Named profile from `[profiles.<name>]` in `~/.config/chvctl/config.toml` (XDG config dir honored) |
| `--ca-cert` | — | Extra PEM CA bundle for the BFF TLS connection (env: `CHVCTL_CA_CERT`) |
| `--output` | `table` | Output format: `table`, `json`, `yaml` |
| `--yes` | off | Skip destructive-action name confirmation (required when stdin is not a TTY) |
| `--allow-version-mismatch` | off | Continue when the control plane reports a different major API schema |

Configuration precedence is CLI flag, environment variable, selected profile,
top-level config, stored login credentials (token only), then the default
server URL. If no server is configured, `chvctl` keeps the backward-compatible
`http://localhost:8080` default and prints a hint to **stderr** (stdout remains
machine-clean). A missing config file keeps these defaults; an unreadable or
malformed config is a startup error. Profile entries accept `server_url`,
`token`, and `ca_cert`:

```toml
[profiles.staging]
server_url = "https://bff.staging.example:8443"
token = "..."            # or use CHVCTL_TOKEN / credentials
ca_cert = "/etc/chv/staging-ca.pem"
```

With `--output json` or `--output yaml`, stdout contains only the machine
document (YAML is emitted by a real serializer); progress, acceptance, and
warning lines go to stderr. Human/`table` mode keeps status lines on stdout.

Destructive commands (`vm delete`, `vm nmi`, `vm disk detach`, `vm nic remove`,
`vm snapshot delete`, `vm snapshot restore`, `volume delete`, `volume detach`,
`volume force-reclaim-clone-target`, `volume force-release-lease`,
`image delete`, `network delete`, `node remove`, `node revoke-certificate`,
`user delete`) prompt `Type the name to confirm` on a TTY and require the
target name to be typed exactly; the prompt goes to stderr. For `vm disk
detach` and `volume detach` the name is the volume id; for `vm nic remove` it
is the attachment id (`nic_id`); for `vm snapshot delete` and `vm snapshot
restore` it is the snapshot id. `--yes` skips the prompt. Without a
TTY and without `--yes`, they refuse locally before sending a request. That
pre-startup refusal can supersede the volume force-reclaim/force-release
`--confirm` marker checks; no request is sent either way. The markers remain
additional required gates on TTY/`--yes` invocations.

### Commands

| Command | Subcommands | Description |
|---------|-------------|-------------|
| `chvctl login` | — | Authenticate and store token |
| `chvctl vm` | `list`, `get`, `create`, `start`, `stop`, `reboot` (alias `restart`), `delete`, `nmi`, `migrate`, `resize`, `disk`, `nic`, `snapshot`, `console`, `boot-log`, `import` | VM lifecycle, diagnostic NMI, disk, NIC, snapshot, and console management |
| `chvctl node` | `list`, `get`, `drain`, `maintenance`, `pause`, `resume`, `remove`, `revoke-certificate` | Node operations |
| `chvctl image` | `list`, `import`, `delete` | Disk image management |
| `chvctl volume` | `list`, `create`, `attach`, `detach`, `resize`, `snapshot`, `clone`, `delete`, `force-reclaim-clone-target`, `force-release-lease`, `migrate`, `migration-status` | Storage volumes |
| `chvctl network` | `list`, `create`, `update`, `delete` | Network management |
| `chvctl task` | `list`, `watch` | Task/operation inspection |
| `chvctl user` | `list`, `create`, `delete` | User management (admin) |
| `chvctl migrate` | `start`, `status`, `cancel`, `list` | Live migration control (start via the vm-mutate path; cancel is admin-tier; status/list on the viewer-tier migration read routes — #372) |
| `chvctl health` | `check`, `report`, `cluster` | Cluster health |
| `chvctl completion` | `bash`, `zsh`, `fish` | Generate a shell completion script (local only; no server needed) |
| `chvctl version` | — | Show version and build info |

`chvctl vm list` supports `--state <running|stopped|paused|failed|created|deleted|crashed|unknown>`
(maps to BFF `filters.powerState`), `--node <node_id>` (BFF `filters.nodeId`;
`all`/empty omits the filter), `--name <query>` (BFF `filters.query`
substring search over VM id/name/node and label keys/values), and
`--label <key|key=value>` (BFF `filters.label`). Malformed label selectors are
rejected locally using the same bounded label validation as the BFF/Core.

`chvctl vm set <vm_id> [--name <display_name>] [--description <text> |
--clear-description] [--label <key=value> ... | --clear-labels]
[--expected-generation <n>] [--wait [--timeout <seconds>]]` updates operator
metadata via `POST /v1/vms/metadata` without touching the VMM, config file, or
VM power state. At least one metadata flag is required. Repeated `--label`
flags replace the label set (pass `--clear-labels` to remove all labels);
`--description ""` or `--clear-description` clears the description; malformed
labels/names/descriptions are rejected locally before any request;
`--expected-generation` supplies the positive CAS fence. The accepted task is
journaled as `UpdateVmMetadata`; `--wait` follows the shared bounded task
watch conventions.

`chvctl vm reboot <vm_id>` and `chvctl vm restart <vm_id>` are equivalent;
both send the VM mutate action `restart`.

`chvctl vm nmi <vm_id>` is an admin-only diagnostic that injects a
non-maskable interrupt into a strictly running VM through
`POST /v1/vms/mutate` (`action = "nmi"`, `force = false`, and a fresh
`operation_id` per invocation). **This may crash the guest OS.** It does not
reboot, stop, or recover the VM, makes no promise that the guest reacts or
survives, and must not be treated as a recovery action. The command prints a
crash warning before destructive-action confirmation (typed VM id on a TTY, or
`--yes`); operators/viewers receive a 403. Admission fails before any guest
operation: a missing VM returns `INJECT_NMI_VM_NOT_FOUND`; a missing/unknown
desired or observed state (including an observed `Unknown` even when the
desired state is not Running) returns `INJECT_NMI_VM_STATE_UNOBSERVED`; and any
other non-Running desired or observed state returns
`INJECT_NMI_VM_NOT_RUNNING`. Legacy nodes report the adapter's real observed
power state in telemetry; absent/empty/`unknown`/unavailable telemetry clears
the stored observation (fail closed) instead of preserving a possibly stale
`Running`, and Core-authority VMs report their persisted Core observation (or
empty when `Unknown`/missing) while skipping the legacy adapter probe. A fresh
NMI admission also requires `vm_observed_state.observed_at` to be no older
than the 45-second inventory staleness bound; missing, stale, future-dated,
or unparseable timestamps return `INJECT_NMI_VM_STATE_UNOBSERVED`. Legacy VM
telemetry clamps a future agent-supplied `reported_unix_ms` to control-plane
receive time before persisting `observed_at` and metrics (historical
timestamps are preserved and still fail the freshness gate until a fresh
report). A desired-generation acknowledgement updates only generation/update
metadata; it never refreshes `observed_at` or implies a power observation, so
an old `Running` row stays stale for NMI and a newly inserted ACK row leaves
`observed_power_state` NULL. Core journal-only NMI acceptance transactionally
re-checks the same missing/version/unobserved/non-Running predicate inside the
Core store so a state change after preflight cannot journal an NMI.

Both Core runtime and the legacy agent handler prove the live VM is `Running`
and send the NMI atomically through the adapter under the same per-VM
lifecycle lock used by pause/resume/stop/delete and lease-loss pausers. If the
live state is not `Running`, missing, or cannot be probed, the call refuses as
`INJECT_NMI_VM_NOT_RUNNING`/`INJECT_NMI_VM_NOT_FOUND`/
`INJECT_NMI_VM_STATE_UNOBSERVED` without invoking the NMI. A pause/stop that
wins the lock first is observed by the under-lock probe and the queued NMI
issues zero `vm.nmi` requests. The same `INJECT_NMI_VM_NOT_FOUND` code is
returned as a marked `failed_precondition` refusal if a VM disappears on the
node between admission and injection; that refusal terminalises rather than
retry. Retrying with the exact same caller `operation_id` replays the original
operation even if the node's authority changed, without re-keying or
re-sending; a new `operation_id` creates a fresh operation under the current
authority. The accepted line names the operation id without claiming the guest
rebooted or recovered.

An interrupted or ambiguous NMI is never automatically re-sent: the interrupt
may already have reached the guest. On a legacy/unmarked operation, an
ambiguous dispatch outcome (for example a timeout or lost acknowledgement)
terminalises once as `Failed` with `INJECT_NMI_VM_OUTCOME_UNKNOWN`, with no
automatic retry. On a Core-managed node the NMI is journaled as `InjectNmiVm`;
adapter ambiguity maps to `RuntimeFailure::Ambiguous` (`RUNTIME_AMBIGUOUS`
abandonment) and the Core journal reports `InspectRequired` (an interrupted
`Running` NMI operation is also classified `InspectRequired` at agent
restart). The control plane keeps that operation non-terminal and observes
the Core journal, replaying only the same idempotent Core operation identity
(never a second NMI side effect) until an operator resolves the journal entry
through `ResolveInspectRequiredOperation`. An interrupted stale `Running`
Core-managed row is enrolled by the reaper into the same direct journal
observation (never reset to `Accepted` or re-dispatched); once enrolled, the
observation runs on the short cadence and, after the 30-minute execution
window, degrades to 60 seconds with the long-running message and metric.
A non-empty but malformed `started_at` anchor is not reset; it is treated as a
degraded observation anchor and uses the same 60-second cadence and
long-running message. `orchestrator_core_operation_inspect_required_total`
counts the transition into operator inspection once, not every observation
tick.

Each accepted Core-managed NMI pins `operations.dispatch_node_id` at
acceptance. Claiming, retrying, and reaper/Core-journal observation use that
immutable dispatch node instead of the VM's current placement; only legacy
rows with a NULL `dispatch_node_id` fall back to resource placement. Moving
or removing the VM's placement node therefore does not redirect NMI
observation, terminalise a queued pinned NMI, or block removal as an in-flight
operation. Removing the pinned node fails any queued (`Accepted`/`RetryPending`)
pinned NMI row with `Failed`/`NODE_REMOVED` and refuses removal while a pinned
NMI is `Running`. If the pinned node cannot be resolved during observation, the
row surfaces `InspectRequired` without retry or re-send. If it cannot be
resolved before any dispatch attempt, missing authority fails closed as a
safe `Failed`/`INVALID_ARGUMENT` terminal and an unreachable advertised agent
endpoint follows the bounded pre-send retry curve to
`Failed`/`DISPATCH_FAILED`.

Node removal resolves operation ownership through the same durable
`dispatch_node_id` pins used by claim/retry for cross-node volume
attach/detach, VM network attachment operations, `RestoreSnapshot`, and
`DeleteVolumeSnapshot`/`RestoreVolume`. Removing the VM, volume, or placement
node therefore does not fail or block queued or `Running` operations pinned to
another live node. Removing the pinned dispatch node fails queued rows with
`Failed`/`NODE_REMOVED`, reverts their optimistic NIC/volume state in the same
transaction, and refuses removal (`NODE_REMOVAL_UNSAFE`) while a pinned
operation is `Running`. Legacy rows with a NULL `dispatch_node_id` fall back to
resource placement.

If the node's Core journal positively reports `NotFound` for a Core-managed
NMI, the control plane distinguishes by durable history. When
`dispatch_attempts` is 0 (provably pre-send), it reconstructs the bounded
pre-send retry curve (10/20/40 seconds, error code
`INJECT_NMI_VM_JOURNAL_NOT_FOUND`) and exhausts truthfully to
`Failed`/`DISPATCH_FAILED`; journal observation itself never sends an NMI RPC.
When any dispatch attempt is recorded or the attempt history is
missing/unreadable, the state is ambiguous (stale or no journal) and the row
surfaces `InspectRequired` without retry or re-send.

A provably pre-send failure on a Core-managed operation — before the NMI RPC
is invoked, such as authority/endpoint resolution, agent connection or
per-node credential resolution, circuit-breaker admission, or recording the
dispatch attempt — does not reach the guest. Circuit-breaker admission
happens before `dispatch_attempts` is incremented, so an open circuit on the
first attempt leaves `dispatch_attempts` at 0 and is classified as pre-send
without sending an NMI RPC. If an admitted NMI RPC returns a typed refusal or
application error (for example `INJECT_NMI_VM_NOT_RUNNING`, `InvalidArgument`,
or `Unimplemented`), the agent answered and `inject_nmi_vm` clears the
half-open breaker probe as a reachable-peer success; only
`BackendUnavailable` counts as a breaker failure. Deterministic typed refusals
(for example an authority mismatch) terminalise with their typed code;
transient setup failures use the bounded retry policy (`RetryPending` with the
typed local error code, then `Failed`/`DISPATCH_FAILED` after exhaustion)
instead of entering Core-journal observation. Once an earlier attempt exists
or the NMI RPC may have been invoked, the post-send ambiguity observation
policy above applies. Verify the VM's state before issuing another NMI.

#### VM Disks, NICs, Snapshots, Console, and Boot Log

- `chvctl vm disk list <vm_id> [--output table|json|yaml]` — list the
  volumes attached to a VM from `/v1/vms/get` (`summary.attached_volumes`).
  Table columns: `volume_id`, `name`, `size`, `device_name`, `read_only`,
  `health`.
- `chvctl vm disk add <vm_id> --size <GiB> [--class <storage-class>]
  [--name <name>] [--wait [--timeout <seconds>]]` — create a standalone data
  volume on the VM's current placement node and attach it to the VM. This is
  the A5 two-step contract: `POST /v1/vms/get` resolves `summary.node_id`,
  `POST /v1/volumes/create` creates the volume (display name defaults to
  `<vm_id>-disk`; `--name` must match `^[A-Za-z0-9 ._-]{1,64}$`), then
  `POST /v1/volumes/mutate` with action `attach` and `vm_id` attaches it.
  `--size` is GiB (`1..=65536`), unlike `volume create --size` (bytes).
  With `--wait`, the create task is awaited before the attach is submitted,
  and both tasks share one `--timeout` deadline; without `--wait`, the accept
  output names each task id and does not claim completion.
- `chvctl vm disk attach <vm_id> <volume_id> [--wait [--timeout <seconds>]]`
  — attach an existing volume through `POST /v1/volumes/mutate` (`action =
  "attach"`, `force = false`, `vm_id`).
- `chvctl vm disk detach <vm_id> <volume_id> [--wait [--timeout <seconds>]]`
  — detach a volume through `POST /v1/volumes/mutate` (`action = "detach"`,
  `force = false`, `vm_id`). Destructive confirmation is required (typed
  volume id or `--yes`).
- `chvctl vm disk resize <vm_id> <volume_id> --size <GiB>
  --expected-generation <n> [--wait [--timeout <seconds>]]` — resize an
  attached volume through the same B3 `POST /v1/volumes/mutate` resize path
  (`action = "resize"`, `force = false`, `resize_bytes = GiB × 1024^3`,
  `expected_generation`). `--size` is GiB (`1..=65536`);
  `--expected-generation` is required and must be positive (`0` rejected
  locally before any request). Before the mutation the CLI reads
  `POST /v1/volumes/get` and requires `summary.attached_vm_id` to equal
  `<vm_id>`; a missing (404), detached, or mismatched VM/volume relation is
  refused locally with no resize mutation request (detached volumes use
  `volume resize`). Core-managed resize is qualified only for local raw `data`
  volumes, growth-only, with the attached VM proven `Stopped` in durable
  desired and observed state; running/online resize is not exposed and server
  stopped-VM-only refusals are surfaced verbatim. Resizing grows the virtual
  disk only; expanding the guest filesystem is the operator's job (the CLI
  prints this note to status/stderr).
- `chvctl vm nic list <vm_id>` — list NIC attachments from `POST /v1/vms/get`
  (`summary.attached_nics`). Table columns: `nic_id`, `network_id`,
  `network_name`, `mac_address`, `ip_address`, `nic_model`,
  `addressing_mode`. `nic_id` is the attachment id used by `vm nic remove`
  and `vm nic set`.
- `chvctl vm nic add <vm_id> --network <network> [--mac <mac>]
  [--attachment-id <id>] [--wait [--timeout <seconds>]]` — attach a NIC via
  `POST /v1/vms/nics/attach` (`vm_id`, `network_id`, plus optional canonical
  `mac_address` and explicit `attachment_id`). Identifiers are validated
  locally and `--mac` is canonicalized locally before any request. Omitting
  `--attachment-id` is a one-shot server allocation: a lost-response retry may
  allocate a new suffix, so inspect `vm nic list` before retrying; an explicit
  stable `--attachment-id` lets a retry converge/replay on the control plane.
  Core network attachment is stopped-VM only by default; running-VM live NIC
  hot-plug is not exposed through `chvctl` (the ADR-053 O2c path is
  default-off/unqualified/unadvertised).
- `chvctl vm nic remove <vm_id> <attachment_id> [--wait [--timeout
  <seconds>]]` — destructively detach a NIC via `POST /v1/vms/nics/detach`
  (`vm_id`, `attachment_id`). Destructive confirmation is required (typed
  attachment id or `--yes`); local validation runs before the prompt.
- `chvctl vm nic set <vm_id> <attachment_id> --network <network> [--wait
  [--timeout <seconds>]]` — replace a NIC's network in one operation via
  `POST /v1/vms/nics/replace` (`vm_id`, `attachment_id`, `network_id`); it
  never chains separate detach and attach. Running-VM live NIC changes are not
  exposed through `chvctl`; live detach/replace remain stopped-only.
- `chvctl volume attach <volume_id> --vm <vm_id> [--wait [--timeout
  <seconds>]]` — attach a volume via `POST /v1/volumes/mutate` (`action =
  "attach"`, `force = false`, `vm_id`).
- `chvctl volume detach <volume_id> [--wait [--timeout <seconds>]]` — detach
  a volume via `POST /v1/volumes/mutate` (`action = "detach"`, `force =
  false`; the BFF resolves the attached VM from the volume row). Destructive
  confirmation is required (typed volume id or `--yes`).
- `chvctl volume resize <volume_id> --size <GiB> [--expected-generation <n>]
  [--wait [--timeout <seconds>]]` — resize via `POST /v1/volumes/mutate`
  (`action = "resize"`, `force = false`, `resize_bytes = GiB × 1024^3`).
  `--size` is GiB (`1..=65536`). `--expected-generation 0` is rejected
  locally; an omitted flag is omitted from the request body. Core-managed
  resize is qualified for local raw `data` volumes only, growth-only, and
  requires a positive matching generation; it supports detached volumes and
  volumes attached to a VM proven `Stopped` in durable desired and observed
  state. Non-local classes and online/non-stopped attached resize remain
  legacy-only.
- `chvctl vm snapshot list <vm_id>` — list snapshots via `POST
  /v1/vms/snapshots` (`{"vm_id": ...}`). Table columns: `snapshot_id`, `name`,
  `description`, `status`, `size_bytes`, `includes_memory`, `created_at`.
- `chvctl vm snapshot create <vm_id> --name <name> [--description <text>]
  [--wait [--timeout <seconds>]]` — create a snapshot via
  `POST /v1/vms/snapshots/create`. There is no client `includes_memory` option:
  the BFF derives `includes_memory` from the VM's observed power state
  (including paused live VMs) and returns no running-VM memory-exclusion
  warning. The response carries `task_id` and `snapshot_id`; status lines go to
  stderr for json/yaml. Without `--wait`, the accept line names the task id and
  does not claim the snapshot exists yet.
- `chvctl vm snapshot restore <snapshot_id> [--expected-generation <n>]
  [--wait [--timeout <seconds>]]` — restore via `POST
  /v1/vms/snapshots/restore` (`{"snapshot_id": ...}` plus
  `expected_generation` only when supplied). Destructive confirmation is
  required (typed snapshot id or `--yes`). The BFF derives the VM from the
  stored snapshot row and refuses running/unknown-state VMs. On Core-managed
  nodes supply the positive VM desired generation from `chvctl vm get
  <vm_id>`; `--expected-generation 0` is rejected locally and omitting the
  flag sends no generation (Core-managed then fails closed). The CLI cannot
  auto-fetch the generation because only the snapshot id is given and no
  snapshot-get endpoint exists.
- `chvctl vm snapshot delete <snapshot_id> [--wait [--timeout <seconds>]]` —
  delete via `POST /v1/vms/snapshots/delete` (`{"snapshot_id": ...}`).
  Destructive confirmation is required (typed snapshot id or `--yes`). Delete
  is synchronous and returns no `task_id`: no polling occurs, no task id is
  fabricated, and `--timeout` is still validated when `--wait` is set.
- `chvctl vm console <vm_id>` — interactive serial console. The CLI fetches
  `GET /v1/vms/{vm_id}/console-url` (`{vm_id, node_id, url, token, expires_at}`),
  resolves relative same-origin URLs against the configured BFF base
  (`http`→`ws`, `https`→`wss`), and connects with the short-lived,
  single-use, node-scoped console ticket as the WebSocket subprotocol
  (`Sec-WebSocket-Protocol`), never in the URL/query string. The BFF route
  `/ws/vms/{node_id}/{vm_id}/console` is served on the existing HTTP listener
  behind the TLS edge; the BFF authenticates the session, enforces
  `require_vm_owner`, validates the path `node_id` against `live_vms`, and
  bridges over the existing control-plane → agent mTLS gRPC (`[agent.grpc]`,
  default `:9443`) on multi-host or the existing Unix socket on single-host.
  There is **no new node port**; `console_bind = "127.0.0.1:8444"` remains
  the loopback default for all-in-one and node roles and must never be
  exposed. Only the existing management mTLS `:9443` may be reachable from
  the control plane to nodes, restricted to the control-plane/management
  network; never open `8444` remotely for this feature. The agent revalidates
  the ticket and its mTLS/credential identity. The managed relay is gated on
  hardened ticket signing keys and the owning node advertising
  `console.rpc-v1`; old agents fail closed with typed
  `CONSOLE_ROUTE_UNAVAILABLE` and never fall back to `:8444`. Stdin bytes are
  relayed as binary frames and PTY output is written raw to stdout; `Ctrl-]`
  (`0x1D`) detaches cleanly (also closes on stdin EOF). Non-TTY/simple stdin
  is supported; raw terminal mode is used only when stdin is a TTY.
  `--output json|yaml` is refused locally with a usage error (stdout would be
  raw console data); use `vm boot-log` for machine-readable output.
  Connection failures include a hint to check that the VM is running and the
  owning node/agent is reachable.
- `chvctl vm boot-log <vm_id> [--follow] [--interval <secs>]` — fetch the
  tailed serial console log via `POST /v1/vms/console` (`{"vm_id": ...}`,
  response `{vm_id, content, lines}`). Boot-log reads are owner-authorized
  (session authentication + `require_vm_owner`) and bounded, and read the
  owning node's `console.log` tail through the agent over the existing
  control-plane → agent mTLS gRPC (`:9443`) or Unix socket — it is no longer
  a control-plane-local filesystem read. The BFF mints a separate
  short-lived, single-use, node-scoped `aud = "chv:console-log"` ticket
  (keeping the interactive ticket `jti` single-use) and requires the response
  `vm_id` to match; the agent bounds the response (at most 256 KiB raw /
  500 lines) and reports truncation metadata. Route, unreachable-agent,
  invalid-response, removed-node, or missing-capability failures return typed
  `503 CONSOLE_ROUTE_UNAVAILABLE` and never fall back to `:8444` or a stale
  local file. Absent/deleted VMs are `404` for admins and the VM owner;
  non-admin non-owners receive `403` because the ownership check runs first.
  For the managed path keep `console_bind = "127.0.0.1:8444"` (loopback
  default, must not be exposed) and restrict only the existing management
  mTLS `:9443` to the control-plane/management network; never open `8444`
  remotely for this feature. Console issuance, attach/close, and boot-log
  reads are audited (`console.issue`, `console.attach`, `console.close`,
  `console.boot_log_read`) with body/content-free metadata, and expose only
  content-free operation/session/frame/byte metrics; ticket bytes, console
  frames, and boot-log content never appear in audit metadata or metric
  labels. Multi-host console/boot-log through the managed bridge remains
  `[CODE-SUPPORTED, UNQUALIFIED]` until live qualification evidence exists.
  Without `--follow`, `table` prints the raw
  content and `json`/`yaml` emits the response as one machine document.
  `--follow` polls every `--interval` seconds (default `2`; `0` is rejected
  locally), prints appended content or the whole changed tail, prints a
  polling (not streaming) notice to stderr, and stops cleanly on `Ctrl-C`.
  `--follow` with `--output json|yaml` is refused locally. Boot-log is
  polling only — it makes no streaming claim.

New mutating verbs (`vm disk add`, `vm disk attach`, `vm disk detach`,
`vm disk resize`, `vm nic add`, `vm nic remove`, `vm nic set`, `volume
attach`, `volume detach`, `volume resize`, `vm snapshot create`,
`vm snapshot restore`) share the existing bounded wait contract:
`--wait` polls the accepted task through `task watch` semantics with
`--timeout` defaulting to `900` seconds, exits non-zero on terminal failure,
and emits one combined `accepted` + `status` document in `json`/`yaml` mode
(progress/status on stderr). Without `--wait`, they print an acceptance line
naming the task id and never claim completion. An out-of-range/overflowing
`--timeout` is rejected locally before any request is sent. `vm snapshot
delete` is asynchronous-task-free (synchronous) as described above: in
`json`/`yaml` mode, `vm snapshot delete --wait` emits the synchronous response
as its single document (there is no task-bearing `accepted`/`status`
combined document).

**Deferred CLI surfaces:** running-VM online disk resize, online disk attach,
and live NIC attach/detach/replace have no CLI controls (ADR-053; online
resize, online disk attach, and live NIC attach are implemented only behind
internal default-off gates with no CLI flag or capability claim). The
stopped/offline `chvctl vm disk resize` and `chvctl vm nic ...` commands are
implemented for the merged B1/B3 Core-backed operations and remain refused by
the server for running/unknown-state VMs.

> **Removed groups:** the `chvctl storage` and `chvctl backup` command
> groups were removed (#372) — every subcommand 404'd against routes
> that never existed. The `storage_pools` catalog itself was later
> removed wholesale (#514): the BFF `/v1/storage-pools` routes, the CP
> stub routes, the UI page, and the table are gone (old clients calling
> those routes get 404; the storage inventory lives at `/volumes` and
> `chvctl volume list`). The `backup` group's removal is part of the same
> posture as the hard fence below: backup execution has no engine, every
> `/v1/backups/*`, `/v1/backup-jobs`, `/v1/backup-history`, and legacy
> `/api/v1/backup*` route answers `501 NOT_IMPLEMENTED` after authentication,
> the WebUI exposes no backup navigation or actions, and the scheduler creates
> no new jobs. Invoking either removed group now fails at argument parsing
> with "unrecognized subcommand".

### Examples

```bash
# List VMs
chvctl vm list
chvctl vm list --state running --node <NODE_ID> --name web

# Use a named profile and extra CA bundle
chvctl --profile staging --ca-cert /etc/chv/staging-ca.pem vm list --output json

# Delete a VM non-interactively (normally prompts for the target name)
chvctl vm delete <VM_ID> --yes

# Generate completions
chvctl completion bash > /etc/bash_completion.d/chvctl

# Show node details
chvctl node get <NODE_ID>

# Drain a node for maintenance
chvctl node drain <NODE_ID>

# Check cluster health
chvctl health cluster

# Watch a task until it completes
chvctl task watch <TASK_ID>

# Resize a VM (at least one dimension; an omitted one is left unchanged)
chvctl vm resize <VM_ID> --cpu 4
chvctl vm resize <VM_ID> --memory 8G
chvctl vm resize <VM_ID> --cpu 4 --memory 8G

# Rename / describe / label a VM (metadata-only; does not touch the VMM)
chvctl vm set <VM_ID> --name web-frontend --description "Public web tier"
chvctl vm set <VM_ID> --label env=prod --label tier=web --expected-generation 7
chvctl vm set <VM_ID> --clear-description --clear-labels
chvctl vm list --label env=prod

# Disk, NIC, and snapshot operations
chvctl vm disk add <VM_ID> --size 10 --class local --wait
chvctl vm disk list <VM_ID>
chvctl vm disk resize <VM_ID> <VOLUME_ID> --size 20 --expected-generation <N> --wait
chvctl vm nic list <VM_ID>
chvctl vm nic add <VM_ID> --network <NETWORK_ID> --attachment-id <NIC_ID> --wait
chvctl vm nic set <VM_ID> <NIC_ID> --network <NEW_NETWORK_ID> --wait
chvctl vm snapshot create <VM_ID> --name pre-upgrade --wait
chvctl vm snapshot list <VM_ID>
chvctl vm snapshot restore <SNAPSHOT_ID> --expected-generation <N> --wait
chvctl vm boot-log <VM_ID>
chvctl vm console <VM_ID>
```


---

## Backup and Restore

> **Scope: the control-plane database only.** CHV does not implement
> tenant-data (VM disk/volume) backup or restore. That surface is
> hard-fenced: every backup/restore API route answers `501
> NOT_IMPLEMENTED`, the WebUI exposes no backup actions, and no artifact is
> ever produced. Protecting VM disks and volumes is the operator's
> responsibility outside CHV (see
> [`DEPLOYMENT-ARCHITECTURE.md`](DEPLOYMENT-ARCHITECTURE.md) §7). The
> procedures below back up and restore the operational database, which is
> required for control-plane recovery and is *not* a DR story for guest
> data.
>
> **Active-passive replication design (ADR-051/E14) is design-only.** Periodic
> verified snapshot bundles (DB + `/etc/chv/encryption.key` + CA/CP certs +
> cluster identity, client-side encrypted with a separate recovery key),
> default replication to a passive second host, optional S3 upload in v1 that
> can become mandatory later via `required = true` (RustFS reference;
> default-flip deferred), fenced `chv-controlplane adopt
> --new-instance` promotion, and the WebUI sync indicator are proposed and
> **not implemented** in this release. No replication, peer-ack, S3, or
> promotion capability may be claimed until E14/E13 evidence is reviewed.

### SQLite Database Backup

The database lives at `/var/lib/chv/controlplane.db`. Back up before upgrades or migrations. Always open the live database read-only (see [Live Database Access](#live-database-access)):

```bash
# Online backup (SQLite backup API, read-only source — safe while the CP runs)
sqlite3 "file:/var/lib/chv/controlplane.db?mode=ro" ".backup '/backup/chv-$(date +%Y%m%d-%H%M%S).db'"

# Automated pre-migration backup (built into chv-controlplane)
# The control plane automatically backs up the DB before running migrations,
# keeping the last 10 backups in /var/lib/chv/backups/ as
# controlplane.db.<YYYYMMDDHHMMSS>.bak. This is a raw DB copy after a
# best-effort WAL checkpoint: it is NOT a complete recovery bundle (no key,
# no PKI, no checksum/manifest). Copy the credential key and certs separately
# until ADR-051/E14 verified snapshots ship.
```

#### Credential encryption key (back it up with the database)

S3 backup credentials, NetBox API tokens, and per-node control-plane → agent
credentials (`node_agent_credentials`) are encrypted at rest with AES-256-GCM.
The key material lives in `/etc/chv/encryption.key` (64 hex characters, mode
0600, owned by the service user), minted once at install time by the package
postinst or `install.sh`. `/etc/chv/encryption.env` is a compatibility shim
containing only `CHV_ENCRYPTION_KEY_FILE=/etc/chv/encryption.key`, loaded by
`chv-controlplane.service` via `EnvironmentFile`. Resolution precedence is
`[secrets] credential_encryption` > `[secrets] credential_encryption_file` >
`CHV_ENCRYPTION_KEY_FILE` > `CHV_ENCRYPTION_KEY` (deprecated). The key is
never regenerated on upgrade; a legacy `CHV_ENCRYPTION_KEY=...` env file is
migrated verbatim.

- **Back it up together with the database.** A database restore without the
  matching key leaves stored S3 credentials unreadable (treated as missing)
  and active per-node agent credentials undecryptable. While backup/restore is
  hard-fenced there is no supported UI or API path to re-enter guest-backup S3
  credentials: the removed backup pages cannot be used, and the fence rejects
  schedule/job mutation with `501`. Treat restored ciphertext under a missing
  key as unrecoverable and keep the key file with the database backup.
- **Fail-closed behavior.**
  - If no usable key is configured (no `[secrets] credential_encryption` /
    `credential_encryption_file` in `controlplane.toml`, and neither
    `CHV_ENCRYPTION_KEY_FILE` nor a non-empty `CHV_ENCRYPTION_KEY` is present),
    the control plane logs a warning and rejects credential writes
    (fail-closed): backup S3, NetBox, and per-node agent credentials are never
    stored in **plaintext**. The `CHV_JWT_SECRET` fallback was removed in #336,
    so a host that used to rely on it now fails closed. A backup schedule that
    carries S3 credentials cannot be created or updated until a key is
    configured. Existing plaintext rows remain readable; previously encrypted
    rows still require the original key.
  - Enrollment and certificate rotation encrypt the fresh per-node agent
    credential **before** consuming the one-time bootstrap token or minting
    certificates, so an unavailable key leaves the token usable and writes
    nothing.
  - Every control-plane → agent dispatch resolves and decrypts the target
    node's active per-node credential before dialing or reusing a pooled
    channel. A missing/wrong/corrupted key, tampered ciphertext, revoked or
    missing active credential for a node with credential history, or
    node/audience mismatch fails the dispatch closed (`NODE_CREDENTIAL_*` or
    an internal fail-closed error); no request is sent. Such a node never falls
    back to the fleet-wide legacy `agent_auth_token`, even on single-host.
    Only a single-host node with no credential history (pre-#1054 upgrade) may
    still use the legacy shared token.
- **Key loss / key change / reissue recovery.** There is no online
  re-encryption tool: ciphertext is only readable with the key that wrote it.
  1. **If the original key is available**, restore `/etc/chv/encryption.key`
     with the database (mode `0600`, owned by the service user), restart
     `chv-controlplane`, and verify a node dispatch works again. If a node was
     already reissued under a newer key, its active credential needs that newer
     key; keep the key that wrote each active credential or reissue under the
     final key.
  2. **If the key is lost or you are deliberately rotating it**, install a
     usable key and `systemctl restart chv-controlplane`:
     ```bash
     sudo sh -c 'umask 077; printf "%s\n" "$(openssl rand -hex 32)" > /etc/chv/encryption.key'
     sudo chown chv:chv /etc/chv/encryption.key
     sudo chmod 0600 /etc/chv/encryption.key
     sudo sh -c 'umask 077; printf "CHV_ENCRYPTION_KEY_FILE=/etc/chv/encryption.key\n" > /etc/chv/encryption.env'
     sudo chmod 0600 /etc/chv/encryption.env
     sudo systemctl restart chv-controlplane
     ```
     S3/NetBox values encrypted under the old key read as missing, not
     corrupted; re-enter them (guest-backup S3 re-entry requires a backup
     implementation and remains fenced in this release).
  3. **Reissue per-node agent credentials under the active key.** Old active
     rows cannot be decrypted, so control-plane → agent dispatch fails closed
     until each affected node gets a fresh credential. Trigger each node's
     certificate rotation (`RotateNodeCertificate`, normally automatic every
     12 h) or re-enroll it with a fresh one-time bootstrap token. Rotation is
     preferred: it atomically mints the fresh credential within the same
     transaction that rotates the node certificate serials, revokes the prior
     active epoch (`revoked_reason = "rotated"`), returns the new secret once,
     and the agent persists it in the new identity generation and switches live
     auth immediately. Re-enrollment issues a fresh credential while replacing
     the node identity. Confirm each node has one active epoch:
     ```bash
     sqlite3 "file:/var/lib/chv/controlplane.db?mode=ro" \
       "SELECT credential_id, node_id, audience, epoch, issued_at, revoked_at, revoked_reason
          FROM node_agent_credentials WHERE node_id = '<NODE_ID>' ORDER BY epoch;"
     ```
     Prior rows remain as revoked/undecryptable metadata. Never delete rows to
     force legacy fallback, never hand-edit `node-credential.json`, and never
     copy credential files between nodes or generations.
- **Upgrading a pre-#335 host:** the postinst mints the key, but a
  *running* control plane does not re-read `EnvironmentFile` until
  restarted — `systemctl restart chv-controlplane` after the upgrade to
  activate encryption.
- **Related procedures:** exact agent-side rotation/refresh behavior (including
  fail-closed shutdown on a failed credential refresh, regular mode-0600 file
  checks, symlink rejection, and no downgrade after adoption) is in
  [`runbooks/agent-auth-and-secret-rotation.md`](runbooks/agent-auth-and-secret-rotation.md)
  (`Trust model`, `Verifying`, and `Rollback` headings); DR restoration steps
  are in [`runbooks/control-plane-dr.md`](runbooks/control-plane-dr.md).

## Live Database Access

The control plane holds the database in WAL mode with a pool of open
connections. Rules for touching it from outside:

- **Reads — always use a read-only URI.** `sqlite3 "file:/var/lib/chv/controlplane.db?mode=ro" "SELECT ..."` is safe while the control plane runs: read-only opens never remove or rewrite the WAL sidecars and cannot race control-plane transactions.
- **Never open the live database read-write.** There is no operation that needs it: while the control plane's connection pool holds open connections, an external read-write close cannot remove the sidecars (SQLite removes `-wal`/`-shm` only when the last connection closes), but on a quiet deployment the pool can drain and an external read-write close then removes them. That is recovered transparently when the control plane reopens, but it is an avoidable risk — and a read-write open takes write locks that can block the control plane.
- **Never manipulate the database files directly while the control plane runs** — deleting `-wal`/`-shm`, copying a file over the database, or "cleaning up" sidecars. With open control-plane connections, subsequent commits continue into the deleted inode and are **silently lost** (verified: the connection keeps accepting writes, nothing errors, the data is gone). If sidecar files are inconsistent, stop the control plane first.
- **Manual writes (seeding, corrections):** stop the control plane, write with the plain `sqlite3` CLI, start it again. This is the pattern the qualification harness uses (`scripts/integration/qual/deploy.sh` seeds in a stop→write→restart window).

### Restore from Backup

Restore is manual and fenced: stop and network/power-fence the old control
plane and record the confirmation before a restored DB starts. Current manual
recovery requires a verified/stopped SQLite database, the matching
`/etc/chv/encryption.key`, and PKI material; a plain DB copy without the
matching key and certificates is not a usable restore. Full procedure:
[`runbooks/control-plane-dr.md`](runbooks/control-plane-dr.md).

```bash
# Stop the old CP first; the old host must also be fenced/stopped so two
# active control-plane writers cannot serve from the same database.
sudo systemctl stop chv-controlplane chv-agent
# Verify the backup before restoring:
sqlite3 /backup/chv-YYYYMMDD-HHMMSS.db "PRAGMA integrity_check;"   # expect ok
sudo install -m 0640 -o chv -g chv \
  /backup/chv-YYYYMMDD-HHMMSS.db /var/lib/chv/controlplane.db
# Restore matching /etc/chv/encryption.key and certs (/etc/chv/certs/ and/or
# /etc/chv/pki/); see control-plane-dr.md.
sudo systemctl start chv-controlplane
# Re-enroll agents only if the CA changed; otherwise they reconnect.
```

Once ADR-051/E14 ships, its cluster identity/epoch/instance metadata and signed
agent trust enforcement (an E14 implementation prerequisite) will be present,
and manual restore will use verified bundles and `chv-controlplane adopt
--new-instance`; that command and schema do not exist today, so manual fencing
is the only substitute.

### Certificate Backup

```bash
# Single-host and multi-host layouts differ; archive whichever certificate
# directory actually exists. Check each path explicitly; do not hide errors.
cert_dirs=()
for dir in /etc/chv/certs /etc/chv/pki; do
  if [ -d "$dir" ]; then
    cert_dirs+=("$dir")
  elif [ -e "$dir" ]; then
    echo "error: $dir exists but is not a directory" >&2
    exit 1
  fi
done
if [ "${#cert_dirs[@]}" -eq 0 ]; then
  echo "error: neither /etc/chv/certs nor /etc/chv/pki exists" >&2
  exit 1
fi
sudo tar czf /backup/chv-certs-$(date +%Y%m%d).tar.gz "${cert_dirs[@]}"
```

Back up the database and matching `/etc/chv/encryption.key` with this archive
using the SQLite and key procedures above; the certificate archive contains
only the PKI directories.

CA key loss without a backup requires every node to re-enroll. Do not copy
the control plane's TLS key or `node-ca.key` to worker nodes.

### Node Certificate Revocation

A stolen or host-compromised node certificate stays cryptographically valid
until expiry. Revoke it — do not wait for expiry:

```bash
chvctl node revoke-certificate <NODE_ID> \
  --reason "suspected host compromise: incident INC-1234"
```

The serial is added to the durable `node_certificate_revocations` denylist and
rejected with `UNAUTHENTICATED` by the gRPC peer-identity interceptor on every
steady-state node-facing RPC. Revocation also **burns rotation** for that
serial: it cannot be exchanged for a fresh certificate, so the node must
re-enroll with a new one-time bootstrap token. Enrollment deliberately remains
reachable with the revoked certificate (the token is the authentication factor);
enrollment rotation is still rejected. The endpoint is admin-only and
idempotent, and writes an audit event.

Use the canonical 8-character lowercase hex value from
`nodes.certificate_serial` when passing `--certificate-serial`;
`openssl x509 -serial` prints a different HEX encoding and is rejected.

- Propagation to authentication is bounded by the snapshot refresh interval
  (`CHV_REVOCATION_REFRESH_SECS`, default 5 s); rotation is database-immediate.
- Production startup fails closed if the denylist cannot be loaded.
- After a database restore, diff the denylist against incident records and
  re-revoke any missing serials.
- `CHV_ALLOW_INSECURE=1` (dev-feature builds only) bypasses revocation.

Full procedure (verify, rotation recovery, re-enrollment, rollback, failure
modes): [Node Certificate Compromise](runbooks/node-certificate-compromise.md).

### Disaster Recovery Runbooks

For detailed step-by-step procedures covering VM snapshot restore, volume snapshot restore, backup artifact restore, control plane DR, and full site recovery, see the runbooks in [`docs/runbooks/`](runbooks/).

| Runbook | Scenario |
|---------|----------|
| [VM Snapshot Restore](runbooks/vm-snapshot-restore.md) | Restore a stopped VM from a local snapshot (API automated; Core-managed requires positive `expected_generation` from the observed VM `desired_generation` exposed via `/v1/vms`, `/v1/vms/get`, `chvctl vm get`, and UI detail; UI restore sends it or fails closed; legacy/narrow-qualification caveats in the runbook) |
| [Volume Snapshot Restore](runbooks/volume-snapshot-restore.md) | Restore a volume from a local snapshot (local/Ceph automated; LVM/iSCSI manual) |
| [Backup Artifact Restore](runbooks/backup-artifact-restore.md) | Restore a VM from an externally produced S3/NFS disk artifact (manual; CHV creates none) |
| [Control Plane DR](runbooks/control-plane-dr.md) | Recover the control plane after host failure or DB corruption |
| [Full Site Recovery](runbooks/full-site-recovery.md) | Rebuild the entire infrastructure from backups |
| [Node Certificate Compromise](runbooks/node-certificate-compromise.md) | Revoke a node certificate, verify rejection, recover rotation, re-enroll |

---

## Scaling: Multi-Node

> **Qualification status:** Multi-host operation is **unqualified**. The
> multi-host mTLS transport, enrollment, rotation/revocation, endpoint fencing,
> and TCP dispatch are implemented (cluster-1.0 E01) and were exercised on a
> five-node nested-KVM lane, but there is no bare-metal 3-/5-node
> qualification, no automatic control-plane HA/failover, and no live-migration
> qualification. ADR-056 native TLS for the Cloud Hypervisor `tcp:` migration
> memory stream is implemented and fail-closed but unqualified
> ([evidence](evidence/migration-memory-stream-tls-1246.md)); `unix:` same-node
> migration and stord disk migration are unchanged.
> Active-passive control-plane SQLite replication with manual fenced
> promotion is design-only (ADR-051/E14). The qualified topology is the
> single-host all-in-one install.
> `scripts/install.sh --role=control-plane` / `--role=node` generates the
> multi-host trust-domain shape (node, CP server/client, and migration CAs) and
> writes the corresponding TOMLs (covered by offline contract tests and tarball
> assembly, not by a bare-metal qualification lane). The runbook below remains authoritative for the trust model and for
> hand-configured deployments. The `--role=control-plane` TLS edge is signed
> by `/etc/chv/pki/cp-server-ca.crt`; trust that CA (not
> `/etc/chv/certs/ca.crt`) for the role host's HTTPS UI/API.

### Add a hypervisor-only node

The authoritative procedure is
[`docs/runbooks/multi-host-pki.md`](runbooks/multi-host-pki.md) — it defines
the multi-host trust model (including the independent ADR-056 migration CA),
the file placement, and the exact configuration fields. In outline:

**Online enrollment (recommended).** On a control plane that has
`[node_enrollment]` configured (`public_url`, `installer_base_url`, and public
CP server/client CA paths; generated by `scripts/install.sh
--role=control-plane`), add a fresh node without stopping or editing the
cluster:

- **WebUI:** as an admin, use `/nodes` -> **Add host**, enter the strict node
  id and canonical unicast management IP, download the one-time
  `chv-join-<node-id>.chvjoin` bundle (`0600`, delete after join), and on the
  fresh node run `sudo ./install.sh --role=node --join-bundle <bundle>`.
- **CLI:** run `chvctl node join-token create --label <label> --ttl 30m
  --max-uses 1 [--intended-node-id <node-id>]`, then execute the printed
  prompt-only one-liner on the fresh node. List with
  `chvctl node join-token list`; revoke with
  `chvctl node join-token revoke --token-id <id>`.

Both paths require a fresh host (the installer refuses active CHV services,
persistent data, or existing CHV config/PKI), use enrollment-only
bootstrap-class/join credentials distinct from `jwt.secret`, and stage the
managed identity before starting only `chv-stord`, `chv-nwd`, and `chv-agent`
on the node. The node does not write `jwt.secret`; its serial console is
explicitly unavailable until per-node console trust is implemented (ADR-029
§6.1). Invitations and tokens are SHA-256-only at rest, one-time display,
bounded TTL/uses, revocable, audited, and rate-limited. Replay of a consumed
token is refused fail-closed; use a fresh invitation/token. Missing
`[node_enrollment]` config keeps the capability unavailable with a reason and
never fails control-plane startup.

The legacy offline/manual procedure (bootstrap token + minted bootstrap
certificate, used for air-gapped or hand-configured deployments) is:

1. **On the control-plane host**, generate the credential set with
   `scripts/gen-multi-host-pki.sh <pki-dir> <cp-address> [cp-dns]`. Configure
   `controlplane.toml` with `deployment.topology = "multi-host"`, the node CA
   as issuer (`[tls].ca_cert_path`/`ca_key_path`, `client_ca_path`), the
   control-plane server leaf, the `[agent_transport]` TCP block with the
   control-plane client leaf, and (for `tcp:` migration) `[migration]
   ca_cert_path`/`ca_key_path` plus an explicit `[migration] network_cidr`
   exclusive migration segment. Set each agent's `[migration] advertise_address`
   to a unicast IPv4 inside that CIDR; TLS never replaces D-CL7 isolation.
2. Mint **one bootstrap token** per node and insert its SHA-256 hash into
   `bootstrap_tokens` (see [`docs/DEPLOYMENT.md`](DEPLOYMENT.md) §10), then
   mint that node's **one-time bootstrap client credential** with
   `scripts/gen-node-bootstrap-cert.sh <pki-dir> <node-id> <outdir>`. Its
   CN/DNS SAN must equal the node id.
3. **On the node**, run `install.sh --role=node` (or install the `chv-node`
   package plus the pinned Cloud Hypervisor VMM and Cloud Hypervisor edk2 UEFI
   firmware (`CLOUDHV.fd`) separately — the package deliberately does not ship
   the VMM or firmware; see
   [`docs/PACKAGING.md`](PACKAGING.md)). The role install writes `agent.toml`
   with the control-plane address, the control-plane **server CA**
   (`control_plane_ca_cert_path`), the bootstrap pair
   (`tls_cert_path`/`tls_key_path`), and the `[agent.grpc]` TCP listener:
   `bind`, `allow_wildcard_bind`, `advertise_addr` (the address the control
   plane dials), `port`, `client_ca_path`, and
   `allowed_client_identity = "chv-controlplane-client"`.
4. Place the token at `/etc/chv/bootstrap.token` (`root:chv`, `0640`) and
   start `chv-stord`, `chv-nwd`, then `chv-agent`. The agent enrolls, receives
   its managed node-client/node-server identities (and, when the CP has a
   migration CA configured, agent-local-CSR migration client/server identities
   plus the public migration CA), and reports inventory. Migration private keys
   stay on the agent; never copy `migration-ca.key` to a node.
5. **Verify** with `chvctl node list --output json`: the node must be
   `TenantReady`, `health: "healthy"`, and `placement.schedulable: true`, and
   `placement.inventory_age_seconds` must be within 45 s. Then create the
   network and place workloads.

Never copy the control plane's `[tls]` key material to a node and never place
`node-ca.key` or `migration-ca.key` on a node: the control plane holds the
issuer keys and delivers each node's long-lived identities in the enrollment
response (migration leaves are signed from agent-local CSRs; only public
material returns to the CP). Delete the bootstrap pair after enrollment.

### Migration memory-stream TLS (ADR-056; implemented, unqualified)

Every `tcp:` Cloud Hypervisor migration memory stream requires native TLS
through the CH v53 `tls_dir` mechanism on both source and destination; there is
no plaintext fallback or insecure override. `unix:` same-node migration is
unchanged. The path is fail-closed at CP preflight before a migration row or
`migration_intent` is journaled, rechecked by the agent before source intent or
destination standby/receive, and validated by the runtime before any CH HTTP
call:

- **CP config:** `[migration] ca_cert_path` and `ca_key_path` must be configured
  together, readable PEM, CA=true, matching keypair, and separate from the node
  CA (certificate and key). Unset/unconfigured migration CA refuses `tcp:`
  migration with `MIGRATION_TLS_MATERIAL_MISSING`; `[migration] network_cidr`
  remains mandatory and unset refuses `MIGRATION_NETWORK_UNISOLATED`.
- **Agent config:** `[migration] advertise_address` is the canonical unicast
  IPv4 inside `network_cidr` that the CH receiver binds and reports; the
  migration server leaf is issued with that exact IP SAN. Changing the address
  requires migration identity rotation; preflight refuses a mismatched SAN with
  `MIGRATION_TLS_TRUST_MISMATCH` until rotated.
- **Agent identity material:** `{runtime_dir}/identity/<generation>/` holds
  `migration-client.crt`/`.key`, `migration-server.crt`/`.key`, and
  `migration-ca.crt` (mode `0600`, validated before generation publish). Never
  hand-edit, copy between nodes, or place migration keys outside the managed
  generation.
- **Per-migration snapshots:** material is copied into confined
  `{runtime_dir}/migration-tls/<vm_id>/<migration_id>/<role>/` directories
  (`0700`, files `0600`, source has `ca-cert.pem`/`client-cert.pem`/
  `client-key.pem`, destination has `ca-cert.pem`/`server-cert.pem`/
  `server-key.pem`), independent of generation rotation and removed after
  worker termination only on definite terminal outcomes; startup sweeps bounded
  orphans without deleting active/live snapshots.
- **Typed refusals:** `MIGRATION_TLS_UNSUPPORTED`,
  `MIGRATION_TLS_MATERIAL_MISSING`, `MIGRATION_TLS_MATERIAL_INVALID`,
  `MIGRATION_TLS_MATERIAL_EXPIRED`, `MIGRATION_TLS_TRUST_MISMATCH` are terminal
  preflight refusals (no journaling, no reaper retry, VM untouched).
  `MIGRATION_TLS_HANDSHAKE_FAILED` is runtime-only with observed source-running
  proof; the source stays running/resumable and no automatic source resume or
  plaintext retry occurs. Logs identify role/stage/peer/classification without
  PEM bodies or private keys.
- **Qualification gap:** unit/integration/wire tests are present, but the
  nested-KVM packet-capture qualification for the Core-managed shared-storage
  path (TLS records/no plaintext guest memory, mismatched-CA handshake,
  rotation isolation) has not been recorded; see
  [`docs/evidence/migration-memory-stream-tls-1246.md`](evidence/migration-memory-stream-tls-1246.md).
  Per the approved 2026-12-31 issue #1399 limitation decision
  ([approved disposition](plans/2026-12-31-1399-core-local-precopy-limitation-and-q1-scope.md)),
  Core-managed pause-first `local_precopy` is out of current Core-managed
  qualification scope; the separate `local_precopy` `tcp:` leg is not a
  prerequisite for shared-storage qualification, #1246 closure, or a
  conditional pin decision, but `local_precopy` `tcp:` TLS remains explicitly
  unqualified/blocked with no encrypted-migration claim and shared-storage
  evidence does not substitute for it. `unix:` legacy remains
  unchanged/unqualified. Do not claim encrypted migration qualification for
  the shared-storage path until its evidence exists and is reviewed, or for
  `local_precopy` `tcp:` without its own separately recorded evidence and
  ADR/security decision.

---

## Supervised Legacy Volume Copies (#959)

`SnapshotVolume`, `RestoreVolume`, and `CloneVolume` are synchronous inside a
legacy-authority agent. The orchestrator runs those three verbs in a bounded,
tick-supervised lane so a slow in-guest copy never blocks the orchestrator
tick. Every other operation (including administrative RPCs) keeps the fixed
30 s dispatch bound.

### Eligibility

A claimed legacy copy is offloaded only when its row is unmarked legacy
compatibility work, its target node has
`node_inventory.authority_mode = 'legacy'`, **and** that node advertises
`legacy_copy_replay_v1`. The lookup is one batch query per claim; a lookup
failure fails closed to the historical inline dispatch. Since row 10
(#1050), the agent advertises `legacy_copy_replay_v1 = true` only for exact
`legacy` authority; `core-managed` and `core-native` advertise `false`.

Core-managed `SnapshotVolume`/`CloneVolume` resolve authority fail-closed
from the durable volume-owning node at accept (missing/NULL/`core-native`/
unknown refuses before journaling), carry the durable
`volume-copy-authority=core-managed;` key marker on generated/fixed/request
keys, dispatch directly to Core without the legacy replay metadata, and use
the Core ack/observation/status path. They are never offloaded to this lane
and never emit its metrics. Core-managed `RestoreVolume` rows (durable
positive `expected_generation`) join the Core ack/observation/status path and
are never offloaded even if the node later downgrades to `legacy`. The lane
and its send seams also refuse Core-marked, malformed-marker, and
authority-mismatched copy rows pre-send, including when a stale/mixed-version
inventory row still advertises the capability. Legacy `RestoreVolume` rows
(durable NULL `expected_generation`) remain eligible only on an explicit
legacy node with the copy capability; legacy `SnapshotVolume`/`CloneVolume`
rows keep their unmarked keys, lane, replay fence/marker, and direct-stord
behavior. `SnapshotVm`, `DeleteVolumeSnapshot`, `RestoreSnapshot`, and
administrative RPCs are never offloaded.

### Queue, concurrency, and deadlines

The lane is configured by `[orchestrator.legacy_copy]` (see
[`docs/examples/controlplane.toml`](examples/controlplane.toml)):

| Limit | Default | Effect |
|-------|---------|--------|
| `max_concurrent` | 4 | In-flight copies control-plane-wide |
| `max_concurrent_per_node` | 1 | In-flight copies per node |
| `max_queued` | 64 | Copies waiting for a slot |
| `queue_timeout_seconds` | 3600 | Queue wait before the row is handed back |
| `timeout_base_seconds` | 300 | Fixed copy-deadline component |
| `timeout_seconds_per_gib` | 120 | Additional deadline per GiB of target capacity |
| `timeout_max_seconds` | 604800 | Copy-deadline ceiling |

The queue, concurrency, and admission budgets apply to the legacy lane only.
A queued legacy copy that times out, or a copy that arrives when the queue is
full, is deferred to `RetryPending` without recording a dispatch attempt and
its `retry_count` is unchanged. The capacity-scaled deadline is
`min(timeout_max_seconds, timeout_base_seconds + ceil(capacity / 1 GiB) *
timeout_seconds_per_gib)`; unknown, zero, or negative capacity uses the
ceiling, never the base. That deadline formula is shared with direct
Core-managed copy dispatch, but the legacy lane's queue/concurrency/admission
budgets and metrics never govern a Core-managed copy row.

### Ambiguous outcomes and restore

`in_progress`, a missing `ResultMeta`, and a timeout or transport loss after
the RPC was sent mean the copy may still be running. The operation stays
non-terminal: the orchestrator schedules a replay-marked re-dispatch, keeps
`retry_count` unchanged, and retains the snapshot marker. A legacy copy-lane
`RestoreVolume` therefore never exhausts the dispatch retry budget through
observation. The agent's `legacy_copy_replay_v1` fence answers a legacy replay with
`in_progress` or the cached terminal ack instead of starting a second copy.
Core-managed copy handlers route to Core authority before replay-fence
admission, so even a stale control plane replay marker cannot make a
Core-managed copy read or write `legacy_copy_replay`. Core-managed
`SnapshotVolume`/`CloneVolume` and `RestoreVolume` use the Core
journal/observation path; a post-send Core copy timeout stays a truthful
non-terminal observation with no terminal write and no legacy retry-budget
consumption.

A pre-send failure (authority resolution, endpoint resolution, connect, or
dispatch-attempt record) on a Core-managed copy whose `dispatch_attempts` is
still zero never started a copy, does not increment `dispatch_attempts`, and
uses the ordinary bounded retry policy, which may end in `DISPATCH_FAILED`. If
an earlier dispatch attempt was recorded, a failure before this re-dispatch's
copy RPC still leaves that earlier execution state unknown and stays in the
Core observation family instead of consuming the retry budget. Deterministic
refusals (`UNIMPLEMENTED`, `INVALID_ARGUMENT`, stale generation) keep their
existing terminal handling.

### Restart, orphan, and shutdown behaviour

The supervision registry is in memory in one control-plane process and owns
only legacy-lane copies. Live legacy copies refresh their operation row's
`updated_at` every 60 s and are excluded from the stuck-operation reaper while
the registry owns them. After a control plane crash or restart the registry is
empty, so the ordinary 600 s copy grace reclaims the orphaned `Running` row;
the replay marker makes the legacy re-dispatch an observation rather than a
second copy. Core-managed marked copy rows are not owned by this registry and
recover through the ordinary 600 s reaper to `Accepted` without losing their
snapshot marker or retry budget. There is **no exactly-once outcome
application across a restart** for the legacy lane; Core-managed copy replay
is guarded by its Core operation identity/status path. No automatic
control-plane failover or HA is claimed; active-passive replication with
manual fenced promotion is design-only (ADR-051/E14).

On graceful shutdown the legacy lane stops admitting, drops queued legacy
copies without sending them, and aborts running legacy tasks without writing
lifecycle state. The affected legacy rows recover through the same orphan
grace. Core-managed copy rows do not use the legacy lane.

### Relevant metrics

These metrics are emitted only for legacy supervised-lane copies. Core-managed
copy rows never enter the lane and emit none of them.

`orchestrator_legacy_copy_queue_depth`,
`orchestrator_legacy_copy_running`,
`orchestrator_legacy_copy_admissions_total{result}`,
`orchestrator_legacy_copy_attempts_total{operation,outcome}`,
`orchestrator_legacy_copy_duration_seconds{operation}`,
`orchestrator_legacy_copy_queue_wait_seconds`,
`orchestrator_legacy_copy_queue_timeouts_total`,
`orchestrator_legacy_copy_stale_results_total`,
`orchestrator_legacy_copy_observations_total{operation}`,
`orchestrator_legacy_copy_ambiguous_outcomes_total{operation}`,
`orchestrator_legacy_copy_outcome_apply_failures_total`,
`orchestrator_legacy_copy_requeue_vanished_total`,
`orchestrator_legacy_copy_abandoned_tasks_total`, and
`orchestrator_legacy_copy_long_running_total`.

---

## Agent In-Band Stord Failures and Attach Refusals (#981, #1004)

stord reports backend failures as RPC-OK with an in-band `error_code`. The
agent's snapshot/clone/restore/delete seam classifies that code as follows:

- **Retryable:** only `BACKEND_UNAVAILABLE` and `IO_ERROR`. Both keep the
  transport class (`ChvError::BackendUnavailable`), so the agent returns a
  gRPC status and the control plane observes/re-dispatches under the normal
  bounded retry policy. `IO_ERROR` covers transient LVM/Ceph spawn/read/write
  failures and must not be terminalised.
- **Ambiguous (non-terminal):** `OUTCOME_UNKNOWN` is the explicit
  post-side-effect ambiguous class (for example an online resize whose
  storage carrier grew before its claim commit failed). It maps to
  `ChvError::OutcomeUnknown`; the current stord online-resize Core path
  consumes it as `RuntimeFailure::Ambiguous`/InspectRequired, and if shared
  legacy copy wrappers receive it they keep it a gRPC status rather than a
  terminal ack. It is not a deterministic caller refusal and must not be
  terminalised or cached as one.
- **Terminal:** every other known code is a deterministic caller refusal,
  acked in-band `Failed` with its own typed code — `SNAPSHOT_UNSUPPORTED_BACKEND`,
  `SNAPSHOT_IN_USE`, `CLONE_CAPACITY`/`RESOURCE_EXHAUSTED`, `NOT_FOUND`, or
  `INVALID_ARGUMENT` — so the operation row ends terminal on that dispatch
  (`retry_count` unchanged). An unrecognised code joins them as
  `INVALID_ARGUMENT` carrying the raw stord code
  (`unmapped stord code <CODE>: <summary>`). To make a new stord code
  retryable, extend the allowlist rather than guessing at runtime.

A spec-level attach refusal follows the same terminal in-band ack path. An
`nfs` attach with a missing/malformed export block, an empty or relative
`nfs.mount_path`, or an `nfs` block on a non-`nfs` class is acked
`Failed`/`INVALID_ARGUMENT` before any lease or stord open; it is not a
retryable transport failure. Stord connect/open/attach failures and lease
authority failures keep their existing gRPC statuses and retry behaviour.

---

## Volume Health Shows `degraded` with `NFS_CAPACITY_EXHAUSTED` (#983)

`GetVolumeHealth` reports `degraded`/`backend_state=degraded` for an `nfs`
volume that recently refused a write because the export (or quota) was full.
The refusal itself is unchanged: stord returns its existing
`RESOURCE_EXHAUSTED`/`NFS_CAPACITY_EXHAUSTED: …` error (the open path keeps
its pre-existing backend-unavailable/retry mapping), and the health surface's
`last_error` carries the same refusal reason. The operation row's code follows
that pre-existing mapping and, under core-managed execution, may persist only
the code; `GetVolumeHealth.last_error` is the authoritative reason while the
observation is fresh.

What the observation means:

- One refusal does not disable the class: `degraded`, not `unavailable`. New
  operations are still attempted and fail on their own merits.
- It is per volume and in memory. A stord restart loses it, so a still-full
  export reads `unknown` until the next refusal — treat that as "no fresh
  observation", not "healthy".
- The observation expires ten minutes after the refusal.

How to confirm:

- stord's `GetVolumeHealth` for the volume id answers
  `degraded`/`backend_state=degraded` with `last_error` beginning
  `NFS_CAPACITY_EXHAUSTED: …` while the observation is fresh. That surface is
  consulted only when the volume has no live session; a live session's own
  `health` probe still wins.
- stord logs `recorded a degraded capacity observation` with the volume id and
  the `NFS_CAPACITY_EXHAUSTED` code when it records one.
- Check free space on the export (or the quota) directly. The authoritative
  reason for a fresh observation is `GetVolumeHealth.last_error`
  (`NFS_CAPACITY_EXHAUSTED: …`); the operation row may show the
  resource-exhaustion code, or the open path's existing backend-unavailable
  retry classification, and core-managed execution may persist only the code.
  A fresh observation always corresponds to such a refusal.
- After a stord restart `GetVolumeHealth` can read `unknown` before the next
  refusal; that is "no fresh observation", not healthy.

How it clears:

- Free space on the export, then either reopen the volume (a successful
  create/open) or let a live session's `health` probe succeed; either clears
  it. Destroying the volume clears it too.
- Otherwise the TTL expires and `GetVolumeHealth` returns to its session-only
  answer (`unknown`/`closed` when detached).

Non-`nfs` classes never emit this observation; their capacity refusals keep
the generic `CAPACITY_EXHAUSTED`/`CLONE_CAPACITY` codes and health does not
change.

---

## Volume Snapshot, Restore, and Delete on Detached Volumes (#1003)

A standalone volume that was never attached has no stord session. The
snapshot family (the BFF routes `POST /v1/volumes/snapshot`,
`/v1/volumes/restore-snapshot`, and `/v1/volumes/delete-snapshot`; the clone
verb rides the volume-mutation path) resolves such a volume through its
canonical local carrier — `{volume_id}.img` under the stord runtime dir — after
the same path-allowlist, regular-file, and symlink gates as `open`. Nothing
outside that allowlist is touched: `delete-snapshot` removes only the snapshot
artifact (`{volume_id}-{snapshot_name}.img`), never the live carrier.

- **`local`** (including the legacy `local-file`/`localdisk` class aliases):
  snapshot, restore, and delete all work detached. The artifact is a sibling
  of the carrier in the stord runtime dir. The runtime filesystem must support
  `user.*` extended attributes: every published local snapshot carries a
  per-creation identity token in `user.chv.snapshot.identity`, and a
  filesystem without that support fails snapshot publication with a typed
  `SNAPSHOT_UNSUPPORTED_BACKEND` refusal (Core deletion fails closed when the
  token is missing). Verified Core deletion moves the entry through the
  service-private `.chv-snapshot-quarantine/` directory; a pending delete
  replay sweeps a matching-identity orphan left by a crash between quarantine
  and unlink, while mismatched entries are retained for operator inspection.
- **A non-`local` class the backend knows (for example `nfs` on the local file
  backend, whose class registry still holds the value recorded when it was
  last served on this node)**: a detached snapshot-family request is refused
  with `SNAPSHOT_UNSUPPORTED_BACKEND` naming the class. That is a capability
  answer, not a missing session: attach the volume to a stopped VM if the
  class needs a session (the Core path then refuses with the same typed code,
  per #981). A same-id file in the runtime dir is never used for such a class.
- **A backend that cannot serve a detached carrier at all** (`lvm`, `ceph`,
  `iscsi`): the same typed refusal, naming the backend that declined.
- **A genuinely absent artifact/carrier**: a `local` carrier that is missing
  (or is a directory/symlink) is a real `NOT_FOUND`, and the message names
  the volume artifact rather than an internal session. After a stord restart
  the in-memory class registry is empty, so a detached volume that has not
  been served since start takes this carrier-miss path even if its class is
  not `local`.

Operators no longer need to attach a local volume to a stopped VM just to
restore or delete a snapshot. This local-carrier resolution does not depend on
pre-restart in-memory handles: after a stord restart with a fresh session
table, detached local snapshot, clone, restore, and delete-snapshot still work
on the canonical carrier (pinned by a #1057 restart test). Non-local classes
that require a session or export identity keep the refusals above and the
#376 cross-restart handle caveat. Re-verify the end-to-end lifecycle after the
upgrade with a detached local volume: snapshot → restore (carrier holds the
snapshot bytes) → delete-snapshot (artifact gone, carrier intact).

---

## VM Snapshot Restore on Core-Managed Nodes (Row 4, narrow qualification)

On post-rc.23 `main` (not in `v0.4.0-rc.22` or `v0.4.0-rc.23`), VM snapshot
restore has a narrow Core-managed path for a **stopped VM only**. It is
**Open — narrow stopped-VM artifact qualification**; no snapshot-integrity,
memory, device, or firmware compatibility qualification and no KVM/lab/release
qualification is claimed.

- **Authority and request shape.** Exact `core-managed` authority routes
  through Core; exact `legacy` keeps the historic direct-CH path and ignores
  the additive field (journals `expected_generation = NULL`); missing/NULL/
  `core-native`/unknown authority fails closed. The BFF
  `POST /v1/vms/snapshots/restore` reads `snapshot_id` and optional
  `expected_generation` (it does not read `vm_id`; the VM is derived from the
  stored snapshot row). The Core accept requires a positive
  `expected_generation` (≤`i64::MAX`) matching the VM's current desired
  generation; absent/null is forwarded as zero and fails Core accept closed,
  malformed/out-of-range values are `BadRequest`; mutation-service
  `BadRequest`/`Conflict` errors propagate typed (HTTP 400/409), and a final
  artifact symlink is refused for restore.
- **Generation exposure and UI fencing.** `/v1/vms` and `/v1/vms/get`
  additively expose `desired_generation` as a JSON number (`0` when no
  desired-state row exists), preserving authentication/authorization and
  redaction. `chvctl vm get` prints the raw detail response including
  `summary.desired_generation`; `chvctl vm list` keeps its table columns while
  structured output carries the additive item field. The UI displays the
  detail generation read-only and its restore flow sends it as
  `expected_generation` only when it is a positive safe integer; missing,
  zero, invalid, or unsafe values fail closed locally before any API call,
  and stale-generation `409 CONFLICT` errors are surfaced truthfully.
- **Stop gate and boundary.** Core accept requires desired power
  `Stopped`/`Created` and observed runtime absent/NULL or `Stopped`/`Created`/
  `Shutdown`; the BFF independently rejects `health_status = "Unknown"` and
  `Running`/`Starting`/`Resuming`. Running-VM restore, changed/unmatched
  attached-disk or device configurations, snapshot-data integrity,
  guest-memory contents, device/firmware compatibility, and broader
  snapshot-restore cases remain explicitly unsupported/unqualified and are
  refused where a gate applies or are not claimed.
- **Artifact and marker behavior.** Before writing any marker or touching a
  VMM, the runtime confines the snapshot under
  `{runtime_dir}/vms/{vm_id}/snapshots` (no symlink ancestors/leaf, bounded
  regular `config.json`/`state.json`/`memory-ranges`, strict
  duplicate-key-free JSON) and cross-checks the snapshot config against the
  persisted `vm-config.json` through a strict Cloud Hypervisor v53 allowlisted
  normalizer (defaults/ranges, disk/payload/device sections, authorized paths,
  and symlink-free path components). This is structural/config validation
  only. A durable `restore-marker.json` (`restore_intent`/`restored_paused`/
  `resuming`) makes retries explicit: the three artifacts are copied into a
  private staging directory (0700/0400), a fresh VMM is spawned with
  `--no-shutdown --api-socket` and no `/vm.create`, `PUT /api/v1/vm.restore`
  uses `resume: false` against the staged copy, and the restored VM must be
  exactly `Paused` (`Created` or any other state is refused and torn down)
  before a controlled resume writes `resuming`, calls `vm.resume`, waits up to
  5 s for `Running`, confirms boot, clears the marker, and ensures vsock.
  Failure or cancellation tears down the child, sockets, pidfile, staging, and
  rolls the marker back. Start recovery re-validates live marker snapshot
  path/config before resume/convergence, re-validates and re-restores dead
  phases, and refuses dead `resuming` (`RESTORE_MARKER_RESUMING_DEAD`) without
  cold-booting; stop/delete clear the marker. Normal paused VMs without a
  marker are unchanged.
- **Troubleshooting codes.** Look for `RESTORE_RUNTIME_ROOT_UNAVAILABLE`,
  `RESTORE_VM_DIR_INVALID`, `RESTORE_CONFIG_INVALID`, `RESTORE_MARKER_INVALID`,
  `RESTORE_MARKER_SNAPSHOT_INVALID`, `RESTORE_STATE_UNEXPECTED`,
  `RESTORE_VMM_ALREADY_RUNNING`, `RESTORE_MARKER_UNEXPECTED_LIVE`, and
  `RESTORE_MARKER_RESUMING_DEAD` in operation status/agent logs. A dead
  `restored_paused` marker re-validates and re-runs the fresh restore on a
  Core restore-operation retry (returning to `Paused`); a live wrong state
  still conflicts. `start_vm` recovery likewise re-adopts/revalidates and
  re-restores before resuming.

See the [VM Snapshot Restore runbook](runbooks/vm-snapshot-restore.md) and the
[Row 4 design writeup](design/row-4-vm-snapshot-restore.md).

---

## Retained Re-dispatched Clone Targets (#990)

A `CloneVolume` that fails after a re-dispatch is deliberately retained. The
target `volumes` row was materialized before the copy, and an earlier attempt
may already have published `{target_id}.img`; the control-plane cannot tell
from the node's filesystem whether it did. The Failed operation row and the
retained target id are the operator-visible evidence. Do **not** assume the id
is free, and do not hand-delete the row.

### Inspect and repair

`chvctl volume force-reclaim-clone-target <volume-id> --confirm` is the
admin-only repair. It first asks the owning node's agent for a read-only
artifact probe:

- the carrier (`{volume-id}.img` under the local runtime dir) and any
  in-flight `.{volume-id}.img.{pid}.part` sibling in the same directory;
- no lease, no session, no cache/generation write.

Only a local-carrier clone target can be probed: its carrier path is recorded
implicitly by the target id. A non-local class (for example `nfs`) keeps its
carrier on an export path that the retained row does not record without a
session, so the command refuses it with `409 Conflict` rather than inspect the
wrong filesystem. The service also refuses with `409 Conflict` when `exists` or
`part_in_flight` is true, or when the stored operation is not terminal `Failed`
with `dispatch_attempts >= 2`. A probe transport failure is a retryable
`NODE_UNAVAILABLE` (HTTP 503) and removes nothing. Only a clean probe reaches
the store's `BEGIN IMMEDIATE` transaction, which re-checks the same guards as
the ordinary refusal discard plus the re-dispatch class: matching clone source
and the retaining operation's acceptance generation, no observed state, no
lease, no child clone intent, no live dependent operation, and no other
non-terminal/Succeeded operation on the target. The delete and the
`ReclaimCloneTarget` audit operation commit together.

The command prints the node, locator, probe facts, removed row id, and the
audit operation id. Without `--confirm` it refuses locally and explains the
probe.

### Residual race (important)

The probe is point-in-time. A clone retry that starts **after** the probe can
still publish into the freed id, because the store transaction cannot observe
node artifacts. The guard set requires a terminal operation and no live
dependency, but it cannot make a future retry impossible, and `--confirm` is
consent to the repair — not proof of quiescence. If the failed operation could
still be replayed, stop or remove it first and make the node quiescent, then
run the reclaim.

---

## Troubleshooting Quick Reference

### Agent Fails to Enroll
| Check | Command |
|-------|---------|
| Bootstrap token exists | `sudo cat /etc/chv/bootstrap.token` |
| Token not expired or consumed | `sqlite3 "file:/var/lib/chv/controlplane.db?mode=ro" "SELECT expires_at, used_at FROM bootstrap_tokens;"` |
| Control plane listening | `ss -tlnp \| grep 8443` |
| Control plane reachable from the node | `nc -z <control-plane-address> 8443` (gRPC; `/health` is on the HTTP port) |
| Bootstrap cert names the node | `openssl x509 -in bootstrap-<node>.crt -noout -subject -ext subjectAltName` — CN/first DNS SAN must equal `node_id` |
| Agent logs | `journalctl -u chv-agent -n 100 --no-pager` |

`peer node_id … does not match request node_id …` means the client certificate
presented at enrollment names a different node than the inventory asserts; the
token is not consumed in that case. The full trust model and failure table are
in [`docs/runbooks/multi-host-pki.md`](runbooks/multi-host-pki.md).

### VM Won't Start
| Check | Command |
|-------|---------|
| KVM available | `ls /dev/kvm && groups chv` |
| Cloud Hypervisor binary | `cloud-hypervisor --version` |
| Storage pool exists | `ls /var/lib/chv/storage/localdisk/` |
| Volume prepared by stord | `journalctl -u chv-stord -n 50` |
| Network bridge up | `ip addr show chvbr0` |

A start that fails with `BOOT_DID_NOT_EXECUTE` means the VMM accepted the boot
and reports Running/Paused, but no Linux kernel banner (`Linux version`)
appeared on the serial console within the boot-liveness window (60 s by
default; the agent's `boot_liveness_timeout_secs` accepts `1..=120`). The
control plane's legacy start/reboot dispatch deadline is 150 s, above the
maximum window. The VMM and its attached storage are retained; the start is
not a healthy success. Check
`/var/lib/chv/agent/vms/<VM_ID>/console.log` and `vm.info`, then either retry
the start (a same-generation retry re-probes once without blocking) or delete
the retained VM. The banner proves guest execution began; it is not a userspace
readiness check. In `core-managed` mode the control plane retains the boot
volume and the VM's observed health remains `Unknown`.

A reboot is gated the same way: a non-2xx `vm.reboot` is accepted only when
`vm.info` proves Running/Paused, and a reboot without a new kernel banner also
fails with `BOOT_DID_NOT_EXECUTE`. If the reboot request provably did not take
effect, the agent does not restore the retired console generation (that
producer may already have exited). It moves to a fresh generation, flushes,
re-opens the still-running VMM's endpoint, and starts a replacement
broadcaster, so console capture survives without another lifecycle call.

On the Pty transport, pinned Cloud Hypervisor v53 re-creates the console
device on `vm.reboot` and allocates a new pty. The agent re-opens the
`/config/serial/file` reported by the current `vm.info` and ignores the old
pty's later output. A reboot that succeeded but whose replacement endpoint
cannot be opened returns retryable `BACKEND_UNAVAILABLE`: that is an
observation gap, not evidence the guest failed to boot, and health is not
promoted. Retrying with `start_vm` on the still-running VM re-opens the pty
from the current `vm.info` (never the stale pre-reboot slave) and returns the
same retryable error if no broadcaster survives; it never reports idempotent
success with capture dead. If the failed reboot's re-establishment flush also
fails, the generation is left usable so that retry can still repair capture.
Capture establishment is tracked as an explicit producer lifecycle, not an
alive flag. The `Draining` acknowledgement is published by the reader itself
immediately before its first read, so a cycle that is merely queued behind the
blocking pool is not reported as established; the reader also publishes the
endpoint-loss state before it returns, so a retry cannot read a stale
`Draining` over a lost endpoint. A retry that arrives while a Socket producer
is reconnecting waits for that attempt, and a spawned producer that exits
before entering its read loop is never reported as established. If no
replacement producer can be established, the retry returns the same retryable
`BACKEND_UNAVAILABLE` rather than idempotent success.

Before any fresh boot or reboot, the agent retires the old console producer,
advances the shared console generation, and waits up to 2 s for the
console-log writer to acknowledge the barrier, so data from the previous boot
is written or dropped before the watermark is sampled. A broadcaster captures
its generation once at start, so a read already in flight at the boundary — or
any later read by that retired producer — is tagged stale and dropped, and the
retired producer stands down rather than reconnecting. A failure returns the
retryable `BACKEND_UNAVAILABLE` (Core `RuntimeUnavailable`) and deliberately
does not issue `vm.boot`/`vm.reboot`; the VMM and attached storage stay
retained, so retry the operation after checking that the agent can write
`/var/lib/chv/agent/vms/<VM_ID>/console.log`. This is distinct from
`BOOT_DID_NOT_EXECUTE`: no boot was attempted.

`AlreadyRunning` is NOT positive health evidence. An adopted VM stays
`Unknown`, and a previously `Unhealthy` VM keeps its `last_error` and failure
bookkeeping until a fresh boot is actually observed (`Healthy`). A `resume` of
an already-running VM, and the migration completion hook, likewise change only
runtime status and do not clear a prior `Unhealthy` verdict.

Serial modes `Off`/`Null` have no console endpoint, so the banner gate cannot
run. Those boots are a documented unverified-liveness exemption: they are not
failed for a missing banner, a one-time warning is logged, and observed health
stays `Unknown` (never promoted to `Healthy`). Monitor those guests in-band.

For a sustained p99 start-latency alert (`VmStartLatencyHighP99`) use
[VM Start Latency](runbooks/vm-start-slow.md); for lifecycle errors
(`VmOpFailureRateHigh`) use [VM Operation Failures](runbooks/vm-op-failures.md).

### VM Create Refused: Placement Unsatisfiable

`chvctl vm create` / `POST /v1/vms` fails with HTTP 409
`PLACEMENT_UNSATISFIABLE`. The message names the node and the first failing
predicate, for example:

```text
{"code":"PLACEMENT_UNSATISFIABLE","message":"placement unsatisfiable:
 qual-node-1: node qual-node-1 is not schedulable: inventory is stale"}
```

A node is schedulable only when its observed **and** desired state are
`TenantReady`, scheduling is not paused, the control plane received heartbeat
evidence within 15 s and inventory within 45 s (strict `>`), derived health is
`healthy`, and the inventory advertises CPU and memory. Storage-class and
network constraints are checked after that and report their own messages.

| Reported reason | What to check |
|---|---|
| `no observed state` | The agent never connected: `systemctl status chv-agent`, `journalctl -u chv-agent -n 100` |
| `lifecycle state is …` | The node has not converged to `TenantReady`; wait for the reconciler, or clear drain/maintenance |
| `scheduling is paused` | `chvctl node resume <node>` (or the Web UI action) |
| `heartbeat evidence is stale` / `no inventory reported` / `inventory is stale` | The agent is down, wedged, or not connected. `chvctl health report <node>` shows `age_seconds`/`stale`; `journalctl -u chv-agent` shows the report cadence |
| `derived health is suspect` (or `unknown`) | Evidence is fresh but not healthy: the agent declared degraded/warning/critical (→ `suspect`), or its health value is missing/unrecognized (→ `unknown`). Inspect node alerts plus `chv-stord`/`chv-nwd` |
| `inventory advertises no capacity` | Broken or pre-migration inventory; restart the agent and confirm a fresh report |
| `does not offer storage class …` | The requested `storage_class` is not advertised by that node |
| network class/uplink messages | The requested network needs a capability the node does not advertise |

The agent reports inventory on its first tick and every 30 s, so a restarted
agent re-reports immediately. If `placement.inventory_age_seconds` keeps
growing, the control plane is not receiving the reports at all — check
`chvctl node list --output json` (node selected, `placement` block) and the
agent log. Placement also refuses a node whose client or server certificate
serial is revoked.

### VM Create Refused: Disk Smaller Than the Image Seed (#1005)

On a `legacy`-authority node `chvctl vm create ... --disk-size-gb <n>` is
range-checked synchronously (1..65536 GiB) and the control plane accepts and
journals the create; the **agent** preflights the boot seed before it journals
the fragment. The agent compares `size_bytes` (`disk_size_gb × 1024^3`)
against the selected image's **materialized** size: the raw on-disk length for
a raw seed, and the qcow2 virtual size for a qcow2 seed. The minimum
`--disk-size-gb` is `ceil(seed_materialized_bytes / 1024^3)`. An undersized
request is refused at agent dispatch with an in-band `CreateVm Failed` /
`INVALID_ARGUMENT` (the task is accepted first, then terminalises on that
dispatch); the VM never becomes `Running`, no reconcile tick is armed, and a
boot volume that was never materialized is released. The guard applies only to
a volume whose artifact does not exist yet — exactly the case where stord would
seed it; an already-populated volume is left untouched.

```text
$ chvctl task list
CreateVm  Failed  INVALID_ARGUMENT
  invalid argument: size_bytes — requested size_bytes 2147483648 is smaller
  than the materialized seed image 3758096384 bytes (/var/lib/chv/images/noble-lab.raw)
```

If the message names a seed size larger than the image you expect, check the
seed's virtual size on the node:

```bash
# raw seed: on-disk length. qcow2 seed: virtual size.
qemu-img info /var/lib/chv/images/<seed>.raw
```

A qcow2 seed requires `qemu-img` (`qemu-utils`) on the node for both this
preflight and the stord materialization guard; raw seeds do not. A missing
seed file is still a reconcile-time failure (`NotFound`), not an accept-time
refusal, so fix a missing image ref/path rather than shrinking the disk.

After the refusal the failed `CreateVm` row is the repair signal. The
operator can delete the VM normally (below); a retry with a sufficient
`--disk-size-gb` creates a new VM/operation.

### Is This VM Actually Running? (#799)

`/v1/overview` reports desired and observed VM counts separately:

| Field | Meaning |
|-------|---------|
| `vms_observed_running` | VMs an agent actually observed as `Running` (**observed-known**) |
| `vms_desired_running` | VMs the control plane projects should be `Running` (a **desired** state, not evidence) |
| `vms_observed_unknown` | Live VMs with no real observation (`vms_total - vms_observed_known`) |

On a legacy deployment the agent probes the hypervisor adapter and reports
its real observed power state in the additive `observed_power_state` field.
On a core-managed deployment the agent still reports the Core/desired
projection as `runtime_status` with `health_status='Unknown'`, and sends the
additive `observed_power_state` only when it has a real hypervisor
observation (empty when unobserved or when a create is `Failed`/`Pending`).
Empty, `unknown`, or unavailable telemetry clears the stored explicit
observation (fail closed) so a stale `Running` cannot authorize an NMI; a
fresh explicit adapter/Core observation (including `Stopped`) updates it.
Core-authority VMs report Core's persisted observed state instead of a legacy
probe, and failed/unavailable probes also clear the observation. Future
agent-supplied telemetry timestamps are clamped to control-plane receive time
before persisting `observed_at`/metrics, and desired-generation
acknowledgements never refresh `observed_at` or create a power observation.
The BFF qualifies authority `Failed`/`Pending` first, then explicit
`observed_power_state`, then legacy health-based observation, then the
desired projection. It never counts a desired projection as running; the VM
list/detail/sidebar/console/action views share that qualified status, and
Start/Run is disabled when the VM is actually observed `Running`. A
`runtime_status='Failed'`/`'Pending'` reported by the Core journal is a real
authority signal even when health is `Unknown`, and wins over stale explicit
observed power.

The overview therefore cannot answer "is this VM running?" on its own. To
answer definitively, use the guest console or `ping` the guest, or inspect the
observed-state row and the agent's Core state:

```bash
sqlite3 "file:/var/lib/chv/controlplane.db?mode=ro" \
  "SELECT vm_id, runtime_status, observed_power_state, health_status, last_error, observed_at \
   FROM vm_observed_state WHERE vm_id='<vm_id>';"
```

`observed_power_state IS NULL` with `health_status='Unknown'` means there is
no explicit observation; confirm with the guest console or the hypervisor
state on the node.

### Deleted VM Still Listed, Retained Volumes, or a Stale DHCP Reservation (#792)

A VM delete is only "gone" once its `DeleteVm` operation reaches terminal
`Succeeded`; until then (or after a terminal `Failed`) it stays visible — in
flight as `Deleting`, on failure as `Failed`. If a VM still appears after the
task is `Succeeded`, confirm the operation row:

```bash
sqlite3 "file:/var/lib/chv/controlplane.db?mode=ro" \
  "SELECT operation_id, status FROM operations \
   WHERE resource_kind='vm' AND operation_type='DeleteVm' AND resource_id='<vm_id>';"
```

The VM is hidden only for a `Succeeded` row; the physical `vms` row is
deliberately retained as an idempotency/audit tombstone (a retried delete
replays the original `200`, never a `500`).

Deleting a VM **detaches but does not delete** its volumes. The
`volume_desired_state.attached_vm_id` pointer is cleared (with the usual
generation bump); the `volumes` row and its backing file survive until an
explicit `volume delete`. List the retained volumes with `chvctl volume list`
and free space with `chvctl volume delete <volume_id>` once the data is no
longer needed.

Deleting a VM that was never materialised (a refused/failed `CreateVm`, or a
runtime entry already force-stopped or removed) now converges: when this node
has local evidence it accepted the VM (a journaled VM fragment, a runtime
directory, or a persisted tombstone), the agent treats its own `vm not found`
during delete as idempotent success, clears the cached desired state, and acks
`ok`, so `DeleteVm` reaches terminal `Succeeded` instead of retrying
`AGENT_REJECTED` forever. The same `NotFound` on a node with none of that
evidence is left to fail: that is a misrouted delete and must surface rather
than ack success while the guest runs elsewhere. A create refused by the seed
preflight journals no fragment, so it records a `create_refused` tombstone —
but only if that dispatch is still current and no accepted fragment exists, so
a preflight that lost the race to a newer create cannot resurrect the evidence
it cleared. Every delete success records `deleted`, which keeps a duplicate
delete (lost ack) converging after the fragment is gone. A later accepted
create for the same id clears the tombstone. Tombstones are node-local
idempotency aids, not desired state: they expire after seven days and the map
is capped at 4096 entries (oldest evicted first), pruned on every write and on
cache load, so a long-lived node cannot accumulate or persist stale evidence
indefinitely. Eviction only narrows convergence back to surfacing the runtime
`NotFound`; it never widens delete acceptance. A terminal `CreateVm`
failure also releases boot volumes that are still `Pending` and have never
been observed; volumes that have an observed state or are no longer `Pending`
are real storage and stay attached under the #792 retention contract.

After a successful tap detach, nwd removes exactly the deleted VM's guest MAC
line from `/var/lib/chv/nwd/dhcp/dnsmasq-<network>.hosts` and reloads dnsmasq.
An empty MAC (legacy caller), a missing hosts file, or an already-removed MAC
is a successful no-op, so a duplicate delete is safe. If a reservation is
still served, inspect the hosts file and reload manually:

```bash
grep -n '<mac>' /var/lib/chv/nwd/dhcp/dnsmasq-<network>.hosts
# remove only that line, then:
kill -HUP "$(cat /run/chv/nwd/dnsmasq-<network>.pid)"
```

### Virtio Multiqueue TAPs (#1252a)

New VM payloads derive virtio queueing from boot vCPUs (cap 4): data disks
use `num_queues = min(boot_vcpus, 4)` and NICs use
`2 * min(boot_vcpus, 4)` RX/TX queues, with CH default queue sizes
(`128`/`256`). Default values (`1` disk queue, `2` net queues) are omitted
from `vm-config.json`; existing payloads without queue keys are not rewritten
and keep their effective defaults until a cold boot/config regeneration.

Pinned Cloud Hypervisor v53 requires a TAP created with `multi_queue`
(`IFF_MULTI_QUEUE`) when the NIC has more than one queue pair (`num_queues >=
4`), and a plain TAP otherwise. nwd sets the flag only on newly created TAPs
from the per-attach `multi_queue` hint. Existing TAPs are reused as-is: after
upgrading, a TAP that an older nwd created as plain must be deleted and
recreated (or the VM cold-booted after tap removal) before a multiqueue NIC can
boot. An older nwd ignores the additive hint and keeps creating plain TAPs, so
upgrade nwd and agents together before relying on multiqueue.

Changing boot vCPUs on a **stopped** VM (tracked or untracked) can cross the
TAP flag boundary before the rewritten config is persisted. The agent derives
each persisted `net` entry's effective old flag by normalizing that entry
against CH defaults (an entry without queue keys is a plain TAP, even when the
payload has 4+ vCPUs), compares it to the target derived flag, and reconciles
only the NICs whose effective flag differs. Unchanged-flag NICs make zero nwd
calls; valid memory-only, no-op, or all-unchanged updates also make none. Every
stopped-VM compute update validates the full persisted device projection
(disks, NICs, and queue fields) before returning success or rewriting the
payload, even when only memory changes; malformed devices fail closed with
zero writes and zero nwd calls, while valid memory-only updates preserve the
device fields and payload bytes. The whole reconciliation runs under the
per-VM lifecycle lock with all payload/device metadata preflighted first;
id-less, unresolvable, or malformed metadata fails closed with zero nwd side
effects. On failure, each touched NIC rolls back to its own pre-update flag.
If a target attach fails after possibly creating a TAP, the agent detaches that
same port before restoring the old flag; if the current NIC detach itself
fails, it restores that NIC's old flag directly (no target TAP exists yet, so
an existing old TAP is reused or a deleted one is recreated). Once rollback
starts, its restorations run non-cancellably in a detached task that retains
the lifecycle guard until every restore completes; cancelling the update
future therefore cannot replay a restore/detach or release lifecycle
serialization early, so a concurrent start/stop/delete cannot race a
half-reconciled TAP layout. Live/running compute updates remain unsupported.

New Core and legacy create paths persist each emitted NIC's stable encoded
`net[].id` (`<attachment_id>::<network_ref>`) in `vm-config.json` together with
matching durable `network-attachments.json` metadata; persistence failure fails
the create and unwinds partial runtime state. The payload builder still omits
`net[].id` for a `VmConfig` that has none (preserving legacy payload/replay
shapes), but durable create persistence requires every emitted NIC to carry a
stable id and fails closed otherwise. Pre-existing id-less persisted VMs remain
readable for normal boot and memory-only/no-op updates but fail closed (zero
nwd calls) when a queue-flag change would require resolving their NIC identity.
Recreate such a VM or rebuild its persisted NIC identity/sidecar metadata
before crossing the TAP flag boundary.

After a restart, delete/cleanup and migration-authority metadata recovery do not
guess the nwd port id from only the in-memory cache or attachment id. The
NodeCache projection carries the encoded `<attachment_id>::<network_ref>` port
id for new VMs, and the delete fallback resolves the authoritative id from the
durable `vm-config.json` / `network-attachments.json` artifacts before the
adapter removes them. Conflicting, malformed, or ambiguous persisted identities
fail closed (typed `Conflict`) instead of detaching a wrong/lone TAP and
leaking the real TAP/DHCP reservation. Pre-#1252a VMs whose persisted payload
is id-less still resolve by the unique persisted MAC to their legacy bare
`{vm_id}-{network_id}` nwd id, so legacy cleanup remains compatible. Delete and
orphan-cleanup paths also remove the `network-attachments.json` sidecar with the
persisted config.

Diagnose with:

```bash
ip -d link show dev <tap>
cat /sys/class/net/<tap>/tun_flags   # includes IFF_MULTI_QUEUE (0x100) only for multiqueue TAPs
journalctl -u chv-nwd | grep -E 'MultiQueueNoTapSupport|MultiQueueNoDeviceSupport'
```

### Standalone Volume Delete on Core-Managed Nodes (#1080)

`chvctl volume delete <volume_id>` (or `POST /v1/volumes/delete`) targets
standalone `volume_kind = 'data'` volumes. On a core-managed node the
accepted `DeleteVolume` operation is now executed by Core rather than
refused at the agent: the operation travels as a volume-subject Core command
(operation kind `delete_volume`, added by additive migration 0008) after the
control plane re-validates durable `owner_id`/`volume_kind` provenance, the
live NFS lease gate, fresh NFS export facts, and the expected generation.
Before any agent RPC the dispatcher also rechecks the durable
`volume_desired_state` tombstone (`desired_status='Deleting'`, tombstone
generation matching the operation and strictly newer than the caller's
`expected_generation`); a missing/mismatched tombstone refuses pre-send.
The agent/runtime re-checks the same provenance and fails closed on **any**
durable attachment (including a stopped VM's attachment), cached volume
handle, in-memory VM side-effect ownership, pending/unreleased NFS lease
authority, or live local open. It also requires the caller's positive
`expected_generation` to equal this node's authoritative last-observed volume
generation before any close/lease/destroy side effect; an absent observation
fails closed, the creation/attach backfill (`ObserveVolumeGeneration`) is
targeted, node-bound, monotonic, and cleared on a node identity switch, and
legacy-mode backfill seeds both cache views. Core attach/detach operations
lock both their VM and backing-volume subjects in canonical sorted order, so
a same-volume delete serializes with them without deadlock. The NFS lease is
released with `reason=volume_delete` and must be confirmed absent (no live
open or cached epoch) before stord unlinks/destroys; stord itself refuses open
sessions and held lease witnesses with typed `VOLUME_IN_USE`, rejects paths
outside the configured allowlist (including symlink escapes), treats an
already-missing local/LVM artifact as idempotent success, and keeps
iscsi/ceph destroy a loud refusal.

Scope limits: this delete path covers core-managed nodes only for detached,
leased-clean standalone `data` volumes. Standalone `chvctl volume create` on a
core-managed node is supported only for backend class `local` (raw `data`
volumes with no NFS export linkage) through the Core-journaled `CreateVolume`
operation, which provisions via stord's provision-only path with
operation-scoped claims and leaves no open session or lease. Non-local classes
(`lvm`, `ceph`, `iscsi`, `nfs`) remain refused on core-managed nodes and
legacy-only. VM-created embedded disks have NULL `volume_kind` so the DP6
guard still refuses them. VM delete still detaches and **retains** disks by
default — it never deletes volumes implicitly. Legacy rows with NULL
`owner_id` or non-`data` kind fail closed at dispatch.

Operational checks:

```bash
# Inspect the tombstone/operation state (rows are retained by design)
sqlite3 "file:/var/lib/chv/controlplane.db?mode=ro" \
  "SELECT operation_id, operation_type, status, error_code, error_message \
   FROM operations WHERE operation_type='DeleteVolume' AND resource_id='<volume_id>';"
sqlite3 "file:/var/lib/chv/controlplane.db?mode=ro" \
  "SELECT desired_status, desired_generation FROM volume_desired_state \
   WHERE volume_id='<volume_id>';"
sqlite3 "file:/var/lib/chv/controlplane.db?mode=ro" \
  "SELECT observed_generation, runtime_status, attached_vm_id \
   FROM volume_observed_state WHERE volume_id='<volume_id>';"
# Node side: stord destroy/refusal evidence
journalctl -u chv-stord -n 200 | grep -iE "destroy|VOLUME_IN_USE|nfs|lease"
```

A terminal `Succeeded` delete leaves the volume rows as tombstones for task
history/idempotent replay while `chvctl volume list` hides it; a terminal
`Failed` delete leaves the volume visible for inspection. Refusals such as an
open/attached session or unreleased NFS lease are safe: the backing artifact
survives.

**High-risk data-deletion and rollback:** once stord destroys the backing file
or LV, the data is irreversibly gone. Migration 0008 is roll-forward only;
older control-plane binaries cannot read the v8 schema, so a binary rollback
requires restoring a pre-0008 control-plane DB backup. Restoring rows does not
restore already-reclaimed artifacts. Re-verify node storage state before
retrying or cleaning up manually.

### Standalone Volume Resize on Core-Managed Nodes (Row 16)

`POST /v1/volumes/mutate` with `action = "resize"` (and the legacy lifecycle
`ResizeVolume` RPC behind it) resizes a standalone volume. `chvctl volume
resize <volume_id> --size <GiB> [--expected-generation <n>]` drives detached or
attached volumes directly, while `chvctl vm disk resize <vm_id> <volume_id>
--size <GiB> --expected-generation <n>` first verifies the VM/volume relation
through `POST /v1/volumes/get` and refuses missing/detached/mismatched VM
attachments locally before the mutation. On a core-managed node the
Core-journaled `ResizeVolume` operation is qualified
**only** for local raw `data` standalone volumes with no NFS export linkage,
safe volume/owner IDs, positive bounded growth-only sizes
(`new_size_bytes > current capacity_bytes`), and a positive
`expected_generation`, either detached or attached to exactly one VM proven
`Stopped` in durable desired and observed power state with explicit matching
`attached_vm_id` (B3 step 1, #1203). The operation status is **Open — local
raw detached and offline-attached growth-only qualification**; this is not
all-class/online/all-case retirement.

Missing/NULL node authority resolves fail-open as `legacy` (pre-#378
compatibility). Refused before any journal/side effect: explicit
unknown/`core-native` or changed authority, non-local classes (`lvm`, `ceph`,
`iscsi`, `nfs`), qcow2/unknown images, NFS export linkage/fields, unsafe IDs,
shrink or equal-size requests, stale/missing `expected_generation` on
core-managed nodes, a resize already owned by another operation, and for
attached volumes a missing/mismatched/unobserved VM, ambiguous/multiple
attachment owners, or a VM not strictly `Stopped` in both desired and observed
state.
Those unqualified classes and online/non-stopped attached cases remain on the
legacy path unchanged. The control plane persists `expected_generation` and an
owner-guarded `resize_operation_id` marker in `volume_desired_state` (migration
`0102`); stale or other-operation terminal acks cannot clear or overwrite a
newer marker or capacity, and capacity only moves monotonically on a matching
success. A failed resize releases only its owned marker without changing
capacity. B3 adds no new migration.

On the node the operation travels as a volume-subject Core command (migration
`0011`, no standalone Core volume table) after the adapter/runtime re-check
provenance, class, raw image, size/growth, generation oracles, and durable
attachment evidence. For an attached resize the command carries the explicit
durable `attached_vm_id`, includes the VM subject in the operation lock set so
it cannot race `StartVm`, and remains fail-closed on an active/resident
attachment handle or open session; the shared delete/snapshot `any_attachment`
oracle is unchanged and a distinct resize oracle carries attachment/power-state
evidence. The runtime re-checks the bound Core VM authority for
desired+observed `Stopped` and never hot-plugs or calls `vm.resize-disk`; the
new capacity is visible to the guest at its next boot, and growing the guest
filesystem is the operator's responsibility. Stord serializes the resize with
other volume mutations on a per-volume gate, rejects any open or ambiguous
session, requires the canonical local `{volume_id}.img` carrier with no-follow
validation, probes the exact old size, and grows the carrier only to exactly
the requested size with file and parent-directory sync before reporting
success. Durable mutation claims bind operation ID + volume ID + locator +
old/new size + options, plus `attached_vm_id` only when non-empty; crash
recovery commits pending work only when the artifact has exactly the new size
and no `.part` sibling remains, otherwise it fails closed as ambiguous. A
reported backend failure aborts the pending claim so replay cannot promote a
false success. Offline attached resize creates no open session or lease and
projects only the observed volume generation, never the VM axis. In the Web UI
Hardware → Disks enables resize for stopped attached local raw `data` volumes,
shows truthful disabled reasons, and notes that guest filesystem growth is the
operator's job.

**Online volume resize (O2a), online disk attach (O2b), and live NIC attach
(O2c) are default-off/unqualified (ADR-053).**
[ADR-053](specs/adr/053-online-volume-and-network-attachment.md) defines
online attached volume growth, online disk attach, and live NIC attach for
running VMs, with explicit additive online intent fields and default-off,
unadvertised compatibility tokens `online-volume-resize`,
`online-volume-attach`, and `online-nic-attach`. O2a implements the online
volume-resize carrier/stord/runtime path, O2b implements the online disk
attach carrier/stord/runtime path, and O2c implements the live NIC attach
distinct Core/runtime path, each only behind an internal default-false gate:
the agent does not advertise any token, and CP/BFF admission additionally
requires exact `core-managed` authority and the owning node's exact durable
`ServiceVersions.feature_capabilities` report to contain the token (reusing
additive CP migration `0107_node_feature_capabilities.sql`; no new Core/CP
migration); absent, empty, malformed, stale, mismatched, legacy/NULL/unknown/
`core-native` authority, malformed/partial/unknown online fields, or
unqualified state fail closed `FEATURE_UNAVAILABLE`/typed validation before
journaling, and dispatch rechecks capability withdrawal. No online UI/CLI
control exists (the merged C1b stopped/offline-only `chvctl vm disk resize`
and `chvctl vm nic ...` commands send no online intent and expose no online
capability), and no live-KVM or guest-network qualification is claimed.
Default Core resize still refuses active sessions and never calls
`/vm.resize-disk`; when the internal gate is enabled it grows storage first
and calls `adapter.resize_disk` with the exact disk id/size, surfacing
partial/ambiguous outcomes for inspection without stopping/restarting the VM
or legacy fallback. Online disk attach accepts only a local raw `data` volume
with clean detached ownership, no lease/copy/migration conflict, a strictly
Running VM, and an explicit safe `attachment_id != volume_id`; stopped/offline
canonical requests/digests remain byte-compatible. Runtime opens/attaches
stord with the exact attachment identity, calls `adapter.add_disk` on the
reachable Running VMM, and requires observed device presence (RPC acceptance
alone is not success) with durable step evidence in existing Core events; VMM
`NotFound`/unreachable/non-running under online intent is a typed failure with
no `vm-config.json` next-boot staging, no stop/restart/recreate, and no legacy
`AddDisk`/`add_disk` fallback. Proven `AttachDiskNotApplied` unwinds only the
new session; other/ambiguous outcomes preserve the session for
`InspectRequired`. Live NIC attach accepts only an access-mode network, strict
desired+observed `Running`, canonical safe attachment/network/VM ids, an
explicit `attachment_id` not equal to the network ref, derived
`<vm_id>-<network_ref>` id, or VM id, a canonical MAC, and complete explicit
IPv4 addressing (`ip_address`, `cidr`, `gateway`), with no duplicate/conflict
attachments; BFF strict online ingress requires those explicit values and
refuses malformed/partial/derived/synthesized inputs, while online
detach/replace are refused. Runtime ensures topology/firewall and
transactionally attaches the nwd port/tap/DHCP with canonical
`<attachment_id>::<network_ref>` identity, calls the owning VMM adapter
`add_net` with the exact NIC id/tap/MAC on the reachable Running VMM, observes
the device, and atomically upserts `vm-config.json` (temp write, fsync,
rename, directory sync, readback verify) for later respawn. Proven pre-device
failure rolls back only newly created port/tap/DHCP state with typed
`NetworkAttachmentRollbackFailed` propagation; proven `add-net` not-applied
rolls back the new port; ambiguous/lost-reply preserves the port and enters
`InspectRequired`; post-device/config-write failure preserves the live
NIC/port and surfaces partial/inspect-required for idempotent config
convergence. It never removes a live NIC, retries a duplicate `add_net`,
stops/restarts the VM, or falls back to stopped mutation/legacy `add_net`.
Old peers/legacy paths fail closed on online intent; stopped-only detach/
replace and stopped/offline canonical requests remain unchanged. Core network
attach remains stopped-only by default and returns `stop the VM or wait for
live NIC hot-plug` for running VMs when the internal gate is off. Do not
attempt operator workarounds that stop/restart VMs, bypass gates, or use
legacy handlers on core-managed nodes; wait for lab qualification. Host
exposure does not mean guest filesystem growth, guest disk recognition, guest
NIC configuration, or guest-online proof. The stopped/offline `chvctl vm disk
resize` and `chvctl vm nic ...` commands are not online controls and remain
refused for running VMs.

Operational checks:

```bash
sqlite3 "file:/var/lib/chv/controlplane.db?mode=ro" \
  "SELECT operation_id, status, error_code, expected_generation \
   FROM operations WHERE operation_type='ResizeVolume' AND resource_id='<volume_id>';"
sqlite3 "file:/var/lib/chv/controlplane.db?mode=ro" \
  "SELECT desired_generation, resize_to_bytes, resize_operation_id \
   FROM volume_desired_state WHERE volume_id='<volume_id>';"
```

Both migrations are additive/roll-forward only; older binaries should not be
run against a database carrying the new columns/operation kind. Retry a
terminal failure after re-reading the volume's current generation and size;
never reuse a stale `expected_generation`.

### Stale Agent VM Fragment Retired at Startup (#1070)

A core-managed agent no longer keeps re-reporting a VM fragment that exists only
in its local NodeCache. At startup, before the projection rebuild, the agent
retires a cached VM id only when every guard below passes:

- **Authority:** the id has no Core `vms` row.
- **No in-flight operation:** no journaled `accepted` or `running` operation
  targets it, so a pending create is never retired.
- **No live VMM:** the real `/proc` scan of
  `/var/lib/chv/agent/vms/<vm_id>/vm.sock` must prove that no live
  cloud-hypervisor owns the directory. Both `Found` and `Unreadable` refuse.
- **Quarantine:** an existing runtime directory must be absent or successfully
  renamed into `orphaned-vms/`, a same-filesystem sibling of `vms/`. A
  directory newer than the agent start, a path that is not a real directory, an
  unreadable mtime, or a rename failure refuses the batch instead of retiring
  the fragment and leaving the directory in the live `vms/` namespace.

An authority read failure also refuses the batch. If any id fails any guard, the
whole batch is refused: the cache and every runtime directory are left
unchanged, and startup logs `refusing startup retirement of an
authority-unknown VM fragment`. Quarantine runs before the cache is saved, so a
skipped or failed move can never commit a retirement. Any move already made for
an earlier id in the same batch is rolled back. A directory that disappears
between the liveness guard and the rename is treated as absent, so retirement
proceeds normally.

After a successful retirement the fragment is removed from the telemetry report
set (`vm_fragments`/`vm_generations`), so the control plane stops answering
`NotFound` for it every tick. A bounded audit record remains in
`/var/lib/chv/cache/agent-cache.json`:

```json
"retired_vm_fragments": {
  "<vm_id>": {
    "generation": "9",
    "retired_unix_ms": 1700000000000,
    "reason": "authority_unknown"
  }
}
```

The map retains at most 64 entries; the oldest `retired_unix_ms` are dropped on
write and on load. It is node-local evidence and is not imported into Core.

An existing runtime directory is renamed once, on the same filesystem, to:

```text
/var/lib/chv/agent/orphaned-vms/<vm_id>-<unix_ms>/
```

`orphaned-vms` is a sibling of `vms/`, deliberately outside the VM-id
namespace: `.orphaned` is itself a valid VM id, so a quarantine root inside
`vms/` could collide with a real VM. Every VM id, including `.orphaned`, gets
its own `<vm_id>-<unix_ms>` entry. The `orphaned-vms/` root is mode `0700`;
the moved `<vm_id>-<unix_ms>/` directory keeps the runtime directory's mode.
Nothing under the root is automatically deleted. A destination collision
appends `-1`, `-2`, and so on. If the directory is newer than the agent start,
the move is refused for this boot; the next boot sees an older mtime and
quarantines it, provided the authority and liveness guards still pass. If the
rename itself fails, startup keeps today's refuse-and-warn behavior rather
than orphaning the directory.

Inspect the retained evidence and quarantine:

```bash
jq '.retired_vm_fragments' /var/lib/chv/cache/agent-cache.json
ls -la /var/lib/chv/agent/orphaned-vms/
journalctl -u chv-agent | grep -E \
  'retiring authority-unknown|quarantined orphaned|refusing startup retirement'
```

Restore an orphan only if you intend to keep the VM. Stop the agent first,
ensure the Core authority has the VM row (re-create or import it), move the
quarantine directory back, then start the agent:

```bash
systemctl stop chv-agent
mv /var/lib/chv/agent/orphaned-vms/<vm_id>-<unix_ms> /var/lib/chv/agent/vms/<vm_id>
systemctl start chv-agent
```

Restoring the directory alone does not re-register the VM; without a Core row
the next startup retires it again. If the data is no longer needed, delete the
quarantine directory manually after confirming the path.

### Web UI Blank or API Errors
| Symptom | Fix |
|---------|-----|
| Blank page | Verify `index.html` exists in the configured UI dir (`/opt/chv/ui/` for manual installs, `/usr/share/chv/ui/` for packages); since #447 the control plane binary serves the tree — check `[webui] enabled = true` and matching `dir` in `/etc/chv/controlplane.toml`, then `journalctl -u chv-controlplane` (the startup line names the dir; a missing dir warns). Check the served `Content-Security-Policy` and browser console: the binary emits per-build inline-bootstrap hashes, so restart `chv-controlplane` after replacing the UI tree; never fix it with an nginx `root`/CSP-hash override. Direct `[http_tls]` support covers basic WebUI/API only. The same-origin WebSocket route exists, but browser and `chvctl` serial console and boot-log access require the installed proxy-only nginx TLS edge under the current support policy (#1345). The managed relay remains default-off and unqualified. |
| JSON parse error | Ensure the nginx `proxy_pass` has NO trailing slash after the port |
| 502 Bad Gateway | Verify control plane is running: `systemctl status chv-controlplane` |
| Console disconnected | Direct binary `[http_tls]` supports basic WebUI/API only; browser and `chvctl` serial console/boot-log require the installed proxy-only nginx TLS edge (#1345), and the edge alone does not enable or qualify the managed relay. Check that nginx proxies `/ws/vms/{node_id}/{vm_id}/console` **unchanged** to the BFF on `127.0.0.1:8080` (not to agent `:8444`) with `Upgrade`/`Connection` headers and long read/send timeouts, and that `/internal/` returns 404. Verify the operator has manually provisioned the CP-only Ed25519 signing key (`[secrets] console_ticket_signing_key_path` on the control plane) and matching public verification key (`[secrets] console_ticket_verify_key_path` on every agent), that `chv-controlplane`/`chv-agent` startup logs show hardened verification mode (`mode=ed25519`), the owning node advertises `console.rpc-v1`, the path `node_id` matches the VM's live node, and the existing management mTLS gRPC `:9443` (or single-host Unix socket) is reachable. Default installs do not generate/configure keys; see [Console and boot-log ticket signing keys](#console-and-boot-log-ticket-signing-keys-1348). Old agents return typed `503 CONSOLE_ROUTE_UNAVAILABLE`; never work around it by exposing `console_bind`/`:8444`, which stays `127.0.0.1:8444` loopback-only. Legacy `/etc/nginx/conf.d/chv-console-backends.conf` `$ws_backend` `IP:port` mappings and `agent_ws_address` direct mode require explicit `console_legacy_direct_enabled = true` opt-in and are deprecated/not required by the managed path. Verify the agent PTY process is running. |
| Browser shows CA warning / curl `SSL certificate problem` | The default edge cert is CHV-CA-signed: trust `/etc/chv/certs/ca.crt` (or `/etc/chv/pki/cp-server-ca.crt` on a multi-host `--role=control-plane` host) or supply `INSTALL_CHV_TLS_CERT`/`INSTALL_CHV_TLS_KEY`. Verify with `curl --cacert /etc/chv/certs/ca.crt https://127.0.0.1/` (use the role CA path on a role host; never use `-k`) |
| `:80` returns 301 to HTTPS | Expected under the D7 default. A plaintext deployment requires the explicit `INSTALL_CHV_PLAINTEXT_HTTP=1` opt-out on a fresh install |
| Secure cookie missing after login | Confirm `/etc/chv/webui.env` contains `CHV_COOKIE_SECURE=1` and the unit loads `EnvironmentFile=-/etc/chv/webui.env`; `CHV_COOKIE_SECURE=1` is required for `Secure` on session/logout cookies |

For a sustained BFF 5xx alert (`BffApiErrorRate`) or a user-visible error
code, use [BFF API Errors](runbooks/bff-errors.md). The `request_id` in the
error body matches the `x-correlation-id` response header.

### chv-stord or chv-nwd Keep Restarting
| Check | Command |
|-------|---------|
| Binary permissions | `ls -l $(command -v chv-stord chv-nwd)` |
| Socket directory | `ls -la /run/chv/stord /run/chv/nwd` |
| Config syntax | `cat /etc/chv/stord.toml` / `cat /etc/chv/nwd.toml` |
| Daemon logs | `journalctl -u chv-stord -f` / `journalctl -u chv-nwd -f` |

If the node runs `chv-agent` with `stord_config_path` set in `/etc/chv/agent.toml`
(#385 respawn config fidelity), the agent's supervisor respawns a dead stord with
the operator's `stord.toml` verbatim — every operator key survives the respawn.
An agent log line `stord_config_path unusable for respawn; falling back to the
supervisor-generated config` means the file was unreadable, malformed, or its
`socket_path` did not match the agent's `stord_socket`: the respawned daemon
then runs the minimal generated config: when `stord_path_allowlist` is set,
the generated allowlist is that list plus the agent runtime dir (legacy
relative locators resolve there), and `runtime_dir` is set under the agent's
data dir. Any operator keys — `backend_type`, `device_allowlist`,
`[migration]`, a custom `runtime_dir` — are NOT in effect until the file is
fixed. The agent user must
be able to read the file (both standard install surfaces grant this via
`chv-stord` group membership: `install.sh` and the `.deb` postinst; note the
timing on package upgrades — the postinst never restarts the agent, so the
grant takes effect at the agent's next start; hardening `stord.toml` before
that restart yields the warn + fallback above until then);
hand-managed deployments should set `stord_config_path` to their
`stord.toml` to get the pass-through behavior.

A `stord.toml` that passes that check can still fail at daemon *startup*: a
missing or unwritable `runtime_dir` parent (stord aborts when it cannot create
its session store), a backend constructor with bad material (e.g. an LVM volume
group that does not exist), or migration TLS files that stord validates when
the listener comes up rather than at parse time. In that case the respawned
stord exits immediately and the supervisor re-validates the file (it still
parses and the socket still matches) and re-execs the operator path on its
normal restart throttle (~5 s): it does **not** fall back to the generated
config, because the fallback covers validation failures only. This mirrors
systemd `Restart=on-failure` restarting `ExecStart=chv-stord /etc/chv/stord.toml`
with the same broken file — the remedy is the same in both cases: fix the
operator config (create/widen the `runtime_dir`, repair the backend or TLS
material). The health check is never wedged: the agent keeps reporting stord
unhealthy and keeps retrying under the throttle while the file is broken.

The same contract applies to `nwd_config_path` (#504 respawn config fidelity,
the nwd twin of #385): with the key set in `/etc/chv/agent.toml`, the agent's
supervisor respawns a dead nwd with the operator's `nwd.toml` verbatim — every
operator key survives the respawn. An agent log line `nwd_config_path unusable
for respawn; falling back to the supervisor-generated config` means the file was
unreadable, malformed, or its `socket_path` did not match the agent's
`nwd_socket`: the respawned daemon then runs the minimal generated config and
any operator keys — the `[overlay]`, `[ebpf]` and `[fabric]` blocks,
`metrics_bind`, a custom `log_level` — are NOT in effect until the file is
fixed. The agent user must be able to read the file (the standard install
ships `nwd.toml` as `root:chv 0640`, so this holds out of the box);
hand-managed deployments should set `nwd_config_path` to their `nwd.toml` to
get the pass-through behavior. A config that passes validation but fails at
daemon startup (e.g. a `[fabric]` block whose provider cannot initialize, or an
unwritable `runtime_dir`) crash-loops on the operator path under the restart
throttle, exactly as stord does above — same posture as systemd
`Restart=on-failure` with the same file, same remedy: fix the operator config.
The health check is never wedged.

### LVM Storage Nodes (#379)

A node serves LVM volumes when its stord runs `backend_type = "lvm"`. The
operator contract:

**1. Provision the VG out-of-band — stord never creates it.**

```bash
pvcreate /dev/nvme0n1
vgcreate chv-vg /dev/nvme0n1
```

**2. Configure stord, and point the agent at the same file.** In
`/etc/chv/stord.toml`:

```toml
backend_type = "lvm"
lvm_volume_group = "chv-vg"          # default when unset
device_allowlist = ["/dev/dm-*", "/dev/mapper/*"]
```

and in `/etc/chv/agent.toml`, `stord_config_path = "/etc/chv/stord.toml"`
(the #385 pass-through key — it makes supervisor respawns keep the LVM shape,
and it is the SAME file the agent parses at startup to learn the node's real
backend class for inventory reporting and LVM locator shaping). **Changing the
backend requires an agent restart**: the agent parses `stord_config_path` once
at startup, so flipping `backend_type` without restarting the agent leaves it
reporting and dispatching against the old class.

**3. Fail-closed startup guards (by design).** stord aborts at startup rather
than serving the wrong backend: a present-but-unrecognized `backend_type`
(e.g. a typo'd `"lvv"`) aborts with `backend_type '…' is not a recognized stord
backend`, and `backend_type = "lvm"` against a VG that does not exist (or a
host without `vgs`) aborts with `backend_type is 'lvm' but volume group '…'
does not exist`. An *absent* `backend_type` still means `local` — the default
contract is unchanged.

**4. Volume opens are dm-path-shaped and allowlist-checked.** The agent opens
LVM-class volumes with a `/dev/mapper/{vg}-{volume_id}` locator token; the
`device_allowlist` check fires only for `lvm`/`block`-class opens, so the
recommended allowlist above admits exactly those tokens while a VM-dir path
(`{volume_id}.img`) is denied. Omitting `device_allowlist` leaves device opens
unconfined (fail-open) — set it explicitly on LVM nodes.

**5. Provisioning is create-on-open; seeding is out-of-band.** An open of an
**absent** LV with a size provisions it (`lvcreate`, sized from the volume's
capacity — a VM's boot disk carries its `volume_size_gb`); an open of an absent
LV *without* a size is rejected (`size_bytes`), and so is any `seed_from`
(`InvalidArgument` — LVM has no seed path by design). To place an image on an
LV, seed it out-of-band while the VM is stopped:

```bash
qemu-img convert -O raw /var/lib/chv/images/noble.raw /dev/chv-vg/<volume_id>
```

**6. Reclamation is out-of-band.** Deleting the VM closes the stord session
but never removes the LV — reclaim capacity with
`lvremove /dev/chv-vg/<volume_id>` once the data is no longer wanted.

**7. Class mismatches are rejected at accept time.** The node's inventory
reports the real backend class (from the parsed `stord_config_path`), and the
control plane rejects a VM create or volume attach requesting a class the node
does not offer (`400`, before any intent is journaled). A NULL/absent class
still means `local` everywhere. A node that has not reported classes (no
inventory yet, or a pre-#379 agent) is never rejected by this check — the
agent's volume open and stord's own backend validation remain the enforcement.

| Check | Command |
|-------|---------|
| VG exists and has free space | `vgs chv-vg` |
| stord running the LVM backend | `journalctl -u chv-stord \| grep backend_type` |
| Node reports the class | `chvctl node list` (storage classes in node detail) |
| LV materialized for a VM volume | `lvs chv-vg` |
| Agent failed to parse the config | `journalctl -u chv-agent \| grep -i stord_config` (silence is expected on success — the agent logs this key only on the warn/degrade path; "Node reports the class" above is the positive signal) |

### Ceph RBD and iSCSI Volume Deletion (Unsupported)

The `ceph` and `iscsi` stord backends implement open/attach/close,
resize, and the snapshot family, but **not `destroy`** (#522/DP3). Their
storage classes are unqualified for independent volume provisioning
(#379 §8), so rather than silently tombstone a volume while reclaiming
nothing, `StorageBackend::destroy` returns `InvalidArgument` naming the
backend.

Operational consequences:

- **Deleting a VM or volume that uses these backends fails at runtime**
  with that `InvalidArgument`; the operation/task shows the failure. The
  backing RBD image or LUN is *not* removed.
- **stord warns at startup** when `backend_type` is `ceph` or `iscsi`,
  naming the limitation. Check for it when commissioning a node:

  ```bash
  journalctl -u chv-stord -n 200 | grep -i "does not implement volume destroy"
  ```

- **Reclaim out-of-band, with ownership confirmed first.** The control
  plane refuses the delete rather than guessing, so an operator (or a
  storage administrator) must remove the backing store directly:

  ```bash
  # Ceph RBD: confirm no VM/snapshot references the image first.
  rbd info <pool>/<volume_id>
  rbd snap ls <pool>/<volume_id>
  rbd rm <pool>/<volume_id>

  # iSCSI: unmap/unexport the LUN through the array/target tooling.
  # Do not tear down a session that another volume on the same target
  # still uses (stord reference-counts shared sessions).
  ```

  Stop the VM and detach the volume before removing anything; a removal
  underneath a live host can corrupt the guest's view of the block
  device.

The fail-closed refusal is deliberate: a silent "deleted" success would
leave the row `Deleting`/tombstoned while the data and capacity leak.
There is no capability flag or automatic reclaim for these backends
today; a future implementation must add a tested per-backend destroy
path rather than weakening the refusal.

### Upgrade Failures

The automated upgrade orchestrator was removed in PR #213, and the `chvctl upgrade` subcommands were removed in #427 — they targeted `/v1/upgrades` BFF routes that were never registered. There is no automated upgrade surface to troubleshoot; upgrades are performed manually (see "Upgrade Procedure (Manual)" below). If a manual binary swap leaves a node drained, force it back to a healthy state:

```bash
curl -X POST http://127.0.0.1:8080/v1/nodes/mutate \
  -d '{"node_id": "<NODE_ID>", "action": "exit_maintenance"}'
```

### Migration Failures

| Symptom | Diagnostic | Resolution |
|---------|-----------|------------|
| `FAILED_PRECONDITION: no migration client identity` | Sender node has no migration client identity configured (migration disabled, or a destination-only stord) | This node does not initiate migrations. Set `migration.client_cert_path`, `migration.client_key_path`, `migration.ca_cert_path`, and `migration.dest_server_name` with `migration.enabled = true` in `/etc/chv/stord.toml` **only if this node should send migrations** — a destination-only stord legitimately has no client identity |
| `failed to connect to peer with mTLS` | Certificate mismatch or network issue | Verify CA cert matches on both nodes; check firewall rules |
| `CRC mismatch reported by receiver` | Data corruption in transit | Check network for packet corruption; retry migration |
| `deadline_exceeded waiting for Ack` | Receiver not acknowledging | Check receiver node health; disk I/O saturation on destination |
| Migration stalled (reaper will clean up) | `chv_migration_phase` gauge stuck and no progress reports | Wait for the reaper's no-progress timeout (default 7200 s, `CHV_MIGRATION_STALL_TIMEOUT_SECS`) or manually fail the row. The reaper resumes the source VM only when the sender is proven quiescent; otherwise the VM may stay paused for operator review |
| Backpressure throttling | `slow_down_factor` in logs | Receiver is overwhelmed; reduce concurrent migrations or add I/O capacity |
| `UNAUTHENTICATED: missing control-plane migration authorization token` | Token did not reach stord (agent/stord version skew, or a manual `TriggerDiskMigration` without `migration_authorization`) | Upgrade the agent and stord together; never hand-drive the stord migration API without a CP-minted token |
| `PERMISSION_DENIED: migration authorization rejected: ...` | Signature/claim failure: wrong destination node id, wrong volume/size, expired, not-yet-valid, or replayed token | Ensure both sides use the *same* dedicated `[migration].signing_secret_file`; check `migration.node_id` matches the agent's node id; check clock skew (≤ 60 s) and that the token TTL is ≤ 900 s. A `size mismatch` line names both the token-authorized and receiver/backend sizes. A replay means the same token was used twice — inspect for a retried dispatch reusing the old token |
| `FAILED_PRECONDITION: this stord has no migration authorization verifier configured` | Destination stord has no secret (`DenyAll`) | Set `migration.node_id` and `migration.signing_secret_file` (or `CHV_MIGRATION_SIGNING_SECRET`) on the destination and restart stord |
| CP logs `disk migration requires a dedicated migration signing secret` | Control plane has attached volumes to migrate but no secret | Set `[migration].signing_secret_file` on the control plane (same secret as destination stords), or explicitly set the development-only `allow_insecure_unauthenticated` on the CP, the source agent (`allow_insecure_migration_dispatch = true`), and the destination stord |
| `RESOURCE_EXHAUSTED: migration admission rejected: ...` | Destination hit its per-node aggregate `max_inflight_receiving` (default 16) or `max_inflight_receiving_bytes` (default 64 TiB) ceiling | Wait for active migrations to finish (capacity is released on stream close or after the 300 s receiver idle timeout), reduce migration concurrency, or raise the limits on the destination. Rejected attempts do not consume the token, so retry after capacity frees. The source agent retries this automatically a few times with exponential backoff before failing |
| `stord restarted during disk migration` / recovered source task reports `Failed` | Source stord restarted (upgrade/OOM/crash) mid-transfer | Expected #1057 fast-fail: the durable source journal rehydrated the task as terminal `Failed` with `needs_vm_pause = false`, so the agent poll resumes the paused source VM without waiting for the reaper. Confirm the VM is running on the source, then retry as a fresh full migration. There is no stream/bitmap resume |

**Check active migrations:**
```bash
sqlite3 "file:/var/lib/chv/controlplane.db?mode=ro" \
  "SELECT migration_id, vm_id, phase, started_at FROM migrations \
   WHERE phase NOT IN ('Completed', 'Failed', 'RolledBack');"
```

### Migration Interrupted by a stord Restart (#1057)

Source and destination stord durably journal in-flight migration ownership under
`<runtime_dir>/migrations/` (`source-<migration_id>.json`,
`destination-<volume_id>.json`). The journal is metadata only (no volume bytes
or authorization tokens), written atomically and schema-versioned; the
`migrations/` directory is required to be a real directory with mode `0700`
(failure to establish `0700` is fatal). Journal write failures are not silent:
a failed initial trigger checkpoint refuses the migration, a failed sender
checkpoint fails it, a failed terminal source-failure write leaves the last
active checkpoint for restart recovery to convert to `Failed`, failed
initial-record cleanup is logged, and failed record cleanup is
logged/retried idempotently on restart.

- **Source stord restart:** an active source record is rehydrated as terminal
  `Failed` with a restart explanation and `needs_vm_pause = false`, and
  `GetDiskMigrationStatus` reports that immediately. The agent poll resumes the
  paused source VM without waiting for the control-plane reaper. A restarted
  source does not resume the byte stream; retrying starts a fresh full
  transfer. Terminal (`Completed`/`Failed`) source records rehydrate as-is so
  status remains readable. These terminal source records are retained and not
  automatically pruned — a known journal-growth residual; an operator may
  remove an old `source-*.json` record once its terminal status is no longer
  needed.
- **Destination stord restart:** a provably stord-created partial receiving
  volume (`Receiving`, or `Preparing` after a pre-create artifact stat proved
  absence) is destroyed idempotently and its record removed. A pre-existing
  carrier is never touched. For local-class records, recovery requires the
  persisted locator to be exactly `{volume_id}.img`, canonically contained
  under `runtime_dir`, and a regular file if present; absolute, `..`,
  unexpected, or symlink-escaping locators fail closed before `destroy`. A
  `Finalized` record (verified digest persisted before the verified
  `FinalizeAck`) keeps the volume; its record is removed only after the
  verified ack is queued, so a crash before removal leaves a `Finalized`
  record that recovery clears while keeping the volume, and a crash after
  removal leaves no record while the volume stays. A `Retained` record
  (explicit CRC/out-of-bounds/finalize-digest fail-closed failure kept for
  inspection) keeps both volume and record. Explicit rejection retention is
  persisted (or the stale active record removed) with bounded retries
  **before** the receiver sends `AckCrcMismatch` or
  `FinalizeAck{verified:false}` (out-of-bounds persists/removes before the
  stream fails, with no Ack), so a crash right
  after the peer observes a rejection cannot let restart recovery delete the
  retained partial. If persisting `Retained` fails, the receiver removes the
  stale `Receiving` record as a fail-closed fallback so restart will not
  destroy the retained partial; it logs a severe outcome and does not claim
  durable `Retained` metadata was persisted, and if removal also fails the log
  explicitly says restart recovery may delete the partial so you must preserve
  it before restarting. An ambiguous intent (`preexisting_artifact = None`), a
  create-failure race with an externally appeared artifact, an invalid local
  locator, or a backend that refuses `destroy` (Ceph/iSCSI) fails startup
  closed and names the manual cleanup step. If a create failure must downgrade
  `Preparing(Some(false))` to the ambiguous shape and that journal write
  fails, stord removes the stale destructive record (or quarantines it as a
  non-`.json` `.migration-quarantine-*.stale` file if removal fails) and
  surfaces a severe error instead of leaving a record that could destroy a
  possibly external artifact on restart; if neutralization also fails, the
  operation fails closed with `DESTINATION_CREATE_FAILURE_JOURNAL_UNSAFE` and
  requires manual journal cleanup before restarting.
- **Corrupt/old journal state:** only regular `*.json` entries are considered;
  interrupted `.tmp` siblings, non-`.json` files, and non-UTF-8 filenames are
  ignored as strays. A `*.json` entry that is a symlink/non-regular file,
  corrupt, misnamed (filename does not match its embedded id), ambiguous, or
  has an unsupported schema version fails stord startup loudly rather than
  silently dropping ownership; a missing `migrations/` directory is the
  normal empty state.

Inspect the journal and artifacts after a restart failure or retained record:

```bash
sudo ls -la /var/lib/chv/storage/localdisk/migrations/  # or the configured runtime_dir/migrations
# Read a named record to see role/phase/peer/volume/locator and the error:
sudo cat /var/lib/chv/storage/localdisk/migrations/destination-<VOLUME_ID>.json
```

For `Retained`, ambiguous, or unsupported-cleanup records, verify the named
destination artifact is the partial transfer (not a live volume), remove that
volume and its journal record, then re-trigger the migration as a fresh full
pass. Local detached snapshot, clone, restore, and delete-snapshot need no
pre-restart session on the local-carrier path documented below; non-local or
unknown classes keep the #376 caveat.

### Migration Interrupted by a Control-Plane Restart

The control-plane migration state machine is an in-process task; it does not
survive a control-plane restart. The agent-side migration task may still be
running. Before any worker (including the reaper) starts, the control plane
reconciles every `migrations` row that is still non-terminal. The row is made
terminal and keeps the interrupted phase in `interrupted_from_phase`, the
recovery time in `interrupted_at`, and an operator-readable reason in
`error_message`. The parent operation is failed with
`error_code = MIGRATION_INTERRUPTED`. Terminal rows are never changed.

Recovery treats the source as *presumed* authoritative for `Pending`,
`PreCopyDisk`, and `ConvergingDisk`; this is an inference, not proof that the
agent-side task stopped. Restart recovery never queues an automatic source-VM
resume. Once the row is terminal, late progress reports from a still-running
agent task are dropped, so the reaper's "sender has been silent" evidence would
be self-fulfilling. Every recovered row is therefore operator-only
(`reaper_resume_state` is cleared). Note that the pause-first gate normally
pauses the source for the entire migration, so "the VM is on the source" does
not mean it is running: resuming it is an explicit operator step.

**Inspect interrupted migrations:**
```bash
sqlite3 "file:/var/lib/chv/controlplane.db?mode=ro" \
  "SELECT migration_id, vm_id, phase, interrupted_from_phase, interrupted_at, \
          error_message \
   FROM migrations WHERE interrupted_at IS NOT NULL \
   ORDER BY interrupted_at DESC;"
```

The interruption fields (`interrupted_from_phase`, `interrupted_at`,
`error_message`) are also returned by `chvctl migrate status <MIGRATION_ID>` and
`GET /v1/migrations/<MIGRATION_ID>`.

| Recovered `phase` | Interrupted `interrupted_from_phase` | Automatic action | Operator action |
|-------------------|--------------------------------------|------------------|-----------------|
| `RolledBack` | `Pending`, `PreCopyDisk`, `ConvergingDisk` | None — no source resume is queued | The source is presumed authoritative. Confirm the VM's actual state on both nodes and check that no agent-side migration task is still writing. Under pause-first the source is normally paused; resume it explicitly if you decide to abandon the migration on the source. The migration is not retried automatically |
| `Failed` | `MemoryMigration`, `Paused`, or an unrecognized phase | None — recovery does not guess a rollback | Inspect `vm_desired_state.target_node_id` and the VM's actual state on both nodes. Resume on the source only if the source still owns the VM state; otherwise finish/clean the destination. The destination stord cleans stord-owned partial receiving volumes on transport abort/restart recovery; explicit `Retained` or ambiguous/unsupported-cleanup records still need manual removal |
| — | `Completed`, `Failed`, `RolledBack` | None | No action; terminal rows are left exactly as found |

Do **not** mark an interrupted row `Completed` to make it disappear: `Completed`
means the destination owns the VM and placement was atomically updated.
Interrupted migrations are not retried automatically; start a new migration only
after confirming placement and cleaning up any partial destination volume.
A cancel request for an interrupted row returns `already_terminal`: the
control-plane state machine is gone, so there is nothing to roll back. Recovery
already queued `migrations.agent_cancel_pending` for the detached agent task;
for a terminal `Failed`/`RolledBack` row an operator cancel also (re-)queues it.
The migration reaper drains the flag through the source and destination agents'
`CancelMigration` RPC. Inspect the row with:

```sql
SELECT migration_id, phase, agent_cancel_pending, agent_cancel_confirmed_at,
       agent_cancel_attempts, agent_cancel_last_attempt_at, agent_cancel_last_error
FROM migrations
WHERE migration_id = '<MIGRATION_ID>';
```

`agent_cancel_pending = 1` means at least one endpoint has not confirmed the
cancel yet. `agent_cancel_confirmed_at IS NOT NULL` with a NULL error means both
agents aborted their detached task (or reported `not_tracked` because the agent
restarted). A cancel that arrives while a task is inside the Cloud Hypervisor
send/receive transfer cannot be confirmed immediately: the agent does not
force-drop that future and returns `Unavailable`, leaving the row pending for a
later drain. If the agent's own VMM call bound expires, or the VMM reply is
lost after the request was delivered, while Cloud Hypervisor may still be
transferring, the task is sealed as "outcome unknown" and remains tracked, so
cancellation stays unconfirmable for that agent process; a restart is the only
mechanical clear (`agent_cancel_pending = 1`) and the paused source VM is left
paused. After the restart the next drain reports `not_tracked`, which counts as
success. That re-enables the ordinary resume gate only for a row already queued
for resume (`reaper_resume_state` `pending`/`resuming` and no ambiguous
interrupted phase); rows left NULL (terminalized by restart recovery) or
`blocked` stay operator-only until explicitly requeued. An operator who cannot
rule out a completed destination transfer must verify the VM and set
`reaper_resume_state = 'blocked'` before restarting the agent if the row is
queued for resume. A non-NULL
`agent_cancel_last_error` means the agent refused
permanently (core-managed or pre-#656 agent, an unsafe/misrouted node id, or an
invalid request); the detached task may still exist, so verify placement and
the agent process before resuming the source VM. The
reaper will not auto-resume a source VM while `agent_cancel_pending = 1`, nor
when `agent_cancel_last_error` records a permanent refusal (the task may still
be running). A confirmed cancel must also settle for 30 s before the resume
pass acts, so a terminal progress report still queued on the agent cannot race
the resume. It also refuses when a late `Completed` report arrived after the
row was terminalized `Failed`/`RolledBack` (`reaper_resume_state = 'blocked'`):
the detached agent may have completed the transfer, so the destination could
own the VM. Only requeue after the node has been upgraded or verified idle, and write all
three columns in one statement:
`agent_cancel_pending = 1, agent_cancel_last_error = NULL,
reaper_resume_state = 'pending'`. The resume pass re-selects a row only when
`reaper_resume_state` is `pending` or `resuming`; a permanent refusal leaves a
reaper-failed row `blocked`, while a restart-recovered row keeps the state NULL,
and neither is resumed automatically. Setting `pending` without the queued
cancel is unsafe: `agent_cancel_pending` is 0, so the resume pass is not held by
an outstanding cancel, and with no fresh confirmation the 30 s settle gate does
not apply — the source could be resumed on the next tick. Even with a
correctly queued cancel, the resume pass considers any row in
`pending`/`resuming` — including a restart-recovered row you flip to `pending` —
except rows whose `interrupted_at` observed `MemoryMigration`/`Paused` (never
auto-resumed) and rows blocked by a late `Completed` (the destination may own
the VM). For a requeued restart-recovered row the quiescence window runs from
its recovery timestamp. Let the requeued cancel confirm and settle, and only
set `pending` once you have verified the destination does not own the VM;
otherwise leave the row blocked and resume explicitly where the VM actually
is.

A successful pause-first migration can leave the destination VM paused. When
the source agent reports `Completed`, the control plane resumes the destination
before moving placement. If every resume attempt fails, placement still moves
(the VM state is on the destination) but `migrations.error_message` records the
failure and `chv_migration_destination_resume_failures_total` increments;
resume that VM on the destination manually rather than on the source.

The startup log line `migration restart recovery completed` reports
`reconciled`, `already_terminal`, and `unresolved` counts; reconciliation also
increments `chv_migration_restart_reconciled_total{recovered_phase=...}`.
`unresolved` rows kept changing during startup (a late progress report raced the
scan). They are left non-terminal but marked with `interrupted_at` and
`interrupted_from_phase` when the observation still matches. The normal reaper
later fails them; if either the marked phase (`interrupted_from_phase`) or the
phase scanned at reap time is `MemoryMigration` or `Paused`, the reaper records
`reaper_resume_state = 'blocked'` and does not resume the source. A row that
changed too fast to mark (or that never carried `interrupted_at`) falls back to
ordinary reaper semantics, so inspect it manually.

`interrupted_at` and `interrupted_from_phase` are **audit markers** and are
never cleared by this recovery path. If a marked, still-non-terminal row is
later driven to `Completed` by the agent's own progress reports, the marker
remains. Treat it as "a restart observed this migration", not as "recovery is
still pending"; only the current `phase` and placement tell you what happened.

**Verify mTLS configuration:**
```bash
# Check cert files exist and are readable
ls -la /etc/chv/certs/node.pem /etc/chv/certs/node-key.pem /etc/chv/certs/ca.pem

# Test TLS handshake to a peer (existing management mTLS listener)
openssl s_client -connect <PEER_IP>:9443 \
  -cert /etc/chv/certs/node.pem \
  -key /etc/chv/certs/node-key.pem \
  -CAfile /etc/chv/certs/ca.pem
```

**Verify migration authorization (issue #663):**

The control plane and every destination stord must load the *same* dedicated
migration-signing secret. It is separate from the user JWT secret, the
enrollment secret, and the TLS keys.

```bash
# Secret file: at least 32 bytes, root:chv 0640, no trailing content
sudo install -d -m 0750 -o root -g chv /etc/chv/migration
sudo sh -c 'openssl rand -hex 32 > /etc/chv/migration/signing-secret'
sudo chown root:chv /etc/chv/migration/signing-secret
sudo chmod 0640 /etc/chv/migration/signing-secret
sudo test "$(tr -d '\r\n' < /etc/chv/migration/signing-secret | wc -c)" -ge 32 && echo ok

# Destination stord config
grep -A12 '^\[migration\]' /etc/chv/stord.toml | grep -E \
  'node_id|signing_secret_file|max_inflight'

# Startup log should say minting/verification is enabled, and must NOT contain
# the insecure-bypass warning.
journalctl -u chv-controlplane -u chv-stord | grep -i 'migration authorization\|allow_insecure'
```

Never set `allow_insecure_unauthenticated = true` in production on either the
control plane or a destination stord, and never set
`allow_insecure_migration_dispatch = true` on an agent; all three gates must
agree before a tokenless CP-dispatched migration can run, and enabling them
disables the control-plane binding so any CA-certified peer could create
receiving volumes. Rotate the secret by updating the file on the control
plane and all stords and restarting them; tokens minted with the old secret
are rejected immediately (maximum exposure is the 900 s token lifetime).

Admission defaults are per-destination-node aggregates: 16 concurrent
receiving streams and 64 TiB (70,368,744,177,664 bytes) of summed
token-authorized volume size — one 16-volume VM, or two 8-volume VM
migrations, can exhaust the default stream budget. The replay cache is
memory-only and bounded by token TTL, and `source_node` is signed but not
matched to the TLS peer identity (defense-in-depth metadata only). An
authenticated peer that never sends `InitMigration`, or stalls mid-stream, is
closed after a 300 s idle timeout so it cannot pin a connection or admission
slot forever.

Development-only insecure mode has a diskless-VM edge: the control plane sets
its transient tokenless marker when no tokens were minted, and a diskless VM
mints none by construction. An agent whose
`allow_insecure_migration_dispatch` is false therefore refuses that
`MigrateVm` with `FAILED_PRECONDITION` even though no volume needed a token.
Enable the agent gate on every source node, or do not combine the
control-plane flag with diskless VMs.

### Restarting the Agent With Running VMs

`chv-agent` supervises the agent process only; the VMMs are child processes
that outlive it by design (`KillMode=process`). A
`systemctl restart chv-agent` therefore leaves running VMs running: the
shutdown drain closes the serial console cleanly, and the new agent adopts
each live VMM through its API socket. `systemctl stop chv-agent` also leaves
the VMs running — there is no agent to reconcile them until it is started
again; stop the VMs through the API if that is the intent.

- Restart one agent at a time. The node reports `Unreachable`/`Degraded`
  while the agent is down and converges back to `TenantReady`/`Healthy`.
- Do not restart while a Core operation is in flight: the 75 s
  `TimeoutStopSec` exists to let the executor drain, and a SIGKILL before
  that budget strands the operation as `InspectRequired` (below). The VMs
  are not killed by that path, but the operation still needs manual
  resolution.
- The agent owns only `/run/chv/agent`; `chv-stord` and `chv-nwd` own their
  own runtime directories, so an agent restart does not unlink their
  sockets.
- Verify after a restart: exactly one `chv-stord` and one `chv-nwd`, node
  `TenantReady`/`Healthy`, and each VMM still present with the same PID.

Removal is different: package remove/purge, `scripts/install.sh --wipe`, and
`scripts/quick-install.sh --uninstall` are final, so they terminate the
CHV-owned VMMs that outlive the agent and delete the host network state nwd
created (per-network bridges, namespaces, tap slaves, `inet chv-*` nftables
tables, and the baseline bridge). A plain package removal still preserves
`/var/lib/chv`, `/etc/chv`, and `/var/log/chv`; see
[uninstall.md](install/uninstall.md).

### Stuck Operations After Agent Crash (InspectRequired)

When the agent process dies while a Core operation is in flight, the next
startup durably marks that operation **InspectRequired** and quarantines its
VM: the executor will not touch the VM again until an operator resolves the
operation. This is fail-closed — the side effect may or may not have happened.

**Recognize it:**

- Agent log at startup: `restart classification marked running operations InspectRequired`
- Scan-time log on any change: `journal scan: inspect-required operations changed`
- Agent metrics (`curl -s http://127.0.0.1:9901/metrics`, core-managed mode
  only): `chv_agent_journal_inspect_required` (current stuck count),
  `chv_agent_journal_healthy` (0 while the journal scanner is wedged)
- Node-local Core API:
  ```bash
  curl -s --unix-socket /run/chv/core/core-v1.sock http://localhost/v1/operations
  ```
  Stuck operations are `status: "running"` **plus** a `recovery_assessment`
  field; in-flight operations are `running` without it.

**Resolve it** — two equivalent paths. Node-local (works even when the
control plane cannot reach the node):

```bash
grpcurl -unix /run/chv/agent/api.sock \
  chv.controlplane.node.v1.LifecycleService/ResolveInspectRequiredOperation \
  -d '{
    "meta": {
      "operation_id": "resolve-<operation_id>",
      "requested_by": "operator-name"
    },
    "operation_id": "<from /v1/operations>",
    "vm_id": "<the operation's vm_id; empty for a volume operation>",
    "disposition": "succeeded",
    "note": "VM is running and healthy; start completed before the crash"
  }'
```

Or via the control plane's relay (no node login required: the control
plane forwards to the owning agent, which validates and
terminal-persists; if the agent socket is unreachable the call fails
with `UNAVAILABLE` and the node-local path above is the fallback). The
target node goes in `meta.target_node_id`. The control plane's gRPC
surface requires mTLS — every request must present a certificate signed
by the control-plane CA (the same requirement as every other node-facing
RPC). The installed agent client certificate works:

```bash
grpcurl \
  -cacert /etc/chv/certs/ca.crt \
  -cert /etc/chv/certs/agent-client.crt \
  -key /etc/chv/certs/agent-client.key \
  127.0.0.1:8443 \
  chv.controlplane.node.v1.LifecycleService/ResolveInspectRequiredOperation \
  -d '{
    "meta": {
      "operation_id": "<operation_id>",
      "requested_by": "operator-name",
      "target_node_id": "<owning node id>"
    },
    "operation_id": "<from /v1/operations>",
    "vm_id": "<the operation's vm_id; empty for a volume operation>",
    "disposition": "succeeded",
    "note": "VM is running and healthy; start completed before the crash"
  }'
```

Use `"disposition": "succeeded"` when the real-world state matches the
operation's intent (e.g. the VM is actually running after a stuck start), and
`"failed"` when it does not. Volume snapshot/clone operations have no VM
identity, so send `"vm_id": ""`; `operation_id` is authoritative and the
agent resolves the subject from its journal. For a VM-subject operation the
`vm_id` must be non-empty and match the journaled subject. The resolution
terminal-persists the operation
under its original attempt token, is replay-idempotent (safe to retry), and
the VM is un-quarantined on the next executor scan. The note must state what
was observed and how it was verified — it is recorded in the journal.

### Lost Terminal Ack (automatic Core journal reconciliation, #947)

`SnapshotVolume`, `CloneVolume`, `DeleteVolume` (#1080), `SnapshotVm`,
narrowly implemented Core `RestoreSnapshot` (row 4; **Open — narrow
stopped-VM artifact qualification**), and qualified Core `ResizeVolume`
(local raw detached and offline-attached growth-only) execute asynchronously
in the node's Core executor, so the dispatch ack only
reports `in_progress`. If the
terminal ack is lost (agent crash, dropped connection, control-plane restart),
the operation used to stay `RetryPending` with its `snapshot_op` marker set
forever. The execution poll now reads the node's journal through the read-only
`GetOperationStatus` RPC and reconciles:

- **Positively identified terminal row** (`succeeded`/`failed`/`unsupported`):
  the control-plane operation is terminalised with the same status, error code,
  and side effects as a terminal ack (volume topology, clone target
  discard/retention, `DeleteVolume` tombstone/observed-state convergence,
  `snapshot_op` cleared only at the matching ownership, and resized capacity
  plus the `resize_operation_id` marker cleared/updated only at the matching
  operation ownership). Both the ack and the status read use the guarded
  (`ActiveOnly`) transition, so a late ack cannot overwrite an already
  terminal row (`NODE_REMOVED`, `Stale`, or a status the observation applied)
  and only the writer that wins the transition applies the destructive side
  effects. The terminal status and the `snapshot_op` clear commit in one
  transaction, so a crash between them cannot strand the marker.

  The clear is fenced by operation type + the owning operation id +
  snapshot name, and a losing terminal writer (one whose guarded status write
  changed no row) does not touch the marker at all. The name is the one the
  accept wrote into `operations.correlation_id` and the dispatch sent; a row
  without a usable name fails closed and leaves the marker for operator
  repair. Snapshot-family accepts are serialised per volume: a second
  `SnapshotVolume`/`RestoreVolume`/`DeleteVolumeSnapshot` accept while another
  operation's marker is live is refused with 409/ALREADY_EXISTS instead of
  replacing the owner, so a live snapshot's marker can never be removed by a
  sibling's terminal transition. A replay of a non-retryable terminal
  operation (`Succeeded`/`Rejected`/`Cancelled`/`Stale`/`Conflict`, or
  `Failed/NODE_REMOVED`) writes no marker state, while a retryable `Failed`
  (e.g. `INTENT_PERSISTENCE_FAILED`) is re-accepted, persists its intent, and
  re-conflicts if another live owner holds the marker. A caller-supplied
  `meta.operation_id` (set by direct gRPC callers; the BFF and `chvctl` do not
  set it) replayed with a different snapshot-family RPC, volume id, or
  canonical `snapshot_name` is refused with 409/`ALREADY_EXISTS` instead of
  being redirected onto the original operation. The refusal names the
  journaled operation type (e.g. `SnapshotVolume`), the volume id, and the
  recorded vs requested `snapshot_name`, writes no marker and no audit-outbox
  row (the adapter's direct failed 409 audit row is still written), and
  leaves the original operation row unchanged. Independently of that
  snapshot-family name check, the accept path enforces the type/resource floor
  for every RPC: a caller-supplied `meta.operation_id` is scoped to one
  operation type and resource id, so replaying it for a different RPC or
  resource is refused with 409/`ALREADY_EXISTS` before any backfill, intent,
  marker, or accept write, naming the journaled vs requested RPC and resource.
  A legacy NULL `correlation_id`
  row is backfilled with the requested `snapshot_name` and re-accepted only
  when the volume's live marker either records the same name for this
  operation id or records no name at all; if the marker proves this operation
  owns a different name, the replay is refused rather than rewriting it. A
  NULL-correlation replay with no marker name (or another owner's marker)
  still falls through to that backfill — only a marker-proven different name
  is refused. Independently of the guard, the marker write binds its
  `snapshot_name` to the owning operation's recorded `correlation_id` in the
  same transaction, so the marker name can never diverge from the operation
  (the loser of a concurrent NULL-correlation replay is refused there). That
  store-binding refusal returns the same 409 and likewise leaves the operation
  row and marker untouched: no terminal status and no failed audit row. Both
  the fast guard's early refusal and this store-binding refusal are
  non-terminalising; only the per-volume live-owner refusal terminalises the
  refused operation as `Failed/INTENT_PERSISTENCE_FAILED`.
- **Row 4 restore-snapshot specifics.** Core-managed `RestoreSnapshot` rows
  are identified by a durable positive `expected_generation`; legacy rows
  (durable NULL) authorize via durable VM authority, preserve historical
  request-node acceptance, dispatch to the effective VM placement node
  (`dispatch_node_id` NULL falls back to `vm_desired_state.target_node_id`,
  then `live_vms.node_id`) on the historical direct-CH path, and are not in the
  Core observation family.
  The control plane journals the durable VM node and
  caller-observed generation, stores the bare source dispatch payload in
  `operations.correlation_id`, uses the generation-derived idempotency key
  `RestoreSnapshot:<node>:<vm>:<generation>:source=<source>` and natural
  observation `(vm, source, expected_generation)` (ambiguity conflicts), and validates replay type/resource/source/expected generation/
  desired generation/dispatch node before probes or power gates. A terminal
  `Succeeded` replay returns the original operation without probes/writes;
  `Failed/NODE_REMOVED` is refused; retryable statuses reuse the journaled
  operation/key; other terminal statuses conflict. A lost Core restore
  response reconciles through `GetOperationStatus` without redispatch, and an
  empty ack is polled. A restart-interrupted Core restore uses the ordinary
  `InspectRequired` policy; runtime `restore-marker.json` phases make a retry
  or start recovery explicit (see the row 4 section above). Pre-send
  refusals and store-read errors stay in the bounded retry arm; Core restore
  rows are excluded from the legacy copy lane.
- **Non-terminal** (`accepted`/`running`), **not found**, **identity
  mismatch**, **observation unsupported**, an **old agent** that predates the
  RPC (gRPC `UNIMPLEMENTED`), or any timeout/transport failure: the row keeps
  the existing fail-closed poll, `retry_count` unchanged, marker retained. A
  failed or unavailable read is never treated as terminal.
- **`inspect_required`**: surfaced in the operation's public-safe
  `error_message` ("operator inspection required") and the
  `orchestrator_core_operation_inspect_required_total` counter. It is **not**
  terminalised and the snapshot intent is retained; resolve it with the
  `ResolveInspectRequiredOperation` flow above.

The status read never supplies the Core operation id: the agent re-derives it
from the same node/kind/subject/generation identity the dispatch used, and an
identity disagreement (including the journal generation) is reported instead of
a state, so a stale row cannot terminalise a newer operation. There is no
control-plane timeout: an unreachable or removed node cannot terminalise an
operation, and the row stays visible for operator repair.

A spec-level attach refusal is not a lost-ack candidate: the agent returns it
as an in-band terminal `Failed`/`INVALID_ARGUMENT` ack on the dispatch, so the
ordinary terminal-ack path writes the row immediately (see
[Agent In-Band Stord Failures and Attach Refusals](#agent-in-band-stord-failures-and-attach-refusals-981-1004)).

---

### Superseded Lifecycle Operation (`stale generation`)

A lifecycle dispatch that was already in flight when a newer mutation was
accepted is refused by the agent's Core journal before it can write any
desired state or journal an operation (#801). The control plane sees a
`failed_precondition` whose message contains `stale generation for vm ...:
offered N is below journaled M`.

This is expected, fail-closed behaviour, not an outage: the newer accepted
mutation is the intent that wins, and the superseded operation is marked
`Stale` by the orchestrator — on the refused dispatch itself when a newer
accepted intent for the same VM is on record, otherwise on the next tick.
No operator action is required — confirm the VM shows the newer desired state
and, if an automation retried the old intent, let the newer one stand.

The agent tags this refusal in gRPC status metadata
(`chv-refusal-reason: stale-generation`), so the control plane classifies it
without matching the message text. When **no** newer intent is on record here,
the row is still terminal — `Stale` with error code `STALE_GENERATION` and the
agent's cause in `error_message` — instead of being retried until its budget
runs out. That shape is the fail-closed restore case below: the intent can
never apply, and retrying it would only hide the condition. Every other
`failed_precondition` (for example "create is still in flight") is *not*
tagged and keeps the ordinary retry/backoff path.

If **every** new mutation for a VM is refused this way (not just one in-flight
dispatch), the control plane's generations have regressed below the agent's
journaled high-water mark — typically a control-plane database restore that
predates the agent's last accepted operations. Reconcile the control plane
and the node journal per the disaster-recovery runbook instead of forcing
the mutations through. The operations journal shows these rows as
`Stale`/`STALE_GENERATION`; their `error_message` carries the agent's
`offered N is below journaled M` text.

---

## Maintenance Windows

Maintenance windows are operator coordination records for one live host
(node-scoped only). Creating, activating, ending, or cancelling a window never
enters maintenance, pauses scheduling, drains, stops, or moves instances.
Cluster-scoped windows are not supported: they remain blocked on an
authoritative cluster-membership contract.

### Graceful Node Drain

Draining a node depends on node authority mode. Legacy drain requests
migrations through the agent reconcile loop (stop-the-world until #394 is
proven; live migration is rejected at the user-facing API, UI, and chvctl).
On core-managed nodes an explicit `DrainNode` request creates/reuses a bounded
control-plane re-home plan. By default (`allow_workload_stop=false`), only
preflight-clean eligible VMs migrate via the Core shared-migration path;
preflight-refused or Blocked entries stay running and the drain is refused with
`DRAIN_BLOCKED`. With explicit `allow_workload_stop=true`, preflight-clean
migratable VMs still follow the re-home migration path while preflight-refused
or Blocked entries are explicitly stopped (journalled `StopVm`); failed,
rolled-back, or cancelled migration outcomes are neither migrated nor silently
stopped. A `Completed` plan leaves the node `Draining` rather than
automatically entering maintenance. No health failure,
scheduling pause, window activation, or unreachable node auto-starts a plan;
no HA/auto-failover or automatic evacuation is claimed. The WebUI maintenance
page reads persisted re-home status per host
(`GET /v1/nodes/{node_id}/rehome`) and exposes no plan cancel/resume/retry
controls.

> **Qualification status:** The drain machinery is code-supported but
> unqualified; no multi-host evidence exists.

**Via CLI:**
```bash
chvctl node drain <NODE_ID>
```

**Via API:**
```bash
curl -X POST http://127.0.0.1:8080/v1/nodes/mutate \
  -H "Content-Type: application/json" \
  -d '{"node_id": "<NODE_ID>", "action": "drain"}'
```

**What happens:**
1. Node transitions to `Draining` — scheduling is paused immediately
2. **Core-managed mode:** the agent is observe-only and issues **no**
   migration requests. An explicit operator `DrainNode` drives a bounded
   re-home plan. By default (`allow_workload_stop=false`), preflight-refused or
   Blocked entries remain running and the drain is refused. With
   `allow_workload_stop=true`, preflight-clean migratable VMs still follow the
   re-home migration path while only preflight-refused or Blocked entries are
   explicitly stopped; failed, rolled-back, or cancelled migration outcomes are
   neither migrated nor silently stopped. Post-send ambiguity becomes
   `NeedsAttention`, and the node stays `Draining` after `Completed` until an
   operator explicitly enters maintenance.
   `EnterMaintenance` is refused while persisted re-home/drain status blocks
   entry (unresolved plan, in-flight or needs-attention entries, or
   non-terminal migrations); `force=true` requires a non-empty reason and never
   hides, cancels, or resolves a plan. See
   [`legacy-authority-retirement.md`](specs/ops/legacy-authority-retirement.md)
   (qualification/operator-enablement pending).
3. **Legacy mode:** the agent reconcile loop migrates VMs to other
   `TenantReady` nodes (stop-the-world until #394 is proven).
4. When all eligible VMs are evacuated, enter maintenance explicitly
5. Perform maintenance (kernel update, hardware swap, etc.)
6. Restart agent: `sudo systemctl start chv-agent`
7. Mark node ready: set desired state to `TenantReady` via API or Web UI

**Monitor drain progress:**
```bash
# Check remaining VMs
sqlite3 "file:/var/lib/chv/controlplane.db?mode=ro" \
  "SELECT count(*) FROM vms v JOIN vm_observed_state o ON v.vm_id = o.vm_id \
   WHERE v.node_id = '<NODE_ID>' AND o.runtime_status NOT IN ('Stopped', 'Deleted');"

# Watch via metrics
watch -n5 'curl -s http://127.0.0.1:9901/metrics | grep chv_node_vm_count'
```

### Rolling Upgrade

> **Status:** No automated rolling-upgrade surface exists. The control-plane
> upgrade stack (`UpgradeOrchestrator`, `SystemdNodeUpgrader`) was deleted as
> dead code in PR #213, and the `chvctl upgrade` subcommands — which targeted
> `/v1/upgrades` BFF routes that were never registered — were removed in #427.
> Use the manual procedure below ("Upgrade Procedure (Manual)") together with
> `chvctl node drain` to upgrade nodes one at a time.

### Compatibility Matrix

The compatibility matrix defines allowed version ranges per component. Located at `/etc/chv/compat-matrix.toml`:

```toml
[compatibility]
[[compatibility.entry]]
component = "agent"
min_version = "0.1.0"
max_version = "1.0.0"

[[compatibility.entry]]
component = "stord"
min_version = "0.2.0"
max_version = "1.0.0"
```

**Check compatibility via API:**
```bash
chvctl health cluster
```

The control plane validates the matrix at upgrade time. If the target version falls outside the allowed range, the upgrade is rejected before any drain begins.

### Upgrade Procedure (Manual)

Use [Upgrade CHV](install/upgrade.md#package-upgrade-deb-and-rpm) for the
package procedure, including backups, configuration merges, and the
role-specific stop/install/restart steps (§2–§5).

The role rule:

- **Control-plane + node (including single-host):** stop, install, and restart
  `chv-controlplane`, `chv-node`, and `chvctl`; then run the `/health` check.
- **Control-plane-only:** handle `chv-controlplane` and `chvctl` only; restart
  only the control plane and run the same `/health` check.
- **Agent-only:** handle `chv-node` and `chvctl` and the node daemons only;
  first stop and disable any leftover `chv-controlplane` from an earlier
  all-host install.

Then drain and upgrade nodes one at a time with `chvctl node drain`.

---

## Multi-Node Operations

> **Qualification status:** The procedures in this section are
> code-supported but unqualified. The qualified topology is single-host,
> capped at KVM-VERIFIED.

### Migration Monitoring

Key Prometheus metrics to watch during migration (stop-the-world until #394
is proven; the finalize wait is bounded at 30 s by default and a timeout is
counted under `chv_stord_migration_errors_total{reason="finalize_ack_timeout"}`):

| Metric | Type | What it tells you |
|--------|------|-------------------|
| `chv_migration_phase` | Gauge | Current phase (0=Pending, 1=PreCopyDisk, 2=ConvergingDisk, 3=MemoryMigration, 4=Paused, 5=Completed, 6=Failed, 7=RolledBack) |
| `chv_migration_bytes_transferred` | Counter | Total bytes copied so far |
| `chv_migration_duration_seconds` | Histogram | End-to-end migration time by outcome |
| `chv_migration_dirty_blocks` | Gauge | Remaining dirty blocks during convergence |
| `chv_migration_restart_reconciled_total` | Counter | Rows reconciled at startup, labelled by `recovered_phase`; nonzero means a restart interrupted migrations |
| `chv_migration_progress_dropped_total` | Counter | Late progress reports dropped after a terminal transition, labelled by `stored_phase` and `reported_phase`; `reported_phase="Completed"` after recovery is especially important |
| `migration_reaper_resume_skipped_total` | Counter | Source-VM resume attempts skipped, labelled by `reason` (`agent_cancel_pending`, `agent_cancel_settling`, `agent_cancel_refused`, `sender_active`, `source_node_not_reporting`, `interrupted_ambiguous`, `resume_blocked`) |
| `chv_migration_agent_cancel_total` | Counter | Detached agent migration tasks signalled, labelled by `outcome` (`cancelled`, `not_tracked`); `not_tracked` is success (agent restarted / task already finished) |
| `chv_migration_agent_cancel_failures_total` | Counter | Agent cancel attempts that did not confirm, labelled by `reason` (`resolve_error`, `unreachable`, `connect_timeout`, `timeout`, `rpc_error`, `permanent`); `permanent` parks the row in `agent_cancel_last_error` |
| `chv_migration_destination_resume_failures_total` | Counter | Destination VM resumes that failed after an agent-reported `Completed`; placement still moved, so the VM may be paused on the destination and `migrations.error_message` explains why |

**Expected phase durations** (100GB disk, 16GB RAM):

| Phase | Typical | Alarm threshold |
|-------|---------|-----------------|
| PreCopyDisk | 10-60 min | >90 min |
| ConvergingDisk | 1-10 min per round | >30 min total |
| MemoryMigration | 30s-5 min | >10 min |
| Paused (final sync) | <5s | >30s |

**When to intervene:**

- `dirty_blocks` not converging after 5 rounds: check I/O write rate on source VM
- Phase stuck in MemoryMigration >10 min: possible network partition between nodes
- Migration rolled back repeatedly: check source/destination connectivity and disk I/O saturation

```bash
# Check active migrations
sqlite3 "file:/var/lib/chv/controlplane.db?mode=ro" \
  "SELECT migration_id, vm_id, phase, bytes_transferred, dirty_blocks_remaining \
   FROM migrations WHERE completed_at IS NULL;"

# Watch migration progress
watch -n5 'curl -s http://127.0.0.1:9901/metrics | grep chv_migration'
```

### VXLAN Overlay Troubleshooting

> **Status:** The VXLAN/WireGuard fabric fails closed in the qualified
> configuration. The qualified network topology is a single-host local
> bridge with taps.

| Symptom | Diagnostic | Resolution |
|---------|-----------|------------|
| Stale FDB entries | `bridge fdb show dev vxlan<VNI>` | Trigger reconcile: restart chv-agent on affected node |
| VXLAN interface down | `ip link show \| grep vxlan` | Check `chv-nwd` logs; verify VTEP registration in DB |
| VNI exhaustion | `sqlite3 "file:/var/lib/chv/controlplane.db?mode=ro" "SELECT count(*) FROM vni_allocations WHERE released_at IS NULL;"` | Release unused VNIs or expand VNI range |
| Cross-node VM unreachable | `tcpdump -i <vtep_interface> udp port 4789` | Verify UDP/4789 not blocked by firewall between nodes |
| MTU issues / fragmentation | `ping -M do -s 1400 <remote_vm_ip>` | Check `[overlay] inner_mtu` in nwd.toml; ensure outer MTU >= inner + 50 |

```bash
# Verify VTEP registry
sqlite3 "file:/var/lib/chv/controlplane.db?mode=ro" \
  "SELECT node_id, vtep_ip, vtep_port FROM vtep_entries;"

# Check VNI allocation for a network
sqlite3 "file:/var/lib/chv/controlplane.db?mode=ro" \
  "SELECT network_id, vni, allocated_at FROM vni_allocations WHERE network_id = '<ID>';"

# Force overlay reconciliation on a node
systemctl restart chv-nwd
```

### eBPF Policy Troubleshooting

| Symptom | Diagnostic | Resolution |
|---------|-----------|------------|
| Program load failure | `journalctl -u chv-nwd \| grep "eBPF"` | Verify `/usr/lib/chv/ebpf/policy_tc.o` exists; check kernel version >= 5.10 |
| Rules not applied | `tc filter show dev <tap> egress` | Check that clsact qdisc is attached; verify rule_map entries |
| Stats all zeros | `journalctl -u chv-nwd \| grep "stats_map"` | eBPF programs may be in stub mode (libbpf-rs not available) |
| VM traffic blocked unexpectedly | Check `chv_ebpf_packets_total{action="denied"}` metric | Review security rules via API; check default_action in `[ebpf]` config |
| Rate limiting too aggressive | Check `chv_ebpf_bytes_total` vs configured rate | Adjust rate_bps in the VM's rate limit policy |

```bash
# Check if eBPF programs are loaded on a tap interface
tc filter show dev tap-<vm_short_id> egress

# View eBPF stats (via metrics endpoint)
curl -s http://127.0.0.1:9901/metrics | grep chv_ebpf

# Verify eBPF object files exist
ls -la /usr/lib/chv/ebpf/policy_tc.o
```

### Backup & Recovery for Multi-Node State

The SQLite backup (see above) automatically includes all multi-node state:

- **VTEP registry**: `vtep_entries` table (node-to-VTEP-IP mapping)
- **VNI allocations**: `vni_allocations` table (network-to-VNI mapping with cooldown)
- **Migration records**: `migrations` table (active and completed migrations)
- **FDB state**: Reconstructed at recovery time from VTEP registry + VM placement

**Recovery procedure for overlay state:**

1. Restore SQLite backup (standard procedure above)
2. Restart control plane: `sudo systemctl restart chv-controlplane`
3. Restart agents on all nodes: `sudo systemctl restart chv-agent`
4. Agents will re-register VTEPs and control plane will reconcile overlay state
5. Verify: `curl -s http://127.0.0.1:8080/v1/nodes | jq '.[].vtep_ip'`

**If overlay state is corrupt but VMs are running:**

```bash
# VMs continue running with stale FDB — connectivity may be intermittent
# Force full overlay rebuild (stop the control plane first — see
# Live Database Access):
sudo systemctl stop chv-controlplane
sqlite3 /var/lib/chv/controlplane.db "DELETE FROM vtep_entries;"
sudo systemctl start chv-controlplane
# Then restart all agents to re-register
```

---

## Security Hardening

- **Default TLS edge (D7):** both install paths serve basic Web UI/API/login
  over TLS by default — `install.sh` via nginx on `:443` with a `:80` 301
  redirect, and the binary-served `[webui]`/quick-install path via `[http_tls]`
  on `0.0.0.0:443`. Direct binary `[http_tls]` supports basic WebUI/API only;
  browser and `chvctl` serial console and boot-log access require the
  installed proxy-only nginx TLS edge (#1345), and the edge does not enable or
  qualify the managed relay, which remains default-off and unqualified.
  Plaintext requires the explicit
  `INSTALL_CHV_PLAINTEXT_HTTP=1` opt-out on a fresh install (logged warning;
  removes `/etc/chv/webui.env`). Remote serial console and boot-log use the
  existing control-plane → agent mTLS gRPC transport (`[agent.grpc]`, default
  `:9443`) on multi-host and the existing Unix socket on single-host, bridged
  by the BFF behind the TLS edge; there is **no new node port**. Keep firewall
  exposure restricted to `80/443` plus the existing management mTLS port
  (`:9443`, restricted to the control-plane/management network); never expose
  `8080`, `8443`, `8444`, or the metrics ports beyond loopback/management
  networks. `console_bind = "127.0.0.1:8444"` remains the loopback default for
  all-in-one and node roles and must not be exposed; direct `:8444` access is
  legacy/opt-in and requires explicit operator action.
- **Edge certificate handling:** `/etc/chv/certs/edge.crt` is `0644 root:root`,
  `/etc/chv/certs/edge.key` is `0600 root:root` (nginx) or `0640 root:chv`
  (binary listener), and the private key is never logged. Operator-supplied
  `INSTALL_CHV_TLS_CERT`/`INSTALL_CHV_TLS_KEY` pairs are validated (readable
  regular files, parseable unexpired PEM, matching cert/key, key not
  world-readable) before being copied to the managed paths. Rotate by replacing
  the pair and reloading/restarting nginx or `chv-controlplane`; verify the
  chain/SAN with `openssl verify -CAfile /etc/chv/certs/ca.crt
  /etc/chv/certs/edge.crt` (use `/etc/chv/pki/cp-server-ca.crt` on a
  multi-host control-plane role host) and `nginx -t`.
- **HSTS and secure cookies:** the TLS edge emits
  `Strict-Transport-Security "max-age=31536000"` when TLS is active, and the
  binary router emits `strict-transport-security` only when `[http_tls]` is
  configured. `/etc/chv/webui.env` carries `CHV_COOKIE_SECURE=1` so login,
  logout, and session/hint cookies get `Secure` (plus existing
  `HttpOnly`/`SameSite=Strict`); the legacy control-plane and BFF logout
  endpoints share the same cookie-attribute semantics.
- **Verify TLS without `-k`:** use `--cacert /etc/chv/certs/ca.crt` (or
  `/etc/chv/pki/cp-server-ca.crt` on a multi-host control-plane role host, or
  trust an operator/public CA) for both loopback and remote checks.
- Replace self-signed CA with organization PKI
- Rotate bootstrap tokens after each use
- Restrict `/etc/chv/certs/` to `root:chv` with `640` permissions (edge key
   `0600 root:root` for nginx, certificate `0644 root:root`)
- Run `chv-stord` under a dedicated service account with device/path allowlists
- Enable firewall rules limiting gRPC port 8443 to known hypervisor IPs
- Set `CHV_COOKIE_SECURE=1` when the BFF is reachable only over TLS (adds
  `Secure` to the session and hint cookies); the installers manage this in
  `/etc/chv/webui.env` automatically under the TLS default

### Browser sessions, revocation, and console tickets (#660)

**The browser credential is an HttpOnly cookie.** `POST /v1/auth/login`
returns no JWT in its response body. It sets:

| Cookie | Scope | Purpose |
|--------|-------|---------|
| `chv_session` | `HttpOnly`, `SameSite=Strict`, `Path=/`, `Max-Age=86400` | The session JWT. Script cannot read it. |
| `chv_role` | script-readable, non-credential | Role hint used only to hide UI controls; the server never authorizes from it. |
| `chv_logged_in=1` | script-readable, non-credential | Authenticated-session hint for the SPA login redirect. |

The UI no longer writes tokens to `localStorage` or `sessionStorage`. Non-browser
clients that need a bearer token (for example `chvctl`) must use the separate
API-only endpoint `POST /api/v1/auth/login`.

**Server-side revocation.** Migration `0066_user_token_version.sql` adds
`users.token_version INTEGER NOT NULL DEFAULT 0`. Every newly issued session
JWT carries a `token_version` claim; the auth extractor compares it with the
database on **every authenticated request**, so revocation is immediate.
`POST /v1/auth/logout`, a successful password change, and an admin
password reset or role change (including demotion) increment the counter, so
every token issued earlier — including a copied one — fails immediately with:

- `401 SESSION_REVOKED` — the token's version is stale, or the user row is gone.
- `503 AUTH_UNAVAILABLE` — the lookup itself failed (database outage).

The per-request read is deliberate fail-closed behavior: if the database is
unavailable, a cookie that looks valid still yields `503 AUTH_UNAVAILABLE`
rather than being trusted without a revocation check.

Pre-#660 tokens carry no `token_version` claim (and no `aud`). During the
rollout they are still accepted for users that exist — the extractor does a
cheap existence/version lookup and rejects a legacy token whose `sub` has no
user row. They cannot be revoked server-side, so they remain a bounded
24-hour `exp` gap. To close it immediately:

1. Ask users to log out and back in, or rotate the JWT secret (invalidates
   all tokens); or
2. Set `CHV_REQUIRE_TOKEN_VERSION=1` on the BFF/control plane. This rejects
   **every** token without a `token_version` claim outright (401
   `SESSION_REVOKED`). Default is off during rollout; enable it after the
   upgrade window or after a suspected compromise.

Rolling the migration back is safe — older binaries ignore the extra column —
but it disables revocation until the column and the #660 binary are restored.

**API-token scopes fail closed.** `api_tokens.scope` is `NOT NULL` and
accepts exactly `full` (user's role) and `readonly` (viewer). Any other
value — empty, mixed case, or an unknown future scope — is rejected with
`403 INVALID_TOKEN_SCOPE`; it never falls back to the user's role. (A NULL
is impossible through the schema; a hand-edited NULL row fails token
deserialization as `401` before the scope check.) Audit existing rows
before upgrading:

```sql
SELECT scope, COUNT(*) FROM api_tokens GROUP BY scope;
```

Fix or recreate any row whose scope is not `full` or `readonly`.

**Console tickets are audience-bound, node-scoped, and out-of-URL.** User
session authentication plus `require_vm_owner` authorize console issuance;
the browser receives a short-lived, single-use, node-scoped console ticket
carried only in the `Sec-WebSocket-Protocol` handshake header, never in the
URL/query string. Console tickets carry `aud: "chv:console"` (or
`aud: "chv:console-log"` for boot-log), a short TTL with a small clock-skew
leeway and `nbf` validation, a unique single-use `jti`, and a node binding;
session JWTs carry `aud: "chv:session"`. Each side enforces its own audience,
so a session JWT or API token cannot open a console and a console ticket
cannot be replayed against the session API. The BFF resolves/validates the
owning `node_id` from `live_vms` and refuses a path node mismatch with a typed
error; the UI calls `new WebSocket(url, [ticket])`; nginx forwards the
subprotocol header by default. The agent revalidates the ticket together with
its mTLS/per-node credential identity, rejecting each audience on the other
endpoint. Hardened signing uses a CP-only Ed25519 keypair: the control plane
signs node-bound claims (`node_id`, `aud`, `jti`, `vm_id`) and agents hold only
the public verification key (no per-node signing keys, no shared cross-host
secret). Legacy HS256 compatibility exists only for single-host/loopback when
no hardened keys are configured and is rejected by hardened agents and the
managed relay. Boot-log reads through `POST /v1/vms/console` are
owner-authorized and bounded and read the owning node's `console.log` tail
through the agent, not a control-plane-local filesystem read.
`console_bind = "127.0.0.1:8444"` remains loopback-default and must not be
exposed; legacy `agent_ws_address`, `?proxied=false`, and
`/etc/nginx/conf.d/chv-console-backends.conf` direct-agent mappings require the
explicit default-off top-level `console_legacy_direct_enabled = true` opt-in
(not under `[secrets]`), are preserved only for explicit compatibility, and
are not required or configured by default. Multi-host console/boot-log via the managed bridge is
`[CODE-SUPPORTED, UNQUALIFIED]` until live qualification evidence exists;
only the existing management mTLS `:9443` may be reachable from the control
plane to nodes, restricted to the control-plane/management network; never
open `8444` remotely for this feature.

### Console and boot-log ticket signing keys (#1348)

The default installation (`scripts/install.sh`, `scripts/quick-install.sh`,
and packages) does **not** generate or configure console/boot-log signing
keys. Console issuance and boot-log reads therefore fail closed with typed
`503 CONSOLE_ROUTE_UNAVAILABLE` until an operator manually provisions a
CP-only Ed25519 signing keypair and distributes the public verification key to
every agent. There is no automatic key generation and no `:8444` fallback.

**Key generation and placement.** Run on a trusted control-plane host with
OpenSSL 1.1.1+ (PKCS#8 private key, SPKI public key):

```bash
sudo sh -c 'umask 077; openssl genpkey -algorithm Ed25519 \
  -out /etc/chv/console-ticket-signing.pem'
sudo chown root:chv /etc/chv/console-ticket-signing.pem
sudo chmod 0640 /etc/chv/console-ticket-signing.pem
sudo openssl pkey -in /etc/chv/console-ticket-signing.pem -pubout \
  -out /etc/chv/console-ticket-verify.pem
sudo chown root:chv /etc/chv/console-ticket-verify.pem
sudo chmod 0644 /etc/chv/console-ticket-verify.pem
```

- `/etc/chv/console-ticket-signing.pem` contains `BEGIN PRIVATE KEY`. Keep it
  only on the control plane, owned `root:chv`, mode `0640` (or `0600` if
  owned by `chv:chv`). It is read by `chv-controlplane` running as `chv`;
  never make it world-readable, put it in agent config, argv, environment, or
  logs, or copy it to a node.
- `/etc/chv/console-ticket-verify.pem` contains `BEGIN PUBLIC KEY`. Copy it
  to every agent at the path configured below, owned `root:chv`, mode `0644`
  (or `0640`). It is not secret and carries no signing capability.
- Verify the pair matches before rollout:
  `openssl pkey -in /etc/chv/console-ticket-signing.pem -pubout | cmp - /etc/chv/console-ticket-verify.pem`.

**Configuration.**

Control plane `/etc/chv/controlplane.toml`:

```toml
# Top-level key (NOT under [secrets]): leave false unless explicitly opting
# into legacy direct browser->agent mode.
# console_legacy_direct_enabled = false

[secrets]
console_ticket_signing_key_path = "/etc/chv/console-ticket-signing.pem"
```

Each agent `/etc/chv/agent.toml`:

```toml
[secrets]
console_ticket_verify_key_path = "/etc/chv/console-ticket-verify.pem"
```

The agent's `node_id` must match its enrolled node id: ticket verification
requires the signed `node_id` claim to equal the local configured node id.
Enabling the managed console/boot-log path also requires `[webui] enabled =
true` on the control plane, the existing control-plane → agent transport
(`[agent.grpc]` mTLS `:9443` restricted to the control-plane/management
network, or the existing Unix socket on single-host), and an upgraded agent
that advertises the `console.rpc-v1` capability. Old agents fail closed with
typed `503 CONSOLE_ROUTE_UNAVAILABLE`. Restart `chv-controlplane` and every
`chv-agent` after changing keys or config.

**Startup and verification.** A configured key path is loaded at startup and
fails closed if missing, unreadable, malformed, or the wrong key type (a
public key at the signer path or a private key at the verifier path is
refused). Successful startup logs `hardened console ticket signing configured`
on the control plane and `console ticket verification configured` with
`mode=ed25519` on the agent (`journalctl -u chv-controlplane`,
`journalctl -u chv-agent`). Then exercise `chvctl vm console <vm_id>` and
`chvctl vm boot-log <vm_id>` (or the UI); issuance must return the relative
`/ws/vms/{node_id}/{vm_id}/console` URL, and the audit log must show
`console.issue`/`console.attach`/`console.boot_log_read` success rows.

**Rotation and rollback.** There is one active signing keypair and a
single-key verifier; there is no online overlap or dual-key trust store, and
tickets are rejected when signer and verifier keys disagree.

1. Generate a new keypair on the control-plane host as above (keep the old
   files until cutover completes).
2. Copy the new public key to every agent's configured
   `console_ticket_verify_key_path`.
3. Install the new private key at the control-plane configured
   `console_ticket_signing_key_path`.
4. Restart `chv-controlplane` and every `chv-agent`. Until all sides run the
   same pair, new console/boot-log attempts fail closed with typed
   authentication/`CONSOLE_ROUTE_UNAVAILABLE` errors; plan a brief cutover
   window. Tickets already issued have a 60-second TTL and do not survive the
   rotation.
5. Rollback is restoring the previous private key on the control plane and
   the previous public key on every agent, then restarting both sides. There
   is no mixed-key mode.
6. If the control-plane private key is compromised, rotate the pair
   fleet-wide; nodes never held signing material, so no per-node signing key
   needs revocation. Do not "roll back" to legacy HS256 on a production
   managed deployment: leaving the hardened keys configured keeps the agent
   refusing HS256, and removing keys disables the managed relay.

**Troubleshooting.**

| Symptom | Check / fix |
|---|---|
| Control plane exits at startup with `invalid console ticket signing key` | Verify `console_ticket_signing_key_path` points to the PKCS#8 private PEM (`BEGIN PRIVATE KEY`), is readable by user `chv`, and matches `root:chv 0640`/`0600`. Never point the signer at the public key. |
| Agent exits at startup with `invalid console ticket verification key` | Verify `console_ticket_verify_key_path` points to the SPKI public PEM (`BEGIN PUBLIC KEY`), is readable by user `chv`, and matches the control-plane private key. Never place the private key on a node. |
| Console URL or boot-log returns `503 CONSOLE_ROUTE_UNAVAILABLE` | Confirm hardened signer is configured (not legacy), the owning node advertises `console.rpc-v1` (old agents fail closed), the VM has a live node, and the existing mTLS `:9443`/UDS transport is reachable. Do not expose `:8444`. |
| Console attach returns `401 CONSOLE_TICKET_INVALID` | Keys disagree between control plane and agent (rotation not complete), agent `node_id` does not match the ticket claim, ticket is for the wrong audience/VM/node, or clock skew exceeds 5 seconds. Confirm the key pair with the `openssl pkey ... | cmp` command above and restart both sides. |
| Legacy `?proxied=false`/direct mode returns `503 CONSOLE_ROUTE_UNAVAILABLE` | `console_legacy_direct_enabled` is `false` (default fail-closed), is configured under `[secrets]` instead of as a top-level key, the node has no valid `agent_ws_address`, or managed relay is not configured. Leave legacy mode off unless explicitly required. |

---

## Architecture Designer day-2 operations

The Architecture Designer (see [`docs/specs/architecture-designer/`](specs/architecture-designer/)) persists desired-state topologies, plans, apply runs, drift reports, and fleet inventory snapshots in the controlplane SQLite database. Day-2 ops mirror the rest of CHV: SQLite backups + targeted retention.

### Backup

The Architecture Designer ships six tables (migrations `0046`–`0051`):

| Table | Purpose |
|-------|---------|
| `architecture_topologies` | Saved topology metadata (id, name, owner, latest version pointer) |
| `architecture_versions` | Immutable, append-only history of every saved YAML revision |
| `architecture_plans` | Generated plans pending or completed (apply / destroy modes) |
| `architecture_apply_runs` | Apply / destroy execution records linked to CHV tasks |
| `architecture_drift_reports` | Drift findings per architecture per check |
| `inventory_snapshots` | Fleet observed state captured for plan determinism and drift baselines |

The standard SQLite backup procedure documented earlier (`sqlite3 ... ".backup"`) covers all six tables — they live in `/var/lib/chv/controlplane.db` along with everything else. No separate dump is required.

**Operator-managed cadence (not implemented or scheduled by CHV):**
- Hourly online backup retained 24h.
- Daily backup retained 30d.
- Weekly off-host backup retained 12 months.

**Current single-node recovery posture (manual):**
- Raw SQLite copies alone are not a complete recovery set; also retain the
  matching `/etc/chv/encryption.key` and CA/CP certificates
  (see [Control Plane DR](runbooks/control-plane-dr.md)).
- For an operator-managed hourly cadence, **RPO** is up to 1 hour (last
  backup); **RTO** is approximately 15 minutes for manual single-node restore
  (stop service → restore DB + key + PKI → start).
- A restored database loses any plans / apply runs created after the backup
  window. Topologies and accepted versions are unaffected if backups are taken before user-facing edits.
- **Proposed ADR-051/E14 active-passive replication** (design-only, not
  implemented) adds cluster identity/epoch/instance metadata and signed agent
  trust enforcement as implementation prerequisites, and targets verified
  encrypted snapshots every 15 minutes with 96 local/peer copies, optional S3,
  manual fenced promotion, and the separate management RPO/RTO targets in that
  contract. Do not present these as current capabilities.

### Starter topologies — opt-out and re-seed

On first boot the controlplane seeds six canonical reference topologies into `architecture_topologies` (see [`docs/plans/2026-06-16-starter-topologies-and-auto-seed.md`](plans/2026-06-16-starter-topologies-and-auto-seed.md)). They land as `status = draft`, `owner_user_id = NULL`, named `starter-NN-<slug>`, and the dashboard never auto-applies them — operators clone, not edit, starters to make their own.

The seed is gated by a sentinel row `seed_starters_completed` in `system_settings`. A single atomic `UPSERT … WHERE value = '0'` flips the sentinel to `'1'` and claims the seed; only the process whose UPDATE affects exactly one row owns the run. Subsequent boots see `value = '1'` and skip cleanly.

**Opt out before first boot** (e.g. on a real production deployment where the operator does not want demo content):

```bash
sudo systemctl stop chv-controlplane
sqlite3 /var/lib/chv/controlplane.db \
  "INSERT OR REPLACE INTO system_settings (key, value, updated_at)
   VALUES ('seed_starters_completed', '1', strftime('%Y-%m-%dT%H:%M:%fZ','now'));"
sudo systemctl start chv-controlplane
# verify: dashboard shows zero topologies; controlplane logs note "starter topologies already seeded; skipping"
```

**Re-seed missing starters** (operator deleted some starter rows and wants them back):

```bash
sudo systemctl stop chv-controlplane
sqlite3 /var/lib/chv/controlplane.db \
  "UPDATE system_settings SET value = '0',
       updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')
   WHERE key = 'seed_starters_completed';"
sudo systemctl start chv-controlplane
# the seeder's per-starter AlreadyExists branch means existing rows are left untouched;
# only the missing ones get re-inserted. The sentinel flips back to '1' on success.
```

**Caveats:**
- The sentinel must be exactly `'0'` to trigger re-seed. Trailing whitespace (`'0 '`) does NOT match — by design, to keep typo-resistant operator overrides idempotent.
- A control plane that cannot read or write `system_settings` refuses to start. Sentinel-write failures are fail-closed; per-fixture parse/insert failures are fail-open and logged via `tracing::error!` so a single bad fixture does not block boot.

### Retention

Until the periodic pruner ships (tracked in [`docs/plans/2026-06-16-snapshot-pruner-followup.md`](plans/2026-06-16-snapshot-pruner-followup.md)), retention is best-effort and operator-driven. Recommended policy:

| Table | Retention | Rationale |
|-------|-----------|-----------|
| `architecture_topologies` | Indefinite | Small, user-curated, no churn. |
| `architecture_versions` | Indefinite | Append-only history of intent; per ADR-039 the YAML is the source of truth. Small. |
| `architecture_plans` | 30 days post-terminal status | Per ADR-041; expired/discarded plans are not re-runnable. Active plans never deleted. |
| `architecture_apply_runs` | 90d for `succeeded`, indefinite for `failed`/`partially_failed` | Failed runs are audit material. Successful runs are operational telemetry. |
| `architecture_drift_reports` | 14 days, **but** retain latest report per architecture indefinitely | Most recent report is the user-facing "current drift" view. |
| `inventory_snapshots` | 7 days | High churn; only the recent ones drive plan determinism. |

Operators who need to free space before the pruner ships can run targeted
deletes (stop the control plane first — manual writes to the live database
are unsafe; see [Live Database Access](#live-database-access)):

```bash
sudo systemctl stop chv-controlplane
# Drop drift reports older than 14 days, keeping the latest per architecture
sqlite3 /var/lib/chv/controlplane.db <<'SQL'
DELETE FROM architecture_drift_reports
WHERE id NOT IN (
    SELECT id FROM (
        SELECT id, ROW_NUMBER() OVER (PARTITION BY architecture_id ORDER BY created_at DESC) AS rn
        FROM architecture_drift_reports
    ) WHERE rn = 1
)
AND created_at < datetime('now', '-14 days');
SQL

# Drop inventory snapshots older than 7 days
sqlite3 /var/lib/chv/controlplane.db \
  "DELETE FROM inventory_snapshots WHERE created_at < datetime('now', '-7 days');"

sudo systemctl start chv-controlplane
```

Always take a backup before manual deletes, and stop the control plane
before writing (see [Live Database Access](#live-database-access)).

### Monitoring

Every daemon exposes Prometheus metrics on its dedicated `metrics_bind` listener (loopback by default): control plane `127.0.0.1:9103`, stord `127.0.0.1:9101`, nwd `127.0.0.1:9102`, and the packaged agent `127.0.0.1:9901`. The Architecture Designer metrics are served there through the shared process registry. The legacy `/metrics` route on the control plane's `http_bind` (default `127.0.0.1:8080`) remains admin-gated for compatibility, but it is not the scraper path — the dedicated listener needs no admin credential. See [OBSERVABILITY.md](OBSERVABILITY.md) for the scrape auth model. The label vocabularies below match the actual emitter source (`crates/chv-webui-bff/src/metrics_apply.rs` and `metrics_drift.rs`); writing alerts against label values the emitter does not produce yields silent dead-on-arrival rules.

```
# Apply attempts (counter)
# status ∈ { started, enqueued, failed }
#   - started:  incremented on every POST /v1/architectures/apply entry,
#               before pre-condition guards run
#   - enqueued: apply_plan returned Ok and the run was accepted for execution
#   - failed:   apply_plan returned Err (4xx pre-condition or 5xx store)
# Note: this counter records the BFF-side enqueue lifecycle. Terminal
# orchestrator outcomes (succeeded / partially_failed / cancelled) are
# recorded in the `architecture_apply_runs.status` column today; a future
# emitter on the orchestrator terminal-state writeback can extend this
# counter or introduce `chv_architecture_apply_terminal_total`.
chv_architecture_apply_total{status="started|enqueued|failed"}

# Apply latency (histogram, BFF handler entry → response)
chv_architecture_apply_duration_seconds_bucket{...}

# Drift checks (counter)
# status ∈ { no_drift, drifted, unknown, check_failed, cache_hit }
#   - no_drift:     fresh compute returned an empty findings list
#   - drifted:      fresh compute returned at least one finding
#   - unknown:      reserved for the wire enum's DriftStatus::Unknown variant
#   - check_failed: snapshot capture or YAML parse failed; the BFF persisted
#                   a check_failed report and returned 200
#   - cache_hit:    the most recent persisted report was within the 5-minute
#                   TTL and force_refresh was false
chv_architecture_drift_total{status="no_drift|drifted|unknown|check_failed|cache_hit"}
```

Recommended alert templates (Prometheus `for:` durations are starting points; tune per environment):

```yaml
- alert: ArchitectureDriftCheckFailing
  expr: increase(chv_architecture_drift_total{status="check_failed"}[5m]) > 0
  for: 5m
  labels: { severity: page }
  annotations:
    summary: "Architecture drift checker is failing"
    description: "Drift checks have returned check_failed in the last 5 minutes — fleet visibility is degraded."

- alert: ArchitectureApplySlow
  expr: histogram_quantile(0.99, rate(chv_architecture_apply_duration_seconds_bucket[15m])) > 600
  for: 15m
  labels: { severity: ticket }
  annotations:
    summary: "Architecture apply p99 > 10 minutes"
    description: "Apply runs are taking longer than expected; investigate task-system backlog."

- alert: ArchitectureApplyEnqueueFailureRate
  # `failed` here is the BFF enqueue-time failure (pre-condition or store);
  # it does NOT cover orchestrator-side terminal failures because those are
  # not surfaced as a Prometheus counter today (see Monitoring note above).
  expr: |
    sum(rate(chv_architecture_apply_total{status="failed"}[15m]))
      / clamp_min(sum(rate(chv_architecture_apply_total{status=~"started|failed"}[15m])), 1e-9) > 0.2
  for: 30m
  labels: { severity: ticket }
  annotations:
    summary: "Architecture apply enqueue failure rate > 20% over 15m"
    description: >
      More than 20% of POST /v1/architectures/apply requests are failing the
      pre-condition or store guard. For terminal orchestrator outcomes
      (succeeded / partially_failed / cancelled), query
      `architecture_apply_runs` directly until a dedicated counter ships.
```

> **Label-vocabulary contract**: the bundled rules in `monitoring/rules/chv.yml` and `recording.yml` reference only labels the emitter actually sets. CI runs `scripts/check-metric-labels.sh` on every push to enforce that contract — see [`docs/specs/adr/009-logging-and-observability.md`](specs/adr/009-logging-and-observability.md). If you extend an emitter to add a new label key, run the gate locally before opening the PR.

### Troubleshooting

**Drift checks return `CheckFailed` repeatedly**

| Diagnostic | Resolution |
|-----------|------------|
| `journalctl -u chv-controlplane \| grep architecture_drift` for the underlying error | Most common cause: a referenced resource (network, datastore) was deleted out-of-band. Re-pin the architecture's baseline by re-running `apply` after editing the topology, or accept the current drift by writing a new version. |
| Inventory snapshot stale (look for `inventory_snapshots.created_at` > 1h old) | Restart the controlplane snapshot loop: `systemctl restart chv-controlplane`. The next drift check uses a fresh snapshot. |

**Apply stuck in `Applying` state**

The apply state machine uses CAS guards (compare-and-set on `status`) to ensure exactly one writer. A stuck `Applying` row usually means the worker process died mid-run.

```bash
# Inspect the run
sqlite3 "file:/var/lib/chv/controlplane.db?mode=ro" \
  "SELECT id, architecture_id, plan_id, status, started_at, updated_at \
   FROM architecture_apply_runs WHERE status = 'applying';"

# Check that no live task is still in flight
sqlite3 "file:/var/lib/chv/controlplane.db?mode=ro" \
  "SELECT operation_id, kind, state FROM operations \
   WHERE meta_json LIKE '%<APPLY_RUN_ID>%';"
```

If the linked task is `Failed` / `Cancelled` and no controlplane process is holding the row (no recent `updated_at`), reset the run to `failed` so a retry is possible (stop the control plane first — see [Live Database Access](#live-database-access)):

```bash
sudo systemctl stop chv-controlplane
sqlite3 /var/lib/chv/controlplane.db <<SQL
UPDATE architecture_apply_runs
SET status = 'failed',
    error_summary = 'manual recovery: stuck applying',
    updated_at = strftime('%Y-%m-%dT%H:%M:%SZ','now')
WHERE id = '<APPLY_RUN_ID>' AND status = 'applying';
SQL
sudo systemctl start chv-controlplane
```

The CAS guard makes this safe: if a live worker still owns the row, the `WHERE status = 'applying'` clause races the update without corrupting state. Always restart the controlplane first if there is any doubt.

**Plan returns `PLAN_EXPIRED` on retry within 15 minutes**

Plans expire 15 minutes after generation (per ADR-041). If a fresh plan is rejected as expired, suspect clock skew between the BFF process and the controlplane.

| Diagnostic | Resolution |
|-----------|------------|
| `date -u` on each host running CHV components | Sync clocks: `sudo chronyc -a makestep` or `sudo systemctl restart systemd-timesyncd`. |
| Inspect the plan row: `SELECT created_at, expires_at FROM architecture_plans WHERE id = '<PLAN_ID>';` | If `expires_at - created_at` is not 15 minutes, the issuing process has wrong wall-clock; restart that process after the clock fix. |
| Container deployments with shared host clock | Verify NTP is enabled on the host; containers inherit host time, so a host-level fix propagates. |

If clocks are correct and the plan still expires immediately, file a bug — the controlplane and BFF should always agree on plan expiry.
