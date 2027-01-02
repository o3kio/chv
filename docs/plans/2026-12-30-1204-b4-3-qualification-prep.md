# B4.3 nested-KVM live-compute qualification preparation plan (#1204)

**Status:** docs-only qualification preparation (2026-12-30). This document
does not run, approve, qualify, enable, advertise, close, re-pin, or release
any capability or issue. B4.3 has **not** been run.

**Baseline:** branch `docs/1204-b4-3-qualification-prep` at
`origin/main@53b1fa23` (merge of PR `#1382`, the B4.2 live-compute
implementation). Nothing in this preparation slice changes production code,
proto/generated Rust, migrations, capability tokens, support/status matrices,
release docs, or evidence status.

**Authoritative inputs:** [ADR-052](../specs/adr/052-live-vm-cpu-memory-hotplug-reservations.md),
the [gap-closure and implementation-progress plan](2026-12-30-gap-closure-and-implementation-progress-plan.md)
(§W10, §4.1–§4.2), the
[claim approval and qualification plan](2026-12-30-claim-approval-and-qualification-plan.md)
(§1.2, Q6/Q8, §5.3), the
[Wave 11 B4.2 implementation plan](2026-12-29-wave11-1204-b4-2-implementation-plan.md),
and the [Core native API contract](../specs/cellhv-core-native-api-v1.md).
Evidence shape follows the provenance conventions in
[`streamed-image-upload-1208.md`](../evidence/streamed-image-upload-1208.md).

## 1. Purpose, current truth, and non-claims

This plan is the bounded preparation package for the **B4.3 nested-KVM
qualification** slice of `#1204`. It defines the prerequisites, exclusive-lab
coordination, pinned inputs, live scenario matrix, expected observable
outcomes, forbidden outcomes, evidence/run-id/archive conventions, and the
exact commands a future qualification operator will run after the blocking
prerequisites are separately reviewed and approved.

### 1.1 Explicit non-claims

- B4.3 nested-KVM/guest qualification is **not run** by this PR.
- This PR makes **no** qualification, approval, enablement, closure,
  compatibility-matrix, support-status, pin, or release-status claim/change.
- **B4.4 remains gated.** There is no capability token, operator flag, CP/BFF
  live flow, UI control, or CLI live-compute resize flow.
- No `live-update-vcpus`, `live-update-memory`, or method-qualified token is
  advertised or enabled. `HostCapabilities.live_update_vcpus` and
  `HostCapabilities.live_update_memory` remain `false`.
- No claim is made for host overcommit/guaranteed backing, shrinking,
  `virtio-mem`, migration of reservation-bearing or pending-resize VMs,
  snapshot/restore live-compute support, or guest utilization from host
  `vm.info` alone.
- Automated B4.2 tests are necessary regression evidence, **not** live
  qualification and not guest-online proof.

### 1.2 Verified baseline implementation state

The following fields and default-off gates exist at this baseline:

| Surface | Exact field / seam at baseline | Default and wiring | Effect at production defaults |
|---|---|---|---|
| Proto inventory | `NodeInventory.compute_reservation_support = 22`; `NodeInventory.cpu_topology_inventory = 23`; `NodeInventory.live_compute_update_support = 24` in `proto/controlplane/control-plane-node.proto` | Field `24` is an internal bool, not a compatibility token. `InventoryReporter.live_compute_update_support` defaults `false`; production `cmd/chv-agent` sets `compute_reservation_support(true)` but does not set live support `true`. | No positive live-support report from production binaries. |
| Proto resize | `ResizeVmRequest.desired_vcpus = 4`, `desired_memory_bytes = 5`, `desired_balloon_bytes = 6`, `expected_generation = 7` | Additive field `7`; live path requires positive matching generation, stopped compatibility enforces when present. | No public CP/BFF live route opens it. |
| Core authority | `OperationService.live_compute_update_support`; setter `set_live_compute_update_support` | Default `false`; only tests call the setter `true`. | Running compute update refuses before journaling with `LIVE_COMPUTE_UPDATE_SUPPORT_UNPROVEN`. |
| Executor | `JournalExecutor.live_compute_update_support`; setter `set_live_compute_update_support` | Default `false`; internal seam only. | Re-checks under claim and refuses without runtime dispatch. |
| Runtime Core | `CloudHypervisorCoreRuntime.live_compute_update_support`; `with_live_compute_update_support` / `set_live_compute_update_support` | Default `false`; internal seam only. | Refuses live core runtime dispatch without VMM side effect. |
| CH adapter | `ProcessCloudHypervisorAdapter.live_compute_granularity_proven`; `with_live_compute_granularity_proof` | Default `false`; only tests opt in `true`; live path refuses with `LIVE_COMPUTE_UPDATE_GRANULARITY_UNPROVEN`. This is a boolean seam, **not** a measured alignment validator. | No production alignment/rounding path exists; positive live growth cannot proceed. |
| CP support fence | `NodeLiveComputeUpdateSupportCache` (process-local) and `with_live_compute_update_support_gate` in `chv-controlplane-service` | Gate defaults `false`; `cmd/chv-controlplane` bootstrap wires only the shared process-local cache. Public CP compute resize still unconditionally requires stopped VM. | CP live support proof is absent; public CP running resize refuses stopped-only before journaling/dispatch. |
| Core API CAS | Native `PATCH /v1/vms/{id}` requires quoted positive `If-Match`; body `{request_id, definition}`; `Idempotency-Key`; durable op id `native:v1:{request_id}` | Stale version is HTTP 412 before journaling; malformed/missing `If-Match` is HTTP 400. Production socket is `/run/chv/core/core-v1.sock`; the qualification deployment maps it to `${QUAL_AGENT_DIR}/core.sock`. | CAS is enforced; live compute still refused by the default-off Core gate. |
| Progress/result events | `operation.live_compute.progress` (`schema_version = 1`, `dimension` = `cpu`/`memory`, `phase` = `send`/`verified`/`ambiguous`, `target`, `observed`, `attempt`, optional `error_code`/`reason`) and `operation.live_compute.result` (`phase` = `partial`/`ambiguous`/`converged`, `confirmed_dimensions`, checked `targets`, `attempt`) | Durable JSON operation events with deterministic IDs under the existing event store; no migration. Only validated result `converged` is terminal. | Per-dimension progress and pending/migration fences are test-proven; not yet live-qualified. |
| Migration/snapshot fences | Reservation-bearing or pending-resize/live-progress migration refuses `COMPUTE_RESERVATION_MIGRATION_UNSUPPORTED` before journaling; restore/persisted config mismatch refuses `COMPUTE_RESERVATION_CONFIG_MISMATCH`; CP/BFF reservation create refuses `COMPUTE_RESERVATION_DURABLE_CARRIER_UNAVAILABLE` | Fail-closed preserved from B4.1/B4.2. | No reservation-bearing migration or CP durable carrier support is opened. |

**Consequence:** current production-default binaries have **no enablement
path** for a positive B4.3 live-compute run. A future qualification attempt
must not patch binaries/seams ad hoc, set a hidden flag, or use direct
Cloud Hypervisor `resize_vm` compatibility to simulate one. The positive
B4.3 matrix rows are therefore **BLOCKER** until the separately reviewed
prerequisites in §2.1 land; only the production-default refusal/non-advertise
checks in S0 can pass on the current candidate bytes.

## 2. Prerequisites, exclusivity, provenance, and stop conditions

### 2.1 Blocking preconditions for a positive B4.3 run

These are prerequisites, not work performed by this docs-only PR:

1. **QP-1 — Reviewed enablement path for qualification.** A separate reviewed
   change must provide an explicit, default-off, non-advertised internal way
   for the exact candidate build to enable the B4.2 gates (Core, executor,
   runtime, CP support cache/gate as needed) for the lab run, without adding a
   public token, UI/CLI flow, `HostCapabilities` flip, or production default.
   Record the prerequisite PR/commit and resulting candidate tree. If no such
   path is approved, positive rows remain BLOCKER; do not inject flags into
   the candidate or mutate the DB to bypass fences.
2. **QP-2 — Pinned granularity/alignment.** The current runtime only checks
   the boolean `LIVE_COMPUTE_GRANULARITY_UNPROVEN` gate; there is no measured
   block-size validation or silent-rounding implementation. B4.3 must record
   the pinned CH/guest memory block size from the guest
   (`/sys/devices/system/memory/block_size_bytes`), choose only aligned
   targets, and land (in a reviewed follow-up) validation that rejects
   unaligned targets rather than rounding. CPU growth must remain within
   immutable `max_vcpus` and preserve topology. Until the pin and validator
   exist, S2–S8 positive rows are BLOCKER; exploratory measurement is not
   qualification.
3. **QP-3 — Reservation-bearing VM path and CP scope.** CP/BFF
   reservation-bearing create is deliberately refused at this baseline with
   `COMPUTE_RESERVATION_DURABLE_CARRIER_UNAVAILABLE` (no durable CP carrier,
   public CP compute resize remains stopped-only). Maintainers must either
   approve a reviewed additive carrier/route for CP-orchestrated B4.3
   scenarios or explicitly bound B4.3 to a Core-native only lab scope and
   record that CP/BFF snapshot/migration/live scenarios are BLOCKER/not
   claimed. Never bypass CP or fabricate DB rows to make a CP path appear
   qualified.
