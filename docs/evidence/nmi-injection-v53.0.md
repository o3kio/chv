# Issue #1249: pinned Cloud Hypervisor v53.0 NMI injection live qualification

**Date:** 2026-12-25 (supporting direct-CH run); 2026-12-26 (primary
adapter/runtime run)
**Verdict:** Qualification passed in both recorded scopes: a running Linux
guest received an NMI through the pinned Cloud Hypervisor v53.0 bodyless
`PUT /api/v1/vm.nmi` request and panicked. The primary run (2026-12-26) booted
the guest through `ProcessCloudHypervisorAdapter` and injected the NMI through
`CloudHypervisorCoreRuntime::execute` with a bound durable Core authority and
journaled `InjectNmiVm` operation. The earlier direct-CH API run (2026-12-25)
is retained below as supporting evidence. Non-running admission/runtime
refusal and the exact bodyless request shape are additionally covered by the
targeted unit tests listed below.

**Scope disclosure (non-claim):** The primary live run invoked the CHV
process adapter and Core runtime with real Cloud Hypervisor v53.0 and a real
Core authority operation/journal (`qual-op-nmi-1249-live`). It did **not** run
the full `chvctl -> BFF -> CP -> agent/Core -> CH` stack, so there is no BFF
request trace or audit id. The adapter request construction, runtime/agent/CP/
BFF/CLI refusal paths, and audit/confirmation flows were verified through the
tested paths listed below. No production code, plan, lockfile, CHANGELOG, or
historical migration pin was modified for this qualification.

## Environment and artifacts

| Item | Value |
|------|-------|
| Host | `dev`, Ubuntu 24.04.5 LTS, 32 CPUs, `/dev/kvm` present (`crw-rw---- root kvm 10,232`) |
| Host kernel | `Linux dev 6.8.0-155-generic #155-Ubuntu SMP PREEMPT_DYNAMIC Wed Dec 2 12:32:28 UTC 2026 x86_64` |
| Hypervisor binary | `/usr/local/bin/cloud-hypervisor` |
| Hypervisor version | `cloud-hypervisor v53.0` (`Migration Protocol Versions: 0`) |
| Hypervisor sha256 | `448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc` |
| Firmware | `/var/lib/chv/hypervisor-fw` (4,194,304 bytes), sha256 `dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624` |
| Guest image (source) | `/tmp/opencode/qual-1251/root.qcow2`, QEMU QCOW2 v3, 3.5 GiB virtual, sha256 `916a18848a08c74f355cd191907e8e150a2cc017909306397edaed7845c4191c` |
| Guest image used (primary) | reflink copy at `/tmp/opencode/qual-1249-live/root-runtime.qcow2` (pre-boot sha256 matched the source); removed after teardown; source image untouched |
| Guest image used (supporting) | reflink copy at `/tmp/opencode/qual-1249-live/root.qcow2`, removed after teardown; source image untouched |
| Guest kernel / OS | `6.8.0-147-generic #147-Ubuntu` / Ubuntu 24.04.5 LTS (cloud image) |
| Cloud-init seed | `user-data` sha256 `20c2bfcb69ae08b0992dbfd635615e6dc2ea840ecb2e926e7e446373b0ab778a`; primary seed ISO built by the process adapter from this user-data; supporting direct-CH seed ISO sha256 `9b95b774e0cf255e63522833e8db75e57b08d88b696a8d2973a079a662ab7fb8`, `meta-data` sha256 `19bb2c4a60ae58604c3e6a3f801f9e106080e276d0dc601bc1a1442b0e610ad6` |
| Lab workdir | `/tmp/opencode/qual-1249-live` (preserved logs; no committed dependency) |

Guest cloud-init `user-data` configured the NMI panic sysctls and wrote a serial
marker before waiting:

```yaml
#cloud-config
network:
  config: disabled
write_files:
  - path: /etc/sysctl.d/99-nmi-qual.conf
    permissions: '0644'
    content: |
      kernel.unknown_nmi_panic = 1
      kernel.panic_on_unrecovered_nmi = 1
      kernel.panic = -1
runcmd:
  - sh -c 'sysctl --system >/dev/null 2>&1 || true; sysctl -w kernel.unknown_nmi_panic=1; (sysctl -w kernel.panic_on_unrecovered_nmi=1 || true); sysctl -w kernel.panic=-1; { echo NMIQ_START; echo NMIQ_KERNEL=$(uname -r); echo NMIQ_SYSCTL_UNKNOWN_NMI_PANIC=$(cat /proc/sys/kernel/unknown_nmi_panic); echo NMIQ_SYSCTL_PANIC_ON_UNRECOVERED_NMI=$(cat /proc/sys/kernel/panic_on_unrecovered_nmi 2>/dev/null || echo unavailable); echo NMIQ_SYSCTL_KERNEL_PANIC=$(cat /proc/sys/kernel/panic); echo NMIQ_READY_UTC=$(date -u +%Y-%m-%dT%H:%M:%SZ); } > /dev/ttyS0; sleep 86400'
```

