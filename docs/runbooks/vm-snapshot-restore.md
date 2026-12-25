# Runbook: VM Snapshot Restore

**Severity:** SEV-2 (data unavailability) / SEV-3 (planned rollback)  
**Automation Level:** API/CLI automated on legacy; on Core-managed nodes the
Web UI supplies `expected_generation` from the VM's observed read-only
`desired_generation` and fails closed if it is missing, zero, or invalid. A
direct API caller can read `desired_generation` from `/v1/vms`,
`/v1/vms/get`, or `chvctl vm get` before calling restore; the CLI command is
`chvctl vm snapshot restore <SNAPSHOT_ID> --expected-generation <N>`. The CLI
does not auto-derive the generation from the snapshot id, so the operator must
read it first. See
[Authority Modes and Qualification](#authority-modes-and-qualification).
**Estimated Time:** 2–5 minutes  
**Prerequisites:**
- Target VM exists and is registered in CHV, and the caller is authorized as
  the VM owner (or admin)
- At least one snapshot exists for the VM (the BFF derives the VM from the
  stored snapshot row)
- Target VM must be **stopped** before restore (enforced by the API: Core
  requires desired power `Stopped`/`Created` and observed runtime absent or
  `Stopped`/`Created`/`Shutdown`; the BFF also rejects `health_status =
  "Unknown"` and `Running`/`Starting`/`Resuming`)
- On **Core-managed** nodes, callers must supply a positive
  `expected_generation` matching the VM's current desired generation. Read the
  current value from `/v1/vms/get` (`summary.desired_generation`), `/v1/vms`
  (`items[].desired_generation`), or `chvctl vm get` (structured output); the
  Web UI does this automatically and fails closed when the value is missing,
  zero, or invalid. A missing desired-state row is reported as `0`; do not
  guess or derive the value from stale operation rows

---

## Authority Modes and Qualification

On post-rc.23 `main` (not in `v0.4.0-rc.22` or `v0.4.0-rc.23`), VM snapshot
restore behavior depends on the node's durable `authority_mode` for the VM's
placement:

- **`legacy`:** the unchanged historical direct Cloud Hypervisor restore path.
  Authorization uses the durable VM authority; request-node acceptance is
  preserved at admission, and dispatch targets the VM's effective durable
  placement node (`operations.dispatch_node_id` NULL falls back to
  `vm_desired_state.target_node_id`, then `live_vms.node_id`).
  `expected_generation` is ignored and
  journaled as `NULL`. This path preserves its prior behavior.
- **`core-managed`:** a narrow **Row 4** Core-journaled `RestoreSnapshot` path
  for a stopped VM only. It requires a positive `expected_generation` fitting
  `1..=i64::MAX` and matching the VM's current desired generation, a strict
  safe VM id, and a structurally valid snapshot path. The runtime confines the
  snapshot under `{runtime_dir}/vms/{vm_id}/snapshots` through pinned
  no-follow fds, requires strict bounded JSON `config.json`/`state.json` and
  bounded regular `memory-ranges` with no symlink ancestors/leaf, and
  cross-checks the snapshot config against the persisted `vm-config.json`
  through a strict Cloud Hypervisor v53 allowlisted normalizer (defaults,
  ranges, device IDs, disk/payload/device sections, authorized paths, and
  symlink-free path components) before any marker write or VMM effect.
- **Missing/NULL/`core-native`/unknown authority:** the control plane fails
  closed before journaling or side effects.

**Qualification caveat:** Row 4 is **Open — narrow stopped-VM artifact
qualification**. Artifact validation is structural/config cross-check only; no
snapshot-integrity, guest-memory, device, or firmware compatibility
qualification is claimed, and no KVM/lab/release qualification is claimed.
Running-VM restore, changed/unmatched attached-disk or device configurations,
and broader snapshot-restore cases are explicitly unsupported/unqualified:
running VMs and config mismatches fail closed, and the remaining cases are not
claimed until implemented and qualified. A Core-managed fresh restore must
leave the restored VM exactly `Paused`; `Created` or any other state is refused
and torn down. The controlled resume/start path is required before the guest
runs. Do not assume a restored guest boots successfully until you verify it.

---

## 1. Verify VM State

The restore API rejects requests for VMs in `Running`, `Starting`, or
`Resuming` states, and for `health_status = "Unknown"`. Core-managed accept
also requires the desired power state to be `Stopped` or `Created` and the
observed runtime status to be absent/NULL or `Stopped`/`Created`/`Shutdown`.

### Via chvctl

```bash
chvctl vm get <VM_ID>
```

Look for `status: Stopped` and read `desired_generation` from the same
output for a Core-managed restore. If the VM is running, stop it first:

```bash
chvctl vm stop <VM_ID>
```

Stopping (or deleting) the VM also clears any stale restore marker on the
node.

### Via API

```bash
curl -s -X POST https://controlplane.example.com/v1/vms/get \
  -H "Authorization: Bearer $TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"vm_id": "<VM_ID>"}' \
  | jq '.summary | {power_state, desired_power_state, observed_power_state, power_state_source, health}'
```

---

## 2. List Available Snapshots

### Via chvctl

```bash
chvctl vm snapshot list <VM_ID>
```

JSON/YAML output carries each snapshot's `snapshot_id`, `name`, `description`,
`status`, `size_bytes`, `includes_memory`, `created_at`, and `snapshot_path`. Before a
Core-managed restore, read the VM's current `desired_generation` with
`chvctl vm get <VM_ID>` (JSON/YAML) or `/v1/vms/get`.

### Via API

```bash
curl -s -X POST https://controlplane.example.com/v1/vms/snapshots \
  -H "Authorization: Bearer $TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"vm_id": "<VM_ID>"}' \
  | jq '.items[] | {snapshot_id, created_at, name}'
```

Note the `snapshot_id` you want to restore. Before a Core-managed restore,
read the VM's current `desired_generation` from `/v1/vms/get`
(`summary.desired_generation`), `/v1/vms` (`items[].desired_generation`), or
`chvctl vm get` (JSON/YAML output). A missing desired-state row is reported as
`0`; a Core-managed restore needs a positive matching value. Do not guess or
derive the generation from stale operation rows. The Web UI reads the same
detail field and fails closed when it is missing, zero, or invalid.

---

## 3. Execute Restore

### Via chvctl

```bash
# Legacy node (expected_generation optional/ignored)
chvctl vm snapshot restore <SNAPSHOT_ID>

# Core-managed node: supply the positive VM desired generation
chvctl vm snapshot restore <SNAPSHOT_ID> --expected-generation <DESIRED_GENERATION>

# Optionally wait for the accepted restore task (bounded by --timeout, default 900s)
chvctl vm snapshot restore <SNAPSHOT_ID> --expected-generation <DESIRED_GENERATION> --wait
```

`vm snapshot restore` is destructive: on a TTY it prompts `Type the name to
confirm` for the snapshot id; non-interactively pass `--yes`. Without `--wait`
it prints an acceptance line naming the task id (never claiming completion);
`--wait` polls the task and exits non-zero on terminal failure or timeout.
An explicit `--expected-generation 0` is rejected locally. Omitting the flag
sends no `expected_generation`; Core-managed accept then fails closed, so read
the current value with `chvctl vm get <VM_ID>` first. The CLI cannot
auto-fetch it because only the snapshot id is supplied and no snapshot-get
route exists.

### Via API

```bash
curl -X POST https://controlplane.example.com/v1/vms/snapshots/restore \
  -H "Authorization: Bearer $TOKEN" \
  -H "Content-Type: application/json" \
  -d '{
    "snapshot_id": "<SNAPSHOT_ID>",
    "expected_generation": <DESIRED_GENERATION>
  }' | jq
```

- The route is `POST` and reads `snapshot_id` plus optional
  `expected_generation` from the payload. It does **not** read `vm_id`; the
  VM is derived from the stored `vm_snapshots` row.
- On a **Core-managed** node, `expected_generation` is required to be a
  positive integer matching the VM's current desired generation. Absent/null
  is forwarded as no generation and the Core accept fails closed; malformed or
  out-of-range values are `BadRequest`. Read the observed value from
  `/v1/vms/get`, `/v1/vms`, or `chvctl vm get`; do not fabricate it.
- On a **legacy** node the field is optional and ignored by the legacy
  direct-CH path.
- A final artifact symlink is refused for restore.

### Via Web UI

1. Navigate to **Default Cloud → Hosts → Instances → `<VM_NAME>`**
2. Click the **Snapshots** tab
3. Find the target snapshot and click **Restore**
4. Confirm the warning: the current VM state will be replaced

> **Caveat:** the Web UI sends the VM detail's observed `desired_generation`
> as `expected_generation`. If the detail did not report a positive safe
> integer (for example missing or `0`), the UI refuses locally and sends no
> restore request. A stale generation is rejected by the control plane as a
> `409 CONFLICT` and surfaced truthfully without reporting success. Core-managed
> restore remains limited to the narrow stopped-VM structural qualification
> above; the UI path preserves the unchanged legacy path behavior where legacy
> authority is selected.

---

## 4. Monitor Restore Progress

Restore is dispatched as a `RestoreSnapshot` operation. With `chvctl vm
snapshot restore ... --wait` the CLI polls it for you; otherwise monitor via
`chvctl task watch <TASK_ID>` or:

```bash
# List tasks and select this VM's RestoreSnapshot operation
curl -s -X POST https://controlplane.example.com/v1/tasks \
  -H "Authorization: Bearer $TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"page": 1, "page_size": 200, "filters": {}}' \
  | jq '.items[] | select(.operation == "RestoreSnapshot" and .resource_id == "<VM_ID>") | {task_id, status, operation, resource_id, started_unix_ms, finished_unix_ms, error_code, error_message}'

# Or fetch one task by its id
curl -s -X POST https://controlplane.example.com/v1/tasks/get \
  -H "Authorization: Bearer $TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"task_id": "<TASK_ID>"}' | jq '.detail'
```

On a Core-managed node a lost terminal ack is reconciled from the node's Core
journal through `GetOperationStatus` (no redispatch); a restart-interrupted
operation becomes `InspectRequired` under the ordinary policy. Runtime retry
and process recovery use the durable `restore-marker.json` phases
`restore_intent`, `restored_paused`, and `resuming`:

- `restore_intent`: a retry re-validates and re-runs the fresh restore when no
  live VMM exists; a live VMM under `restore_intent` is refused
  (`RESTORE_MARKER_UNEXPECTED_LIVE`).
- `restored_paused`: a live paused VM is accepted idempotently; a live wrong
  state conflicts. A dead/absent VMM re-validates and re-runs the fresh
  restore (returning to `Paused`) on retry. `start_vm` recovery re-validates
  the marker snapshot path/config before resuming a live paused VM, and
  re-validates and re-restores a dead restored VM before resuming.
- `resuming`: a live paused VMM retries resume; live running converges by
  confirming boot, clearing the marker, and ensuring vsock; a dead or
  missing-config VMM is refused (`RESTORE_MARKER_RESUMING_DEAD`) without cold
  booting or `/vm.create`.

The fresh Core restore path validates any existing marker before snapshot
artifact/persisted-config validation (so malformed, mismatched, or `resuming`
markers are not masked) and validates the persisted config before staging,
copies the three artifacts into a private staging directory (mode 0700/0400),
and spawns a fresh VMM with `--no-shutdown --api-socket` and no `/vm.create`.
It proves no live VMM before stale-socket cleanup
(`RESTORE_VMM_ALREADY_RUNNING`), retires a dead tracked console generation,
uses no-follow stderr logs, an atomic no-follow `ch.pid` write (it reads and
validates but never writes `vm-config.json`), and confined socket cleanup that
unlinks only Unix sockets (regular files and symlinks are refused/preserved;
shared create/re-spawn/reboot-vsock/tracked-and-untracked-delete/orphan-cleanup/
hot-remove/migration-adoption paths use the confined helpers for the
pidfile/config/socket operations each performs; compute-update/attach-
persistence config writers and vsock relay socket cleanup remain pre-existing
and are not claimed as confined in this slice), calls
`PUT /api/v1/vm.restore` with `{source_url: "file://<private staged copy>",
resume: false}` (the marker stores the canonical original snapshot path), and
requires the restored VMM to be exactly `Paused`. A controlled resume
(writing `Resuming` before `vm.resume`) waits up to 5 s for `Running`,
confirms boot, clears the marker, and ensures vsock. `Resuming` start recovery
converges a live `Running`/`Paused` VMM only after revalidating the marker
snapshot path/config. Failure or cancellation tears down the child (reaped or
retained by a detached reaper until reaped), exact sockets, pidfile, staging
copy, and rolls the marker back to its previous phase.

Or check the agent logs:

```bash
sudo journalctl -u chv-agent -f | grep -i restore
```

---

## 5. Verify Restore

### Start (or resume) the VM

```bash
chvctl vm start <VM_ID>
```

For a Core-managed restored VM this is the controlled resume path. A normal
paused VM without a restore marker is unchanged.

### Verify guest health

Connect to the VM via SSH or the configured console. Verify data integrity:
filesystems, running services, and application state. Remember that Row 4
qualifies only structural artifact confinement and configuration cross-check;
verify guest memory, devices, and firmware behavior yourself.

---

## 6. Rollback of a Restore (if needed)

If the restored snapshot is corrupt or incorrect, you can restore a different
snapshot. A restore replaces the VM's current runtime state with the snapshot
artifact contents on the selected path. There is no automatic "undo" — ensure
you have multiple snapshots before performing a restore on a production VM.

**Best practice:** Create a new snapshot immediately before any restore:

```bash
chvctl vm snapshot create <VM_ID> --name pre-restore-safety --wait
```

Or via the API:

```bash
curl -X POST https://controlplane.example.com/v1/vms/snapshots/create \
  -H "Authorization: Bearer $TOKEN" \
  -H "Content-Type: application/json" \
  -d '{"vm_id": "<VM_ID>", "name": "pre-restore-safety"}'
```

---

## Troubleshooting

| Symptom | Diagnostic | Resolution |
|---------|-----------|------------|
| `VM must be stopped before restore` or running-state refusal | VM is running/starting/resuming, or Core desired/observed state is not stopped (`Stopped`/`Created`, observed absent/`Stopped`/`Created`/`Shutdown`) | Stop the VM first (`chvctl vm stop`) and wait for `Stopped` |
| `FailedPrecondition` during accept | VM has no owning node, unknown/missing authority, or missing desired-state row | Check placement/authority mode and VM desired state; do not bypass by editing files |
| `BadRequest` for `expected_generation` | Malformed, non-unsigned-integer, or out-of-`i64` value | Supply a positive integer matching the VM's current desired generation |
| Core-managed request rejected for missing generation | UI sent no `expected_generation`, or API/CLI omitted it (no generation forwarded, so Core fails closed) | Read `desired_generation` via `chvctl vm get` and pass `--expected-generation` (or include it in the API body) |
| `RESTORE_VMM_ALREADY_RUNNING` | A live Cloud Hypervisor still answers the VM socket | Verify the real VM/process state; do not delete sockets blindly |
| `RESTORE_CONFIG_INVALID`, `RESTORE_MARKER_SNAPSHOT_INVALID`, `RESTORE_VM_DIR_INVALID`, `RESTORE_RUNTIME_ROOT_UNAVAILABLE` | Snapshot artifact/config failed confinement, strict v53 normalization/range checks, or persisted-config cross-check (including live marker revalidation) | Verify the snapshot directory is a regular, non-symlink artifact under `{runtime_dir}/vms/{vm_id}/snapshots`, with valid strict `config.json`/`state.json`/`memory-ranges` matching the persisted config |
| `RESTORE_MARKER_INVALID` | Malformed/mismatched marker, symlink/non-regular marker, non-real VM runtime directory, or existing marker against a fresh restore path that does not match/is `resuming` | Inspect the VM runtime dir; do not follow or replace symlinks |
| `RESTORE_MARKER_UNEXPECTED_LIVE` | `restore_intent` marker with a live VMM | Inspect the live VMM; recovery must not boot or re-restore over it |
| `RESTORE_MARKER_RESUMING_DEAD` | `resuming` marker but the VMM is dead or config is missing | Do not cold boot via this path; inspect logs/state and follow operation recovery |
| `RESTORE_STATE_UNEXPECTED` | Restored VMM came up in an unexpected state | Check agent logs and Cloud Hypervisor state; stop/delete clears the marker |
| `RestoreSnapshot operation failed` | Check agent logs | `journalctl -u chv-agent -n 200` — look for Cloud Hypervisor API errors and the `RESTORE_*` code |
| `Snapshot not found` | Snapshot was deleted by retention or not present for this VM | Check the VM's snapshot list; follow [Backup Artifact Restore](backup-artifact-restore.md) only for externally produced artifacts |
| VM won't start after restore | Cloud Hypervisor restore may have left partial state or the guest snapshot may be incompatible | Preserve logs and the runtime/marker state for diagnosis; stop the VM (clears the marker) and restore from a known-good artifact or follow [Backup Artifact Restore](backup-artifact-restore.md) |

## What Happens Under the Hood

1. The backend-for-frontend (BFF) verifies ownership/authorization, the
   stopped/runtime/health gate, `snapshot_id`, and optional
   `expected_generation` (against the stored snapshot row's VM), and resolves
   the snapshot artifact path (refusing a final symlink for restore).
2. The control plane resolves the VM's durable placement and authority:
   - **legacy:** dispatches `RestoreSnapshot` through durable VM placement to
     the effective node's `chv-agent` (`operations.dispatch_node_id` NULL falls
     back to `vm_desired_state.target_node_id`, then `live_vms.node_id`;
     historical request-node acceptance is preserved at admission), which calls the Cloud Hypervisor
     API with the snapshot source path (unchanged historical behavior;
     `expected_generation` ignored).
   - **core-managed:** validates a positive matching `expected_generation`,
     strict VM id/path, desired power `Stopped`/`Created`, and observed
     runtime absent/`Stopped`/`Created`/`Shutdown`; journals a VM-subject
     Core `RestoreSnapshot` operation (journal-only, no desired-state or
     generation change) with durable replay/authority/dispatch-node fences;
     the orchestrator dispatches it to the node's Core executor and observes
     the result through the Core journal/`GetOperationStatus`.
3. On the Core executor, the runtime re-validates the command/journal binding,
   confines and cross-checks the snapshot artifact/config, writes the durable
   restore marker, stages a private 0700 copy, spawns a fresh VMM without
   `/vm.create`, calls `PUT /api/v1/vm.restore` with `resume: false` against the
   staged copy, requires exact `Paused`, and registers ownership; the
   controlled resume/start path writes `Resuming`, calls `vm.resume`, confirms
   `Running`/boot, clears the marker, and ensures vsock.
4. The control plane marks the operation `Succeeded` or `Failed` from the
   terminal ack or reconciled Core journal status; `stop`/`delete` clear a
   restore marker.

## Related Runbooks

- [Backup Artifact Restore](backup-artifact-restore.md) — When the local snapshot has been pruned or the artifact came from outside CHV
- [Volume Snapshot Restore](volume-snapshot-restore.md) — For volume-level (not VM-level) recovery