4. **QP-4 — Pinned guest matrix and online policy.** Pin the exact guest
   image digest (stock cloud image plus deterministic build recipe and
   resulting patched image digest), kernel version, kernel cmdline, and
   CPU/ACPI-memory online policy. `patch-guest-image.sh` currently patches
   GRUB root/initrd only and does **not** add `memhp_default_state=online` or
   equivalent udev policy. If the pinned guest does not auto-online ACPI
   memory/CPUs, record FAIL/BLOCKER for guest-online qualification; do not
   restart/retry the host blindly and do not call host `vm.info` guest proof.
5. **QP-5 — Reviewed live fault injection for partial/lost-reply/config
   ambiguity.** Hermetic B4.2 tests use mock adapters/injected failures; no
   production fault seam exists for the live matrix. A reviewed lab-only
   harness (timeout/connection drop, controlled agent kill between
   VMM-observed apply and verified event, or equivalent) must be approved and
   hashed. If unavailable, S7/S8 sub-rows are BLOCKER, not PASS from fake
   tests. Never patch the candidate binary or harness to convert a failure to
   pass.
6. **QP-6 — Second node/CP full-stack boundary for S10/S11.** Snapshot/restore
   and cross-host migration fail-closed evidence must use the reviewed lab
   topology. If the CP path/carrier or second node is unavailable, record
   BLOCKER; do not claim snapshot/migration support from automated tests.
7. **QP-7 — Entry gates already satisfied.** B4.2 automated gates, high-risk
   disclosure, and independent review to `NO FINDINGS` (or recorded
   disposition) must be on record. This prep document does not substitute for
   G0–G4 approval or an exclusive lab slot.

### 2.2 Exclusive lab coordination (W1.3 status)

- **Status update (2027-01-01):** W1.3/Q1 live evidence on `1efaf7d0` merged
  in PR `#1428`; exercised narrowed Core-managed shared-storage scope PASS, but
  W1.3/Q1 remains NOT QUALIFIED pending G1/G2/G3/D1 and advisory-discharge
  exit criteria (see
  [`2027-01-01-1246-d1-approval-decision-request.md`](2027-01-01-1246-d1-approval-decision-request.md)).
  No default W1.3 rerun is scheduled; if review requires a bounded W1.3 rerun,
  it retains lab priority. **Exclusive live lab rule:** do not schedule a
  concurrent B4.3 live leg, or any other live leg, without explicit exclusive
  `/dev/kvm` and deployment-root coordination. Record the coordinator,
  reservation window, host identity, deployment root, and confirmation that
  no other live leg or CH/QEMU workload is active.
- Use a clean, fixed candidate checkout/worktree and a root-owned qualification
  root (`CHV_QUAL_ROOT`, default `/var/lib/chv-qual`) with no chv/group/other
  writable ancestor. Reserve a unique deployment root per attempt.
- Build only with the standard locked release profile:
  `cargo build --release --workspace --locked`. No temporary lockfile
  normalization, diagnostic flags, host-side workarounds, `--seccomp false`,
  `log`/`errno` seccomp modes, plaintext fallback, new node port, or trust
  downgrade. Keep default seccomp on every Cloud Hypervisor invocation.
- Pin and record:
  - candidate branch/commit/tree and clean-worktree proof;
  - SHA-256 of every staged binary (`chv-controlplane`, `chv-agent`,
    `chv-stord`, `chv-nwd`, `chvctl`) and `CANDIDATE_SHA`;
  - Cloud Hypervisor v53.0 SHA-256
    `448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc`;
  - firmware `ch-97eeb7b09` `CLOUDHV.fd` size `4194304`, SHA-256
    `dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624`;
  - stock guest image SHA-256 via explicit `GUEST_SHA256` (the script does
    not digest-pin the guest by default), plus patched guest build recipe and
    output SHA-256;
  - hashes of `deploy.sh`, `env-preflight.sh`, `lib.sh`, `host-safety.sh`,
    the reviewed B4.3 harness, and any guest helper/scripts.
- Capture a host guard **before and after** every attempt: host identity,
  `uname`/kernel, `/proc/version`, `/dev/kvm`, CH/firmware/guest hashes,
  baseline links and nftables tables, CH processes, managed-unit/process
  residue check, and deployment-root listings. Record archive path, file
  hashes, commands, durations, and result totals.

### 2.3 Stop conditions and preserved failed attempts

Stop the current leg immediately and record the attempt as FAIL/STOP (never
delete or overwrite it) if any of the following occurs:

| Stop condition | Required action |
|---|---|
| Lab exclusivity lost; another live leg, CH/QEMU VM, or host change is active | Stop before mutating; record coordinator/host state; reschedule. |
| `/dev/kvm` missing; host guard baseline dirty; host guard after run differs with leaked links, nft tables, processes, or deployment residue | Stop; capture diff and host state; clean only through the documented disposable-lab teardown; do not edit evidence to hide residue. |
| Candidate dirty/unexpected commit; binary/firmware/guest/harness hash mismatch; non-locked or non-release build; debug/unsafe seccomp or trust workaround | Stop before boot/update; preserve provenance mismatch; fix via reviewed build only. |
| Baseline guest fails to boot or online baseline CPUs/memory; VMM reservation does not match persisted config; reservation fields stripped or silently changed | Record FAIL/BLOCKER; no live growth attempt; preserve config/guest logs. |
| Unexpected CH restart/respawn, guest reboot/panic/OOM, host `MemAvailable` below the declared safety floor, or host memory pressure process unsafe | Stop pressure/update, preserve kernel/CH/guest logs and host samples; do not silently restart or retry as pass. |
| Any forbidden outcome in §3 (e.g. over-ceiling/shrink accepted, `virtio-mem` selected/fallback, migration journaled/staged, reservation mismatch accepted, duplicate resend after send/ambiguous, success reported while unresolved) | Record FAIL; preserve the failed attempt tree and DB/artifacts; open/track the defect; never patch the evidence binary/harness to turn it into pass. |
| Secret/credential material appears in logs or archive; default-off token/capability becomes advertised/true | Stop; preserve the attempt with restricted handling; report immediately; do not publish raw secret material. |

Failed attempts are archived in full (`result-summary`, logs, DB/artifact
hashes, host guards, provenance) with the exit code and failure class. A retry
gets a new attempt/run ID; the earlier failure remains linked and counted.

## 3. B4.3 nested-KVM live matrix

### 3.1 Matrix conventions

For every scenario record:

- **Verdict:** `PASS` (expected behavior + guest/host evidence + no forbidden
  outcome), `REFUSAL` (expected typed fail-closed refusal with exact code/event
  and proven no side effect; not a capability pass), `FAIL` (wrong/forbidden
  behavior, guest-online failure, or missing required artifact), or `BLOCKER`
  (prerequisite/fault seam/topology unavailable; no verdict).
- **Evidence:** exact attempt ID, UTC timestamps, command/exit code,
  `vm.info`/persisted `vm-config.json` hashes, operation/event IDs and payload
  hashes, guest command output, CH PID/start-time, host guard before/after,
  DB/artifact hashes, and any preserved failed attempt.
- **Baseline shape:** unless a reviewed prerequisite changes it, use a
  disposable ACPI-reserved VM with e.g. `vcpus=2`, `memory_bytes=1 GiB`,
  `max_vcpus=4`, `max_memory_bytes=2 GiB`,
  `memory_hotplug_method="acpi"`; choose the exact memory targets after
  measuring the pinned guest's memory block size and record them in the run
  manifest. Current validation requires **strict positive headroom**: live
  targets must remain strictly below the immutable `max_vcpus` /
  `max_memory_bytes` ceilings (target `>=` ceiling refuses
  `LIVE_COMPUTE_UPDATE_OUT_OF_RESERVATION`). A target is never silently
  rounded.
- **Guest observation channel:** use the reviewed qualification guest
  console/SSH channel and record the channel and commands. Host `vm.info` is
  never guest-online proof.

Guest commands to capture before/after each relevant scenario (exact text,
run inside the guest and save output verbatim):

```bash
uname -a; cat /proc/cmdline
nproc; getconf _NPROCESSORS_ONLN
awk '/^processor/{n++} END{print n+0}' /proc/cpuinfo
cat /sys/devices/system/cpu/online
cat /sys/devices/system/memory/block_size_bytes
awk '/^MemTotal:/{print $2" kB"}' /proc/meminfo
for f in /sys/devices/system/memory/memory*/state; do printf '%s ' "${f%/*}"; cat "$f"; done | sort
```

### 3.2 Scenario matrix