## Primary adapter/runtime qualification (2026-12-26)

A temporary ignored integration test in
`crates/chv-agent-runtime-ch/tests/qual_live_1249_tmp.rs` (removed after the
run; log preserved) drove the real CHV adapter and Core runtime:

- Constructed `ProcessCloudHypervisorAdapter::new("/usr/local/bin/cloud-hypervisor")`
  and called `create_vm` + `start_vm` with the pinned firmware, the fresh guest
  image copy, the seed user-data above, 2 vCPUs, and 1 GiB RAM. The persisted
  `vm-config.json` emitted by the adapter is preserved as
  `/tmp/opencode/qual-1249-live/vm-config-primary.json`
  (sha256 `9d7dbd18229c759cea7392e8b8bfcb0123cca08b48dd5fa48c42873df0850070`):
  firmware payload `/var/lib/chv/hypervisor-fw`, 2 boot vCPUs, root qcow2 disk,
  seed ISO, socket serial, console off.
- Seeded a real `OperationService` + `AuthorityActor` with a durable VM
  (`desired=running`, `observed=running`, `resource_version=2`) and bound its
  `AuthorityHandle` to `CloudHypervisorCoreRuntime`.
- Submitted and claimed Core operation `qual-op-nmi-1249-live` through the
  durable authority, executed `CoreVmRuntime::execute` with `InjectNmiVm`, and
  finished the operation as `Succeeded(None)`.

Exact command and result (`/tmp/opencode/qual-1249-live/adapter-runtime-qual.log`,
sha256 `2d77a4b24de3afa8a26b00204b3bc26770fc38b125ce05ae9bd89321b6f698cf`):

```bash
cd /root/chv-1249
cargo test -p chv-agent-runtime-ch --test qual_live_1249_tmp -- --ignored --nocapture
# test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 22.31s
```

Runtime result artifact (`nmi-runtime-result.txt`, sha256
`76b5fa6a2dae426be110ac82bd891bfa11b24d02ea48d5a617b450637b042016`):

```text
executed_unix_s=1798244745
operation_id=qual-op-nmi-1249-live
result=Ok(None)
```

Completed operation journal (`nmi-operation-journal.json`, sha256
`d5d03158d8b6ac39bb6541dd5ebec4109fa7dfd8e55bb35aa5d26b158eee19f8`):

```json
{
  "operation": {
    "id": "qual-op-nmi-1249-live",
    "kind": "inject_nmi_vm",
    "vm_id": "qual-1249-nmi-live",
    "status": "succeeded",
    "request_fingerprint": "877c40e2a5263394f139ee7eff183befd1a2036b90a776d7b784f49333ba5147",
    "attempt_count": 1,
    "max_attempts": 3
  },
  "request": {
    "command": {
      "command": "inject_nmi_vm",
      "vm_id": "qual-1249-nmi-live"
    },
    "expected_vm_version": 2
  },
  "result": null,
  "error": null,
  "request_metadata": {
    "requested_by": "qualification-admin",
    "external_operation_id": "external-qual-op-nmi-1249-live",
    "request_unix_ms": 1800000000000,
    "legacy_generation": null
  }
}
```

Durable VM state before and after the NMI remained byte-identical
(`nmi-durable-vm-before-after.json`, sha256
`9bd7702fd22e0d36c505415a7dbbc88c30d384812a036ff735f878b31bc5cccd`):
both snapshots show `requested_power_state=running`, `observed_power_state=running`,
`resource_version=2`.

### Guest sysctl confirmation (adapter console.log)

Captured before injection (`adapter-console-ready.log` / `adapter-console-pre-nmi.log`,
both sha256 `6aa1bf11a34fd85d9cb2ed33ee177fdf7200b2b4df17093f13a545b70cd1217d`):

