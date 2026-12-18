# Runbook: VM Operation Failures (`VmOpFailureRateHigh`)

**Scenario:** The `VmOpFailureRateHigh` warning has fired — more than 5% of VM
lifecycle operations (create/start/stop/delete/pause/resume) are returning
errors for 5 minutes. The SLO is under 1%; 1–5% is degraded and above 5% is
breaching ([`docs/OBSERVABILITY.md`](../OBSERVABILITY.md#sli-2-vm-lifecycle-operation-error-rate)).
Use this runbook for **failed** operations. If operations are **succeeding but
slow**, use [VM Start Latency](vm-start-slow.md).

**Severity:** **SEV-2** for a sustained >5% error rate or multiple affected
VMs. **SEV-1** when create/delete failures risk data loss, a whole node's VMs
are affected, or a storage backend is failing. **SEV-3** for one failed
operation with no broader trend.

**Impact:** the affected lifecycle action is not completing. A failed delete
can leave stord/nwd handles open, and an ambiguous operation is quarantined
until an operator resolves it. Read the operation journal before retrying.

**Automation level:** The alert is automatic. `core-managed` accepts a
mutation durably and its executor retries an accepted operation up to the
fixed attempt bound; an already-running VM returns success idempotently. There
is no automatic resolution for a terminal `failed`/`unsupported` operation or
for an ambiguous `InspectRequired` one.

## Metrics availability

The agent's `/metrics` endpoint renders its hand-built `chv_agent_*` families
plus the global Prometheus registry. `VmOpGuard` records
`chv_vm_ops_total` and `chv_vm_op_duration_seconds` into that registry, so
packaged agents expose both series from the default `127.0.0.1:9901` listener.

## Prerequisites

- `ssh` and `sudo` on the node, plus `chvctl` configured against the control
  plane.
- Access to the agent metrics listener (packaged default
  `127.0.0.1:9901`) or Prometheus. See
  [Metrics availability](#metrics-availability) — the listener exposes
  `chv_agent_*` plus the VM-op registry families.
- Knowledge of the node's authority mode:
  `grep -E '^authority_mode' /etc/chv/agent.toml`.
  Shipped configurations select `core-managed`; a missing key defaults to
  `legacy`; `core-native` does not serve the legacy metrics/console stack.

## 1. Scope the failures by operation

```promql
sum by (op) (rate(chv_vm_ops_total{result="err"}[5m]))
/
sum by (op) (rate(chv_vm_ops_total[5m]))
```

Also break down by node/scrape target. One `op` points at a specific path
(e.g. all deletes fail after a storage change); all ops failing points at the
node, the executor, or a shared dependency.

On the node, confirm the listener is healthy and both the hand-built and
registry segments are present:

```bash
curl -s http://127.0.0.1:9901/metrics \
  | grep -E '^(chv_agent_|chv_vm_ops_total|chv_vm_op_duration_seconds)'
```

Then use §2 to read the real outcome from the operation journal.

## 2. Determine the authority mode and read the real outcome

**In `core-managed` mode the gRPC acknowledgment means "accepted", not
"completed".** The Core journal executor performs the effect. Always read the
operation journal before concluding why a request failed:

```bash
curl -s --unix-socket /run/chv/core/core-v1.sock \
  http://localhost/v1/operations \
  | jq '.[] | select(.operation.vm_id=="<VM_ID>")
        | {id:.operation.id, kind:.operation.kind,
           status:.operation.status,
           attempts:.operation.attempt_count,
           max_attempts:.operation.max_attempts,
           error, result,
           recovery_assessment}'
```

| Journal state | Meaning | Action |
|---|---|---|
| `accepted` | Durable, not yet claimed by the executor | Check executor health/backlog; do not re-submit blindly |
| `running` without `recovery_assessment` | In flight in the live process | Let it finish or time out; check host/storage/network |
| `running` with `recovery_assessment` | **InspectRequired** — the owning process is gone; the VM is quarantined | Resolve via the RPC in §4 |
| `failed` | Terminal failure after a claim | Read `error` for the stable code; fix the cause, then re-drive |
| `unsupported` | The executor does not implement this operation | Use a supported surface; this is not retryable |

An operation starts with attempt count zero and has a fixed maximum of three
attempts. A terminal operation rejects every further claim. Success, failure,
and unsupported require a prior `running` claim.

**In `legacy` mode**, the reconciler/AgentServer owns the mutation surface;
use the agent logs and the control-plane task/operation record. The Core
operation journal and `chv_agent_journal_*` metrics are not the legacy path.

**In `core-native` mode**, the native power action routes
`POST /v1/vms/{id}/actions/start`, `stop`, and `reboot` deliberately return a
structured `422 unsupported`; they do not enter the executor. `/actions/pause`
and `/actions/resume` are unregistered and return `404 not_found`.
Create/delete and compute-only `PATCH` updates are accepted through the native
CRUD surface
and executed by the composed journal executor. A stopped/non-running VM update
persists next-boot config; a running VM needing a live compute change is
refused typed `unsupported` before side effects, and live resize is not
advertised. The legacy metrics listener and console are absent. Do not expect
a legacy task record.

## 3. Check the component named by the failure

1. **Control plane / task dispatch:** confirm the node is enrolled and the
   control plane can reach the agent socket. Check
   `journalctl -u chv-controlplane -n 200 --no-pager` for the operation ID.
2. **Agent:** read the structured log for the VM and operation:

   ```bash
   # -o cat prints the raw log line; structured fields need CHV_LOG_FORMAT=json.
   journalctl -u chv-agent -o cat --since '-30 min' \
     | jq 'select(.fields.vm_id=="<VM_ID>" or .fields.op=="<OP_ID>")'
   ```

   Recurring markers and their meaning:

   - `failed to start vm` — the legacy reconciler path's provider start
     failed; inspect the wrapped error in the same event. Executor-mode
     failures are reported through the operation journal, not this marker.
   - `guest execution was not observed on the serial console within the boot
     liveness window` — the fresh boot was accepted by the VMM but no Linux
     kernel banner appeared within the boot-liveness window (60 s by default;
     the agent's `boot_liveness_timeout_secs` accepts `1..=120`, and the legacy
     start/reboot dispatch deadline is 150 s, above the maximum window). The
     start fails with the typed `BOOT_DID_NOT_EXECUTE` code; the VM and its
     attached storage are retained
     for delete or retry. Inspect `console.log` below.
   - `vmm process exited, re-spawning` — the VMM died; the adapter is trying
     to recover.
   - `cannot determine vmm liveness; refusing to re-spawn` — the retry is
     required; the adapter will not risk a double-spawn.
   - `vm.boot returned non-success (VM may have auto-booted)` — check
     `vm.info` and the console before retrying.
   - `core journal executor terminated fatally` — the process exits non-zero
     for a supervisor restart; do not try to keep it alive.

3. **Storage (`chv-stord`):** deletes are especially sensitive because the
   effector drains volume sessions even when the hypervisor delete fails.

   ```bash
   systemctl status chv-stord --no-pager
   journalctl -u chv-stord -n 100 --no-pager
   ls -l /run/chv/stord/
   ls -l /var/lib/chv/storage/localdisk/ /var/lib/chv/storage/lvm/
   ```

   For a crash/restart that left volumes open, the documented manual drill is
   to list and close the leaked sessions through the stord
   `ListVolumeSessions`/`CloseVolume` RPCs, then detach the NIC through the
   nwd equivalent — see
   [`docs/specs/cellhv-core-journal-executor.md`](../specs/cellhv-core-journal-executor.md).

4. **Network (`chv-nwd`):** create/start failures often come from topology or
   NIC setup.

   ```bash
   systemctl status chv-nwd --no-pager
   journalctl -u chv-nwd -n 100 --no-pager
   ip -br link
   ```

5. **Host capacity:** disk full, memory pressure, and KVM/device problems
   produce deterministic failures:

   ```bash
   df -h /var/lib/chv /run
   free -h
   ls -l /dev/kvm
   dmesg | tail -n 50
   ```

6. **Per-VM artifacts:** a failed create/start may leave inspectable state:

   ```bash
   ls -la /var/lib/chv/agent/vms/<VM_ID>/
   tail -n 100 /var/lib/chv/agent/vms/<VM_ID>/console.log
   curl -s --unix-socket /var/lib/chv/agent/vms/<VM_ID>/vm.sock \
     http://localhost/api/v1/vm.info | jq .
   ```

## 4. Remediate

1. **Transient dependency failure:** restart the failed `chv-stord`/`chv-nwd`
   daemon, confirm its socket is back, then re-drive the mutation through the
   API/`chvctl`. Do not restart `chv-agent` for a dependency outage.
2. **Terminal `failed` operation:** read its `error` code, fix the cause, then
   submit the mutation again. A terminal operation is never re-run in place.
   Use a fresh idempotency key/operation identity for a genuinely new attempt.
3. **`BACKEND_UNAVAILABLE` on a start/reboot/create boot:** the pre-boot
   console generation barrier was not acknowledged within 2 s (or its channel
   closed), so the agent deliberately did not issue `vm.boot`/`vm.reboot` and
   retained the VMM/storage. This is retryable, not a terminal
   `BOOT_DID_NOT_EXECUTE`. Check agent write access/space for
   `/var/lib/chv/agent/vms/<VM_ID>/console.log` and re-drive the operation.
   The same code is returned when a reboot succeeded but the replacement
   console endpoint could not be opened (notably a Pty reboot whose new
   `/config/serial/file` is unreadable): the guest may have booted fine, so
   this is an observation gap rather than proof of failure. The VMM/storage
   are retained; check `vm.info` and the new pty path, then retry. An
   idempotent `start_vm` retry re-opens the pty reported by the current
   `vm.info` (not the stale pre-reboot slave) and returns this same retryable
   error if no broadcaster survives, so a retry that still reports failure
   means capture really is unavailable, not that the guest failed. The agent
   tracks producer state explicitly: a retry that catches a Socket producer
   reconnecting waits for that attempt and returns this error if it exhausts,
   a producer that exits before its startup acknowledgement is never reported
   as established capture, and the startup acknowledgement comes from the
   executing reader rather than from queueing it, so a retry cannot succeed
   over a reader that has not started.
4. **`BOOT_DID_NOT_EXECUTE`:** the VMM is deliberately left running because
   the boot may still complete. First read `console.log` and `vm.info`: a
   delayed kernel banner means the console/storage path is slow; no banner at
   all means the guest never started executing (for example a firmware-only or
   unbootable disk). Do not assume the Running VMM is healthy. Decide between
   retrying the start (which re-probes once for the same generation) and
   deleting the retained VM and its attached storage. In `core-managed` mode
   the control plane retains the boot volume; the VM's observed health remains
   `Unknown`. The same code is returned by a reboot that produced no new
   kernel banner or whose non-2xx response was not proven by `vm.info`; a
   failed reboot re-establishes capture on a fresh generation, and a Pty
   reboot follows the new pty reported by `vm.info`. Serial
   modes `Off`/`Null` cannot produce a banner: those boots are an unverified
   liveness exemption with a one-time warning, and observed health stays
   `Unknown`. A `resume` never clears a prior `Unhealthy` verdict.
5. **`unsupported`:** do not retry. Use the supported lifecycle surface for
   the mode. Compute-only VM updates (`UpdateVm`) are supported for stopped or
   non-running VMs as next-boot config persistence; a running VM that needs a
   live compute change is refused typed `unsupported` before any VMM side
   effect. Stop the VM and retry the update if next-boot application is
   acceptable (no implicit restart occurs). Live vCPU/memory resize is not
   implemented or advertised. In `core-native`, the registered `start`/`stop`/
   `reboot` power routes are deliberately unsupported (`422`) in v1, while
   `/actions/pause` and `/actions/resume` are unregistered (`404 not_found`).
6. **InspectRequired:** verify the real-world VM state, then resolve with the
   matching disposition (`succeeded` when the intent happened, `failed` when
   it did not). Follow
   [Stuck Operations After Agent Crash](../OPERATIONS.md#stuck-operations-after-agent-crash-inspectrequired).
   The resolution is replay-idempotent and records your note.
7. **Executor fatal / agent exit:** let systemd restart the agent. Then check
   the new startup classification; any operation that was running becomes
   InspectRequired. Do not loop-restart the unit.
8. **Storage data-loss risk:** stop destructive retries, preserve the volume
   and stord session state, and escalate to the storage owner before
   attempting delete again.

## Escalation

- **SEV-1 / page:** storage backend failure, delete failures that may leak or
  destroy data, a whole node unable to create/start any VM, or a crash-looping
  agent/executor.
- **SEV-2:** sustained >5% error rate, repeated VMM crashes, or a dependency
  that does not recover after one restart.
- **SEV-3:** one isolated failure with a clear, corrected cause.
- Escalate to the storage owner for LVM/iSCSI/Ceph/RBD and to the VMM/runtime
  owner for repeated Cloud Hypervisor faults.

## What not to do

- **Do not `systemctl restart chv-agent` (and never `kill -9`) while
  operations are in flight.** `TimeoutStopSec=75` is sized above the 60 s
  executor drain budget; a SIGKILL strands operations as InspectRequired.
- **Do not delete or edit `core.db`, the operation journal, or the legacy
  cache** to clear a failure.
- **Do not retry a destructive operation blindly** after an ambiguous
  failure. Inspect the operation and the volume/NIC state first.
- **Do not resolve InspectRequired as `succeeded` without checking that the
  VM is actually in the intended state.**
- **Do not treat `status: ok` in the gRPC acknowledgment as completion** in
  `core-managed` mode.
- **Do not manually stop `chv-stord` to "free" a volume** while VMs are
  running; drain or stop the guests first.
- **Do not raise the 5% threshold** before the root cause is understood.

## Related

- [VM Start Latency](vm-start-slow.md)
- [BFF Errors](bff-errors.md)
- [`docs/OPERATIONS.md`](../OPERATIONS.md#stuck-operations-after-agent-crash-inspectrequired)
- [`docs/specs/cellhv-core-operation-model.md`](../specs/cellhv-core-operation-model.md)
- [`docs/specs/cellhv-core-journal-executor.md`](../specs/cellhv-core-journal-executor.md)
- [Service-User Isolation](../specs/ops/service-user-isolation.md)
