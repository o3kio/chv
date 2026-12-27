# ADR-033 — Live Migration on Shared Storage (Memory-Only Cutover)

## Status

Proposed — 2026-12-08; amended 2026-12-26 by
[ADR-056](056-migration-memory-stream-tls.md) (native TLS migration memory
stream, implemented fail-closed in #1246; unqualified). Drafted for the `cluster-1.0` program
([brief](../../plans/2026-12-08-chv-cluster-program-brief.md) D3) and its
timeline ([transition plan](../../plans/2026-11-02-multihost-and-volvisor-transition.md)).

Relationship to existing decisions:

- **Extends** [`../component/live-migration-spec.md`](../component/live-migration-spec.md).
  It does not supersede it: the state machine, operation integration, reaper,
  progress reporting, digest discipline, and agent code remain authoritative.
  This ADR adds a **shared-storage mode** that removes the disk phases.
- **Adopts** [ADR-031](031-shared-storage-migration-substrate.md)'s `nfs`
  class and single-writer lease as the only substrate this mode accepts.
- **Narrows** the #656 pause-first fail-closed gate
  (`live-migration-spec.md:36-49`) **only** for VMs that pass the shared-storage
  preflight in §4. The gate itself remains in force for every local-pre-copy
  migration.
- **Does not solve #394**, does not depend on it, and does not claim
  concurrent-write disk migration. No disk stream exists in this mode, so the
  dirty-bitmap problem is not on the path.
- **Consumes** [ADR-032](032-cluster-network-vlan-model.md) for the migration
  network, guest-network L2 continuity, GARP, and MTU checks.
- **Amended by** [ADR-056](056-migration-memory-stream-tls.md) (implemented
  fail-closed in #1246; unqualified): for `tcp:` memory streams the stream MUST
  use Cloud Hypervisor v53 native mTLS via `tls_dir` with a dedicated migration
  CA, no unencrypted fallback, and fail-closed preflight; D-CL7 isolation
  remains mandatory in addition. `unix:` same-node migration and the stord disk
  channel are unchanged. Live nested-KVM/packet-capture qualification remains
  pending.
- **Consumed by** [ADR-035](035-rolling-upgrade-and-cluster-compatibility.md)
  (drain evacuates VMs with this mode). The former ADR-034 HA-lite consumer is
  superseded by ADR-051/E14; live-migration ownership/lease invariants remain
  in force.
- **Does not amend** ADR-004, ADR-011, ADR-012, ADR-021, ADR-028, or ADR-029.

## Context

### 1. The current migration path always moves the disk

The existing flow is `PreCopyDisk → ConvergingDisk → MemoryMigration → Paused
→ Completed` (`crates/chv-controlplane-service/src/migration.rs:3,26-27`). The
source agent runs `source_migration_with_disk_precopy`
(`crates/chv-agent-core/src/migration.rs:657`): stord bulk copy plus dirty
rounds, a pause for the final disk sync, then `send_memory_migration`
(`migration.rs:844`) and `.send_migration(...)` (`migration.rs:891`). The
Cloud Hypervisor calls are `send_migration`
(`crates/chv-agent-runtime-ch/src/process.rs:5312`) and `receive_migration`
(`process.rs:5379`).

For local storage that is necessary. On shared storage it is pure cost: the
destination sees the same files, so the copy is redundant and
capacity-doubling, and the dirty-bitmap machinery is not correct under
concurrent writes (`live-migration-spec.md:13-49`), which is why #394 exists.

### 2. The disk does not need to move

With ADR-031 the volume is a raw file on an NFS export mounted at the same
path on both hosts. The destination's Cloud Hypervisor can open the **same
file** and receive only memory and device state. Nothing about the guest's
disk changes; the source's final memory transfer already contains all pending
I/O state.

This is the classic shared-storage live migration, and it is the reason the
program chose a shared substrate first: it removes #394 from the critical
path instead of solving it.

### 3. What is actually hard

Memory-only migration is not "just send-migration". The hard parts are:

1. **Proving the disk is shared and migratable** before touching the VM — one
   local disk or qcow2 volume falsifies the memory-only assumption.
2. **Single-writer handover** — both hosts can open a raw file; the ADR-031
   lease is the authority and the cutover must transfer it in a defined order.
3. **A definitive cutover point** — before it rollback is safe; after it the
   destination is authoritative and rollback loses writes. The reaper already
   encodes this (`migration_reaper.rs`, `live-migration-spec.md:235-239`); the
   shared mode maps onto it rather than inventing a second model.
4. **Network continuity** — same VLAN/subnet/MTU and a destination tap ready
   before the pause (ADR-032 §9).
5. **A truthful downtime number** — memory-only cutover still has a blackout
   (final memory round + device state + resume + GARP).

### 4. Constraints in the tree

- Cloud Hypervisor qcow2 image locking forbids a two-host open; migratable
  volumes are raw by ADR-031 (`process.rs:1888-1903`).
- `pause_first` is a disk concept (`proto/controlplane/control-plane-node.proto:708-717`),
  not the memory cutover.
- Migration uses TCP on ports 49152–49200
  (`crates/chv-agent-core/src/migration.rs:22-23,57-68,70-78`). At the time of
  this ADR CHV sent that stream in plaintext and had no TLS for this socket;
  [ADR-056](056-migration-memory-stream-tls.md) (implemented fail-closed in
  #1246; unqualified) requires CH v53 native mTLS via `tls_dir` for every
  `tcp:` stream, with no plaintext fallback.
- Preflight checks heartbeat and destination schedulability but explicitly has
  **no destination capacity check** (`live-migration-spec.md:81-83`).
- The only overlay interaction is post-migration GARP
  (`live-migration-spec.md:85-89`); guest-network overlay is out of scope
  (ADR-021).

## Decision

### 1. Mode

The migration request carries a `mode` field (D-CL2):

```
mode = local_precopy | shared_storage_memory
```

- `local_precopy` is the existing behaviour (the default when `mode` is
  absent, for legacy clients) and is unchanged.
- `shared_storage_memory` is this ADR. It requires every attached volume to be
  on a shared class with a validated mount (ADR-031) and skips `PreCopyDisk`
  and `ConvergingDisk` entirely.

Phase sequence for `shared_storage_memory` (D-CL2):

```
Requested → Preflight → Prepared → Transferring → Cutover → Activating → Completed
                            │            │           │
                            │            │           └── activation failure → NeedsAttention
                            │            └── send error, source still running → RolledBack
                            └── pre-transfer failure → RolledBack
```

`Prepared` means the destination VM exists (not booted), taps are pre-created,
and every volume has a `handoff_prepared` grant at `E+1`. `Cutover` is the
successful `send_migration`; `Completed` additionally requires `E+1` active and
placement committed.

### 2. Reuse, do not fork

- Destination: allocate a port and call `receive_migration`
  (`process.rs:5379`, `agent_server.rs:3632-3660`). Source: call
  `send_migration` (`process.rs:5312`) with the destination URL — but **not**
  through `source_migration_with_disk_precopy`. A shared-mode entry point
  calls `send_memory_migration`'s transfer-window logic directly
  (`migration.rs:844-935`), preserving the non-cancellable-transfer-window and
  paused-source semantics.
- The control plane reuses `MigrationState`, `validate_preconditions`,
  `complete_migration_atomically`, `notify_overlay_after_migration`, the
  operation record, and `MigrationReaper`. It does not add a second migration
  table or a second recovery loop.
- Progress reporting keeps the existing phase vocabulary. `PreCopyDisk`/
  `ConvergingDisk` are simply never entered; a UI that renders them must show
  "not applicable" rather than a stuck phase.

### 3. The #656 gate, narrowed

The #656 gate exists because `pause_first=false` means a concurrent-write
**disk** copy, which is not proven. `shared` mode makes no disk copy, so
`pause_first` is not meaningful and MUST be reported as such.

- `local_precopy` keeps the gate exactly as written: absent/false `pause_first` is
  `400 Bad Request`; `pause_first=true` remains the only admitted value.
- `shared_storage_memory` is admitted with `pause_first` absent; the API MUST
  refuse `pause_first=true` together with `shared_storage_memory` as
  `MIGRATION_PAUSE_FIRST_UNSUPPORTED`, or any §4 preflight failure.
- The gate is narrowed by **mode**, not by an operator override: preflight
  proves there is no disk to copy, so `shared_storage_memory` cannot bypass disk
  safety.
- The VM is still paused for the final memory/device-state transfer. `shared`
  is not zero downtime and does not reintroduce a live disk path.

### 4. Preflight (fail closed, before any state change)

A VM is eligible for `shared` only if **all** of the following hold. Each
failure is a typed error naming the check; none is a warning.

Checks run in two tiers, and both precede every side effect (disk open,
standby create, `receive_migration`, pause):

- **Request-time** (`migrate_vm`, before the operation is journaled): every
  check answerable from committed control-plane state without the new
  migration row — health, placement, inventory freshness and attribution,
  export identity, disks, NICs, migration network. A refusal is
  `FAILED_PRECONDITION` (HTTP 409) on the request and journals nothing.
- **Dispatch-time** (`validate_preconditions`, after the row exists and before
  any side effect): the checks whose answer depends on that row — one active
  migration per VM and hard anti-affinity membership. The in-flight
  reservation for a same-group member *is* its journal row, so evaluating it
  earlier cannot close the race.

The dispatch tier repeats the request-tier checks as the fenced TOCTOU
recheck: state may have changed between admission and dispatch.

**Volumes**

1. Every attached volume exists, is healthy, and has `storage_class = nfs`
   (ADR-031), owner `legacy-stord`, `format = raw`, `migratable = true`.
2. No volume is local/`local-file`/`lvm`/`iscsi`/`ceph`, no qcow2, no
   Volvisor-owned volume.
3. No local seed ISO or any other file-backed device that is not on the shared
   export. A cloud-init/seed disk on the destination host is a local disk.
4. The source holds a valid lease for every volume, with `owner_epoch = E`.
5. The destination sees the same `server:/export`, mount path, `fstype`, NFS
   version, UID/GID posture, and sparse capability (ADR-031 §1.1), with free
   capacity for the memory image.

**VM shape**

6. `memory.shared = true` (or hugepages) on **both** source and destination
   hypervisor settings; no SR-IOV, passthrough, or host device that cannot be
   reconstructed. Every migratable disk MUST be opened with `direct=true`
   (O_DIRECT); buffered I/O on a shared export is incoherent across hosts
   (ADR-031 §3).
7. No NIC on a NAT or overlay/VXLAN network (ADR-032 §6, ADR-021); the VM and
   every NIC network are `migratable = true`.
8. CPU compatibility: the destination exposes the CPU features the VM was
   started with (same vendor/family or configured baseline); otherwise refused.
   This MUST be explicit — Cloud Hypervisor accepts a transfer, then fails to
   resume a guest with missing features.
9. Destination memory: available memory ≥ VM configured memory + the migration
   headroom configured for the host. The current "no capacity check" gap
   (`live-migration-spec.md:81-83`) MUST be closed for this mode.
10. Same CHV/agent version within the N-1 matrix (ADR-035); same Cloud
    Hypervisor version for v1 (no cross-version migration claim).

**Network**

11. Destination `NetworkReady` (ADR-003) for every VM network; same VLAN,
    subnet, and MTU as the source (ADR-032 §3, §7).
12. The destination tap can be pre-created and attached to the correct bridge
    before the pause.
13. The migration channel (49152–49200) is reachable source→destination and
    satisfies the transport rule in §7: for `tcp:`, mandatory D-CL7 isolation
    **and** ADR-056 native TLS capability/material validation on both nodes
    (refused before journaling with `MIGRATION_TLS_*` when missing/invalid/
    expired/mismatched); `unix:` same-node is unchanged.

**Operations**

14. No other migration, snapshot, restore, or volume mutation is in flight for
    the VM or its volumes.
15. The destination is not cordoned, draining, maintenance, or quorum-blocked
    (ADR-030 §4).

### 5. Cutover protocol

The authoritative state machine, hard rules, and failure table are
[**D-CL2**](../../plans/2026-12-08-cluster-canonical-decisions.md). This section
records the mechanism. The ordering MUST be:

1. **Pre-create** the destination tap, attach it to the bridge, leave it down.
2. **Pre-commit the handoff.** In one transaction the CP creates a
   `handoff_prepared` grant at `E+1` for every volume and refuses if any volume
   already has a prepared handoff. The destination may then `vm.create`
   (**standby: created, not booted**) with the shared disk paths and call
   `receive_migration`. No guest vCPU runs; the source keeps `E`.
3. **Persist the migration intent.** Before invoking `send_migration`, the
   source agent durably records `migration_intent(vm_id, operation_id,
   destination)`. Reconciliation and the reaper MUST NEVER resume or restart a
   VM with an unresolved intent. This is what prevents a lost CP from
   resurrecting the source after cutover. The intent is cleared only when the
   VMM answers definitively that the send failed and the source is confirmed
   `Running` again (the node is the writer, nothing was handed off), when this
   node is explicitly chosen as the destination for the VM, or when the VM is
   deleted. On the source-agent path the definitive answer is the typed
   `MigrationSourceResumed` signal, and the agent additionally requires its
   follow-up resume to succeed before clearing the intent. It is never cleared
   after a successful send or an unknown outcome.
4. **Start `send_migration` on the source while the VM is still running.**
   Cloud Hypervisor performs the iterative memory pre-copy and pauses the VM
   itself for the final stop-and-copy round
   (`crates/chv-agent-runtime-ch/src/process.rs:5312`). The CP MUST NOT pause
   the VM first: a pre-pause turns the operation into stop-and-copy and makes
   blackout equal to the full memory transfer, defeating the mode's purpose.
5. **`send_migration` success is the cutover point.** The source is paused and
   has stopped writing. The destination receiver completes at that instant and
   Cloud Hypervisor resumes it
   (`crates/chv-agent-core/src/migration.rs:142`). There is therefore **no
   pre-resume hook and no window in which both guests run**: the receiver
   resumes only after the state transfer the source had to complete while
   paused. The destination then activates `E+1` within
   `activation_deadline = 60 s`.
6. The CP records `cutover_at`, brings the destination tap up, emits GARP
   (ADR-032 §9), and marks `Completed` **only after** `E+1` is active and
   placement is committed.
7. Source cleanup destroys the tap and VMM definition and releases only the
   source's `E` record. It MUST NOT release or rewrite `E+1`.
8. **Rollback is permitted only before `send_migration` is invoked.** If the CP
   confirms the source is still running and never entered the send path, it
   destroys the destination VM, releases the prepared `E+1`, durably clears the
   intent, and resumes the source (`RolledBack`). A source that may have
   accepted migration state — even if the send result was not observed — MUST
   NOT be resumed; that case is a post-cutover failure and follows the rule
   below.

**After a successful `send_migration`, or any outcome that does not prove the
sender stopped, the source is never resumed**, even if the CP dies, the
destination fails to activate, or placement is not persisted. The only outcomes
are forward completion or `NeedsAttention`. A failed send is different only
when it carries the typed `MigrationSourceResumed` signal: Cloud Hypervisor has
already resumed the source, so the agent's idempotent resume call confirms that
state rather than rolling back a cutover, and the durable intent is retained
unless that confirmation succeeds. This is the guarantee that replaces a
lease-before-resume hook that the current wrappers do not provide.

Forward completion is executed by startup reconciliation for a shared row left
in `Cutover`/`Activating`: it re-runs the idempotent `E+1` activation, tolerates
a ticket the destination already promoted, waits for `held`, and commits
placement atomically (marking the operation `Succeeded`). Any refusal — a
missing ticket, a fenced/suspect lease, a promotion timeout — records
`NeedsAttention` with the refusal on the row; it never rolls back. A ticket
release that failed during an earlier rollback is reclaimed by an idempotent
orphan sweep (startup and every reaper tick) that only touches tickets whose
owning migration is terminal or gone, so a live attempt's ticket is never
released.

### 6. Failure model

| Failure point | Source state | Destination state | Outcome |
|---|---|---|---|
| Preflight fails | Running, owns lease | Unchanged | Refused, no operation |
| Destination receiver setup fails | Running, owns lease | Cleaned up | `RolledBack`, source resumed |
| Failure after intent, before `send_migration` invocation | Running | Receiver closed | Intent cleared only after source confirms it never sent; then `RolledBack` |
| `send_migration` returns an error while the source is confirmed `Running` | Running | Partial state discarded | `RolledBack` |
| `send_migration` returns an error or timeout with the source not confirmed Running | Unknown | Partial state | `NeedsAttention`; no automatic resume, source inspected first |
| `send_migration` succeeds, destination does not activate `E+1` | Paused/stopped | Running, unactivated | `NeedsAttention` (`MIGRATION_ACTIVATION_FAILED`); **no rollback**, no source resume |
| Destination activates, CP dies before `Completed` | Stopped, durable intent | Running, `E+1` active | Recovery completes placement; source never auto-resumed |
| Post-cutover network blackhole | Stopped | Running | Detected by probe; `NeedsAttention`; no rollback |

Rules:

1. **Definitive cutover point** = successful `send_migration`, which coincides
   with the source paused and the destination receiver having accepted the
   final state. Before it, the source is authoritative; after it, the
   destination is.
2. **Before `send_migration` is invoked**, rollback is automatic and must resume
   the source. The existing `PausedVmGuard` (`migration.rs:646-655`) remains the
   mechanism.
3. **After `send_migration` is invoked**, automatic rollback is forbidden and
   the source MUST NOT be resumed or restarted. Its memory is stale, and
   resuming it would run two divergent guests or lose writes. The reaper treats
   an interrupted `MemoryMigration`/`Paused` row as operator-only
   (`live-migration-spec.md:235-239`); `shared` MUST NOT add an automatic
   resume path. `migration_intent` makes this survive an agent restart.
4. Every transition carries the epoch in the operation record, proving which
   host was allowed to write.

### 7. Transport and isolation

**Amended by [ADR-056](056-migration-memory-stream-tls.md) (implemented
fail-closed in #1246, unqualified; 2026-12-26).** At the time of this ADR Cloud
Hypervisor's migration socket was plaintext TCP and CHV did not wrap it in TLS
(`migration.rs:70-78`). The pinned Cloud Hypervisor v53 supports native mutual
TLS through `tls_dir`, and the implemented ADR-056 path requires it for every
`tcp:` memory stream with no plaintext fallback; live nested-KVM/packet-capture
qualification remains pending, and the D-CL7 isolation rule below remains a
mandatory transport control in addition.

- `shared_storage_memory` migration MUST run on an isolated migration L2/L3: a
  dedicated VLAN with no tenant or management access (ADR-032 role
  `migration`), or a WireGuard/IPsec tunnel dedicated to migration traffic.
  There is **no `transport_security` toggle and no insecure override**: D-CL7 is
  unconditional, and the control plane MUST refuse the mode
  (`MIGRATION_NETWORK_UNISOLATED`) when the configured channel is neither
  isolated nor tunneled, before journaling.
- For `tcp:`, ADR-056 additionally requires a role-correct, agent-materialized,
  confined per-migration `tls_dir` snapshot (`ca-cert.pem` plus client or
  server cert/key; directories `0700`, files `0600`), a dedicated migration CA,
  and agent-local CSR-issued keys. Missing/malformed/expired/mismatched
  material is refused before journaling/`migration_intent` with the contract
  §5.1 `MIGRATION_TLS_*` codes; there is no unencrypted fallback for `tcp:` and
  no plaintext retry. TLS is **not** a replacement for isolation; both controls
  are mandatory. `unix:` same-node migration is unchanged.
- The migration VLAN must not be reachable from tenant or management networks;
  qualification gate 8 proves the stream is confined and, per ADR-056, that
  captured `tcp:` migration traffic carries TLS records with no plaintext guest
  memory. Native `tls_dir` supersedes the earlier "TLS is a future option"
  position; a TLS-terminating proxy remains rejected because CH v53 provides
  native mTLS.

### 8. What this does not claim

- **#394 is not solved and is not needed.** No disk bytes are streamed, no
  dirty bitmap is consulted, and no post-pause disk sweep occurs. A VM with a
  local disk still takes the gated `local_precopy` path (pause-first) or is
  refused.
- **Zero downtime is not claimed.** The blackout is the final memory round +
  device state + destination resume + GARP.
- **Cross-version migration is not claimed.** Same Cloud Hypervisor and
  compatible CHV versions only (ADR-035). Post-copy is not offered, and a VM
  with a local seed ISO, SR-IOV, NAT, or overlay NIC is not migratable.
- **Concurrent migrations** are bounded by the existing per-node in-flight
  limits and the migration port pool; this ADR does not raise them.
- **No transport-encryption qualification claim from this ADR alone.** Native
  TLS for `tcp:` memory streams is designed in ADR-056 and implemented
  fail-closed in #1246, but remains unqualified until nested-KVM
  packet-capture evidence lands; until then no encrypted-migration
  qualification or support-table claim is made.

### 9. Blackout target and measurement

For the qualified profile (guest ≤ 64 GiB, NFS on a 10 GbE or better path):

- **Target:** ≤ 1 s blackout.
- **Acceptable:** ≤ 5 s, recorded per migration as measured, not estimated.
- **Failure:** > 5 s is a qualification failure and a bug, not "normal".

Measurement follows **D-CL8**. The canonical value is the host timeline
`destination_running_at − source_paused_at` on NTP-synchronized hosts, with
`blackout_clock_verified`. A guest-side probe result is reported separately as
`blackout_guest_ms` when a probe exists; otherwise it is `null`, never
synthesized. If clocks are not verified the record says `blackout_unknown`.

The current agent progress reports are synthetic start/completion values
(`migration.rs:862-875`, `:900-913`) and MUST NOT feed blackout or convergence
claims. The budget is an SLO enforced by qualification (p99), not a pre-cutover
abort: Cloud Hypervisor exposes no dirty-rate projection through the current
wrappers, so v1 does not claim one.

## Consequences

### Positive

- Live migration arrives without #394 and without a disk copy.
- Reuses the existing state machine, agent RPCs, reaper, and progress model;
  the new code is preflight, phase skipping, and lease handover.
- Downtime is bounded by memory size and network, not disk size.
- The shared-storage investment (ADR-031) pays for migration, backup, and
  upgrade drain at once.

### Negative

- A shared-storage outage affects every VM on the export; migration cannot
  help because the destination has no disk either.
- Raw-only and no qcow2 reduce flexibility for migratable VMs.
- Plaintext transport before L3b required network isolation, which is operator
  work and a new failure mode when the migration VLAN is misconfigured. ADR-056
  adds mandatory native mTLS and a fourth trust domain (migration CA) to
  provision, rotate, and qualify; isolation remains required in addition.
- Post-cutover failures have no automatic recovery; they are operator events
  by design.
- CPU compatibility refusal will reject some heterogeneous fleets that
  "worked" for cold migration.

### Risks

| Risk | Likelihood | Impact | Mitigation |
|---|---|---|---|
| Two hosts write one volume at cutover | Medium | Critical (corruption) | Lease epoch handover only after definitive transfer stop; destination opens after `E+1`; negative test |
| Preflight misses a local disk (seed ISO, extra device) | Medium | Critical (guest corruption/panic) | Enumerate every disk source, not just volumes; refuse unknown devices; test with a seed ISO |
| CPU feature mismatch passes preflight and fails resume | Medium | High | Explicit CPU baseline check; homogeneous-fleet qualification; negative test with masked features |
| Post-cutover failure leaves no owner | Medium | High (outage) | Destination keeps lease and state; `Failed` is operator-visible; backup/restore path; no auto-rollback |
| Migration stream exposed on shared L2 | Medium | High (memory disclosure) | Dedicated migration VLAN or WireGuard/IPsec; refuse a non-isolated channel unconditionally; ADR-056 native mTLS for `tcp:` (implemented fail-closed in #1246; unqualified); capture test proves isolation and TLS/no plaintext |
| Blackout exceeds 5 s under load | Medium | Medium | Measure, cap guest size in the profile, qualify on 10 GbE, report per-migration |
| #656 gate is weakened by mistake for local_precopy | Low | Critical | Mode is explicit and orthogonal; `local_precopy` tests unchanged; negative test that `shared` refuses a local disk |
| NFS latency makes the final memory round slow | Medium | Medium | Preflight export health/latency; blackout measurement; document the profile |

## Alternatives considered

| Alternative | Why rejected |
|---|---|
| Block migration (#394) as the first path | The hard problem the program deliberately excludes; needs dirty tracking stord cannot observe. Not required once storage is shared. |
| Pause-first stop-the-world for shared storage | Unnecessarily long downtime: it pauses for a disk copy that does not happen. `shared` still pauses for memory only. |
| Post-copy migration | Needs demand paging and a failure model that keeps the source authoritative after cutover; far more complex, and not needed for the profile. |
| Overlay/VXLAN for the guest network | ADR-021 excludes it; adds encap MTU and unqualified guest ARP behavior on top of migration. |
| Ceph RBD / iSCSI as the substrate | Unqualified in CHV, and requires infrastructure the target site does not run (ADR-031 alternatives). |
| Cold migration (stop, copy, start) | Simple but downtime equals the disk copy; defeats the purpose of the program. Remains the fallback for non-migratable VMs. |
| Provider-managed migration (libvirt) | ADR-018 keeps delegation out of the core path; CHV's own cutover is the qualified mechanism. |
| TLS terminator/proxy in front of Cloud Hypervisor | At v43 the migration socket had no TLS and a proxy would add a data-path component; the pinned Cloud Hypervisor v53 provides native mTLS via `tls_dir`, which [ADR-056](056-migration-memory-stream-tls.md) requires for `tcp:` instead of a proxy. |
| Zero-downtime claim via multi-queue/early resume | Not measured, not implemented; claiming it would be dishonest. |

## Implementation plan

Mapped to the program waves (brief §6).

**Wave 0 — Contract and preflight skeleton**

- Proto (additive): `MigrationConfig.migration_mode` enum
  (`LOCAL_PRECOPY`/`SHARED_STORAGE_MEMORY`), next free tag; keep `pause_first`
  for `local_precopy`. HTTP field is `mode` (D-CL2).
- Preflight module with the checks in §4, each returning a typed error; unit
  tests for every refusal.
- Config: migration VLAN/tunnel declaration, blackout probe settings,
  destination memory headroom.

**Wave 2 — Control-plane orchestration**

- `shared_storage_memory` branch in
  `crates/chv-controlplane-service/src/migration.rs`: `Pending →
  MemoryMigration` without stord calls; reuse `validate_preconditions`,
  `complete_migration_atomically`, and `notify_overlay_after_migration`. The
  operation record carries `mode`, `cutover_at`, and the lease epoch; UI/CLI
  shows "shared (memory-only)" and hides disk phases.

**Wave 4 — Lease handover and agent path**

- Source agent shared-mode entry point: persist `migration_intent` → call
  `send_migration` on the running VM (reuse `TransferWindow`,
  `migration.rs:844-935`). Destination agent: `vm.create` standby,
  `receive_migration`, activate `E+1`, tap-up, GARP. No pre-send pause.
- Failure paths per §6 and D-CL2; no new reaper loop, and no auto-resume for a
  VM with an unresolved intent.

**Wave 5 — Live migration qualification**

- End-to-end on the 3-host lane with ADR-031 storage and ADR-032 network.
- Blackout measurement on the migration record.

**Wave 7 — (Historical) HA integration**

- The superseded ADR-034 fenced-recovery direction would have reused the same
  ordering; no separate cutover code is proposed. ADR-051/E14 control-plane
  replication does not restart or migrate VMs.

**Wave 8 — Hardening**

- Chaos: kill source/destination agent, CP, NFS server, switch port, at each
  step; verify the outcome table in §6.

## Qualification gates

Evidence artifacts under `docs/evidence/cluster-1.0/033-live-migration/`.

1. **End-to-end migration**: 3 hosts, 8 GiB guest, raw NFS disk; migration
   completes; guest keeps IP/MAC; an established TCP flow survives (or
   recovers within the measured blackout); disk digest unchanged before/after;
   no stord disk-copy phase in the operation record.
2. **Blackout measurement**: host-timeline value plus an independent
   guest/network probe. Calibrate the probe with an injected known pause (for
   example `vm.pause` for 2 s on a non-migrating VM) and a clock-skew case
   (`blackout_clock_verified=false` → `blackout_unknown`, never a fabricated
   number). Record p50/p95/max across at least 20 migrations; target ≤ 1 s,
   acceptable ≤ 5 s. Synthetic progress percentages are rejected as evidence.
3. **Preflight refusals**: one negative test per §4 check — local disk, qcow2,
   buffered I/O (`direct=false`), seed ISO, Volvisor owner, missing lease,
   different export, low destination memory, CPU mismatch, NAT/overlay NIC,
   VLAN/subnet/MTU mismatch, destination not `NetworkReady`, version skew,
   missing tap, unisolated migration network, quorum block. Each produces the
   typed error and no VM pause.
4. **Lease handover**: source at `E`, destination `handoff_prepared` at `E+1`;
   the destination may create but not boot before cutover; a second migration
   for the same volume is refused; after cutover the source cannot write and a
   resurrected source with `E` is refused/paused; a destination attach without
   a handoff ticket is refused with `NFS_LEASE_HELD`.
5. **Pre-cutover rollback**: drop the stream before `send_migration`; source
   resumes, guest continues, no data loss (guest `fsck`/checksum), prepared
   `E+1` released, lease remains at `E`.
6. **Post-cutover failures** (one per row of §6): activation failure, CP death
   after cutover, destination tap failure. In every case the source is never
   auto-resumed; the outcome is `NeedsAttention` or forward completion.
   `migration_intent` survives an agent restart and blocks resume.
7. **CP restart mid-migration**: restart during `Prepared`, `Transferring`, and
   after cutover; rows reconcile per D-CL2, operator-only for ambiguity, no
   auto-resume, and activation/placement complete after cutover.
8. **Transport isolation and native TLS**: capture on the migration VLAN shows
   the memory stream confined; a tenant VM cannot reach the migration port
   range; a non-isolated or shared-management channel is refused
   unconditionally. Per ADR-056 (implemented fail-closed in #1246; unqualified),
   `tcp:` capture also shows TLS records and **no plaintext guest memory**; missing/invalid/expired
   material is refused before journaling/`migration_intent`; a mismatched CA
   fails the handshake with the source `Running`/resumable and attributable
   logs; rotation during an in-flight migration leaves its snapshot intact;
   `unix:` remains unchanged.
9. **Network continuity**: GARP observed after cutover; guest ping resumes
   within blackout; switch MAC table moves; no duplicate IP.
10. **Repeatability**: 20 migrations with no leaked ports, taps, or leases and
    stable memory on both agents.
11. **Gate preservation**: `local_precopy` + `pause_first=false` is still rejected
    by #656; `shared_storage_memory` + a local disk is rejected by preflight,
    not the gate; `pause_first=true` with the shared mode is
    `MIGRATION_PAUSE_FIRST_UNSUPPORTED`.

## Related documents

- [`../component/live-migration-spec.md`](../component/live-migration-spec.md)
  (extended; state machine, reaper, #656 gate, #394 boundary); [ADR-031 —
  Shared-Storage Migration Substrate](031-shared-storage-migration-substrate.md)
- [`../cluster/core-managed-live-migration-design.md`](../cluster/core-managed-live-migration-design.md)
  (Proposed Phase 7 P7-2 addendum for Core-managed authority and explicit
  drain/re-homing; design only, no behavior or qualification claim)
- [ADR-056 — Native TLS for the Cloud Hypervisor Migration Memory Stream](056-migration-memory-stream-tls.md)
  (implemented fail-closed in #1246, unqualified amendment for `tcp:` native mTLS; D-CL7 remains mandatory)
- [ADR-032 — Cluster Network and VLAN Model](032-cluster-network-vlan-model.md)
- [ADR-034 — HA Fencing and Failure Recovery](034-ha-fencing-and-failure-recovery.md)
  (superseded by ADR-051; ownership/lease invariants remain in force)
- [ADR-035 — Rolling Upgrade and Cluster Compatibility](035-rolling-upgrade-and-cluster-compatibility.md)
- [ADR-036 — Backup and Restore Architecture](036-backup-and-restore-architecture.md)
- [ADR-012 — Block-Level Disk Migration](012-disk-migration-precopy.md)
- [ADR-021 — Stretched-L2 VXLAN / WireGuard Fabric](021-stretched-l2-vxlan-her-wireguard-fabric.md)
- [`../../plans/2026-12-08-chv-cluster-program-brief.md`](../../plans/2026-12-08-chv-cluster-program-brief.md) §2, §4 D3, §6 Wave 5
- [`../../DEPLOYMENT-ARCHITECTURE.md`](../../DEPLOYMENT-ARCHITECTURE.md) §5 UC-6
- `crates/chv-controlplane-service/src/migration.rs` (`MigrationPhase`,
  `validate_preconditions`, finalize)
- `crates/chv-controlplane-service/src/migration_reaper.rs` (ambiguity rules)
- `crates/chv-agent-core/src/migration.rs:657,844,891` (disk-precopy wrapper,
  memory send)
- `crates/chv-agent-runtime-ch/src/process.rs:5312,5379` (`send-migration`,
  `receive-migration`); `proto/controlplane/control-plane-node.proto:708-717`
- `docs/specs/cluster/live-migration-cluster-spec.md` (specification)