```text
[   15.479289] cloud-init[946]: kernel.unknown_nmi_panic = 1
[   15.482870] cloud-init[946]: kernel.panic_on_unrecovered_nmi = 1
NMIQ_START
NMIQ_KERNEL=6.8.0-147-generic
NMIQ_SYSCTL_UNKNOWN_NMI_PANIC=1
NMIQ_SYSCTL_PANIC_ON_UNRECOVERED_NMI=1
NMIQ_SYSCTL_KERNEL_PANIC=-1
NMIQ_READY_UTC=2026-12-26T00:25:45Z
```

### Non-running refusal (live authority/runtime)

For durable stopped VM `qual-1249-nmi-stopped`, authority admission refused
with typed code `INJECT_NMI_VM_NOT_RUNNING` and zero journaling
(`refusal-admission.txt`, sha256
`fd87070ff937bb585e404822e37eb772aa5f4de9e94053f80d41112e389615f8`):

```text
code=INJECT_NMI_VM_NOT_RUNNING
reason=vm qual-1249-nmi-stopped must have desired and observed power state running (desired=Stopped, observed=Stopped)
```

The runtime `execute` refusal path for the same stopped VM returned
`Err(RuntimeFailure::InjectNmiVmNotRunning)` before any adapter call. The
pre-injection console was byte-identical to the ready console and contained no
`Uhhuh. NMI received` line, proving the refused calls delivered no NMI to the
live guest.

### Live injection and serial panic evidence (primary)

The guest-ready marker was at `2026-12-26T00:25:45Z`; the runtime operation
execution artifact reports Unix time `1798244745` (`2026-12-26T00:25:45Z`).
The adapter-fed console grew from 61,957 pre-injection bytes to 81,758 bytes
after the panic. The exact 19,801-byte post-injection segment is preserved at
`/tmp/opencode/qual-1249-live/adapter-console-after-nmi.bin` (sha256
`7635ad22d5e6a96f20dbfb023045d6b648ba2a8814d01845f275e57e4acde8cd`);
the full post-panic console is `adapter-console-panic.log` (sha256
`002b464ac7c72ae6b0b646cf0de20b753b834247ac61036deae7054df03aaba5`). The
first lines after injection show the guest CPUs receiving the NMI and the
kernel panicking:

```text
[   15.912583] Uhhuh. NMI received for unknown reason 20 on CPU 1.
[   15.912583] Kernel panic - not syncing: NMI: Not continuing
[   15.914522] Uhhuh. NMI received for unknown reason 20 on CPU 0.
[   15.912583] CPU: 1 PID: 0 Comm: swapper/1 Not tainted 6.8.0-147-generic #147-Ubuntu
[   15.912583] Hardware name: Cloud Hypervisor cloud-hypervisor, BIOS 0
[   15.912583] Call Trace:
[   15.912583]  <NMI>
...
[   15.912583]  nmi_panic+0x2b/0x50
[   15.912583]  unknown_nmi_error+0x7d/0xb0
[   15.912583]  default_do_nmi+0xf3/0x150
[   15.912583]  exc_nmi+0x1c5/0x290
...
[   15.912583] Shutting down cpus with NMI
```

A post-injection real CH API `GET /api/v1/vm.info` still reported
`state=Running` for the same 2-vCPU firmware guest
(`adapter-vm-info-after-nmi.json`, sha256
`c61aeb158e973ebe9754755963a496487d060c9015e0955cc755a34f75654ed5`). The
harness force-stopped the qualification VM after capture.

## Supporting direct-CH qualification (2026-12-25)

This predecessor run exercised the same pinned binary directly on its Unix API
socket and confirms the raw CH wire behavior; it has no Core operation id and
is superseded in scope by the primary run above.

Exact Cloud Hypervisor launch command (`/tmp/opencode/qual-1249-live/launch.sh`,
sha256 `2103c0dc8dde09d3052cbb9239337803fe9cc163ab311b5108aa195f4c0d4117`):

```bash
/usr/local/bin/cloud-hypervisor \
  --api-socket path=/tmp/opencode/qual-1249-live/vm.sock \
  --firmware /var/lib/chv/hypervisor-fw \
  --cpus boot=2 \
  --memory size=1024M \
  --disk path=/tmp/opencode/qual-1249-live/root.qcow2,image_type=qcow2 \
  --disk path=/tmp/opencode/qual-1249-live/seed.iso,image_type=raw,readonly=on \
  --serial socket=/tmp/opencode/qual-1249-live/serial.sock \
  --console off
```