| ID | Scenario | Primary verdict focus |
|---|---|---|
| S0 | Production-default refusal and non-advertisement | REFUSAL/PASS only if gates/tokens stay off and no side effects |
| S1 | Reserved ACPI baseline create/boot and guest baseline | PASS/REFUSAL; proves reservation plus guest online baseline |
| S2 | CPU growth, guest online/enumeration, ceiling/shrink refusal | PASS/REFUSAL; guest `nproc`/`/proc/cpuinfo` proof |
| S3 | ACPI memory growth, block alignment, guest online/MemTotal/ceiling | PASS/REFUSAL; guest `/proc/meminfo` and block states |
| S4 | Combined CPU+memory growth ordering and per-dimension persistence | PASS/REFUSAL; durable progress order and readback |
| S5 | No-op, replay, and retry idempotence | PASS/FAIL; no duplicate operation/side effect |
| S6 | CAS (`If-Match` / `expected_generation = 7`) | REFUSAL/PASS/BLOCKER for gRPC surface |
| S7 | Partial progress, bounded host memory pressure, retry | REFUSAL/PASS; no overcommit, no resend of verified CPU |
| S8 | Lost reply / ambiguous / config-write ambiguity | REFUSAL/PASS/BLOCKER for fault seam |
| S9 | Explicit stop/start reservation preservation | PASS/FAIL; reservation and current values preserved |
| S10 | Snapshot/restore preservation and mismatch fail-closed | PASS/REFUSAL/BLOCKER; no new snapshot claim |
| S11 | Cross-host migration fail-closed (converged and pending) | REFUSAL/BLOCKER; no journal/ticket/staging |
| S12 | `virtio-mem` separate/unqualified rejection | REFUSAL/PASS; no fallback or claim |
| S13 | Old-agent support withdrawal / pending-resize / CP fence verification | REFUSAL/PASS/BLOCKER; automated vs live distinction |

### S0 — Production-default refusal and non-advertisement

- **Preconditions:** clean production-default candidate binaries (no QP
  enablement); one running VM reachable through Core native API/CP; exact
  candidate/host hashes recorded.
- **Steps:** (1) `GET /v1/host/capabilities` from Core API and record
  `live_update_vcpus`/`live_update_memory`. (2) Record operation/event counts,
  CH PID/start-time, and `vm-config.json` hash. (3) Submit a running compute
  change through native `PATCH /v1/vms/{id}` with current quoted `If-Match`
  and a fresh `request_id`/`Idempotency-Key`; also submit a public CP/BFF
  `chvctl vm resize` against the running VM. (4) Re-read VM, operations,
  events, config, CH process, and guest state. (5) Run the no-token/UI/CLI
  checks in §5.3.
- **Expected observable outcome:** capabilities flags both `false`; native
  live change refuses with `LIVE_COMPUTE_UPDATE_SUPPORT_UNPROVEN` before
  journal/event/config/VMM side effect; public CP running resize refuses
  stopped-only before journaling/dispatch; no token/UI/CLI control exists;
  VM remains Running with unchanged CH PID/config/guest.
- **Forbidden outcomes:** any capability `true`; live update accepted or
  journaled; CH `/vm.resize` call; implicit restart; token/UI/CLI enablement;
  refusal after journaling/side effect.
- **Required artifacts/recording:** capabilities JSON, PATCH/CLI responses,
  operation/event lists before/after, config hash, CH PID/cmdline, `rg`/help
  output, full source/default/non-claim check log. Record REFUSAL/PASS for
  production-default refusal; FAIL on any side effect or advertisement.

### S1 — Reserved ACPI baseline create/boot and guest baseline

- **Preconditions:** QP-1..QP-4 satisfied; reviewed reservation create route
  (Core native or approved carrier) available; pinned guest; exclusive host.
- **Steps:** (1) Create reserved definition with `max_vcpus=4`,
  `max_memory_bytes=2 GiB`, `memory_hotplug_method="acpi"`; record accepted
  response/resource version. Attempt invalid create variants: zero headroom
  (`max_vcpus == vcpus`, `max_memory_bytes == memory_bytes`), and `virtio-mem`
  (separate S12). Also record what an unreserved legacy create does (it remains
  a legacy/non-live VM and must later refuse live update with
  `LIVE_COMPUTE_UPDATE_RESERVATION_REQUIRED`). (2) Start through the approved
  lifecycle surface (Core native power actions are structured unsupported; use
  BFF/`chvctl` only when the reservation-bearing VM is visible through CP, and
  record BLOCKER if QP-3 prevents that); wait for guest boot/logind. (3)
  Inspect CH `vm.info`, persisted `vm-config.json`, CH cmdline/PID, and guest
  baseline commands. (4) Record block size bytes and select aligned future
  targets.
- **Expected observable outcome:** create accepts valid reserved spec and
  refuses zero-headroom and `virtio-mem` specs before side effects (and the
  CP/BFF route without a reviewed durable carrier refuses
  `COMPUTE_RESERVATION_DURABLE_CARRIER_UNAVAILABLE`); an unreserved legacy
  definition is not live-update-eligible and any live attempt refuses
  `LIVE_COMPUTE_UPDATE_RESERVATION_REQUIRED`; CH `vm.info`
  shows `boot_vcpus` matching current, `max_vcpus` reservation, memory `size`,
  explicit `hotplug_method=Acpi`, positive `hotplug_size` equal to ceiling
  minus base, and no `hotplugged_size`; persisted config matches reservation;
  guest boots and reports baseline CPUs/memory; no implicit restart.
- **Forbidden outcomes:** accepted zero-headroom/virtio-mem create; treating an
  unreserved legacy create as live-update-eligible; reservation invented or
  stripped; missing/zero `hotplug_size`; `hotplugged_size` with ACPI; host
  `vm.info` assumed to prove guest online; config/CH mismatch.
- **Required artifacts/recording:** create responses/refusals, full definition
  and config JSON, CH `vm.info`, process cmdline/maps/seccomp evidence, guest
  baseline logs and system/memory outputs, selected target manifest. Record
  PASS only when both host config and guest baseline pass; else FAIL/BLOCKER.

### S2 — CPU growth, guest online/enumeration, ceiling/shrink refusal

- **Preconditions:** S1 PASS; QP-1/QP-2; reviewed API route with CAS; guest
  CPU online policy pinned.
- **Steps:** (1) Read current VM version, CH PID/start-time, guest CPU state.
  (2) Native `PATCH`/approved route to `vcpus=3` (within `max_vcpus=4`) with
  current quoted `If-Match` and fresh request ID/key; wait operation terminal;
  capture durable events and post-state. (3) Run guest CPU commands. (4)
  Attempt target `vcpus=4` (`>= max_vcpus`, strict headroom) and target
  `vcpus=2` (shrink) with fresh CAS; record typed refusals and prove no
  operation/event/CH/config side effect.
- **Expected observable outcome:** CPU dimension `send` then `verified` with
  observed/target 3; CH PID unchanged and `boot_vcpus=3`, `max_vcpus=4`;
  persisted config readback has current `boot_vcpus=3` and reservation
  preserved; guest `nproc`/online processors/`/proc/cpuinfo` observably
  increase to 3 without guest reboot; ceiling attempt refuses
  `LIVE_COMPUTE_UPDATE_OUT_OF_RESERVATION`; shrink refuses
  `LIVE_COMPUTE_UPDATE_SHRINK_UNSUPPORTED`; no unrequested memory change.
- **Forbidden outcomes:** CH restart/respawn or guest reboot; max/topology
  change; accepting `>= max_vcpus`; accepting shrink; duplicate CPU send;
  guest fails to online while row is marked guest PASS; silent rounding.
- **Required artifacts/recording:** before/after `vm.info`, config JSON hash,
  events with ids/payloads, CH PID/`/proc` state, guest outputs, refusal
  responses and no-side-effect snapshots. Record PASS only if guest online and
  host/persisted state both match; guest-online failure is FAIL/limitation,
  not a host retry pass.

### S3 — ACPI memory growth, block alignment, guest online/MemTotal/ceiling

- **Preconditions:** S1/S2 baseline as applicable; QP-2 pinned block size and
  reviewed alignment validation; pinned guest ACPI memory online policy;
  enough safe host free memory (no pressure leg here).
- **Steps:** (1) Record guest `block_size_bytes`, current `MemTotal`, online
  memory block states, CH `vm.info` `size`/`hotplug_size`, persisted config.
  (2) Select an aligned target strictly below `max_memory_bytes` (e.g. one or
  more measured blocks above base); issue memory PATCH with CAS; wait terminal
  and collect events/config/guest output. (3) Attempt an unaligned target
  (exact value chosen just off a measured block boundary) with fresh CAS;
  attempt target `>= max_memory_bytes`; attempt shrink; attempt reservation
  field change/`memory_hotplug_method` change. (4) Verify typed refusals and
  no side effects.
- **Expected observable outcome:** memory progress `send`/`verified`;
  `vm.info` `size` equals aligned target, `size + hotplug_size` still equals
  the immutable ceiling (so ACPI `hotplug_size` decreases to the remaining
  headroom and remains positive), ACPI method unchanged, no `hotplugged_size`;
  persisted config preserves the ceiling/reservation and readback current
  memory with recalculated positive `hotplug_size`; guest `/proc/meminfo`
  `MemTotal` increases by the expected block-adjusted delta and newly exposed
  memory blocks are online; unaligned target refused by the reviewed alignment
  validator before send; over-ceiling
  `LIVE_COMPUTE_UPDATE_OUT_OF_RESERVATION`; shrink
  `LIVE_COMPUTE_UPDATE_SHRINK_UNSUPPORTED`; reservation/method changes refused
  immutably (`LIVE_COMPUTE_UPDATE_RESERVATION_MISMATCH` /
  `LIVE_COMPUTE_UPDATE_METHOD_UNSUPPORTED` as applicable).
