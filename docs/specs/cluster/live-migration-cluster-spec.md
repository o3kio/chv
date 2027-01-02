# Live Migration (Cluster, Shared Storage) Spec

**Status:** Proposed — 2026-12-08; amended 2026-12-26 by [ADR-056](../adr/056-migration-memory-stream-tls.md) (native TLS migration memory stream; implemented fail-closed in #1246, unqualified)
**Owner:** `chv-controlplane-service` (`migration.rs`, `migration_reaper.rs`, orchestrator) and `chv-agent-core` (pause/resume coordination)
**Authority:** [ADR-012](../adr/012-disk-migration-precopy.md) (disk pre-copy; **not used** in shared mode), [ADR-029](../adr/029-multi-host-dispatch.md) (dispatch/identity), [ADR-004](../adr/004-storage-datapath.md) as amended by the [NFS spec](nfs-shared-storage-spec.md); new ADR-033 `docs/specs/adr/033-live-migration-shared-storage.md` (Proposed); [ADR-056](../adr/056-migration-memory-stream-tls.md) (Proposed; implemented in #1246, unqualified) owns native TLS for `tcp:` memory streams

**Extends:** [`docs/specs/component/live-migration-spec.md`](../component/live-migration-spec.md), which remains authoritative for disk pre-copy, convergence constants, the stord migration protocol, flow control, finalize digests, and the pause-first disk path. This spec adds **shared-storage, memory-only** mode and cluster behavior; it does not restate or modify the disk protocol.
**Contract:** proposed [`chv-live-migration-v1`](../contracts/chv-live-migration-v1.md); [`chv-cluster-api-v1`](../contracts/chv-cluster-api-v1.md) for the BFF surface.
**Core-managed design:** [`core-managed-live-migration-design.md`](core-managed-live-migration-design.md) (Proposed design, Phase 7 P7-2; design only, no behavior or qualification claim).
**Program:** [`docs/plans/2026-12-08-chv-cluster-program-brief.md`](../../plans/2026-12-08-chv-cluster-program-brief.md) §D3.

## 1. Purpose

Make live migration a first-class cluster operation for VMs whose disks are on
the shared `nfs` class: memory/CPU/device state is pre-copied while the VM runs,
and only a short stop-and-copy window is visible to the guest. Reuse Cloud
Hypervisor `send-migration`/`receive-migration`
(`crates/chv-agent-runtime-ch/src/process.rs:5312`, `:5379`) and the existing
orchestrator phases, progress, atomic placement commit, destination resume, and
reaper.

## 2. Scope

- `mode = shared_storage_memory`: skip `PreCopyDisk`/`ConvergingDisk`; migrate
  memory only.
- Preflight checks and typed refusals (the product gate).
- Destination VM/tap pre-creation, network continuity, and the cutover/blackout
  SLO with its measurement.
- Rollback rules, including no-auto-rollback-after-cutover, plus API/CLI/UI
  semantics, `pause_first`, progress, failure reasons, and the runbook.

## 3. Non-goals

- Block-level / dirty-tracking live migration for local disks (#394). **Not
  solved by this spec and not required by this program** (§9.6).
- Post-copy memory/disk migration, and qcow2 shared volumes (refused; [NFS spec](nfs-shared-storage-spec.md) §5.5).
- NAT, overlay/VXLAN, SR-IOV/passthrough, local seed ISOs, or any local-only
  attachment (brief §D3).
- Cross-control-plane migration (each CP manages its own cluster); multi-VM
  batch migration (v1 moves one VM per operation).
- Native TLS for the Cloud Hypervisor memory stream is no longer a non-goal:
  [ADR-056](../adr/056-migration-memory-stream-tls.md) (implemented in #1246,
  unqualified) requires Cloud Hypervisor v53 mTLS via `tls_dir` for every
  `tcp:` migration, with unconditional network isolation (D-CL7) still
  mandatory and no unencrypted fallback. Out of scope here: changing the stord
  disk-migration channel (already mTLS), multi-connection/timeout tuning
  (#1247), and post-copy; `unix:` same-node migration is unchanged. No
  encryption/qualification claim is made until nested-KVM packet-capture
  evidence is reviewed (`docs/evidence/migration-memory-stream-tls-1246.md`).
- Automatic retry of a failed migration.

## 4. Terminology

| Term | Meaning |
|---|---|
| Shared-storage mode | Disk reachable at the same path from both hosts; no disk copy. |
| Pre-copy | Iterative memory transfer while the VM runs. |
| Stop-and-copy | Final blackout: vCPUs stopped, remaining pages + device state sent. |
| Cutover point | Successful `send_migration`: the source is paused and the destination receiver has accepted final state. The destination auto-resumes at that instant. |
| Blackout | Host-timeline interval `destination_running_at − source_paused_at`; a guest probe is reported separately (D-CL8). |

## 5. Architecture

### 5.1 Shared-storage path

```text
 CP: preflight (incl. D-CL7 + ADR-056 TLS) → journal MigrateVm(mode=shared_storage_memory)
   ├─► CP: commit handoff_prepared(E+1) for every volume
   ├─► dest agent: validate/materialize destination tls_dir snapshot;
   │               dest VM dir, tap/bridge, vm.create (standby, not booted),
   │               same disk path, direct=true, memory.shared=true
   ├─► dest agent: vm.receive-migration(receiver_url=tcp://dest:port,
   │                                     tls_dir=<destination snapshot>)
   ├─► source agent: validate/materialize source tls_dir snapshot;
   │               persist migration_intent;
   │               vm.send-migration(destination_url,
   │                               tls_dir=<source snapshot>)
   │     (CH pre-copies memory while the guest runs)
   ├─► CH stops vCPUs at convergence, sends final state
   ├─► dest: resume VM, GARP, confirm Running
   └─► CP: atomic (migration=Completed, placement=dest)
```

For `tcp:` URLs, both agents validate and materialize a confined, immutable
per-migration `tls_dir` snapshot before any side effect (destination before
standby `vm.create`/`receive-migration`; source before persisting
`migration_intent`); CP preflight refuses missing/invalid/expired/mismatched
material before journaling and agent revalidation refuses the same conditions
with the same code before `migration_intent`/side effects (rolling back
pre-send if admission was journaled), never as a mid-transfer failure. `unix:`
same-node migration carries no `tls_dir` and is unchanged (ADR-056).

Source-side disk phases are skipped. The source holds the volume lease during
pre-copy. The CP pre-commits every volume's `handoff_prepared` grant at `E+1`
before transfer; the destination activates `E+1` only at cutover, because early
activation would fence the source and stall the VM. There is no
release-then-acquire gap and no third host can win a second prepared handoff.

### 5.2 Memory and CPU preconditions

Cloud Hypervisor requires `memory.shared = true` (or hugepages) for live
migration. The setting exists in the create payload
(`crates/chv-agent-runtime-ch/src/process.rs:1946-1948`) and
`crates/chv-controlplane-store/src/hypervisor_settings.rs:11` but is not
enforced for migratable VMs. Cluster-created VMs default `migratable = true`
and `memory.shared = true`; preflight refuses anything else (brief §11 q4).
CPU compatibility is **not** checked today: the CP compares a CPU-baseline
fingerprint reported in inventory and refuses a destination lacking required
features (brief §11 q3). Explicit `--cpu` masking is an advanced documented
option, not a v1 default.

### 5.3 Eligibility

A VM is migratable when **all** hold: every disk is on `nfs` with
`migratable = true` and format `raw`; `memory.shared = true`; every NIC is
bridged or access-mode VLAN; no passthrough; no local seed ISO (the seed is on
NFS or regenerated deterministically at the destination); no snapshot in
progress; no other migration for the VM. The seed ISO counts as a disk (brief
§12 "do not forget the cloud-init seed disk and console state").

### 5.4 Preflight (complete)

Checks run on the CP against fresh inventory and are re-verified by the
destination agent before `vm.create` (defense in depth; the CP view can be 45 s
stale).

| # | Check | Source of truth | Refusal |
|---|---|---|---|
| 1 | Source/dest schedulable, not cordoned/draining/maintenance (ordinary shared lane; see P7-6 note below) | CP membership | `MIGRATION_SOURCE_UNREACHABLE` / `_DEST_UNREACHABLE` |
| 2 | Dest inventory fresh (≤ 45 s) | CP | `MIGRATION_DEST_UNREACHABLE` |
| 3 | `memory.shared = true` (or hugepages) on **source and dest** | VM hypervisor settings | `MIGRATION_MEMORY_NOT_SHARED` |
| 4 | Every disk on `nfs`, `migratable=true`, `raw`, `direct=true` (O_DIRECT) | volume rows + VM config + dest stord | `MIGRATION_UNSUPPORTED_LOCAL_STORAGE` / `MIGRATION_UNSUPPORTED_QCOW2` / `MIGRATION_DISK_BUFFERED_IO` |
| 5 | Same relative path, export identity (`(server:/export, fsid)`), mountpoint on dest | dest `ValidateExport` | `MIGRATION_DEST_PATH_MISMATCH` |
| 6 | Dest can acquire the volume lease at `E+1` at cutover (standby open now) | dest stord | `MIGRATION_LEASE_CONFLICT` |
| 7 | CPU baseline fingerprint matches (or masking covers it) | inventory + VM config | `MIGRATION_CPU_INCOMPATIBLE` |
| 8 | NICs bridged/access-VLAN, same network ids realized on dest, MTU end-to-end | CP network model + dest nwd | `MIGRATION_UNSUPPORTED_NETWORK` |
| 9 | Migration network is an exclusive migration VLAN or dedicated tunnel (unconditional, D-CL7; no toggle) | CP config + inventory | `MIGRATION_NETWORK_UNISOLATED` |
| 10 | Dest capacity: vCPU, memory+overhead, storage free | inventory | `MIGRATION_DEST_CAPACITY` |
| 11 | No other migration for the VM; host-pair limit | CP migrations table | `MIGRATION_IN_PROGRESS` |
| 12 | VM `Running`, no transient VMM state, no snapshot job | agent report | `MIGRATION_VM_UNHEALTHY` |
| 13 | Seed disk on shared export or regenerable | volume rows | `MIGRATION_SEED_LOCAL` |
| 14 | Anti-affinity group not violated on dest | anti-affinity model | `MIGRATION_ANTI_AFFINITY` |
| 15 | No stale tap/VM with the same id on dest | dest agent | `MIGRATION_DEST_CONFLICT` |
| 16 | For `tcp:` only: both nodes advertise `live-migration.memory-stream-tls` and CH v53 native TLS support; request selects `stream_security = TLS_REQUIRED` (`UNSPECIFIED` refused). `unix:` skips 16–18 and must not carry TLS fields. | `ServiceVersions` inventory + CP config/request | `MIGRATION_TLS_UNSUPPORTED` |
| 17 | For `tcp:` only: CP migration CA configured/consistent; both node migration identities have a non-empty safe agent generation and match one issued public identity exactly (CA/leaf fingerprints, serials, validity windows, IP SANs), serials are issued, non-revoked, and unique under CP issuance checks, chained to the same CA; server leaf IP SAN equals destination `[migration] advertise_address`; CA fingerprint matches CP/request | CP migration CA + issued history + fresh inventory | `MIGRATION_TLS_MATERIAL_MISSING` / `MIGRATION_TLS_MATERIAL_INVALID` / `MIGRATION_TLS_TRUST_MISMATCH` |
| 18 | For `tcp:` only: both sides' migration material is present, confined, regular, readable, `0700`/`0600`, keypair/cert/CA match, required EKUs/SANs, and valid now and through the resolved transfer deadline plus bounded skew; agents revalidate/materialize before side effects | fresh inventory + agent materialization recheck | `MIGRATION_TLS_MATERIAL_MISSING` / `MIGRATION_TLS_MATERIAL_INVALID` / `MIGRATION_TLS_MATERIAL_EXPIRED` |

Codes are normative in [`chv-live-migration-v1`](../contracts/chv-live-migration-v1.md)
§5.1; codes not yet listed there (`MIGRATION_LEASE_CONFLICT`,
`MIGRATION_VM_UNHEALTHY`, `MIGRATION_SEED_LOCAL`, `MIGRATION_ANTI_AFFINITY`,
`MIGRATION_DEST_CONFLICT`) MUST be added to the contract before implementation.
Checks 3–6 and 12–13 are the ones the current tree does not perform; they are
this wave's acceptance criteria. Checks 16–18 are the ADR-056 native-TLS
preflight and refuse before journaling; the destination validates/materializes
before standby create/receive and the source before `migration_intent`/send.
The full TLS decision, materialization/rotation lifecycle, CH v53 assumptions,
and qualification requirements are in ADR-056.

**P7-6 bounded re-home source exception (core-managed only).** The table above
remains the ordinary shared/legacy migration preflight. For an explicit,
bounded P7-6 `DrainNode` re-home, check 1 has a documented source exception:
because `DrainNode` writes `Draining` before re-home preflight/admission runs,
the source may be `TenantReady` or `Draining` in desired and observed state,
provided it is healthy, fresh (heartbeat ≤ 15 s, inventory ≤ 45 s), an active
member, and reports explicit `core-managed` authority. Source scheduling-paused
is allowed because pausing scheduling blocks new placement, not evacuation;
`Maintenance` and other lifecycle states remain refused. The destination has no
exception: it must be `TenantReady` in desired and observed state,
healthy/fresh, schedulable, and never scheduling-paused, cordoned, draining, or
in maintenance. The ordinary shared/legacy lane is unchanged.

**P7-6 CPU-baseline evidence convention.** Strict P7-6 re-home compares an
explicit durable node-inventory label (`node_inventory.labels` JSON object key
`cpu_baseline`, whose value must be a non-empty canonical token of at most 128
ASCII characters from `[A-Za-z0-9._:+-]`) on fresh source and destination
inventory and requires exact equality. Missing labels/key/value, non-string
values, empty or malformed tokens, or mismatched values refuse
`MIGRATION_CPU_INCOMPATIBLE`; stale inventory is refused fail-closed earlier
by the node freshness gate (`MIGRATION_SOURCE_UNREACHABLE` /
`MIGRATION_DEST_UNREACHABLE`), so a stale baseline is never accepted.
Compatibility is never inferred from architecture, CPU count, empty
capabilities, or missing labels. This is the CP P7-6 fail-closed evidence
convention only: it does not resolve the global v1 CPU detection/masking open
question ([`chv-live-migration-v1`](../contracts/chv-live-migration-v1.md) §11
q2) and is not a fleet, lab, or homogeneous qualification claim.

### 5.5 Network handling and cutover

1. **Pre-create on destination:** nwd creates the bridge/VLAN realization and
   the tap (`vm-<vm_id>-<idx>`) before `vm.create`, with the same MAC and
   network id. The tap is untagged on the access-mode bridge
   ([VLAN spec](cluster-network-vlan-spec.md) §5); an existing tap is
   `MIGRATION_DEST_CONFLICT`, not a reuse.
2. **No NAT, no overlay.** Source and destination share an L2 (or the same
   routed VLAN); no translation, no VXLAN in v1 (ADR-021 is design-only).
3. **MAC/IP continuity:** the guest keeps MAC and IP; the destination does not
   run DHCP for it, and a renewal after cutover must reach the external server
   ([VLAN spec](cluster-network-vlan-spec.md) §7). A short lease expiring during
   migration is a warning, not a failure.
4. **GARP after cutover:** destination nwd sends gratuitous ARP once the VM is
   Running (reuse the post-migration path); it is best-effort, and MAC-table
   convergence is not a correctness assumption.
5. **Console:** re-established on the destination; the source socket closes
   during cleanup. The token audience is `node:<dest>` after commit (ADR-029 §6).
6. **Clock:** the guest sees a wall-clock jump if the blackout crosses a second;
   CHV performs no time sync. Documented, not fixed.

### 5.6 Standby open and the lease witness (storage mechanics)

The destination VM definition must exist before `receive-migration`, so the
destination opens every volume while the source still holds write authority at
`E`. The storage contract (§4 rules 3 and 5) makes that legal only under a
`handoff_prepared` ticket and only without write authority; this section pins
how the two sides implement it. No second transport and no new agent-facing
lease RPC are introduced: activation stays control-plane internal (D-CL1).

1. **Ticket first.** Before any destination contact the CP commits
   `handoff_prepared(E+1)` for every attached volume. The destination agent
   acquires that ticket over the existing `AcquireVolumeLease` with purpose
   `handoff_prepare`; the returned grant names the source epoch `E`, this node
   as `handoff_destination_node_id`, and `handoff_epoch = E+1`.
2. **Standby open carries no grant and writes nothing.** The destination opens
   each volume with `standby = true` in the stord open request and **no**
   `VolumeLeaseGrant`: a standby create carries no epoch (contract §4 rule 3).
   The destination agent refuses the standby open unless its own
   `AcquireVolumeLease(handoff_prepare)` call returned the ticket for this
   node; stord cannot read the control plane, so the agent is the enforcement
   point and stord treats the witness as forensic, not authority (the same
   trust split every other `nfs` open uses). stord requires a readable witness
   in `held` or `handoff_prepared` — `fenced`/`suspect` refuse — and returns a
   normal attachment handle **without writing, rewriting, or deleting the
   witness**. This is what "a standby create carries no epoch" means: the
   witness keeps the source's `held@E` record, so a rolled-back transfer needs
   no witness repair and the source is never fenced by its own destination.
   Presenting `E+1` on a write grant here would look like the next epoch to
   stord and would fence the still-live source; the flag exists so no caller
   can do that by accident. Nothing is writable by policy because no guest
   vCPU runs; the deployment relies on the guest not being booted, exactly as
   the contract states.
3. **Activation is observed, never granted to the agent.** After cutover the CP
   verifies the source is quiesced (observed `Paused` or `Stopped`; the store
   parameter is `source_confirmed_stopped`, but contract §4 rule 7 accepts a
   confirmed pause because the safety property is "guest vCPUs quiesced") and
   calls the internal `activate(destination, E+1)`. The row becomes
   `handoff_active`, owned by the destination at `E+1`. The destination agent
   discovers activation by retrying `AcquireVolumeLease(purpose=write)` for its
   prepared hints: before activation the source still owns `E` and the call is
   `NFS_LEASE_HELD`; after activation the same owner sees an idempotent renewal
   at `E+1`, which **promotes the row once to `held`** and turns the prepared
   hint into a write hint (renewal, release, and start authority all require
   `held`; without the promotion a migrated VM could never be explicitly
   restarted). No new stord RPC is needed: the witness stays `held@E` by the
   source until the destination's next lease-confirmed open, which presents
   `E+1`. A witness epoch **behind** the CP grant is the accepted direction and
   is rewritten on that open; only a witness epoch **ahead** of the grant
   fences. The rewrite is forensic ordering, not exclusion: the CP row already
   refuses every other grant, and the source is paused. The guest may already
   be running (the CH receiver resumes at transfer completion); the only
   writer is still this node.
4. **Prepared hints are inert.** A prepared hint never renews and never counts
   as a renewal failure episode, so it can never trigger the pause → stop →
   `write_unfenced` ladder over a non-writable ticket. Enforcement applies only
   to write hints. A prepared hint whose row is `fenced`, `suspect`, released,
   or owned by another node is dropped with a warning; it pauses nothing and
   starts nothing. Every guest-start path (`StartVm`, `RebootVm`, `ResumeVm`
   including the Core-managed Row 9 handler's current-epoch check and the
   executor's durable resume-fence authorization, automatic create/recover)
   already requires the current **write** epoch, so a VM with a prepared hint
   cannot be booted.
5. **Rollback and failure.** A failure before `send_migration` deletes the
   destination VM, closes the prepared handles (no witness change), and
   releases the tickets (`ReleaseVolumeLease` for the prepared row); the source
   keeps writing `E`. A failure after `send_migration` never rewrites the
   witness unless activation succeeded, and never resumes the source (§9.2).
6. **Steady state.** After a completed migration the witness is `held@E+1` by
   the destination and the source holds no handle. The next epoch comparison is
   therefore correct without any cleanup step.

### 5.7 Migration network proof (D-CL7)

Isolation is unconditional, so it needs a proof the CP can evaluate, not a
toggle:

- CP config `[migration] network_cidr` — the exclusive migration segment or the
  operator tunnel's address range. **Unset means every shared migration is
  refused** with `MIGRATION_NETWORK_UNISOLATED`; there is no default and no
  disable switch.
- Agent config `[migration] advertise_address` — the address the migration
  listener binds and the only address reported in inventory. It is not derived
  from the management or public interface.
- Preflight refuses with `MIGRATION_NETWORK_UNISOLATED` when either side is
  unset, when an address is outside `network_cidr`, when the two nodes report
  the same address, or when a source/destination address is the management
  endpoint. The destination URL is `tcp://<dest advertise_address>:<receiver
  port>` and the receiver binds **exactly** that address, never `0.0.0.0`.
- The nested lab sets `advertise_address` to the WireGuard peer address on each
  node, so the memory stream only traverses the tunnel. ADR-056 (implemented
  fail-closed in #1246; unqualified) additionally requires native mTLS on
  `tcp:` streams, so isolation is no longer the sole control but remains
  mandatory; TLS never relaxes CIDR/bind/receiver-URL checks or adds a toggle.
- The migration server leaf IP SAN MUST equal the destination
  `[migration] advertise_address` used in the receiver URL, binding CH v53
  hostname verification to the isolated endpoint; a mismatch refuses
  `MIGRATION_TLS_TRUST_MISMATCH` before journaling. No TLS configuration may
  cause the receiver to bind `0.0.0.0` or a management address.

## 6. State machines

```text
  Pending ──► PreflightPassed ──► Prepared ──► Transferring ──► Cutover
     │              │                 │              │             │
     │ refusal      │ dest/lease      │ before send  │ after send  ▼
     ▼              ▼                 ▼              ▼         Activating
  Refused      RolledBack        RolledBack     NeedsAttention      │
                                                                    ▼
                                                                Completed
```

`Transferring` covers Cloud Hypervisor's memory pre-copy and the final round;
`Cutover` is successful `send_migration`. `Activating` covers `E+1` activation
and the placement commit, and `Completed` requires both. A failure after
`send_migration` is `NeedsAttention`, never a rollback. New enum values ship
only via the contract. Disk phases are never entered in shared mode.

| From | Failure | Edge | Guest impact |
|---|---|---|---|
| Preflight | any typed refusal | → `Refused` | none; VM untouched |
| Prepared | destination create/tap/lease failure | → `RolledBack` | none; source still runs |
| Transferring, before `send_migration` is invoked | intent not persisted / send not started | → `RolledBack` | none; source still runs |
| Transferring/Cutover, after `send_migration` is invoked | link error, timeout, dest CH error | → `NeedsAttention` | source MUST NOT resume; operator inspects |
| Activating | `E+1` not activated within 60 s | → `NeedsAttention` | cutover happened; source stopped |
| Commit | DB/placement write fails | → `NeedsAttention` (retry commit; never `Failed`, never resume source) | dest runs; placement repaired by operator |
| Cleanup | GARP/telemetry failure | stay `Completed` | warning only |

**Cutover is definitive:** it is the successful `send_migration` final round,
recorded as `cutover_at`. The destination receiver resumes at that instant
(`crates/chv-agent-core/src/migration.rs:142`), which is physically after the
source was paused, so guest execution never overlaps. Before cutover the source
is authoritative; after it the destination is. Once `send_migration` has been
invoked the source is **never** auto-resumed, even when activation or placement
commit fails; the reaper resolves ambiguity to `NeedsAttention`, never to a
rollback. (D-CL2.)

## 7. API and proto surface

### 7.1 Proto (behavior; numbering owned by the contract)

`MigrateVmRequest` gains:

| Field (Proposed) | Meaning |
|---|---|
| `mode` | `shared_storage_memory` \| `local_precopy`. Absent is the legacy `local_precopy`; shared MUST be explicit. Proto enum `MigrationMode`; numbering additive. |
| `pause_first` | Rejected with `shared_storage_memory` (§7.3). |
| `preflight_only` | Run preflight and return the report without journaling. |
| `blackout_budget_ms` | Operator SLO ceiling (default 5000) recorded on the row; overrun alerts, it does not abort a cutover (D-CL8). |

`MigrationProgress` adds `mode`, memory bytes/rounds, `blackout_ms`,
`blackout_guest_ms`, `blackout_clock_verified`, `cutover_at`, and
`preflight_report` (check/result/reason).

ADR-056 additive carriers (implemented in #1246; exact tags in contract §7 and
ADR-056 §8): `MigrationConfig.stream_security = 14`
(`MIGRATION_STREAM_SECURITY_UNSPECIFIED = 0`,
`MIGRATION_STREAM_SECURITY_TLS_REQUIRED = 1`; no plaintext enum value),
`MigrationConfig.migration_tls_ca_sha256 = 15`, `NodeInventory.migration_tls = 20`
(public certificate metadata only including agent identity
`generation = 14`, never keys/PEM/CSR bodies), additive migration CSR/identity
fields on enrollment/rotation, and feature token
`live-migration.memory-stream-tls`. `MigrateVmRequest` carries these through
its `config = 6`; no separate operator TLS field, BFF toggle, or
`transport.security` override is added. `unix:` migration omits them.

### 7.2 Typed refusals

`MIGRATION_UNSUPPORTED_LOCAL_STORAGE`, `MIGRATION_UNSUPPORTED_QCOW2`,
`MIGRATION_DISK_BUFFERED_IO`, `MIGRATION_DEST_PATH_MISMATCH`,
`MIGRATION_CPU_INCOMPATIBLE`, `MIGRATION_UNSUPPORTED_NETWORK`,
`MIGRATION_NETWORK_UNISOLATED`, `MIGRATION_DEST_CAPACITY`,
`MIGRATION_IN_PROGRESS`, `MIGRATION_VM_UNHEALTHY`,
`MIGRATION_SOURCE_UNREACHABLE`, `MIGRATION_DEST_UNREACHABLE`,
`MIGRATION_LEASE_CONFLICT`, `MIGRATION_SEED_LOCAL`,
`MIGRATION_PAUSE_FIRST_UNSUPPORTED`, `MIGRATION_TLS_UNSUPPORTED`,
`MIGRATION_TLS_MATERIAL_MISSING`, `MIGRATION_TLS_MATERIAL_INVALID`,
`MIGRATION_TLS_MATERIAL_EXPIRED`, `MIGRATION_TLS_TRUST_MISMATCH`. Runtime
`MIGRATION_TLS_HANDSHAKE_FAILED` (contract §5.2) is used only when a handshake
failure is proven to leave the source `Running`/resumable; otherwise the
existing ambiguous/no-source-resume rules apply. This list is a convenience
view only; the normative registry is
[`chv-live-migration-v1`](../contracts/chv-live-migration-v1.md) §5.1. A code
not in that registry MUST NOT be used. Refusals are terminal and returned
**before journaling** (brief §D3). The reaper MUST NOT retry them; no refusal
falls back to plaintext or auto-resumes the source.

### 7.3 `pause_first` semantics change

Today `pause_first=false` is rejected everywhere by the #656 gate
([`live-migration-spec.md`](../component/live-migration-spec.md)). In shared
mode the disk phase does not exist, so:

- `pause_first` is **rejected** for shared VMs with
  `MIGRATION_PAUSE_FIRST_UNSUPPORTED`: pausing before memory pre-copy would
  make it stop-and-copy and violate the blackout SLO.
- For `local_precopy`, the #656 gate is unchanged until #394 is proven: only
  `pause_first=true`.
- The UI chooses the mode from eligibility: shared VMs show "Live (shared
  storage)" and the blackout target; others show the stop-the-world warning.

### 7.4 CLI and BFF

`chvctl vm migrate <vm> --to <node> [--mode shared-storage-memory|local-precopy]
[--preflight] [--blackout-budget 5s]`. `--mode shared-storage-memory` on an
ineligible VM prints the typed reason and exits non-zero; `--preflight` never
mutates. The BFF uses `mutateWithRefresh()` and reads the CP's eligibility
report rather than re-deriving it.

## 8. Data model

Additive to the existing `migrations` table (numbering owned by the
implementation PR):

| Column | Meaning |
|---|---|
| `mode` | `shared_storage_memory` \| `local_precopy`; immutable after journaling. |
| `preflight_report_json` | Per-check result, so a refusal is auditable. |
| `memory_total_bytes`, `memory_bytes_transferred`, `precopy_round` | Progress; persisted every ~5 s. |
| `cutover_at` | Set exactly once; gates auto-rollback (§9). |
| `blackout_ms` | Canonical host-timeline blackout (D-CL8). |
| `blackout_guest_ms` | Guest/network probe result, or `NULL`. |
| `blackout_clock_verified` | Whether host clocks were NTP-verified for this measurement. |
| `source_vmm_id`, `dest_vmm_id` | Split-VM detection. |
| `reaper_resume_state` | `none` \| `allowed` \| `blocked`; post-cutover is `blocked`. |
| `placement_decision_id` | Links to the CP placement decision ([control-plane spec](cluster-control-plane-spec.md) §8.3). |

Idempotency: one non-terminal migration per VM (partial unique index on
`vm_id` where state is non-terminal); a duplicate request returns `Conflict`.
The reaper keys off `updated_at` and `cutover_at`, never agent wall-clock.

## 9. Failure modes and recovery

### 9.1 Before `send_migration` is invoked

The source still runs (it is paused only inside the final round of
`send_migration`). A failure here is `RolledBack` **only** when the CP confirms
the source is still running and never entered the send path; then tear down the
destination VM/tap, release the prepared `E+1`, and keep the source placement.
If the source may have accepted migration state, it is a post-cutover failure
(§9.2) and MUST NOT be resumed. Partial destination state is cleaned by the
agent; failed cleanup is reaped boundedly.

### 9.2 After `send_migration` is invoked

No automatic rollback and **no source resume**, ever. If activation or
placement commit fails, the migration is `NeedsAttention`; the source remains
stopped with a durable `migration_intent`, and the destination is the only
possible writer. The reaper sets `reaper_resume_state = blocked`; the operator
follows the runbook ([`docs/OPERATIONS.md`](../../OPERATIONS.md), migration
section). A destination left running without `E+1` active is an incident:
alert on `NeedsAttention` with `cutover_at != null`.

### 9.3 Split-VM

The CP records both VMM ids and `cutover_at`. If both agents report `Running`
after cutover, it opens a critical split-VM incident — a journal event
(`event=split_vm`), not an API refusal code, because §5.1 is the only refusal
registry — instructs the source to stop, and escalates to host fencing if it
cannot; the design prevents it by never resuming the source after cutover.

### 9.4 Reaper

Reuses `migration_reaper.rs`: a non-terminal migration whose `updated_at` has
not moved past the stall timeout is failed; `agent_cancel_pending` drains
`CancelMigration` to both agents, and a CH transfer task is not force-dropped. A
stale row with `cutover_at != null` is never auto-rolled-back.

### 9.5 Operator runbook

1. `chvctl migration show <id>` → phase, blackout, cutover, agent task state.
2. Pre-cutover stuck: cancel; confirm source Running; delete dest leftovers.
3. Post-cutover stuck: do **not** start the source; inspect the destination
   console; resume/rebuild, or restore from backup ([backup spec](backup-restore-spec.md)).
4. Split-VM alert: stop one side immediately; preserve both consoles/logs.

### 9.6 Relationship to #394

#394 (concurrent-write block migration) is **not solved by this program and not
required for it**. Shared-storage migration moves no disk blocks, so the dirty
bitmap/write-canary defect in
[`live-migration-spec.md`](../component/live-migration-spec.md) does not apply.
`local_precopy` remains stop-the-world and gated as today; no document may claim
this spec fixes #394 or enables live migration on local storage.

## 10. Security

- **For `tcp:`, the CH memory stream uses native mTLS (ADR-056, implemented in
  #1246, unqualified) and remains subject to D-CL7.** Both controls are mandatory: a
  dedicated `role = migration` network (exclusive VLAN/segment, firewalled to
  cluster nodes) or an operator-provided WireGuard/IPsec tunnel, **and** a
  role-correct confined `tls_dir` snapshot per migration (`ca-cert.pem` plus
  client or server cert/key, directories `0700`, files `0600`; never a secret
  in CP journals). There is no unencrypted fallback for `tcp:` and no
  `migration.transport.security` toggle/insecure override; existing
  development-only `allow_insecure_unauthenticated` /
  `allow_insecure_migration_dispatch` flags cover only stord disk-token
  dispatch and cannot disable memory-stream TLS. A non-isolated
  network is refused (`MIGRATION_NETWORK_UNISOLATED`); missing/malformed/
  expired/mismatched material is refused before journaling/`migration_intent`
  with `MIGRATION_TLS_*`; a runtime handshake failure fails before memory
  transfer, leaves the source `Running`/resumable only with observed proof,
  logs attributable role/stage/peer details (compare #402), and never retries
  in plaintext or auto-resumes on a TLS error string. `unix:` same-node
  migration and the stord disk channel are unchanged.
- **Migration TLS trust domain:** a dedicated migration CA separate from node,
  CP, and stord trust; migration keys are agent-local CSR-issued identities
  (private keys never reach the CP), server leaf IP SAN binds to destination
  `[migration] advertise_address`, preflight validates CA/trust/EKU/SAN/expiry/
  revocation on both nodes, and rotation affects only new handshakes (in-flight
  migrations stay pinned to their materialized snapshot). CH v53 verifies the
  client CA chain, not source node identity; residual risk is documented in
  ADR-056 §10 and mitigated by the dedicated CA, per-node certs, revocation/
  preflight, and mandatory D-CL7.
- **Control-plane dispatch** uses ADR-029 mTLS and per-node identities; no new
  transport here.
- **Migration token:** the existing CP-minted HMAC binds
  source/destination/volume/expiry and is checked by the destination stord
  (`crates/chv-stord-core/src/migration/auth.rs`). Shared mode does **not** mint
  per-volume migration authorizations and does not use the token to grant disk
  access; storage authority is the CP `volume_lease` transaction (D-CL1). The
  token remains for the `local_precopy` disk stream.
- **Destination and source authenticity:** dispatch uses node identity
  (ADR-029) and the CP-supplied endpoint. For `tcp:` memory streams, the CH
  stream additionally authenticates the destination server certificate against
  the dedicated migration CA and destination IP SAN and requires a migration
  client certificate (CA chain only; no source CN pinning in CH v53). **Tenant
  isolation:** migration never changes tenant ownership, and the destination
  must be in the same tenant/project scope; cross-tenant is refused.

## 11. Observability

| Metric | Type | Labels |
|---|---|---|
| `chv_migration_total` | counter | `mode`, `result` |
| `chv_migration_blackout_seconds` | histogram | `mode` |
| `chv_migration_preflight_refusal_total` | counter | `code` |

These names are canonical in D-CL12; E06 owns the dictionary. Logs: one event
per phase transition with `migration_id`, `vm_id`, source/dest, `mode`,
`blackout_ms`, `blackout_source`, `reason`. Alerts: `NeedsAttention` with
`cutover_at != null`; blackout p99 > 5 s for 1 h; split-VM (page).

## 12. Performance and SLO

| Objective | Target | Acceptable | Measurement |
|---|---|---|---|
| Blackout | **≤ 1 s p99** | ≤ 5 s p99 | Canonical host timeline: destination running minus source paused on NTP-synchronized hosts (`blackout_clock_verified`). A guest/network probe is reported separately as `blackout_guest_ms`; it is never substituted for the host value. If clocks are unverified, report `blackout_unknown` (D-CL8). |
| Migration success | ≥ 99 % first attempt under load | — | 100 consecutive runs (brief §9) |
| Pre-copy convergence | ≤ 60 s for a 16 GiB idle-ish VM on 10 GbE | ≤ 180 s | CH progress events |
| Concurrency | 1/VM; ≤ 2/host pair; `host.max_concurrent_migrations` default 2 | — | CP admission |

Blackout is dominated by final dirty-page transfer and device-state
serialization; a high-dirty-rate VM may never converge. The CP caps pre-copy
rounds and wall time with `max_precopy_rounds` and `max_precopy_seconds`
(independent of the blackout SLO), and either forces stop-and-copy (recorded
explicitly in the progress record) or refuses with
`MIGRATION_DID_NOT_CONVERGE`. `blackout_budget_ms` is not a pre-copy cap and
does not abort a cutover (D-CL8).

## 13. Rollback

Operation rollback, not version rollback: failures before `send_migration` is
invoked roll back automatically (§9.1); after it, nothing is rolled back and
the source is never resumed (§9.2). Disabling `migration.live.enabled` stops
new shared migrations; in-flight ones finish or are cancelled by the operator.
Shared mode changes no disk state, so there is nothing to revert on storage;
reverting placement is another migration. The `local_precopy` rollback behavior
is unchanged and owned by
[`live-migration-spec.md`](../component/live-migration-spec.md).

## 14. Qualification

1. 3- and 5-node lanes: 100 consecutive shared migrations per topology under
   CPU/memory/network/disk load; zero data-integrity failures, zero lost VMs,
   blackout p99 ≤ 5 s (target ≤ 1 s), distribution recorded.
2. Every typed refusal in §7.2 has a negative test that fails before journaling
   and leaves the VM untouched.
3. Failure injection (kill destination agent, break the migration network,
   stall CH) before `send_migration` rolls back and resumes the source; after
   it, produces `NeedsAttention` + `reaper_resume_state = blocked` and **no**
   source resume. Kill the CP immediately after cutover and assert the source
   still never resumes.
4. Split-VM test: force both sides Running; assert the critical alert and the
   runbook path.
5. Network continuity: guest keeps IP/MAC, ARP resolves within 1 s after GARP,
   no DHCP conflict; console reconnect targets the destination and the source
   token is refused; evidence under `docs/evidence/cluster-1.0/` records exact
   CHV/CH versions and host count ([qualification spec](cluster-qualification-spec.md)).
6. Native TLS migration stream (ADR-056, issue #1246): nested-KVM qualification
   evidence under `docs/evidence/` with exact CHV commit and CH v53 hash shows
   TCP `shared_storage_memory` migration succeeds with mTLS on both sides;
   packet capture at a point where plaintext would be visible absent TLS
   (inside/decapsulated from the operator tunnel or on the exclusive migration
   segment before encapsulation) shows TLS records and **no plaintext guest
   memory**; missing/invalid/expired material is refused before journaling/
   `migration_intent` with the VM untouched; a mismatched CA fails the handshake
   with source `Running`/resumable and attributable logs; rotation during an
   in-flight migration does not break its pinned snapshot; `unix:` same-node
   migration remains unchanged; D-CL7 isolation is still enforced with no
   toggle/downgrade. Per the approved 2026-12-31 issue #1399 limitation
   decision
   ([approved disposition](../../plans/2026-12-31-1399-core-local-precopy-limitation-and-q1-scope.md)),
   Core-managed pause-first `local_precopy` is out of current Core-managed
   qualification scope and the separate `local_precopy` (pause-first
   disk+memory) `tcp:` leg is not a prerequisite for Core-managed
   `shared_storage_memory` qualification, #1246 closure, or a conditional pin
   decision. The `local_precopy` `tcp:` path itself requires its own separate
   nested-KVM evidence with the same checks and no-plaintext packet capture if
   it is ever claimed; shared-storage evidence does not substitute for it, and
   until it is recorded `local_precopy` `tcp:` TLS remains explicitly
   unqualified/blocked with no encrypted-migration claim covering that path.
   Any future Core-managed `local_precopy` support or encrypted-migration claim
   for that path requires a separate ADR/security decision, implementation, and
   qualification plan. `unix:` legacy remains unchanged/unqualified and
   end-to-end legacy CLI/BFF proof remains unexecuted/unqualified/out of
   current scope because #1416 closed deferred on 2027-01-02 with no supported
   `receiver_url` carrier. Keep #1246 open until its other shared-storage/
   D-CL7/security/advisory/provenance/independent-review/approval gates pass.

## 15. Open questions

1. Resolved: no release-then-acquire gap. The CP pre-commits
   `handoff_prepared(E+1)` before transfer and the destination activates it at
   cutover (D-CL1, D-CL2). A third host cannot win because the CP refuses a
   second prepared handoff.
2. Resolved: `pause_first` is **rejected** for
   `shared_storage_memory` (`MIGRATION_PAUSE_FIRST_UNSUPPORTED`), not ignored.
3. Resolved: convergence is capped by `max_precopy_rounds` and
   `max_precopy_seconds`; `blackout_budget_ms` is an SLO, not an abort. Forcing
   stop-and-copy is explicit in the progress record.
4. Resolved: host-side timeline on NTP-synchronized hosts is the canonical v1
   measurement; a guest probe is reported separately or as `null` (D-CL8).
5. Multi-NIC ordering and GARP burst rate.
6. Hugepages as an alternative to `memory.shared`: supported or refused?
7. Is migration allowed while a backup snapshot runs ([backup spec](backup-restore-spec.md)
   §6)? Current answer: no concurrent migration and backup for the same VM.
8. Resolved and implemented in #1246 by
   [ADR-056](../adr/056-migration-memory-stream-tls.md): `tcp:` memory streams
   use Cloud Hypervisor v53 native mTLS via `tls_dir` with a dedicated
   migration CA, fail-closed `MIGRATION_TLS_*` preflight, confined
   per-migration snapshots, rotation isolation, attributable handshake logs,
   and D-CL7 still mandatory; `unix:` and stord unchanged. The implementation
   remains **unqualified**: the 2027-01-01
   [Q1/W1.3 evidence](../../evidence/migration-tls-q1-qualification-1efaf7d0.md)
   (`1efaf7d0`, merged in PR `#1428`) records exercised narrowed Core-managed
   shared-storage scope PASS including D-CL7 direct-CH TLS/plaintext-capture
   checks, but Q1 is NOT QUALIFIED pending G1 approver dispositions, G2
   review/security acceptance, advisory-discharge plan §5 exit criteria
   disposition, G3 maintainer approval, and D1; see also
   `docs/evidence/migration-memory-stream-tls-1246.md` for the earlier evidence
   lineage and `docs/plans/2027-01-01-1246-d1-approval-decision-request.md` for
   the pending decisions.