Guest sysctl confirmation was captured in
`serial-capture.final.log` (sha256
`edc057c18c99201bc3d11d1599220b1182c5ef2b1514dddbc015aedc695b179a`) with
`NMIQ_READY_UTC=2026-12-25T22:56:19Z`. Immediately before injection,
`GET /api/v1/vm.info` (2026-12-25T22:56:26Z) reported `state = "Running"`
(`vm-info-before.json`).

Exact live request (2026-12-25T22:56:26Z; curl exit `0`; response body 0
bytes):

```bash
curl --unix-socket /tmp/opencode/qual-1249-live/vm.sock \
  -sS -v -X PUT http://localhost/api/v1/vm.nmi
```

Request/response trace (`/tmp/opencode/qual-1249-live/nmi-request-trace.txt`):

```text
> PUT /api/v1/vm.nmi HTTP/1.1
> Host: localhost
> User-Agent: curl/8.5.0
> Accept: */*
> 
< HTTP/1.1 204 
< Server: Cloud Hypervisor API
< Connection: keep-alive
< 
* Connection #0 to host localhost left intact
```

There is no `Content-Length`, `Content-Type`, or request body and no body was
sent. This matches the process adapter call at
`crates/chv-agent-runtime-ch/src/process.rs`:
`Self::ch_api_mutating_request(&api_socket, "PUT", "/api/v1/vm.nmi", None, "vm.nmi")`.

The direct serial stream grew from 83,320 bytes before injection to 151,281
bytes after; the exact 47,938-byte post-injection segment is preserved at
`/tmp/opencode/qual-1249-live/serial-after-nmi.bin` (sha256
`eb6292e4624ad2472b8fb3c4f6e3a087ed41b968e43310d7d57187048188b807`). It
showed `Uhhuh. NMI received for unknown reason 20 on CPU 1`,
`Kernel panic - not syncing: NMI: Not continuing`, CPU 0 also receiving the
NMI, and `Shutting down cpus with NMI`. Observed follow-on: after the panic
output the serial stream showed a guest reset/reboot while the same CH process
remained alive and `vm.info` still reported `Running`; the cause of that guest
reset was not investigated.

## Unit-test evidence (worktree)

Targeted test commands and results in `/root/chv-1249`:

| Command | Result |
|---------|--------|
| `cargo test -p chv-agent-runtime-ch inject_nmi -- --nocapture` | 4 lib + 4 integration tests passed, 0 failed |
| `cargo test -p chv-agent-core nmi -- --nocapture` | NMI tests passed, including legacy strict-running refusal, typed adapter error mapping, and pause/stop serialization tests |
| `cargo test -p chv-controlplane-service nmi -- --nocapture` | NMI admission/replay/refusal tests passed, including durable authority marker/refusal and legacy terminalization tests |
| `cargo test -p chv-webui-bff nmi -- --nocapture` | 4 passed, 0 failed |
| `cargo test -p chvctl nmi -- --nocapture` | 2 unit + 4 contract tests passed, 0 failed |
| Full affected packages (`cellhv-core-executor`, `cellhv-core-operations`, `cellhv-core-store`, `cellhv-core-types`, `cellhv-core-runtime-owner`, `chv-agent-core`, `chv-controlplane-service`, `chv-agent-runtime-ch`, `chv-webui-bff`, `chvctl`) | 4507 passed, 0 failed, 7 ignored across 76 test binaries |

Re-review hardening (2026-12-26) added targeted coverage for the six review
findings; the following commands passed after `cargo fmt --all`:

| Command | Result |
|---------|--------|
| `cargo test -p chv-controlplane-service --lib nmi -- --nocapture` | 47 passed, 0 failed |
| `cargo test -p chv-controlplane-service --lib malformed_started_at_polls_generic_core_operation_degraded -- --nocapture` | 1 passed, 0 failed |
| `cargo test -p chv-controlplane-service --lib half_open_probe_release_allows_retry_after_pre_send_failure -- --nocapture` | 1 passed, 0 failed |
| `cargo test -p chv-agent-core inject_nmi -- --nocapture` | 9 passed, 0 failed |
| `cargo test -p cellhv-core-operations inject_nmi -- --nocapture` | 4 passed, 0 failed |
| `cargo clippy -p <package> --all-targets -- -D warnings` for `chv-controlplane-service`, `chv-agent-core`, `cellhv-core-operations`, `chv-controlplane-store` | clean |