- **Forbidden outcomes:** rounding/accepting unaligned target; maximum-memory
  ceiling mutation or losing positive ACPI headroom; `hotplugged_size` with
  ACPI; guest MemTotal unchanged while claiming guest-online PASS; host
  overcommit claim; host crash/OOM.
- **Required artifacts/recording:** guest block size and memory block output,
  before/after `MemTotal`, `vm.info`, config, events, refusals, host memory
  samples. Record PASS only with guest online proof and alignment evidence;
  otherwise FAIL/BLOCKER.

### S4 — Combined CPU+memory growth ordering and per-dimension persistence

- **Preconditions:** S1–S3 baseline; both targets aligned/within reservations
  and strictly below ceilings; QP-1/QP-2.
- **Steps:** (1) From below-target baseline (e.g. after a fresh reserved VM
  boot), issue one combined compute update raising CPU and memory. (2) Capture
  durable event order, per-dimension config rewrites/readbacks, CH PID/state,
  and guest post-state. (3) Verify only changed dimensions were sent (record
  request-body/log evidence through the reviewed harness; do not use a
  production binary patch).
- **Expected observable outcome:** CPU progress `send`/`verified` precedes
  memory `send`/`verified`; each confirmed dimension is persisted/readback
  verified before the next; final result is validated `converged` with both
  targets; CH PID unchanged; guest sees both new CPUs and memory; no implicit
  restart.
- **Forbidden outcomes:** memory sent before CPU; duplicate send of a verified
  dimension; `converged` before both verified/persisted; config readback
  skipped; guest reboot; CH restart.
- **Required artifacts/recording:** ordered events, config snapshots after
  each dimension, `vm.info`, guest output, CH PID. Record PASS/FAIL; missing
  request-capture mechanism is a BLOCKER only for that sub-claim, not a
  fabricated capture.

### S5 — No-op, replay, and retry idempotence

- **Preconditions:** S4 converged at target; QP-1/QP-2.
- **Steps:** (1) Record operation/event counts, CH PID/start-time, and config
  hash. (2) Submit a fresh same-desired update (current `If-Match`, new
  `request_id`/key) for the already-observed target; wait terminal. (3)
  Re-send the exact same `request_id`, `Idempotency-Key`, body, and
  `If-Match` and record disposition. (4) Try same request ID/key with a
  different body and confirm conflict/no side effect. (5) Re-read operations,
  events, config, CH PID, guest state.
- **Expected observable outcome:** same-desired update converges idempotently
  without `/vm.resize` and without duplicate progress/side effects; exact
  replay returns the same durable operation id with replay disposition and no
  second operation/event/VMM call; conflicting reuse fails closed with no side
  effect.
- **Forbidden outcomes:** second operation or repeated verified dimension;
  VMM resize call for no-op; replay dispatch; false convergence while an
  unresolved live-compute marker exists; wrong operation id.
- **Required artifacts/recording:** request/replay responses, operation/event
  lists/diffs, config hashes, CH PID, guest output. Record PASS/FAIL.

### S6 — CAS (`If-Match` and `expected_generation = 7`)

- **Preconditions:** S1; QP-1; native API available; reviewed gRPC
  qualification surface only if `ResizeVmRequest` is in scope.
- **Steps:** (1) Read VM resource version. (2) Issue a valid live update with
  quoted current `If-Match`; record accepted operation and new version. (3)
  Immediately issue another update with the now-stale quoted version and
  fresh request ID/key; expect HTTP 412. (4) Issue malformed/missing/zero/
  unquoted/leading-zero `If-Match` variants; expect HTTP 400 before
  journaling. (5) Issue two concurrent updates with the same observed
  `If-Match`; expect one accepted and one stale-412, with only one side
  effect. (6) On an approved core-managed gRPC route, verify
  `ResizeVmRequest.expected_generation = 7`: `Some(0)` returns gRPC
  `INVALID_ARGUMENT` (`expected_generation must be greater than zero`);
  missing generation on a live resize returns `FAILED_PRECONDITION` with a
  message containing `LIVE_COMPUTE_UPDATE_CAS_REQUIRED`; stale generation
  returns `FAILED_PRECONDITION` with a stale-generation message and
  `stale_generation` refusal metadata (not the CAS error code); all refuse
  before journaling, while positive matching succeeds. If no approved gRPC
  live route exists, record that sub-row BLOCKER rather than using direct
  legacy resize.
- **Expected observable outcome:** stale CAS has zero operation/event/config/
  VMM/guest side effect; malformed requests are HTTP 400; concurrency yields
  one winner; positive matching generation is enforced; no live update
  without CAS; gRPC zero, missing, and stale generation cases produce the
  distinct statuses/messages/metadata above before journaling.
- **Forbidden outcomes:** stale accepted; live update admitted without
  generation; two side effects from one generation; CAS refusal after
  journaling; using legacy direct `resize_vm` to bypass.
- **Required artifacts/recording:** HTTP statuses/bodies, version history,
  operation/event counts, config/CH hashes, concurrency logs, gRPC
  status/message/metadata if applicable. Record PASS/REFUSAL; mark gRPC-only
  gap BLOCKER.

### S7 — Partial progress, bounded host memory pressure, and retry

- **Preconditions:** S1–S4; QP-1/QP-2/QP-5; reviewed bounded host-pressure
  helper with explicit safety floor and kill/cleanup path; enough host memory
  to leave safe margin while making the target growth fail.
- **Steps:** (1) Record baseline host `MemAvailable`, guest CPU/memory, CH
  PID, config, and target (raise CPU and memory). (2) Start the reviewed
  pressure helper under a declared cap, monitoring `MemAvailable`; never cross
  the safety floor. (3) Issue combined growth with CAS; observe CH response
  and durable events. If the helper cannot safely produce a typed memory
  rejection, record BLOCKER; if the host threshold would be violated, stop and
  release pressure. (4) Capture typed failure (`VMM_RESIZE_REJECTED` or the
  expected reviewed pre-send partial seam), per-dimension progress and result,
  guest state, config/CH PID, host samples. (5) Release pressure and verify
  host recovery; issue a fresh retry operation with current `If-Match` and
  same desired target; capture events/side effects and guest final state.
- **Expected observable outcome:** host pressure is bounded and never OOMs
  host/guest; if CPU confirmed before memory fails, CPU progress is `verified`
  and memory is `ambiguous` (`VMM_RESIZE_REJECTED`) with non-terminal
  `ambiguous` result (or a reviewed test-seam `partial` result with one
  confirmed dimension), never success; no CH restart/guest reboot; retry
  inspects durable progress/live `vm.info`, skips already verified CPU (no
  duplicate CPU resize), applies remaining memory, persists/readbacks, and
  reaches validated `converged`; guest shows final CPU/memory; no overcommit
  claim.
- **Forbidden outcomes:** host/guest crash or OOM; pressure above safe floor;
  automatic retry/restart; resending CPU; reporting `converged` while memory
  ambiguous/unverified; treating pressure rejection as host overcommit
  policy.
- **Required artifacts/recording:** pressure helper command/config/cap/log,
  host `MemAvailable` samples, CH/guest logs, events/result, config/CH PID,
  retry evidence, guest outputs. Record REFUSAL/PASS for each expected step;
  pressure-unavailable is BLOCKER; any unsafe/forbidden outcome is FAIL/STOP.

### S8 — Lost reply, ambiguous outcome, and config-write ambiguity

- **Preconditions:** S1–S4; QP-1/QP-2/QP-5; reviewed fault-injection method
  (connection drop/timeout after send, controlled agent kill during the
  post-send/pre-verified window, or approved lab proxy). No production seam is
  assumed.
- **Steps:** (1) Record baseline events/config/CH PID and target. (2) Inject
  a post-send lost reply or controlled agent crash after CH accepts the resize
  but before the verified progress/config readback is durably recorded.
  (3) Observe durable `send` and `ambiguous` progress (expected code
  `VMM_RESIZE_OUTCOME_UNKNOWN` or the approved fault outcome), result
  `ambiguous`, and ensure the agent does not resend or restart the VM.
  (4) Restart/recover through the reviewed procedure; runtime must inspect
  `vm.info`/config, persist confirmed live pair, resolve only when observed
  equals target, and converge without a duplicate `/vm.resize`; if not at
  target, leave ambiguous/inspect-required until explicit retry. (5) If
  approved fault injection can fail persisted config rewrite/readback after
  VMM success, record `LIVE_COMPUTE_CONFIG_AMBIGUOUS` result ambiguity; no
  success until inspected/recovered.
- **Expected observable outcome:** durable progress sequence is
  inspectable/replay-safe; only validated result `converged` is terminal;
  no blind resend/lifecycle side effect; confirmed live value is persisted and
  read back before verification; ambiguous/partial events keep migration and
  mutation fences pending.
- **Forbidden outcomes:** resend after `send`/`ambiguous`; success from
  host-side apply without persistence/readback; implicit stop/restart/reboot;
  overwriting or deleting ambiguous evidence; treating malformed/unknown
  events as converged.
