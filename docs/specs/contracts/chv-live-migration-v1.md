# CHV Live Migration v1
**Status:** Proposed — 2026-12-08; amended 2026-12-26 by [ADR-056](../adr/056-migration-memory-stream-tls.md) (native TLS migration memory stream; implemented fail-closed in #1246, unqualified)
**Consumers:** `chv-webui-bff`, `chvctl`, `chv-controlplane-service` (orchestrator, migration, reaper), `chv-agent-core` (migration), `chv-nwd-core` (tap pre-create + GARP), qualification harness
**Authority:** ADR-033 (live migration over shared storage), extending ADR-012 (disk pre-copy, which remains the pause-first path), with ADR-029 owning dispatch transport and ADR-031 owning the storage substrate; [ADR-056](../adr/056-migration-memory-stream-tls.md) owns the native TLS migration-stream design
**Core-managed design:** [`core-managed-live-migration-design.md`](../cluster/core-managed-live-migration-design.md) (Proposed design, Phase 7 P7-2; contract codes and invariants in this document are unchanged, and no runtime behavior is claimed).

## 1. Purpose and scope

This contract defines the operator-facing and CP↔agent shape for
**shared-storage, memory-only live migration**: the VM's disks stay on the
same NFS export at the same absolute path on both hosts; only memory, CPU, and
device state move.

In scope:

- the migration request/response shape, including the mode discriminator;
- preflight, with typed refusal codes, executed before journaling;
- progress, blackout measurement, and the definitive cutover point;
- rollback and no-rollback semantics per phase;
- interaction with the existing pause-first path.

Out of scope, and explicitly **not claimed**:

- local-storage live migration (block migration). Issue **#394** is not
  solved by this contract and remains out of scope. The pause-first path
  (`pause_first=true`) stays the fallback for local-disk, NAT, overlay,
  passthrough, and non-shared-memory VMs.
- concurrent-write disk convergence, dirty-bitmap interception of guest
  writes, or post-pause dirty sweeps.
- cross-control-plane migration, multi-VM batch migration, and post-copy.
- Volvisor-owned `native-local` volumes, which remain migration-ineligible
  (`chv-volume-backend-v1` §10).

The implementation MUST reuse `send_migration`/`receive_migration`
(`crates/chv-agent-runtime-ch/src/process.rs`) and the existing orchestrator
phases; it MUST NOT reimplement Cloud Hypervisor migration.

## 2. Normative terms

The key words **MUST**, **MUST NOT**, **SHOULD**, and **MAY** are normative.

| Term | Meaning |
|---|---|
| Shared-storage mode | `mode = shared_storage_memory`. Disk bytes do not cross hosts. |
| Pause-first mode | The existing `pause_first=true` path (`mode = local_precopy`). VM paused for the whole disk+memory transfer. Not live migration. |
| Preflight | A side-effect-free evaluation of every precondition, returning either `ok` or one typed refusal. |
| Cutover | Successful `send_migration`: the source is paused and the destination receiver has accepted the final state. Before it, rollback to the source is permitted; after it, the source is never resumed. Placement commit follows. |
| Blackout | Host-timeline interval `destination_running_at − source_paused_at` on NTP-synced hosts; guest probe reported separately (D-CL8). |
| Migration network | The L2/L3 segment carrying Cloud Hypervisor's memory migration stream. For `tcp:` it is the unconditionally isolated segment/tunnel (D-CL7) carrying native mTLS (ADR-056); `unix:` same-node migration is unchanged. |

## 3. Wire/API shape

### 3.1 Request

`POST /v1/vms/mutate` with `action = "migrate"` (JSON), the existing route used
by the WebUI and `chvctl`; preflight is the same route with
`"preflight": true`. No new migration route is invented. The gRPC carrier is
the existing `MigrateVmRequest` in
`proto/controlplane/control-plane-node.proto`; new fields are additive and
generated code owns numbering.

```json
{
  "action": "migrate",
  "vm_id": "vm-123",
  "target_node_id": "node-b",
  "mode": "shared_storage_memory",
  "expected_placement_generation": 7,
  "operation_id": "op-01J...",
  "options": {
    "blackout_budget_ms": 5000,
    "bandwidth_limit_bytes_per_second": null
  }
}
```

Rules:

1. `mode` is **required** for new clients. `shared_storage_memory` is the only
   live value. An **absent** `mode` retains the legacy `local_precopy`
   (pause-first) behavior on the same route, unchanged; it MUST NOT be treated
   as shared. A client that explicitly sends an unknown mode is
   `INVALID_ARGUMENT`.
2. `pause_first` MUST NOT be accepted with `shared_storage_memory`; it is
   `MIGRATION_PAUSE_FIRST_UNSUPPORTED`. A caller that wants pause-first sends
   `mode = local_precopy` with `pause_first = true`.
3. `source_node_id` MUST equal the VM's recorded placement, and MUST NOT equal
   `dest_node_id`.
4. `expected_placement_generation` fences concurrent placement changes.
5. `operation_id` MUST be stable across client retries of the same logical
   migration.
6. In shared-storage mode the CP MUST NOT mint per-volume migration
   authorizations (`MigrationVolumeAuthorization`). No disk stream is opened;
   minting them would imply a disk phase that does not exist.

### 3.2 Response

```json
{
  "migration_id": "mig-...",
  "operation_id": "op-01J...",
  "vm_id": "vm-123",
  "mode": "shared_storage_memory",
  "phase": "PreflightPassed|Prepared|Transferring|Cutover|Activating|Completed|Failed|RolledBack|NeedsAttention",
  "placement_generation": 8
}
```

`placement_generation` is the generation the migration intends to commit
(`expected_placement_generation + 1`); it is not applied until cutover.

### 3.3 Preflight

Preflight is idempotent, read-only, and safe to call repeatedly. It MUST be
executed by the CP with fresh observations from **both** agents before the
migration is journaled. A refusal is terminal for that request; the caller
gets a new request only after the operator changes the configuration.

```json
{
  "ok": false,
  "refusals": [
    {"code": "MIGRATION_UNSUPPORTED_QCOW2", "volume_id": "vol-9",
     "detail": "qcow2 image lock prevents a two-host open; class nfs requires raw"}
  ],
  "evaluated_at": "2026-12-08T10:00:00Z",
  "source_node_id": "node-a",
  "dest_node_id": "node-b"
}
```

Preflight MUST check, at minimum: every disk's storage class, image type, and
`direct=true` (O_DIRECT) mode; `memory.shared` (or hugepages) on **both**
source and destination; CPU baseline compatibility; the destination's mount
path and export identity for every volume; destination capacity; network
identity and tap pre-creation feasibility; **unconditional** migration-network
isolation (D-CL7); for every `tcp:` migration, native TLS capability, CA/trust
consistency, and valid confined migration material on both nodes (§3.5,
ADR-056); and the absence of another in-flight migration for the VM.

### 3.4 Cloud Hypervisor v53 migration send tuning (#1247)

CHV sends **explicit** migration tuning on every `vm.send-migration` call.
The defaults below are CHV-owned policy pinned to Cloud Hypervisor v53
semantics, not implicit upstream defaults: every request body MUST serialize
all four tuning keys alongside `destination_url`, including defaults and in a
stable order.

| Field | CHV default | Valid values | Semantics |
|---|---|---|---|
| `downtime_ms` | `300` | integer `>= 1` | Maximum downtime target, milliseconds. |
| `timeout_s` | `3600` | integer `>= 1` | Worker-side migration timeout, seconds. |
| `timeout_strategy` | `Cancel` | `Cancel` or `Ignore` | `Cancel` cancels the transfer on timeout and leaves the source authoritative/running; `Ignore` continues. |
| `connections` | `1` | integer `1..=128` | Parallel migration TCP connections. `> 1` MUST be refused for `unix:` destination URLs before any connect or HTTP call. |

Default request body for `tcp:` (ADR-056, implemented in #1246; `tls_dir`
always present for `tcp:` and omitted for `unix:`, as described in §3.5):

```json
{"destination_url":"tcp:10.0.0.2:49152","tls_dir":"/var/lib/chv/agent/migration-tls/<vm_id>/<migration_id>/source","downtime_ms":300,"timeout_s":3600,"timeout_strategy":"Cancel","connections":1}
```

Wire and validation rules:

1. The gRPC carrier adds optional fields to `MigrationConfig`:
   `downtime_ms = 10`, `timeout_s = 11`, `timeout_strategy = 12`
   (`MIGRATION_TIMEOUT_STRATEGY_UNSPECIFIED = 0`, `CANCEL = 1`, `IGNORE = 2`),
   and `connections = 13`. They are additive: absent fields, legacy requests,
   and old peers select the CHV-owned defaults above. An explicit zero,
   out-of-range value, or unknown strategy value fails closed.
2. The BFF `MutateVmRequest` adds optional `downtime_ms = 6` and
   `timeout_s = 7`; `chvctl vm migrate` and `chvctl migrate start` expose
   `--downtime-ms` and `--timeout-s`. Omitting them preserves the pre-#1247
   request shape and default behavior. BFF and CP remain the
   validation/authorization/audit authorities.
3. The CP validates tuning at admission **before journaling** and freezes the
   resolved options in the durable request/correlation carrier used for
   dispatch and replay, with no DB migration. For the legacy E09 path the
   frozen values ride `operations.correlation_id` as stable optional
   `:downtime_ms=...:timeout_s=...:timeout_strategy=...:connections=...`
   tokens only when non-default (default correlation strings stay
   byte-identical; absent legacy keys select the CHV defaults, while
   present-but-malformed, out-of-range, or unknown-strategy tuning tokens fail
   closed with a typed error instead of silently changing policy); the Core
   P7-5 path carries them in the durable `MigrateVm` command JSON and
   correlation carrier. Replay uses the frozen values; reusing the same
   operation id with changed tuning is `CONFLICT`.
4. **Transport timeout vs worker timeout.** Cloud Hypervisor v53
   `vm.send-migration` returns after spawning the asynchronous migration
   worker. The adapter's HTTP send timeout is a fixed bounded transport guard
   (currently 2 h) and is **distinct** from the worker-side `timeout_s`. A
   timed-out HTTP send or lost reply is ambiguous: the request may have
   reached the VMM and the worker may still be running, so it MUST NOT by
   itself be classified as definite source-still-running.
5. **Completion wait.** The adapter waits for the worker's terminal state
   using a deadline derived from `timeout_s` plus bounded grace (currently
   `min(timeout_s, 7 days) + 60 s`), replacing the former fixed 2 h completion
   wait. The CP's `MigrationConfig.total_timeout_seconds` and phase timeouts
   remain the outer migration deadline. If the completion deadline expires
   without observed proof, the outcome is ambiguous/fail-closed
   (`MIGRATION_CUTOVER_UNKNOWN` / `NeedsAttention`), never a definite
   source-resumed classification.
6. **Cancel timeout proof.** A Cloud Hypervisor worker timeout under `Cancel`
   yields the typed migration failure `MIGRATION_TIMEOUT_CANCELED`
   (`ChvError::MigrationTimeoutCanceled`) only when both of these are present:
   (a) observed source-resumed proof through the existing VMM
   lifecycle/`vm.counters` probe showing the source resumed and the VMM still
   alive (`vm.counters` HTTP 200), and (b) Cloud Hypervisor v53's explicit
   worker-timeout diagnostic for the exact requested `timeout_s`
   (`Precopy: Timeout reached: {timeout_s}s: migration didn't converge in time`)
   appended to `cloud-hypervisor.stderr.log` after the pre-send byte watermark
   captured before issuing `vm.send-migration`. The adapter bounds this check
   to a 64 KiB tail starting at `max(watermark, len - 64 KiB)`. Elapsed client
   time alone never proves the worker timeout fired because Cloud Hypervisor
   starts the worker timeout clock later (in `MemoryMigrationContext::new()`
   after destination setup). If the log is missing, unreadable, shorter than
   the watermark, or the exact diagnostic is absent (including a non-timeout
   failure after the client deadline, a stale line before the watermark, or a
   diagnostic for a different `timeout_s`), the adapter conservatively returns
   the existing typed `ChvError::MigrationSourceResumed` (still definite
   source-still-running, never timeout-canceled); this is also the fallback
   for adopted VMs without a usable runtime log. When the typed
   timeout-canceled failure is emitted, the source VM remains `Running`, the
   migration record clears its intent with reason `timeout_canceled` and
   clears the source start fence, and the operation terminates as `Failed`
   with the typed `MIGRATION_TIMEOUT_CANCELED` reason — not
   `OutcomeUnknown`/`NeedsAttention`. Source-still-running is asserted only
   from observed proof; an unproven timeout remains ambiguous/fail-closed and
   never auto-resumes the source.

### 3.5 Native TLS migration stream (ADR-056, implemented; unqualified)

**Status:** implemented fail-closed in #1246; ADR-056 remains authoritative for
the full decision, and nested-KVM packet-capture qualification has not been
recorded (`docs/evidence/migration-memory-stream-tls-1246.md`). Passing tests
does not qualify or authorize an encrypted-migration support claim.

- Every Cloud Hypervisor `vm.send-migration` and `vm.receive-migration` whose
  URL is `tcp:` MUST carry a role-correct, agent-materialized `tls_dir`:
  source directory contains exactly `ca-cert.pem`, `client-cert.pem`,
  `client-key.pem`; destination directory contains exactly `ca-cert.pem`,
  `server-cert.pem`, `server-key.pem`. There is **no unencrypted fallback for
  `tcp:`** and no operator transport toggle. `unix:` URLs are unchanged and
  MUST NOT carry `tls_dir` (CH v53 rejects the combination).
- The migration stream uses a dedicated migration CA trust domain, separate
  from node/CP/stord identities. Migration private keys are generated agent-side
  and issued via CSRs (never returned by the CP or stored in CP journals);
  server leaf IP SAN is the exact destination `[migration] advertise_address`.
  Public metadata only is reported in `NodeInventory.migration_tls`, including
  the committed agent identity generation (`generation = 14`); the capability
  token is `live-migration.memory-stream-tls`; additive carriers and exact
  proto tags/config fields are in ADR-056 §8. Issued serials are unique across
  nodes and kinds as enforced by CP issuance checks/transactions (no new schema
  migration or DB unique index is added in L3b), recorded atomically with
  append-only public issued-identity metadata; preflight requires a non-empty
  safe generation and exact public-field equality with one issued identity for
  that node (prior still-valid generations allowed, mixed/unissued/revoked
  refused).
- Each agent materializes an immutable, confined per-migration snapshot under
  its runtime state (`{runtime_dir}/migration-tls/<vm_id>/<migration_id>/<role>/`,
  directories `0700`, files `0600`, regular files only, symlinks/traversal
  rejected), atomically published after validating the complete role file set,
  key/cert match, chain/CA trust, EKUs/SANs, and validity. The source agent
  materializes **before** persisting `migration_intent`; the destination agent
  materializes **before** standby `vm.create`/`receive-migration`. Failure is a
  typed §5.1 refusal (CP preflight before journaling; agent revalidation with
  the same code rolled back pre-send if admission was already journaled)
  before `migration_intent`/CH transfer, never a mid-transfer failure.
- Preflight (before the CP journals the migration) evaluates both nodes' fresh
  capability and public material metadata, CP migration CA config, CA/trust
  consistency, EKU/SAN binding, and validity horizon through the resolved
  transfer deadline. Missing/malformed/expired/mismatched material is refused
  with the §5.1 `MIGRATION_TLS_*` codes. Dispatch-time revalidation is
  mandatory defense-in-depth before side effects.
- In-flight migrations are pinned to their materialized snapshot. Identity/CA
  rotation affects only new preflight/handshakes and MUST NOT mutate or delete
  a snapshot used by an in-flight transfer. Cleanup occurs only after CH
  workers/connections terminate; ambiguous crash leftovers are retained/logged
  by a bounded non-destructive orphan sweep.
- A runtime handshake failure (for example a mismatched CA/material changed
  after preflight) MUST fail before memory transfer, keep the source
  `Running`/resumable with observed source-running proof (otherwise the
  existing ambiguous/no-resume rules apply), clean up the destination, log
  attributable `migration_id`/`operation_id`/`role`/`stage`/peer details without
  key/PEM material, and never retry in plaintext or auto-resume the source on a
  TLS error string (compare #402). Misclassification uses
  `MIGRATION_TLS_HANDSHAKE_FAILED` (§5.2) only with that proof; the source
  durably rolls back intent with provenance `tls_handshake_failed`, persists
  observed `Running`, retains the source snapshot on non-success, and a
  persistence/cancellation failure parks `NeedsAttention` with the fence
  closed. The destination never claims source-running proof: a classified
  destination runtime handshake failure surfaces as internal
  `ChvError::MigrationTlsHandshakeFailed` and may remove only the destination
  snapshot after its in-flight receive worker returns, while the record still
  parks `NeedsAttention`/`MIGRATION_CUTOVER_UNKNOWN` and retains standby/tickets;
  generic post-receive-start failures/unknowns retain the snapshot.
- **D-CL7 remains unconditional.** TLS is additional confidentiality and
  authentication, not a replacement for an exclusive migration VLAN or
  dedicated operator tunnel; a non-isolated network is still
  `MIGRATION_NETWORK_UNISOLATED` before journaling, and no `transport.security`
  toggle or insecure override exists. Existing development-only
  `allow_insecure_unauthenticated`/`allow_insecure_migration_dispatch` flags
  cover only stord per-volume authorization tokens and MUST NOT bypass
  memory-stream TLS. The stord disk-migration channel (already mTLS) is
  unchanged.
- Qualification evidence MUST cover each claimed `tcp:` migration path
  (nested-KVM packet capture showing TLS records and no plaintext guest memory,
  plus the preflight/refusal, mismatched-CA handshake/source-running, rotation,
  and `unix:` checks). In particular, a `local_precopy` `tcp:` claim requires
  its own separate `local_precopy` qualification evidence. Shared-storage
  evidence does not qualify the `local_precopy` path; absence of separate
  `local_precopy` evidence keeps `local_precopy` `tcp:` TLS explicitly
  unqualified/blocked and no encrypted-migration claim may cover it. Per the
  approved 2026-12-31 issue #1399 limitation decision
  ([approved disposition](../../plans/2026-12-31-1399-core-local-precopy-limitation-and-q1-scope.md)),
  Core-managed pause-first `local_precopy` is out of current Core-managed
  qualification scope and the separate `local_precopy` `tcp:` leg is not a
  prerequisite for Core-managed `shared_storage_memory` qualification, #1246
  closure, or a conditional pin decision. Any future Core-managed
  `local_precopy` support or encrypted-migration claim for that path requires a
  separate ADR/security decision and its own separately recorded nested-KVM
  qualification evidence.

## 4. Data model and invariants

1. Migration mode is durable on the migration row. A row without a mode is a
   pre-v1 pause-first row and MUST NOT be resumed as live.
2. The phase set for shared-storage mode is D-CL2: `Pending` →
   `PreflightPassed` → `Prepared` → `Transferring` → `Cutover` →
   `Activating` → `Completed`, with `Failed`, `RolledBack`, and
   `NeedsAttention` terminal. `PreCopyDisk` and `ConvergingDisk` MUST NOT be
   entered. (The existing `MigrationPhase` enum already reserves `PENDING`,
   `MEMORY_MIGRATION`, `PAUSED`, `COMPLETED`, `FAILED`, `ROLLED_BACK`; the new
   values are additive.)
3. At most one non-terminal migration per VM, enforced in the store, not only
   in the handler.
4. The source **and destination** VMs MUST be created with
   `memory.shared=true` (or hugepages) for the migration to be eligible.
   Preflight refuses otherwise. Cluster-created VMs default `migratable=true`
   and shared memory on.
5. Disks MUST be `raw` on the `nfs` class for `migratable=true` VMs, opened
   with `direct=true` (O_DIRECT) to keep the two hosts' caches coherent. The
   destination must see the **same absolute path** and the same export
   identity; a path, export, or buffered-I/O mismatch is a typed refusal.
6. Every volume MUST have a CP-committed `handoff_prepared` grant at `E+1`
   before `Transferring`, and the destination VM definition MUST be created
   before `receive-migration`, **standby (created, not booted)**, with identical
   device topology, disk paths, MAC addresses, CPU model/features,
   `direct=true`, and `memory.shared=true` as the source. No guest vCPU runs
   until the receiver resumes at transfer completion, which is coincident with
   the source pausing. The destination MUST activate `E+1` within 60 s and the
   CP MUST NOT mark `Completed` before activation.
7. The source agent MUST persist `migration_intent` before invoking
   `send_migration`, and reconciliation MUST NEVER resume or restart a VM with
   an unresolved intent. `send_migration` success is the point of no return:
   the CP MUST NOT resume the source afterwards, even if placement or
   activation fails (ADR-033 §5, D-CL2).
8. The VM's networks MUST be access-mode VLANs or bridged networks with the
   same network identity on both hosts. NAT, overlay/VXLAN, SR-IOV, and
   passthrough are refused.
9. Placement is committed atomically with the terminal `Completed` transition.
10. The source volume and its backing file are **not** deleted after migration.
    Cleanup is an operator action.
11. Migration send tuning is resolved and frozen at admission (§3.4);
    present-but-malformed or out-of-range persisted tuning fails closed rather
    than defaulting. A timeout under Cloud Hypervisor's `Cancel` strategy is
    classified as a definite source-still-running failure only from observed
    source-resumed proof, and `MIGRATION_TIMEOUT_CANCELED` additionally
    requires the explicit CH v53 worker-timeout diagnostic for the exact
    `timeout_s` appended to the VMM stderr log after the pre-send watermark.
    An unproven HTTP or completion timeout stays ambiguous and fail-closed.
12. Native TLS for a `tcp:` migration (ADR-056) is mandatory and has no
    operator-selectable toggle or plaintext fallback. Both agents MUST pass
    preflight and agent-side material validation/materialization into an
    immutable confined per-migration `tls_dir` before side effects; missing,
    malformed, expired, or mismatched material is a terminal refusal before
    journaling/`migration_intent`. Rotation and cleanup MUST NOT mutate an
    in-flight snapshot. `unix:` same-node migration and the stord disk channel
    are unchanged.

## 5. Error codes and mapping

### 5.1 Preflight refusals

| Code | Condition |
|---|---|
| `MIGRATION_UNSUPPORTED_LOCAL_STORAGE` | Any disk is on `local`, `lvm`, `iscsi`, `ceph`, or a Volvisor `native-local` class. |
| `MIGRATION_UNSUPPORTED_QCOW2` | Any migratable volume is qcow2 (Cloud Hypervisor image locking). |
| `MIGRATION_VOLUME_READ_ONLY` | A migratable volume is `read_only`; v1 has no shared read-only `nfs` mode. |
| `MIGRATION_DISK_BUFFERED_IO` | A migratable disk is not opened with `direct=true` (O_DIRECT); shared-export page caches would be incoherent. |
| `MIGRATION_DISK_SPEC_UNRESOLVED` | The source cannot read/parse the applied disk fragment, cannot prove `direct=true`, or a source applied data disk is missing/mismatched against the deterministic virtio-blk `serial` derived from its declared durable volume id (`storage_ref`), so the destination would expose a different guest by-id identity; fail closed instead of assuming all disks are direct or equivalent. A pre-serial source `vm-config.json` is not backfilled by stop/start or respawn and requires VM recreation/rebuild through the create path (or config regeneration with the derived serials) before retrying migration. |
| `MIGRATION_UNSUPPORTED_NETWORK` | Any NIC is NAT, overlay/VXLAN, SR-IOV, passthrough, or otherwise not access-mode/bridged. |
| `MIGRATION_UNSUPPORTED_NAT` | Explicit NAT refusal, kept distinct for operator clarity. |
| `MIGRATION_CPU_INCOMPATIBLE` | Destination lacks a required CPU model/feature. For scoped P7-6 core-managed re-home only, also missing, malformed, non-string, empty, or mismatched `node_inventory.labels.cpu_baseline` evidence on fresh source or destination inventory (see §11 q2). |
| `MIGRATION_ARCHITECTURE_MISMATCH` | A VM with an ADR-022 v1 boot identity requires an architecture that does not match the destination node's fresh `node_inventory.architecture` (trimmed, ASCII case-insensitive; missing/empty destination architecture fails closed). Firmware requires `boot_ref_architecture`; direct-kernel resolves `image_boot_sets.architecture` scoped to image ids matched by `vm_desired_state.image_ref` (exact image id or local source URL), falling back to a digest-wide uniqueness check only when `image_ref` resolves to no image row. Refused in shared migration preflight (no handoff tickets, agent dispatch, or VM mutation; an already-journaled shared attempt row is terminalized to `RolledBack`) and as a structured node re-home refusal without journaling. |
| `MIGRATION_BOOT_IDENTITY_INVALID` | Durable `vm_desired_state` boot columns are malformed or partial: v1 columns without `boot_contract_version`, unknown mode/version, forbidden cross-mode fields, or missing/invalid required v1 fields. Refused at the same shared-preflight/re-home-preflight points as `MIGRATION_ARCHITECTURE_MISMATCH`, never falling back to legacy dispatch or configured defaults. |
| `MIGRATION_BOOT_ARCHITECTURE_UNRESOLVED` | A direct-kernel VM's boot-set digest has no `image_boot_sets` row for the `image_ref`-scoped image (or for the digest-wide fallback when no image row matches `image_ref`), or the applicable rows carry a blank, invalid, or conflicting normalized architecture. Refused at the same preflight points instead of waiving the architecture gate. |
| `MIGRATION_MEMORY_NOT_SHARED` | Source or destination VM was not created with `memory.shared=true`/hugepages. |
| `MIGRATION_DEST_PATH_MISMATCH` | Disk path or NFS export identity differs on the destination. |
| `MIGRATION_DEST_CAPACITY` | Destination lacks vCPU/memory headroom, or the export lacks free space for snapshot/scratch needs. |
| `MIGRATION_IN_PROGRESS` | A non-terminal migration already exists for the VM. |
| `MIGRATION_NETWORK_UNISOLATED` | The migration channel is neither an exclusive migration VLAN nor a dedicated tunnel (unconditional, D-CL7). |
| `MIGRATION_TLS_UNSUPPORTED` | For a `tcp:` migration, the CP/agent lacks native TLS support or either node does not advertise `live-migration.memory-stream-tls`, or the request selects `stream_security` other than `TLS_REQUIRED`. |
| `MIGRATION_TLS_MATERIAL_MISSING` | Migration CA config, enrollment/rotation migration identity, a required `tls_dir` file/report field, or material on either node is absent/unprovisioned. |
| `MIGRATION_TLS_MATERIAL_INVALID` | Migration material is malformed/unreadable, not regular/confined, has unsafe permissions/symlink, key/cert mismatch, wrong EKU/SAN, malformed CA, materialization failure, or the on-disk directory cannot be validated. |
| `MIGRATION_TLS_MATERIAL_EXPIRED` | Leaf or CA migration certificate is expired or not yet valid at admission (outside bounded clock skew), or lacks the required validity horizon through the resolved transfer deadline. |
| `MIGRATION_TLS_TRUST_MISMATCH` | Migration CA fingerprint differs between CP/nodes or source/destination; leaf does not chain to the CP migration CA; serial is unissued/revoked; node identity or server IP SAN does not match the expected node/`[migration] advertise_address`; or the requested `migration_tls_ca_sha256` does not match. |
| `MIGRATION_LEASE_CONFLICT` | A volume already has a `handoff_prepared` grant, or the CP cannot commit `E+1`. |
| `MIGRATION_PAUSE_FIRST_UNSUPPORTED` | `pause_first=true` was sent with `mode=shared_storage_memory`. |
| `MIGRATION_VM_UNHEALTHY` | The VM is not `Running`, has a transient VMM state, or has a snapshot/restore job in flight. |
| `MIGRATION_SEED_LOCAL` | A seed ISO or other file-backed device is local to the source and is neither on the shared export nor regenerable. |
| `MIGRATION_ANTI_AFFINITY` | Placing the VM on the destination violates its anti-affinity group. |
| `MIGRATION_DEST_CONFLICT` | A stale tap or VM definition with the same id already exists on the destination. |

ADR-055 slice-2 hugepage refusal codes (implemented; carried in
`crates/chv-controlplane-service/src/migration.rs`
`TERMINAL_MIGRATION_REFUSALS` and covered by the §5.1 terminal-classification
test so none spends retry budget):

| Code | Condition |
|---|---|
| `MIGRATION_HUGE_PAGE_UNSUPPORTED` | Source or destination node lacks the `hugepage-accounting` capability token, the requested hugepage size or host default hstate is unsupported, or the CP/agent otherwise lacks slice-2 hugepage support. |
| `MIGRATION_HUGE_PAGE_INVENTORY_UNAVAILABLE` | Source or destination persisted hugepage inventory is absent, stale, withdrawn, or non-OK/PARTIAL/UNAVAILABLE, or node admission reports `HUGE_PAGE_INVENTORY_UNAVAILABLE`. |
| `MIGRATION_HUGE_PAGE_CAPACITY_EXHAUSTED` | CP inventory-based fast-fail capacity check or destination node Core admission fails (`HUGE_PAGE_CAPACITY_EXHAUSTED`); durable capacity is enforced authoritatively only at node Core admission. |
| `MIGRATION_HUGE_PAGE_POLICY_MISMATCH` | Source desired/runtime persisted hugepage policy (boolean + explicit size) differs from the destination definition or required policy. |

### 5.2 Runtime errors

| Contract code | Condition | `ChvError` | Retry |
|---|---|---|---|
| `MIGRATION_PRECONDITION_FAILED` | Post-preflight state changed (node went unreachable, placement moved) | `Precondition { code, .. }` (`FAILED_PRECONDITION`, HTTP 409) | No; re-preflight |
| `MIGRATION_TLS_HANDSHAKE_FAILED` | TLS handshake fails before memory transfer (e.g. mismatched CA or material changed after preflight) with observed source-running proof; without that proof the existing ambiguous/no-source-resume rules apply | `Precondition { code, .. }` (`FAILED_PRECONDITION`, HTTP 409) | No; inspect and retry with a new operation id |
| `MIGRATION_SOURCE_UNREACHABLE` | Source agent dial fails | `BackendUnavailable` | Bounded |
| `MIGRATION_DEST_UNREACHABLE` | Destination agent dial fails | `BackendUnavailable` | Bounded |
| `MIGRATION_ACTIVATION_FAILED` | `E+1` was not activated within 60 s of cutover | `Internal` | No; `NeedsAttention`, no rollback |
| `MIGRATION_CUTOVER_UNKNOWN` | Cutover/send/completion outcome ambiguous (including an unproven timeout) | `Conflict` (in-doubt) | No until inspected |
| `MIGRATION_TIMEOUT_CANCELED` | Worker timeout under `Cancel` with observed source-resumed proof and the explicit CH v53 worker-timeout diagnostic for the exact `timeout_s` appended to the stderr log after the pre-send watermark | `MigrationTimeoutCanceled` (operation `Failed`; source remains `Running`) | No; inspect/retry explicitly |
| `MIGRATION_DID_NOT_CONVERGE` | Pre-copy exceeded `max_precopy_rounds`/`max_precopy_seconds` and forcing stop-and-copy was not permitted | `DeadlineExceeded` | No; operator may retry with a higher cap |

All four `MIGRATION_HUGE_PAGE_*` codes are terminal preflight refusals:
`MIGRATION_HUGE_PAGE_UNSUPPORTED` (token absence, unsupported size/default
hstate, same-node hugepage transfer, or legacy `local_precopy`/`unix:`
same-node migration of an effective hugepage VM),
`MIGRATION_HUGE_PAGE_INVENTORY_UNAVAILABLE` (missing/stale/non-OK persisted
inventory), `MIGRATION_HUGE_PAGE_CAPACITY_EXHAUSTED` (inventory fast-fail or
authoritative destination Core admission), and
`MIGRATION_HUGE_PAGE_POLICY_MISMATCH` (source/destination policy or persisted
runtime config divergence). CP preflight fast-fail is inventory-based;
destination node Core admission remains authoritative for durable page
reservation and revalidates destination standby admission in a node-local
serialized critical section with a fresh host probe and Core `BEGIN IMMEDIATE`
before VMM materialization, refusing `HUGE_PAGE_CAPACITY_EXHAUSTED` early
without a VMM effect.

Rules: a preflight refusal maps to `FAILED_PRECONDITION` (HTTP 409) and is
never retried by the reaper. The implementation carries every §5.1 refusal as
`ChvError::Precondition { code, reason }`, so the contract code survives into
the HTTP/gRPC surface, the operation row, and the retry policy without
string-matching the message. `MIGRATION_CUTOVER_UNKNOWN` MUST NOT be mapped to
success or to `BackendUnavailable`. A timeout alone MUST NOT be mapped to
`MIGRATION_TIMEOUT_CANCELED` or `MIGRATION_SOURCE_RESUMED`; only observed
source-resumed proof permits the typed source-still-running failure, and
`MIGRATION_TIMEOUT_CANCELED` additionally requires the explicit CH v53
worker-timeout diagnostic for the exact `timeout_s` appended to the stderr log
after the pre-send watermark. All `MIGRATION_TLS_*` preflight codes are
terminal, map to `FAILED_PRECONDITION`/409, and are never retried by the
reaper; `MIGRATION_TLS_HANDSHAKE_FAILED` never authorizes a plaintext retry or
automatic source resume without observed proof.

## 6. Idempotency and retries

1. `operation_id` keys the migration row and the agent-side detached task, as
   with the existing pause-first path. Replaying the same `operation_id`
   returns the same `migration_id`.
2. Reusing an `operation_id` with a different source/destination/mode or
   different resolved migration tuning is `CONFLICT`; replay uses the frozen
   tuning values rather than silently changing policy.
3. Preflight is free of side effects and MAY be retried freely.
4. The migration itself MUST NOT be retried automatically. A failed
   migration requires operator review; the reaper terminalises stale rows and
   queues agent cancellation, it does not re-dispatch. A deterministic
   pre-send refusal (every §5.1 code) is terminal even though
   `send_invoked_at` is unset: re-sending the same request cannot change the
   answer, so the dispatcher must not spend its retry budget on it.
5. `expected_placement_generation` mismatch aborts before journaling. A retry
   must re-read placement and carry the fresh generation with a **new**
   `operation_id`.
6. Agent-side cancellation follows the existing `CancelMigration` RPC;
   `not_tracked` counts as success.
7. Legacy requests and old peers without tuning fields default to the
   CHV-owned values in §3.4 at admission; the resolved values are then frozen
   for retries/replay through the existing durable carrier.
8. Native TLS (ADR-056) is mandatory, not a tuning value: no TLS material,
   path, or secret is carried in `operations.correlation_id` or durable request
   bytes, and no new tuning token is added. A TLS preflight refusal is terminal
   (rule 4); a retry after correcting material/config uses a new `operation_id`.
   Every dispatch/replay revalidates agent-local material before side effects;
   an admitted migration's materialized `tls_dir` snapshot is immutable and is
   not changed by identity rotation.

## 7. Compatibility and versioning

1. `mode` is additive; pre-v1 requests (no `mode`) remain pause-first and MUST
   continue to work unchanged until removed by a documented breaking change.
2. A CP that understands `shared_storage_memory` MUST refuse to dispatch it to
   an agent that does not advertise the capability
   (`live-migration` token in the compatibility matrix), rather than falling
   back to pause-first silently.
3. New preflight codes are additive. Removing or repurposing one requires a
   contract version bump, because automation branches on them.
4. The existing `MigrateVmRequest.config.pause_first` field remains for the
   pause-first path and is not redefined.
5. Migration rows created by a newer CP with an unknown `mode` are refused on
   downgrade, not reinterpreted.
6. The §3.4 tuning fields are additive proto/BFF fields. Absent fields,
   legacy callers, and old peers continue to default to CHV-owned v53 values;
   explicit zero/out-of-range values and unknown strategy values fail closed.
7. Non-default tuning is carried in existing durable fields
   (`operations.correlation_id` on the legacy path, the `MigrateVm` command
   JSON plus correlation on the Core path) so no schema/DB migration is
   required and replay does not drift from the admitted policy.
8. Native TLS proto fields, `MigrationConfig.stream_security = 14`,
   `migration_tls_ca_sha256 = 15`, `NodeInventory.migration_tls = 20`
   (`MigrationTlsInventory.generation = 14`), the enrollment/rotation
   CSR/identity fields, and the `live-migration.memory-stream-tls` token are
   additive (ADR-056 §8); serial uniqueness is enforced by CP issuance
   checks/transactions, not a new DB unique index (a DB-level unique index is an
   explicit follow-up). A CP
   implementing ADR-056 MUST refuse a `tcp:` migration to a node that does not
   advertise the token (`MIGRATION_TLS_UNSUPPORTED`) before journaling and MUST
   NOT send TLS fields to a pre-TLS agent that would ignore them and run
   plaintext. `unix:` migration is unchanged. Upgrade order is CP first, then
   agents; a new agent refuses `tcp:` when `stream_security` is absent/
   unspecified; existing migration rows are never reinterpreted as TLS or
   plaintext-retroactive.

## 8. Security

1. Dispatch authentication is ADR-029's mTLS. This contract adds no transport
   of its own.
2. For `tcp:`, Cloud Hypervisor's memory migration stream MUST use native
   mutual TLS via CH v53 `tls_dir` (ADR-056, implemented in #1246) and remains
   subject to **unconditional** D-CL7 network isolation: an exclusive migration
   VLAN with no tenant or management access, or an operator-provided
   WireGuard/IPsec tunnel. TLS is mandatory with no unencrypted fallback and no
   `transport.security` toggle/insecure override. The CP MUST refuse an
   unisolated network with `MIGRATION_NETWORK_UNISOLATED` before journaling and
   missing/invalid/expired/mismatched TLS material with the §5.1
   `MIGRATION_TLS_*` codes before journaling/`migration_intent`. `unix:`
   same-node migration and the stord disk channel are unchanged for
   non-hugepage VMs; an effective hugepage VM is refused
   `MIGRATION_HUGE_PAGE_UNSUPPORTED` for same-node `unix:`/`local_precopy`
   migration because same-node hugepage transfer is out of slice-2 scope and
   must fail closed rather than duplicating pages unaccounted.
3. The migration port pool (`49152–49200`) MUST be reachable only from the
   destination host on the migration network, never from tenants or the internet.
4. Both agents MUST pin the peer identity to the expected `node_id` per
   ADR-029; a migration request naming a node whose certificate CN does not
   match is refused.
5. For `tcp:`, the implemented CH mTLS path encrypts guest memory in transit
   and the transport remains confined by D-CL7. Until the nested-KVM
   packet-capture evidence required by ADR-056 §11 is reviewed, this spec MUST
   NOT describe migration as qualified encrypted migration; even after
   qualification it MUST NOT claim protection against compromised
   endpoints/metadata or against a node holding a valid migration CA client
   certificate (CH v53 verifies CA chain, not source node identity; residual
   risk in ADR-056 §10).
6. The migration memory stream uses a dedicated migration CA trust domain and
   agent-local CSR-issued identities (ADR-056); node/CP/stord identities and
   private keys are never reused, migration private keys never reach the CP,
   and `tls_dir` snapshots are confined `0700`/`0600` immutable per-migration
   copies with rotation-safe cleanup. Runtime handshake failures MUST be logged
   attributably (`migration_id`/`operation_id`, role, peer, stage and
   classification where CH exposes it) without PEM/key material, must leave
   the source `Running`/resumable only with observed proof, and must never
   silently retry in plaintext or auto-resume on a TLS error string (compare
   #402).

## 9. Observability

Required metrics (canonical dictionary in D-CL12 / E06):
`chv_migration_blackout_seconds{mode}` (histogram),
`chv_migration_preflight_refusal_total{code}`, and
`chv_migration_total{mode,result}`. D-CL12 fixes this set; a document MUST NOT
add a parallel migration metric name. The legacy pre-copy
`chv_migration_duration_seconds` remains an existing pre-copy series and is not
part of the cluster dictionary.

Required logs: preflight decision with every refusal code evaluated, phase
transitions with timestamps, cutover with `placement_generation`, blackout
measurement and `blackout_source`, rollback reason. Native TLS preflight
refusals log the §5.1 code and use
`chv_migration_preflight_refusal_total{code}`; runtime handshake failures log
`migration_id`/`operation_id`, `vm_id`, role, peer address/port, stage
(`tls_config`/`tls_handshake`), and an attributable classification where CH v53
exposes it (or a bounded sanitized VMM error watermark when it does not), never
PEM/private keys/request secrets. No new/parallel migration metric name is
introduced, and no plaintext retry or downgrade is logged as success.

Alerts: blackout p99 > 5 s; any `MIGRATION_CUTOVER_UNKNOWN`; migration row
non-terminal beyond the stall timeout.

Blackout measurement follows D-CL8: `blackout_ms = t_dest_running −
t_source_paused` on NTP-synchronized hosts, with `blackout_clock_verified`.
A guest/network probe result is recorded separately as `blackout_guest_ms` or
`null`. When host clocks are not comparable the record carries
`blackout_unknown=true`; the CP MUST NOT fabricate a value, and progress
percentages MUST NOT be used as a measurement.

## 10. Examples

QCOW2 refusal:

```json
{"ok": false, "refusals": [{"code": "MIGRATION_UNSUPPORTED_QCOW2", "volume_id": "vol-9",
  "detail": "qcow2 image lock prevents a two-host open; rewrite as raw on nfs"}]}
```

Progress:

```json
{"migration_id": "mig-1", "phase": "MemoryMigration", "bytes_transferred": 8589934592,
 "total_bytes": 17179869184, "progress_percent": 50.0, "blackout_ms": null}
```

Cutover:

```json
{"migration_id": "mig-1", "phase": "Completed", "placement_generation": 8,
 "blackout_ms": 420, "cutover_at": "2026-12-08T10:04:12.310Z"}
```

## 11. Open questions

1. Do hugepages satisfy "shared memory" for Cloud Hypervisor migration as
   reliably as `memory.shared=true`? Evidence needed before preflight accepts
   them.
2. How is the CPU baseline detected and compared — CPUID leaves, a curated
   model list, or operator-declared `cpu_baseline` labels? v1 assumes a
   homogeneous fleet plus an explicit `--cpu` mask. Open for the global v1
   migration lane. Scoped P7-6 convention only: strict CP core-managed re-home
   requires an explicit durable `node_inventory.labels` key `cpu_baseline`
   (non-empty canonical token of at most 128 ASCII characters from
   `[A-Za-z0-9._:+-]`) on fresh source and destination inventory with exact
   equality; missing, non-string, empty, malformed, or mismatched values
   refuse `MIGRATION_CPU_INCOMPATIBLE`, stale inventory fails closed at the
   freshness gate, and compatibility is never inferred from architecture, CPU
   count, empty capabilities, or missing labels. This is fail-closed P7-6
   evidence only; it does not settle this open question, provide detection or
   masking, or claim fleet, lab, or homogeneous qualification.
3. Resolved: blackout uses the host timeline on NTP-synchronized hosts
   (`blackout_clock_verified`). If skew is not verified the record is
   `blackout_unknown`; no monotonic-counter anchoring is required in v1
   (D-CL8).
4. Resolved: `blackout_budget_ms` is an **SLO reported after the fact**, not a
   pre-cutover abort. Cloud Hypervisor exposes no dirty-rate projection through
   the current wrappers, so v1 does not claim one. An overrun emits
   `migration_blackout_exceeded` and an alert; it never rolls back a completed
   cutover (D-CL8).
5. Resolved: storage and migration are separate roles (ADR-032). The migration
   VLAN MUST NOT carry NFS data; a deployment that combines them is refused by
   preflight.
6. Resolved and implemented in #1246 by ADR-056: `tcp:` memory streams use
   Cloud Hypervisor v53 native mTLS via `tls_dir` with a dedicated migration
   CA, fail-closed preflight refusal codes, immutable per-migration snapshots,
   and mandatory D-CL7 isolation; `unix:` and stord are unchanged. The pinned
   CH v53 runtime assumptions in ADR-056 §12 and nested-KVM packet-capture
   qualification have not been recorded; the implementation remains
   unqualified. Qualification evidence must cover each claimed `tcp:`
   migration path; a `local_precopy` `tcp:` claim requires its own separate
   qualification evidence. Shared-storage evidence does not qualify
   `local_precopy`, and absence of `local_precopy` evidence keeps that path
   explicitly unqualified/blocked with no encrypted-migration claim covering
   it. Per the approved 2026-12-31 issue #1399 limitation decision
   ([approved disposition](../../plans/2026-12-31-1399-core-local-precopy-limitation-and-q1-scope.md)),
   Core-managed pause-first `local_precopy` is out of current Core-managed
   qualification scope and that separate `local_precopy` `tcp:` leg is not a
   prerequisite for Core-managed shared-storage qualification, #1246 closure,
   or a conditional pin decision; any future Core-managed `local_precopy`
   support or encrypted-migration claim for that path requires a separate
   ADR/security decision and its own separately recorded evidence.