This hardening covers the marked `INJECT_NMI_VM_NOT_FOUND` refusal, Core
journal `NotFound` pre-send retry versus `InspectRequired`, circuit-breaker
admission before dispatch-attempt accounting, unknown desired/observed state
refusal, malformed `started_at` degraded observation, and immutable
`dispatch_node_id` claim/reaper behavior. The full affected-package suite in
the table above was run before this hardening pass and was not rerun.

Second re-review hardening (2026-12-26) fixed two follow-up findings:
`UNFENCED_CORE_MANAGED_START_POWER_ON_REMOVAL_SQL` now resolves operation
ownership through `effective_operation_node_sql!("o")` so an unfenced
Core-managed `RestoreSnapshot` pinned to node A neither blocks removal of a
moved placement node B nor bypasses the guard when pinned A is removed; and a
half-open `inject_nmi_vm` circuit probe now closes when the agent returns a
typed refusal/application error (`Precondition`/`InvalidArgument`/
`Unimplemented`) instead of leaving `probe_in_flight` wedged, while
`BackendUnavailable` still records a breaker failure. Targeted verification:

| Command | Result |
|---------|--------|
| `cargo test -p chv-controlplane-store --lib tombstone_node` | 28 passed, 0 failed (includes new `tombstone_node_unfenced_restore_snapshot_honors_pinned_dispatch_node`) |
| `cargo test -p chv-controlplane-service --lib inject_nmi` | 42 passed, 0 failed |
| `cargo test -p chv-controlplane-service --lib half_open_probe` | 2 passed, 0 failed (includes new `half_open_probe_is_cleared_by_typed_inject_nmi_rpc_errors`) |
| `cargo clippy -p chv-controlplane-store -p chv-controlplane-service --all-targets -- -D warnings` | clean |
| `cargo fmt --all` | clean |

Third re-review hardening (2026-12-26) fixed the High fail-closed gaps, two
Medium findings, and the Low UI finding:

- Observed-state telemetry now fails closed at every layer: the control-plane
  store clears `observed_power_state` on an absent/empty report instead of
  coalescing the prior value; legacy agents emit empty when the adapter probe
  fails or is unavailable; Core-authority VMs report Core's persisted state
  (mapping `Unknown`/missing to empty) and failed adapter probes clear Core's
  persisted state to `Unknown`; CP NMI admission rejects missing/stale/
  unparseable `vm_observed_state.observed_at` older than the 45-second bound;
  and Core runtime re-probes the live adapter, refusing non-Running, missing,
  or probe-error states without durable mutation or NMI side effects.
- Legacy lease-loss pause/stop `NotFound` paths now record observed `stopped`
  evidence instead of retaining prior state.
- Deferred NMI recovery lookup errors in `Orchestrator::tick` are logged and
  retained without aborting the tick's reaper, liveness, or claim work.
- The VM detail page stays at the 300-line size limit: the NMI confirmation
  dialog wrapper is extracted to `VmDetailNmiDialog.svelte` and wired through
  `VmDetailHeader.svelte` (no NMI additions grew `[id]/+page.svelte`).

| Command | Result |
|---------|--------|
| `cargo test -p chv-controlplane-store --lib test_upsert_vm_observed_power_state` | 1 passed, 0 failed (clear-on-absent observation) |
| `cargo test -p chv-agent --bin chv-agent observed_power_state_wire` | 1 passed, 0 failed |
| `cargo test -p chv-agent-core --lib legacy_lease_pauser_not_found_records_stopped_evidence` | 1 passed, 0 failed |
| `cargo test -p chv-agent-core --lib legacy_refresh_probe_failure_clears_running_evidence_fail_closed` | 1 passed, 0 failed |
| `cargo test -p chv-agent-core --lib legacy_inject_nmi` | 5 passed, 0 failed |
| `cargo test -p chv-agent-runtime-ch --test core_runtime_test inject_nmi` | 6 passed, 0 failed (includes live-probe refusal tests) |
| `cargo test -p chv-controlplane-service --lib nmi` | 53 passed, 0 failed (includes freshness/stale admission, non-aborting recovery tick, and fail-closed E2E) |
| `cargo clippy -p chv-controlplane-store -p chv-agent -p chv-controlplane-service -p chv-agent-runtime-ch -p chv-agent-core --all-targets -- -D warnings` | clean |
| `cargo fmt --all -- --check` | clean |
| Node 22 (`PATH=/tmp/opencode/node22/bin:$PATH`) `npx vitest run` on `VmDetailHeader.test.ts`, `[id]/nmi-wiring.test.ts`, `NmiInstanceDialog.test.ts`, `VmDetailActions.test.ts`, `instance-actions.test.ts`, `vm-detail-actions.test.ts` | 6 files, 52 tests passed, 0 failed |
| Node 22 `npm run check` | Svelte size guard passed (339 components); `svelte-check` 0 errors, 0 warnings |
| Node 22 `npm run build` | passed |