- **Required artifacts/recording:** fault injection command/log, agent/CH/
  guest logs, process PIDs/start-times, durable event sequence, config hashes
  before/after, introspection after restart/retry. Record REFUSAL/PASS;
  unavailable approved injection is BLOCKER.

### S9 — Explicit stop/start preservation

- **Preconditions:** S2/S3/S4 converged; proper graceful guest stop/start
  procedure from the qualification harness; QP-1/QP-2.
- **Steps:** (1) Record current guest/host state, config, reservation, CH PID.
  (2) Explicitly stop through the approved lifecycle surface (BFF/`chvctl` when
  the reservation-bearing VM is visible through CP; otherwise record BLOCKER
  under QP-3) and wait for VMM absence; capture exit/console evidence and
  persisted `vm-config.json`. (3) Explicitly start and wait for guest boot;
  record new CH PID/cmdline, `vm.info`, persisted config, and guest CPU/memory
  commands.
- **Expected observable outcome:** explicit stop cleanly retires VMM; persisted
  CH `vm-config.json` keeps confirmed current `cpus.boot_vcpus`/`memory.size`
  and the immutable vCPU ceiling `cpus.max_vcpus`, with explicit ACPI
  `memory.hotplug_method` and positive `memory.hotplug_size` recalculated as
  the immutable memory ceiling minus current `memory.size`; the memory ceiling
  is reconstructed as `memory.size + memory.hotplug_size` rather than stored
  as a `max_memory_bytes` key (the durable definition/reservation model
  carries `max_memory_bytes`); new start rebuilds CH with same
  reservation/current values and guest observes the grown CPU/memory; no
  reservation stripping or max reset to boot count. Refused/ambiguous updates
  in earlier rows did not trigger any implicit stop/start.
- **Forbidden outcomes:** reservation fields lost/altered; max reset to boot;
  hotplug region dropped; implicit restart during contrary scenario; host/
  guest boot failure hidden as pass.
- **Required artifacts/recording:** stop/start commands and responses, old/new
  CH PID/start-time/cmdline, config/reservation before/after, `vm.info`,
  guest outputs, console logs. Record PASS/FAIL.

### S10 — Snapshot/restore preservation and mismatch fail-closed

- **Preconditions:** reviewed lab topology/CLI/BFF path for snapshots; QP-3/
  QP-6; disposable reserved VM; no new snapshot support claim.
- **Steps:** (1) Record reserved VM state/config and snapshot inputs. (2)
  Attempt the supported snapshot/restore flow on a disposable reserved VM;
  record status/artifact paths/hashes and any typed refusal. (3) If a
  supported restore path exists and succeeds, verify restored config/CH
  `vm.info` preserves the reservation and method, and guest/VM state matches
  the snapshot's documented capability. (4) If a reviewed disposable
  snapshot-fixture path exists, alter only a disposable copy to create a
  coherent but different reservation (`cpus.max_vcpus` and/or positive ACPI
  `memory.hotplug_size`, or the durable definition's `max_vcpus`/
  `max_memory_bytes`/method where that is the fixture input) and attempt
  restore; expect `COMPUTE_RESERVATION_CONFIG_MISMATCH` before any side
  effect (a fixture that instead changes persisted method to `virtio-mem`
  expects `COMPUTE_MEMORY_HOTPLUG_METHOD_UNSUPPORTED`). Note the persisted CH
  config has no `max_memory_bytes` key: its ceiling is reconstructed as
  `memory.size + memory.hotplug_size` and compared against the durable
  definition's `max_memory_bytes`. Never alter the canonical snapshot or
  production DB.
- **Expected observable outcome:** matching restore preserves reservation or
  the supported path records its existing typed refusal; any mismatch refuses
  before side effects with `COMPUTE_RESERVATION_CONFIG_MISMATCH`; no silent
  strip/ceiling rewrite or downgrade.
- **Forbidden outcomes:** reservation stripped/altered; mismatch accepted;
  guest/VMM side effects on refusal; claiming new live snapshot/restore
  support from this row; editing canonical evidence/DB to create a pass.
- **Required artifacts/recording:** snapshot/restore responses/status,
  artifact/config hashes, restored `vm.info`/guest output, mismatch refusal
  proof, side-effect snapshots. Record PASS/REFUSAL for preservation/refusal;
  absent supported public path or approved mismatch fixture is BLOCKER/
  explicit limitation, not a support claim.

### S11 — Cross-host migration fail-closed (converged and pending)

- **Preconditions:** two-node/full-stack lab or approved CP harness boundary;
  QP-3/QP-6; source VM reservation-bearing and, separately, a VM with
  non-terminal UpdateVm/live-compute progress.
- **Steps:** (1) Record source/CP migration rows, operation journal, events,
  tickets/leases/staging paths, VM config, CH PID, and source Running state.
  (2) Attempt cross-host migration of the reservation-bearing converged VM
  through the supported BFF/`chvctl`/CP flow. (3) Repeat for a VM with
  non-terminal pending-resize/live progress (`send`/`verified` without terminal
  `converged`, or result `partial`/`ambiguous`), using the reviewed fault/partial
  setup. (4) Re-read source and destination state and CP DB artifacts.
- **Expected observable outcome:** both attempts refuse before journaling,
  migration row/ticket/lease/destination staging/dispatch with
  `COMPUTE_RESERVATION_MIGRATION_UNSUPPORTED`; source VM remains Running with
  unchanged config/CH/guest; no destination VM/artifact; only a validated
  terminal `converged` result is non-pending in the shared predicate, while
  reservation-bearing migration still fails closed as designed.
- **Forbidden outcomes:** migration accepted/started; journal/ticket/destination
  staging created before refusal; reservation stripped/downgraded on
  destination; pending/malformed/unknown events treated as converged.
- **Required artifacts/recording:** migration request/response, journal/DB
  before-after dumps/hashes, ticket/lease/staging absence proof, source
  `vm.info`/config/CH PID, events. Record REFUSAL for fail-closed; missing
  second node/CP route/fault setup is BLOCKER.

### S12 — `virtio-mem` separate and unqualified

- **Preconditions:** S1 validation surface; no virtio-mem guest driver claim.
- **Steps:** (1) Attempt create and update with
  `memory_hotplug_method: "virtio-mem"` on disposable definitions through the
  reviewed route. (2) Record exact typed refusal and prove no VM/config/CH/
  journal side effect. (3) Confirm no ACPI matrix row silently selects or
  falls back to virtio-mem.
- **Expected observable outcome:** current baseline rejects `virtio-mem` at
  create/`ComputeSpec` validation with
  `COMPUTE_MEMORY_HOTPLUG_METHOD_UNSUPPORTED` and rejects a live `vm.info`
  observation of `virtio-mem` with `LIVE_COMPUTE_UPDATE_METHOD_UNSUPPORTED`
  before side effects. A live ACPI-to-virtio-mem update is also refused before
  side effects, with the exact code depending on the exercised path: the
  production default-off gate refuses with
  `LIVE_COMPUTE_UPDATE_SUPPORT_UNPROVEN`, while with the reviewed live seam
  enabled `validate_live_compute_transition` rejects the changed immutable
  method as `LIVE_COMPUTE_UPDATE_RESERVATION_MISMATCH` before the virtio-mem
  method check. Record the exact typed refusal for whichever path is
  exercised; ACPI remains explicit-only; virtio-mem stays separate/unqualified
  and requires its own future lane.
- **Forbidden outcomes:** accept virtio-mem or silently normalize/fallback to
  ACPI; use `hotplugged_size`; any virtio-mem support/qualification claim.
- **Required artifacts/recording:** request/refusal payloads, no-side-effect
  snapshots, grep/config proof. Record REFUSAL/PASS for rejection/non-claim.

### S13 — Old-agent support withdrawal, pending-resize, and CP fence

- **Preconditions:** production-default candidate plus reviewed qualification
  seam for CP internal support cache/dispatch recheck; optional old-agent
  binary pinned by hash if testing mixed nodes. If the CP live internal seam
  is not exposed in a reviewed lab build, live sub-rows are BLOCKER and rely
  on the automated tests below for code evidence only.
- **Steps:** (1) Verify inventory report absent/false field `24` clears/never
  creates support in `NodeLiveComputeUpdateSupportCache`; fresh false withdraws
  prior true; CP restart/stale report fails closed; no COALESCE. (2) Attempt a
  live intent under absent/false/stale/withdrawn support through the reviewed
  internal CP seam; expect typed refusal before journaling/dispatch and no
  agent wire request. (3) With an old-format agent binary, confirm it receives
  no live-intent wire request. (4) Create/retain non-terminal UpdateVm or live
  progress and attempt conflicting update/migration; expect
  `LIVE_COMPUTE_UPDATE_UNRESOLVED_PROGRESS` /
  `COMPUTE_RESERVATION_MIGRATION_UNSUPPORTED` before journal/side effect; only
  validated result `converged` makes a completed sequence terminal.
- **Expected observable outcome:** all absent/false/stale/restarted/withdrawn
  states fail closed; no wire dispatch to old agent; pending-resize fences
  hold; metadata/no-op cannot bypass unresolved progress; synthetic fresh
  positive report only satisfies the internal cache, never advertises a token.
- **Forbidden outcomes:** stale/withdrawn support accepted; wire request to
  old agent; cache retained/COALESCE after false or restart; pending treated
  terminal; token/capability created from inventory field.
- **Required artifacts/recording:** inventory reports/cache transition logs,
  wire-request absence capture, old-agent hash, operations/events, automated
  test logs, refusals. Record PASS/REFUSAL for live observations; otherwise
  record automated-only evidence and BLOCKER for live sub-claim.

## 4. Automated B4.2 gates already present vs live gaps

### 4.1 Existing automated evidence (not qualification)

Exact focused tests present at baseline (run them in a future change/lab
preflight; they were not run for this docs-only PR):

| Package | Test names / command to run later | What it proves / limits |
|---|---|---|
| `cellhv-core-types` | `b4_2_live_compute_progress_and_result_validation_and_pending_predicate`, `b4_2_live_transition_enforces_reservation_growth_acpi_and_headroom`; `cargo test -p cellhv-core-types b4_2_` | Event schema validation, only validated `converged` terminal, strict positive headroom, immutable reservation, ACPI growth, shrink/method/out-of-reservation refusals. Fake/model only. |
| `cellhv-core-store` | `b4_2_live_compute_events_reopen_pending_and_conflict_fail_closed`, `b4_2_update_vm_admission_blocks_pre_progress_window_without_side_effects`, `b4_2_nonterminal_partial_live_compute_rearms_reopens_and_keeps_history`; `cargo test -p cellhv-core-store b4_2_` | Durable event idempotency/reopen/pending/conflict, pre-progress admission, nonterminal partial history. No live guest. |
| `cellhv-core-operations` | `b4_2_live_compute_admission_gate_reservation_and_unresolved_refusals`, `b4_2_update_vm_admission_blocks_pre_progress_window_and_releases_after_terminal_convergence`, `b4_2_partial_live_compute_resolution_gate_historical_and_retry_semantics`; `cargo test -p cellhv-core-operations b4_2_` | Default-off gate, admission/CAS/unresolved-progress/immutability refusal, terminal recovery. No real VMM. |
| `cellhv-core-executor` | `b4_2_executor_rechecks_live_gate_and_runtime_support_under_claim`, `b4_2_executor_partial_live_compute_is_inspectable_retryable_and_only_converged_succeeds`, `b4_2_partial_retry_gate_withdrawal_and_preflight_refusal_stay_retryable`; `cargo test -p cellhv-core-executor b4_2_` | Claim-time gate/support recheck, partial/retry/terminal semantics, withdrawal/preflight retry. Fake runtime. |
| `cellhv-core-api` | `strict_preconditions_use_412_for_stale_versions`, `native_update_vm_persists_compute_only_and_rejects_immutable_changes`, `compute_reservation_create_fails_closed_without_internal_support`, `compute_reservation_create_update_preserve_if_match_and_reject_immutable_changes`; `cargo test -p cellhv-core-api strict_preconditions_use_412_for_stale_versions` (and each name) | Native API `If-Match` 412/400, idempotency/definition immutability, reservation fail-closed. HTTP fake authority, no VMM. |
| `chv-agent-core` | `b4_2_additive_proto_fields_round_trip_and_default_off`; `cargo test -p chv-agent-core b4_2_additive_proto_fields_round_trip_and_default_off` | Additive proto field `24` default false/round trip, no advertisement. No old-agent live run. |
| `chv-agent-runtime-ch` (process) | `b4_2_process_live_compute_gates_and_preflight_refuse_before_side_effects`, `b4_2_process_live_compute_orders_cpu_then_memory_and_persists_readback`, `b4_2_process_live_compute_skips_dimension_already_at_target`, `b4_2_process_live_compute_partial_stops_before_memory_send`, `b4_2_process_live_compute_lost_reply_ambiguous_then_inspect_without_resend`, `b4_2_process_live_compute_config_write_failure_after_vmm_is_operation_ambiguous`, `b4_2_process_live_compute_fully_at_target_is_idempotent_without_resize_call`; `cargo test -p chv-agent-runtime-ch b4_2_process_` | Adapter ordering/preflight/partial/lost-reply/config ambiguity/skip/no-op with mock CH API and temp configs. Does not exercise real CH/guest. |
| `chv-agent-runtime-ch` (runtime integration) | `b4_2_runtime_live_compute_default_gates_refuse_before_side_effects`, `b4_2_runtime_live_compute_converges_in_order_records_durable_events_and_replays_without_dispatch`, `b4_2_runtime_live_compute_partial_is_durable_and_retry_skips_verified_dimension`, `b4_2_runtime_live_compute_post_send_ambiguity_inspects_not_resends`, `b4_2_runtime_live_compute_operation_level_config_ambiguity_records_result_marker`, `b4_2_runtime_live_compute_same_desired_fully_observed_converges_without_dimension_dispatch`; `cargo test -p chv-agent-runtime-ch b4_2_runtime_` | Core runtime durable progress/result, replay/recovery, partial/ambiguity, same-desired no dispatch. Mock adapter/temp store; no real guest. |
| `chv-controlplane-service` | `b4_2_live_compute_support_cache_replaces_and_fails_closed`, `b4_2_live_compute_fence_requires_gate_and_fresh_positive_report`, `b4_2_live_compute_inventory_report_replaces_process_local_support_cache`, `b4_2_live_compute_cp_pre_dispatch_fence_refuses_before_journaling`, `b4_2_live_compute_dispatch_recheck_withdrawal_refuses_without_dispatch`; plus B4.1/restore regressions `compute_reservation_inventory_report_replaces_process_local_support_cache`, `compute_reservation_cp_migration_gate_refuses_durable_evidence_before_journaling`, `compute_reservation_cp_core_migration_gate_refuses_before_live_observation`, `compute_reservation_projected_maxima_are_charged_by_placement_without_overcommit`; `cargo test -p chv-controlplane-service b4_2_` and `cargo test -p chv-controlplane-service compute_reservation_` | CP process-local cache freshness/withdrawal, pre-dispatch no-wire refusal, migration fail-closed before journaling, reserved-maxima placement. Internal seam/tests, no live CP/BFF route. |
| Runtime restore regressions | `restore_snapshot_authority_bound_preserves_matching_reserved_configuration`, `restore_snapshot_authority_bound_refuses_reservation_mismatch_without_side_effects`, plus B4.1 reservation create/restore tests; `cargo test -p chv-agent-runtime-ch restore_snapshot_authority_bound` | Matching reservation preservation and mismatch `COMPUTE_RESERVATION_CONFIG_MISMATCH` without side effects. Artifact/unit tests, not live snapshot qualification. |

Future full repository gates before any lab use (also not run in this docs-only
PR) remain the repository ladder:
`cargo nextest run --workspace --no-fail-fast`, `cargo test --workspace --doc`,
`cargo clippy --workspace -- -D warnings`, `cargo build --release --workspace --locked`,
and `make docs-check`.

### 4.2 Gaps that require live evidence (cannot be closed by tests)

- Real pinned Cloud Hypervisor v53.0 + pinned guest boot: CPU hotplug guest
  online/enumeration (`nproc`, `/proc/cpuinfo`, sysfs online) and ACPI memory
  block online/`MemTotal` growth/alignment/ceiling; host `vm.info` alone is
  not sufficient.
- Actual measured `block_size_bytes` and reviewed alignment rejection rather
  than a boolean test seam; strict positive headroom behavior against real CH.
- Real host memory pressure/refusal without host OOM/overcommit; partial
  progress and explicit retry behavior on real CH/config readback.
- Real lost-reply/ambiguous/config-write failure injection through an approved
  lab mechanism; crash/restart inspection and no blind resend.
- Real explicit stop/start preservation of current and reservation fields;
  guest re-boot and resource visibility.
- Real snapshot/restore preservation/mismatch failure and real cross-host
  migration fail-closed before journaling/tickets/staging; no support claim
  from tests.
- Live old-agent/CP cache withdrawal and no-wire behavior if a reviewed CP
  seam exists; otherwise record BLOCKER and keep automated-only evidence.
- Live production-default non-advertisement (capabilities/tokens/UI/CLI) and
  no public CP/BFF live route. These checks are not qualification of live
  growth; they verify default-off truth.

### 4.3 Verification commands for CAS, progress, fences, and non-advertisement

Future preparation/lab preflight commands (do **not** run against a shared
host; none executed for this PR):