### Fourth re-review hardening (2026-12-26)

The final independent full-diff re-review findings were fixed and pinned with
targeted regressions:

- **Future timestamps fail closed / CP clamping:** CP NMI freshness rejects
  future-dated `observed_at` (negative age). Legacy VM telemetry clamps a
  future agent-supplied `reported_unix_ms` to control-plane receive time before
  persisting both `vm_observed_state.observed_at` and metric `collected_at`,
  while preserving legitimate historical timestamps (which still fail the
  freshness gate until a fresh report). New tests:
  `chv-controlplane-service::lifecycle::inject_nmi_state_tests::nmi_observation_freshness_gate_fails_closed`,
  `tests::lifecycle_inject_nmi_refuses_stale_future_or_unparseable_observation_without_side_effects`
  (now includes future `observed_at`), and
  `tests::legacy_future_telemetry_timestamp_is_clamped_and_nmi_admission_stays_truthful`.
- **Atomic live Running proof and NMI send:** `HypervisorAdapter::inject_nmi_if_running`
  acquires the adapter per-VM lifecycle lock, probes `vm.info` under that lock,
  refuses missing/uninspectable/non-Running VMs with typed codes, and only then
  sends the bodyless `vm.nmi` PUT while still holding the lock. Core runtime,
  `VmRuntime`, and the legacy agent NMI handler use this atomic operation.
  Process and mock pause/resume/stop/delete/lease-pauser paths use the same
  per-VM lock. New process fake-socket tests prove Running success makes
  exactly one `GET /api/v1/vm.info` followed by one exact bodyless
  `PUT /api/v1/vm.nmi`, while Paused/Stopped and lock-winning races make zero
  `vm.nmi` HTTP requests:
  `inject_nmi_if_running_probes_running_and_refuses_paused_or_stopped_without_nmi`,
  `inject_nmi_if_running_waits_for_pause_lifecycle_lock_and_refuses_without_nmi`,
  `inject_nmi_if_running_waits_for_winning_lifecycle_lock_and_refuses_stopped`.
  Core/legacy race tests:
  `core_runtime_test.rs::inject_nmi_waits_for_lifecycle_lock_and_refuses_when_pause_or_stop_wins`
  and
  `agent_server.rs::tests::legacy_inject_nmi_waits_for_adapter_lock_and_refuses_when_pause_or_stop_wins`.
- **Generation ACK cannot refresh power freshness:** VM generation-ack
  conflict update no longer overwrites `observed_at`; ACK inserts keep
  `observed_power_state` NULL. New test
  `chv-controlplane-service::tests::lifecycle_generation_ack_preserves_old_observation_and_keeps_nmi_refused`
  seeds an old Running row with stale `observed_at`, applies a current-time
  generation ACK, and proves the timestamp is preserved and CP NMI admission
  still refuses as `INJECT_NMI_VM_STATE_UNOBSERVED`; it also checks an ACK-only
  inserted row has NULL observed power and refuses NMI.
- **Transactional Core-store NMI predicate:** Core store
  `persist_accepted_desired_state` re-checks missing/deleted VM -> typed
  `INJECT_NMI_VM_NOT_FOUND`, stale expected version -> `StaleVersion`, observed
  `unknown` -> `INJECT_NMI_VM_STATE_UNOBSERVED`, and desired/observed not both
  `running` -> `INJECT_NMI_VM_NOT_RUNNING`. The three refusal codes are in the
  operations store-error mapping allowlist so the facade restores structured
  `Refused` errors. New store test
  `cellhv-core-store::tests::inject_nmi_vm_store_acceptance_rechecks_power_state_after_preflight`
  starts from a Running VM, changes power state before direct acceptance, and
  asserts the typed refusals and zero journaled operations; existing NMI
  store roundtrip/interrupted tests now seed desired+observed Running.

Targeted validation for the fourth re-review hardening:

| Command | Result |
|---------|--------|
| `cargo test -p cellhv-core-store inject_nmi_vm -- --nocapture` | 4 passed, 0 failed |
| `cargo test -p cellhv-core-operations inject_nmi_vm -- --nocapture` | 4 passed, 0 failed |
| `cargo test -p cellhv-core-operations migration_store_error_mapping -- --nocapture` | 1 passed, 0 failed |
| `cargo test -p chv-controlplane-service --lib nmi -- --nocapture` | 55 passed, 0 failed |
| `cargo test -p chv-controlplane-service --lib legacy_future_telemetry_timestamp_is_clamped_and_nmi_admission_stays_truthful -- --nocapture` | 1 passed, 0 failed |
| `cargo test -p chv-controlplane-service --lib lifecycle_generation_ack_preserves_old_observation_and_keeps_nmi_refused -- --nocapture` | 1 passed, 0 failed |
| `cargo test -p chv-controlplane-service --lib lifecycle_inject_nmi_refuses_stale_future_or_unparseable_observation_without_side_effects -- --nocapture` | 1 passed, 0 failed |
| `cargo test -p chv-controlplane-store upsert_vm_observed_power_state -- --nocapture` | 1 passed, 0 failed |
| `cargo test -p chv-controlplane-service --lib generation_ack_does_not_rewrite_a_succeeded_delete_tombstone -- --nocapture` | 1 passed, 0 failed |
| `cargo test -p chv-agent-runtime-ch inject_nmi -- --nocapture` | 7 lib + 7 integration tests passed, 0 failed |
| `cargo test -p chv-agent-core inject_nmi -- --nocapture` | 10 passed, 0 failed |
| `cargo test -p chv-agent-core pauser -- --nocapture` | 4 passed, 0 failed |

Mock/fake-socket proof for the exact bodyless request
(`process.rs::tests::inject_nmi_sends_exact_bodyless_put_and_accepts_200_or_204`)
asserts:

```rust
assert_eq!(
    mock.requests(),
    vec!["PUT /api/v1/vm.nmi HTTP/1.1".to_string()],
    "NMI must be a bodyless PUT to the tracked socket"
);
assert_eq!(
    mock.request_bodies(),
    vec![String::new()],
    "vm.nmi request must carry no body"
);
assert_eq!(mock.vm_info_requests(), 0, "NMI must not preflight with vm.info");
```

The same test verifies response `200` is accepted in addition to `204`, both
requests are bodyless, and `vm.info` is never preflighted.

Non-running/unobserved/missing refusal proof:

- `process.rs::tests::inject_nmi_runtime_refusal_sends_zero_fake_ch_requests`:
  stopped VM returns `RuntimeFailure::InjectNmiVmNotRunning`, missing VM
  returns `RuntimeFailure::InjectNmiVmNotFound`, with
  `h.mock.requests().is_empty()` and `h.mock.request_bodies().is_empty()`
  (zero fake CH socket requests/body).
- `core_runtime_test.rs::inject_nmi_refuses_non_running_unobserved_and_missing_without_adapter_calls`:
  stopped/paused/created and desired-stopped observed-running return
  `InjectNmiVmNotRunning`; unknown returns `InjectNmiVmStateUnobserved`; missing
  returns `InjectNmiVmNotFound`; unbound authority returns
  `InjectNmiVmStateUnobserved`; invalid id returns `InvalidRequest`; all
  refused cases assert zero adapter calls/lifecycle/host side effects.
- `agent_server.rs::tests::legacy_inject_nmi_vm_requires_strict_running_evidence`
  passed for the legacy NodeCache gate with zero adapter calls on refusal.
- `chv-controlplane-service` tests
  `lifecycle_inject_nmi_refuses_unproven_vm_state_before_journaling`,
  `lifecycle_inject_nmi_refuses_missing_null_or_unknown_authority_before_journaling`,
  and BFF/CLI confirmation/refusal tests passed as listed above.

## Legacy observed-power and lifecycle qualification caveats

- Legacy agents now report the real hypervisor-adapter observed power state
  (not just `runtime_status`/health). Empty, `unknown`, or unavailable telemetry
  clears the stored `observed_power_state` (fail closed) instead of preserving
  a possibly stale `Running`; a fresh explicit adapter observation (including
  `Stopped`) updates it. The end-to-end test
  `chv-controlplane-service::tests::legacy_telemetry_fails_closed_and_reaches_agent_nmi`
  covers legacy telemetry -> CP admission -> real agent UDS NMI dispatch, the
  cleared-observation refusal, and `Stopped` refusal.