```bash
# Proto/field/default checks (source truth)
rg -n 'live_compute_update_support = 24|cpu_topology_inventory = 23|compute_reservation_support = 22' \
  proto/controlplane/control-plane-node.proto
rg -n 'expected_generation = 7' -B 6 -A 3 proto/controlplane/control-plane-node.proto
rg -n 'live-update-vcpus|live-update-memory|live_update_vcpus|live_update_memory' \
  proto crates cmd ui docs/specs/contracts docs/release || true

# Runtime capabilities over the qualification Core socket
CORE_SOCK="${QUAL_AGENT_DIR:?run under reviewed deploy map}/core.sock"
curl -sS --unix-socket "$CORE_SOCK" http://localhost/v1/host/capabilities \
  | tee "$ARCHIVE_ROOT/api/capabilities.json" \
  | jq -e '.live_update_vcpus == false and .live_update_memory == false'

# Native API CAS refusal check (stale If-Match must be 412 before journaling)
VM_ID="${VM_ID:?set disposable VM id}"
CURRENT_FILE="$ARCHIVE_ROOT/api/stale-current.json"
curl -sS --unix-socket "$CORE_SOCK" "http://localhost/v1/vms/${VM_ID}" \
  > "$CURRENT_FILE"
VER="$(jq -r '.resource_version' "$CURRENT_FILE")"
STALE_VER="$((VER + 1))"
STALE_NEXT="$((VER + 2))"
STALE_REQUEST_ID="b43-stale-${RUN_ID}"
STALE_BODY="$(jq -nc --arg rid "$STALE_REQUEST_ID" --argjson next "$STALE_NEXT" \
  --slurpfile cur "$CURRENT_FILE" \
  '{request_id:$rid,definition:($cur[0] | .resource_version=$next
    | .compute.vcpus=(.compute.vcpus + 1))}')"
printf '%s\n' "$STALE_BODY" > "$ARCHIVE_ROOT/api/stale-patch-request.json"
curl -sS -o "$ARCHIVE_ROOT/api/stale-patch.json" -w '%{http_code}\n' \
  --unix-socket "$CORE_SOCK" -X PATCH "http://localhost/v1/vms/${VM_ID}" \
  -H 'content-type: application/json' \
  -H "Idempotency-Key: ${STALE_REQUEST_ID}" \
  -H "If-Match: \"${STALE_VER}\"" \
  -d "$STALE_BODY"

# Event/operation inspection helper shape
REQUEST_ID="${REQUEST_ID:?set reviewed operation request id}"
curl -sS --unix-socket "$CORE_SOCK" \
  "http://localhost/v1/operations/native:v1:${REQUEST_ID}" \
  > "$ARCHIVE_ROOT/api/${REQUEST_ID}-operation.json"
EVENT_AFTER="${EVENT_AFTER:-0}"
curl -sS --unix-socket "$CORE_SOCK" \
  "http://localhost/v1/events?after=${EVENT_AFTER}&limit=1000" \
  | jq --arg op "native:v1:${REQUEST_ID}" \
    '[.[] | select(.operation_id == $op
      and (.kind | startswith("operation.live_compute.")))]' \
  | tee "$ARCHIVE_ROOT/api/live-compute-events.json"

# CLI has no live compute CAS/resize flow; record help text
XDG_CONFIG_HOME="$QUAL_CHVCTL_CONFIG_DIR" "$QUAL_CHVCTL" vm resize --help \
  > "$ARCHIVE_ROOT/api/chvctl-vm-resize-help.txt"
```

The stale-patch request above deliberately sends `If-Match: "${STALE_VER}"`
(`current + 1`, not the current version) while carrying a fresh body/version;
it must return HTTP 412 and leave operation/event/config/CH counts unchanged.
For a valid update, compute `definition.resource_version = current + 1` in the
same read-modify-PATCH transaction and use the current quoted `If-Match` plus a
fresh request ID/key as in §5.2. Review any `jq` shape against the deployed API
response before running; do not mutate the DB to force a result.

## 5. Future lab run commands and evidence convention (do not execute)

None of the commands in §5 were executed for this PR. They are the intended
future sequence after the QP prerequisites and an exclusive lab slot are
approved. Paths marked `[QP]` are prerequisites that must be added/reviewed
before execution; do not substitute an unreviewed local script or binary
patch.

### 5.1 Pinned build, staging, and deployment

```bash
set -euo pipefail
export CHV_QUAL_ROOT=/var/lib/chv-qual
export RUN_ID="$(date -u +%Y%m%dT%H%M%SZ)"
export ARCHIVE_ROOT="/tmp/opencode/qual-1204-b43-${RUN_ID}/full-${RUN_ID}"
mkdir -p "$ARCHIVE_ROOT"/{host,provenance,logs,api,guest,db,attempts}

# Run from a clean candidate checkout on the exclusively reserved lab host.
# env-preflight, guest patching, root-owned staging, and deploy need root;
# this block uses sudo for those privileged steps.
readonly PINNED_CH_SHA256='448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc'
readonly PINNED_FW_SHA256='dc2fc8f0e43b96712d9fccc52a3a5907696064123e1bc911d217addd3bef624'
readonly PINNED_FW_SIZE=4194304
readonly PINNED_STOCK_SHA256='<record 64-hex sha256 before run>'
readonly PINNED_PATCHED_SHA256='<record 64-hex sha256 before run>'
readonly PINNED_CANDIDATE_COMMIT='<record reviewed candidate commit sha before run>'

host_guard() {
  date -u +%FT%TZ
  id; uname -a; cat /proc/version
  ls -l /dev/kvm
  for f in /usr/bin/cloud-hypervisor "${CHV_QUAL_ROOT}/hypervisor-fw" \
    "${CHV_QUAL_ROOT}/images/noble-server-cloudimg-amd64.img" \
    "${CHV_QUAL_ROOT}/images/${GUEST_IMAGE:-noble-qual-patched.img}"; do
    if [ -e "$f" ]; then sha256sum "$f"; else echo "MISSING $f"; fi
  done
  pgrep -af '(^|/)cloud-hypervisor( |$)' || true
  pgrep -af '(^|/)(chv-agent|chv-controlplane|chv-stord|chv-nwd)( |$)' || true
  ip -o link show
  sudo nft list tables
  systemctl list-units --all --no-pager 'chv*' 2>/dev/null || true
  sudo find "${CHV_QUAL_ROOT}/deployments" -maxdepth 2 -mindepth 1 \
    -printf '%M %u:%g %p\n' 2>/dev/null | sort || true
}

# 1) Fast exclusive-lab gate before provisioning or boot
test -e /dev/kvm
test -z "$(pgrep -f '(^|/)cloud-hypervisor( |$)' || true)"

# 2) Environment, pinned stock guest, deterministic patched guest recipe [QP-4]
sudo env CHV_QUAL_ROOT="$CHV_QUAL_ROOT" \
  GUEST_IMAGE=noble-server-cloudimg-amd64.img \
  GUEST_SHA256="$PINNED_STOCK_SHA256" \
  ./scripts/integration/qual/env-preflight.sh
sudo env CHV_QUAL_ROOT="$CHV_QUAL_ROOT" \
  GUEST_IMAGE=noble-server-cloudimg-amd64.img \
  ./scripts/integration/qual/patch-guest-image.sh --force
export GUEST_IMAGE=noble-qual-patched.img
sha256sum "${CHV_QUAL_ROOT}/images/noble-server-cloudimg-amd64.img" \
  "${CHV_QUAL_ROOT}/images/${GUEST_IMAGE}" \
  | tee "$ARCHIVE_ROOT/provenance/guest.txt"
test "$(sha256sum "${CHV_QUAL_ROOT}/images/noble-server-cloudimg-amd64.img" \
  | awk '{print $1}')" = "$PINNED_STOCK_SHA256"
test "$(sha256sum "${CHV_QUAL_ROOT}/images/${GUEST_IMAGE}" \
  | awk '{print $1}')" = "$PINNED_PATCHED_SHA256"

# 3) Pinned pre-run host guard after provisioning, before build/deploy
host_guard | tee "$ARCHIVE_ROOT/host/pre-run.txt"
test "$(sha256sum /usr/bin/cloud-hypervisor | awk '{print $1}')" \
  = "$PINNED_CH_SHA256"
test "$(stat -c%s "${CHV_QUAL_ROOT}/hypervisor-fw")" -eq "$PINNED_FW_SIZE"
test "$(sha256sum "${CHV_QUAL_ROOT}/hypervisor-fw" | awk '{print $1}')" \
  = "$PINNED_FW_SHA256"
test -z "$(pgrep -f '(^|/)cloud-hypervisor( |$)' || true)"

# 4) Standard release build; no lockfile normalization or diagnostic flags
git status --short --branch | tee "$ARCHIVE_ROOT/provenance/worktree.txt"
git rev-parse HEAD | tee "$ARCHIVE_ROOT/provenance/candidate-commit.txt"
test -z "$(git status --porcelain)"
test "$(git rev-parse HEAD)" = "$PINNED_CANDIDATE_COMMIT"
cargo build --release --workspace --locked
sudo install -o root -g root -m 0755 target/release/chv-controlplane \
  target/release/chv-agent target/release/chv-stord \
  target/release/chv-nwd target/release/chvctl "$CHV_QUAL_ROOT/bin/"
printf '%s\n' "$(git rev-parse HEAD)" \
  | sudo tee "$CHV_QUAL_ROOT/bin/CANDIDATE_SHA" >/dev/null
sudo chmod 0644 "$CHV_QUAL_ROOT/bin/CANDIDATE_SHA"
sha256sum "$CHV_QUAL_ROOT/bin/"{chv-controlplane,chv-agent,chv-stord,chv-nwd,chvctl,CANDIDATE_SHA} \
  | tee "$ARCHIVE_ROOT/provenance/binaries.sha256"
sha256sum scripts/integration/qual/*.sh /tmp/opencode/b43-live-matrix.sh \
  | tee "$ARCHIVE_ROOT/provenance/harness.sha256"

# 5) Deploy and run the reviewed B4.3 harness [QP-1..QP-6]; preserve failures
set +e
sudo env CHV_QUAL_ROOT="$CHV_QUAL_ROOT" GUEST_IMAGE="$GUEST_IMAGE" \
  RUN_ID="$RUN_ID" ARCHIVE_ROOT="$ARCHIVE_ROOT" \
  B43_RUN_ID="$RUN_ID" B43_ARCHIVE_ROOT="$ARCHIVE_ROOT" \
  ./scripts/integration/qual/deploy.sh \
    --binary-dir "$CHV_QUAL_ROOT/bin" \
    --test-dir "$CHV_QUAL_ROOT/deployments/b43-${RUN_ID}" \
    --exec /tmp/opencode/b43-live-matrix.sh \
    > "$ARCHIVE_ROOT/logs/qualification.log" 2>&1
RC=$?
set -e
printf 'qualification_rc=%s\n' "$RC" | tee "$ARCHIVE_ROOT/result-summary.txt"

# 6) Post-run host guard and archive capture (even on failure)
host_guard | tee "$ARCHIVE_ROOT/host/after.txt"
diff -u "$ARCHIVE_ROOT/host/pre-run.txt" "$ARCHIVE_ROOT/host/after.txt" \
  > "$ARCHIVE_ROOT/host/host-guard.diff" || true
# After deploy returns (including any preserved failed deployment tree under
# ${CHV_QUAL_ROOT}/deployments), copy deployment DB/config/logs/trees and the
# preserved failed tree into "$ARCHIVE_ROOT/attempts/attempt-<NN>/" before
# cleaning up; never overwrite a prior attempt. Record sha256 for every
# archived file.
```