- Core-authority VMs skip the legacy adapter telemetry probe and report Core's
  persisted observed state (mapped to the wire vocabulary; `Unknown`/missing
  clears the CP observation) so the control plane never retains a stale
  `Running`. A failed legacy adapter probe refresh likewise records `unknown`
  (fail closed).
- Fresh NMI admission also requires `vm_observed_state.observed_at` to be no
  older than the 45-second inventory staleness bound; missing, stale,
  future-dated, or unparseable timestamps fail closed as
  `INJECT_NMI_VM_STATE_UNOBSERVED` without journaling. Future legacy telemetry
  timestamps are clamped to CP receive time before persistence; generation
  ACKs preserve prior `observed_at` and never create a power observation. Core
  runtime and the legacy handler prove live `Running` and send NMI atomically
  under the adapter per-VM lifecycle lock shared with pause/stop/delete, so a
  pause/stop winning the lock prevents the NMI with zero `vm.nmi` requests;
  live probe failures fail closed without durable mutation or adapter NMI
  calls. Core journal-only acceptance re-checks the NMI predicate inside the
  store transaction. Deferred NMI recovery failures in the orchestrator are
  logged and retained without aborting the tick's reaper, liveness, or claim
  work.
- Legacy lifecycle transitions (`create_vm`, `apply_vm_desired_state`,
  reconciliation start/stop/recovery/delete, migration pause/resume/mark-running
  /abort-delete, lease-loss pause/stop, and direct start/stop/reboot/pause/
  resume/delete/NMI/resize/power-button/snapshot/restore handlers) serialize on
  the shared per-VM lifecycle lock and update observed power evidence under that
  lock so NMI cannot race an in-flight transition.

## Final workspace validation

After the final independent re-review returned `NO FINDINGS` across High,
Medium, and Low, the complete repository gates passed:

| Command | Result |
|---------|--------|
| `cargo fmt --all -- --check` | clean |
| `cargo build --workspace` | passed |
| `cargo clippy --workspace -- -D warnings` | passed |
| `cargo nextest run --workspace --no-fail-fast` | 6978 passed, 33 skipped, 0 failed |
| `cargo test --workspace --doc` | passed |
| `python3 tests/test_cellhv_core_architecture.py -q` | 57 passed |
| `python3 tests/test_migrations_immutable.py -q` | 15 passed |
| `cd ui && npm run check` (Node v22.17.0) | size guard + svelte-check 0 errors/0 warnings |
| `cd ui && npm test -- --run` | 190 files, 1789 tests passed |
| `cd ui && npm run build` | passed |
| `cd ui && PLAYWRIGHT_PORT=4174 npx playwright test tests/e2e/lifecycle-actions.spec.ts -g "VM detail More actions"` (Node v22.17.0) | 1 passed |

The full workspace run covers the required NMI test suites
(`chv-agent-runtime-ch` NMI, `chv-controlplane-service` NMI, Core operations
and store NMI tests, and CLI/BFF/UI contracts).

## Explicit non-claims

- Lab evidence only on the pinned CH v53.0 binary, host kernel, guest kernel,
  and Ubuntu cloud image recorded above; no other hypervisor version, guest
  OS/kernel, or host is qualified by this run.
- No full-stack `chvctl -> BFF -> CP -> agent/Core -> CH` NMI run was
  performed; the primary run covers the real process adapter + Core runtime +
  durable Core authority/journal, with no BFF/audit id. BFF, CLI, and CP paths
  are covered by tests only here.
- No kdump/crash-kernel recovery guarantee; no claim that the guest survives,
  crashes deterministically on other kernels, or is automatically recovered.
- No change to desired power state or lifecycle was tested live beyond the
  durable-state equality assertion; unit tests cover journal-only/no-state
  mutation behavior.

## Cleanup

The primary qualification harness force-stopped its adapter-tracked VM, and
the adapter runtime directory and writable image copy under
`/tmp/opencode/qual-1249-live` were removed after evidence capture; the source
assets under `/tmp/opencode/qual-1250` and `/tmp/opencode/qual-1251` were not
modified. The supporting direct-CH qualification Cloud Hypervisor process
(PID 2166900), its launch shell (PID 2166898), and the serial drain reader
(PID 2166897) were terminated; sockets and the writable guest image copy were
removed after capture.