The future harness must run `deploy.sh` only through a reviewed, hashed script
and must record `QUAL_MAP`, all PIDs, guest/channel details, and
`result-summary` counts. If `deploy.sh` fails before scenario execution,
preserve its failed deployment tree and log as an attempt rather than rerunning
over it.

### 5.2 Core API request shape for the live scenarios

Under the qualification map, `QUAL_AGENT_DIR` is exported by `deploy.sh` and
the Core socket is `${QUAL_AGENT_DIR}/core.sock` (production default is
`/run/chv/core/core-v1.sock`). Use a fresh `request_id`/`Idempotency-Key` per
distinct mutation; read the current VM and version first, increment the
definition's `resource_version` by one, and never reuse a key for a different
body:

```bash
CORE_SOCK="${QUAL_AGENT_DIR}/core.sock"
api_core() { curl -sS --unix-socket "$CORE_SOCK" "$@"; }
VM_ID="${QUAL_VM_ID:?set disposable reserved VM id}"
REQUEST_ID="b43-cpu-memory-${RUN_ID}-attempt-01"
CURRENT_FILE="$ARCHIVE_ROOT/api/${REQUEST_ID}-current.json"
api_core "http://localhost/v1/vms/${VM_ID}" > "$CURRENT_FILE"
CUR_VER="$(jq -r '.resource_version' "$CURRENT_FILE")"
NEW_VER="$((CUR_VER + 1))"
BODY="$(jq -nc --arg rid "$REQUEST_ID" --argjson next "$NEW_VER" \
  --argjson cpu 3 --argjson mem 1610612736 \
  --slurpfile cur "$CURRENT_FILE" \
  '{request_id:$rid,definition:($cur[0] | .resource_version=$next
    | .compute.vcpus=$cpu | .compute.memory_bytes=$mem)}')"
printf '%s\n' "$BODY" > "$ARCHIVE_ROOT/api/${REQUEST_ID}-request.json"
api_core -X PATCH "http://localhost/v1/vms/${VM_ID}" \
  -H 'content-type: application/json' \
  -H "Idempotency-Key: ${REQUEST_ID}" \
  -H "If-Match: \"${CUR_VER}\"" \
  -d "$BODY" | tee "$ARCHIVE_ROOT/api/${REQUEST_ID}-response.json"
```

Replace the example `cpu`/`mem` with the aligned targets recorded in the
scenario manifest. The example memory value is illustrative only and must not
be used unless it matches the measured guest block size and strict ceiling
headroom. For a replay, resend the exact same body/key/`If-Match`; for a
retry use a new `request_id`/key and current `If-Match`. Capture
`GET /v1/vms/{id}`, `/v1/operations[/{id}]`, and `/v1/events?after=N&limit=M`
before/after every mutation, and verify `operation_id` is
`native:v1:{request_id}`.

### 5.3 Guest, secret, defaults, and non-claim checks

Run the §3.1 guest command block through the reviewed guest channel and save
verbatim output with the guest image/kernel/cmdline/policy manifest. Then run:

```bash
# Non-advertisement/token/CLI checks (record output + hashes)
rg -n 'live-update-vcpus|live-update-memory|live_update_vcpus|live_update_memory' \
  proto crates cmd ui docs/specs/contracts docs/release || true
XDG_CONFIG_HOME="$QUAL_CHVCTL_CONFIG_DIR" "$QUAL_CHVCTL" vm resize --help \
  > "$ARCHIVE_ROOT/api/chvctl-resize-help.txt"
curl -sS --unix-socket "$CORE_SOCK" http://localhost/v1/host/capabilities \
  | tee "$ARCHIVE_ROOT/api/capabilities-after.json"

# Secret/default scans: no secret values or forbidden weakening in evidence/config
rg -n 'CHV_ALLOW_INSECURE|--seccomp[ =](false|log|errno)|jwt\.secret|BEGIN .*PRIVATE KEY' \
  "$ARCHIVE_ROOT" "$CHV_QUAL_ROOT/deployments/b43-${RUN_ID}" || true
```

Expected: no production live-compute token/UI/CLI control; capabilities remain
`false`; no insecure/seccomp/trust weakening; no admin password, private key,
signing secret, agent credential, or CP key material in archived evidence
(record only non-secret hashes, status, redacted config). Review every
`rg` hit; an expected source-code occurrence in a docs/spec file is not
permission to advertise or enable it. Record explicit non-claims in the
future evidence document (B4.3 not run until a real review; no B4.4
enablement; no overcommit/shrink/virtio-mem/migration/snapshot support claim).

### 5.4 Run-id, archive, and result-summary convention

- **Run ID:** immutable UTC `RUN_ID=YYYYMMDDTHHMMSSZ`; API request IDs and
  attempt labels use the `b43-...` prefix. Each retry is a new `attempt-NN`
  under the same campaign or a new run ID, linked to the failed predecessor.
- **Archive root:** `/tmp/opencode/qual-1204-b43-${RUN_ID}/full-${RUN_ID}` with
  a `full-current` symlink only after the archive is complete; preserve all
  failed attempt trees under `attempts/attempt-NN/` and never overwrite them.
- **Required layout:** `result-summary.txt`, `result-summary.json`,
  `qualification.log`, `host/{pre-run.txt,after.txt,host-guard.diff}`,
  `provenance/{candidate-commit.txt,worktree.txt,binaries.sha256,guest.txt,harness.sha256}`,
  `api/` (requests/responses/events/capabilities/help), `guest/` (outputs,
  guest manifest, sysfs/memory/cpu state), `db/` (read-only DB dumps/hashes),
  `logs/` (daemon/CH/guest logs; secret-redacted), and `attempts/`.
- **Result summary:** per scenario ID and attempt: verdict
  (`PASS`/`REFUSAL`/`FAIL`/`BLOCKER`), exact command/exit code, start/end UTC,
  artifacts with SHA-256, expected/observed outcome, failure class, and
  residual gap. Totals must distinguish `PASS` from `REFUSAL`; a refused
  fail-closed check is not positive capability qualification.
- **Provenance:** record all hashes, host guard before/after, deployment map,
  archive/DB hashes, attempt history, and independent verifier notes. Keep raw
  artifacts outside the repo; add an evidence document under `docs/evidence/`
  only after a real reviewed run—this prep PR adds none.

## 6. Entry/exit gate for the future B4.3 campaign

**Entry (all required):** QP-1..QP-7 satisfied; B4.2 automated gates and
independent review accepted; exclusive `/dev/kvm` + deployment-root slot
reserved with any bounded W1.3 rerun priority/coordination confirmed (W1.3/Q1
evidence is merged but pending G1/G2/G3/D1 as of 2027-01-01); clean fixed
candidate and pinned
CH/firmware/guest/harness hashes; reviewed guest/online policy and fault
injection; stop-condition/safety plan acknowledged.

**Exit (only a future reviewed evidence document may claim):** all S0–S13 rows
recorded with PASS/REFUSAL/FAIL/BLOCKER and no unrecorded gaps; every failed
attempt preserved; host guards clean; guest-online proof for both CPU and ACPI
memory growth/alignment/ceiling; no forbidden outcome; production-default
non-advertisement verified; migration/snapshot fail-closed verified or
explicitly bounded; independent review and G1/G2 complete. Even then this
does **not** enable B4.4: capability tokens, CP/BFF/UI/CLI live flows,
`HostCapabilities` flags, docs/support matrix, `#1050` rows, and release
status remain unchanged until a separate maintainer enablement decision and
G3/G4 approval. `Refs #1204`; no closing claim.
