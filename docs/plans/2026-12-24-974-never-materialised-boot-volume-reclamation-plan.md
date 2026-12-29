# #974 safe never-materialised boot-volume reclamation plan

**Status:** execution plan (2026-12-24), recorded before implementation; docs-only.
**Recorded maintainer decisions (2026-12-29):** Option A (standard terminal
`DeleteVolume` tombstone), narrow boot-kind `DeleteVolume` authority only on
Core-managed nodes with the durable create-transaction marker and
never-materialised proof, legacy/absent-authority behavior unchanged or typed
refusal until separately qualified, #792 retention unchanged, and one additive
CP migration approved at implementation time (no concrete slot reserved) are
recorded in
[`2026-12-29-wave9-maintainer-decisions.md`](2026-12-29-wave9-maintainer-decisions.md)
§2.2. Implementation remains a separate reviewed slice; this plan implements
nothing.
**Issue:** #974 (`bug`, `p2`, `data-protection`).
**Baseline:** `/root/chv-open-issues-batch2-plan` at `f1cd078a` (CP migrations
end at `0107_node_feature_capabilities.sql`; Core migrations end at
`0017_network_attachment_operations.sql`). P7-5 reserves CP `0108` and P7-6
reserves CP `0109` per the
[Day-2 Phase D plan](2026-12-24-day2-phase-d-migration-rehome-plan.md).

**Predecessor and authority docs:**
- [Phase 5/7 plan](2026-12-20-phase-5-evidence-legacy-parity-and-cluster-execution-plan.md)
  (`P5-P1` #974 acceptance rule; decision gate §7.4).
- [#792/#1005 boot contract](../specs/contracts/chv-vm-boot-contract-v1.md)
  and the existing #792/#1005/#1015/#1036 retention comments in
  `crates/chv-controlplane-store/src/operations.rs`.
- [#1080 Core `DeleteVolume`](../../crates/cellhv-core-operations/src/lib.rs),
  `crates/chv-agent-runtime-ch/src/core_runtime.rs`, and
  `crates/chv-agent-core/src/legacy_core_adapter.rs`.
- [P7-5/P7-6 handover](2026-12-22-p7-5-p7-6-implementation-handover.md) and
  [Day-2 Phase D plan](2026-12-24-day2-phase-d-migration-rehome-plan.md).

This is an execution plan for a bounded post-stable data-protection slice. It
does not implement #974, close #974/#1031, change release branches/tags, or
claim runtime/lab evidence.

## 1. Scope, non-claims, and recorded product decision

### 1.1 In scope

- Reclaim only boot volume rows that were created atomically by a **terminal
  failed `CreateVm` transaction** and are proven by durable create-transaction
  ownership plus a journaled `DeleteVolume` lifecycle.
- Trigger reclamation from the create terminal-failure correction transaction,
  not from an observed-state re-drive scan and not from a VM-wide predicate.
- Add exact, durable boot-volume identity/provenance at BFF VM-create time.
- Route partial materialisation on **Core-managed nodes** through journaled
  `DeleteVolume` (idempotent absent-artifact success; never blind row delete).
  Legacy/absent-authority behavior remains unchanged or typed refusal until
  separately qualified; do not widen normal `DeleteVolume` to all boot volumes.
- Preserve #792 detach-and-retain for materialised volumes and successful VM
  deletes, #1015/#1036 `BOOT_DID_NOT_EXECUTE` retention, and #1081 lease
  authority. Any lease row vetoes automatic reclaim.
- Cover delete-first ordering, idempotent replay, no duplicate `DeleteVolume`,
  lease veto, partial materialisation, and #792 regressions.

### 1.2 Explicitly out of scope

- No hard delete of arbitrary `Pending` + unattached/unobserved rows (#1031
  was closed unmerged because that predicate did not prove artifact absence or
  ownership).
- No predicate using `volume_kind IS NULL`/`boot`, `device_name='vda'`, or
  `attached_vm_id=<vm>` alone as the proof of boot-volume identity.
- No reversal or weakening of #792/#1015 detach-and-retain for materialised
  volumes, no automatic delete of successful-VM boot disks, no cascade of
  `volume_lease`/authority history.
- No new WebUI/API delete route for boot disks, no UI mutation semantics
  change, no background artifact-sweep job, and no legacy authority collapse.
- No P7-5/P7-6 migration or migration-orchestration edits; no edits to CP
  `0107`, `0108`, or `0109`.

### 1.3 Recorded product/data-protection decision

Maintainers recorded the disposition on 2026-12-29 in
[`2026-12-29-wave9-maintainer-decisions.md`](2026-12-29-wave9-maintainer-decisions.md)
§2.2. For a never-materialised boot volume whose journaled `DeleteVolume`
reached terminal `Succeeded`:

| Option | Disposition after `DeleteVolume` Succeeded | Assessment |
|---|---|---|
| **A (recorded)** | Retain the `volumes`/`volume_desired_state` rows as the standard terminal `DeleteVolume` tombstone (`desired_status='Deleting'`, succeeded operation; excluded from `live_volumes`). | Consistent with every other volume delete, preserves idempotency/audit/history, avoids cascading lease/observed rows, and requires no hard-delete policy. |
| B | Hard-delete the volume row after successful `DeleteVolume`. | Smaller residue, but destroys history/lease evidence and needs explicit cascade/audit policy. Not part of the minimal fix; do not ship without a separate ruling. |

The recorded decision also confirms the narrow boot-kind `DeleteVolume`
qualification in §4.3 **only on Core-managed nodes** with the durable immutable
create-transaction ownership marker and proven never-materialised evidence,
because normal `DeleteVolume` remains `volume_kind='data'`-only.
Legacy/absent-authority behavior remains unchanged or typed refusal until
separately qualified. High-risk data-protection disclosure and linked
tests/evidence are required in the implementation PR.

## 2. Verified baseline and why #1031/current release is insufficient

- The BFF `create_vm` transaction writes the optimistic boot volume in the same
  transaction as the VM/desired state and `CreateVm` operation:
  `volumes` (`volume_kind` unset/NULL, owner, capacity, class/locator fields)
  and `volume_desired_state` (`desired_generation=1`, `desired_status='Pending'`,
  `attached_vm_id=vm_id`, `device_name='vda'`). It does **not** persist a
  pointer to the creating operation or a durable boot-ownership marker.
- #1005/#1015 currently release a create failure by selecting
  `UNMATERIALIZED_ATTACHED_VOLUME_IDS_SQL`
  (`attached_vm_id=$vm AND desired_status='Pending' AND NOT EXISTS
  volume_observed_state`) and calling `CLEAR_VOLUME_ATTACHMENT_SQL`, which
  clears `attached_vm_id` and sets `desired_status='Detached'` at a fresh
  generation. That leaves an orphan `Detached` row with no product delete path
  on core-managed nodes. It also treats generic failures (anything except
  `BOOT_DID_NOT_EXECUTE`) as releasable without an artifact-cleanup journal.
- #1015's correction runs for submit-acked Core creates; the terminal operation
  row remains the repair signal.
- #792 `complete_delete_vm_succeeded` detaches and retains all affected volumes
  (`attached_vm_id=NULL`, `desired_status='Detached'`, fresh generation,
  observed `Available`). It must remain unchanged for materialised/successful
  VM volumes.
- #1080's Core `DeleteVolume` exists on `main`, with `stord` destroy idempotent
  for an absent artifact. Current qualification rejects non-`data` volumes in
  the BFF route, CP orchestrator `DeleteVolume` dispatch, Core legacy adapter,
  Core operation validation, and Core runtime. Therefore a core-managed boot
  row has no deletion path even after a failed create.
- #1031 hard-deleted `Pending` + unobserved rows without proving artifact
  absence and was rejected. Any redesign must keep `#792` retention and use
  journaled storage cleanup.

## 3. Ownership and evidence model

### 3.1 Durable create-transaction marker (one additive CP migration required)

Existing columns cannot prove that a row was born in a specific `CreateVm`
transaction: timestamps have one-second resolution, `volume_kind` is NULL for
boot and legacy rows, and `attached_vm_id`/`desired_status` are mutated by
detach/delete ordering. A durable marker is therefore required.

- Add **one nullable, immutable creator identity** written only by the BFF
  `create_vm` transaction, recommended
  `volume_desired_state.create_operation_id text` (or equivalently
  `volumes.create_operation_id`; choose one, never dual-source). It is set to
  the exact `operations.operation_id` of the same-transaction `CreateVm` row.
- Migration must be additive and never edit a pinned migration. **Avoiding a
  migration is not safe** with the current schema; if maintainers require zero
  schema change, only an operator-only repair path is acceptable and automatic
  reclaim must not ship on a heuristic predicate.
- Slot rule: the 2026-12-29 recorded decision approves **one additive CP
  migration at implementation time** for the nullable immutable
  create-transaction marker (no Core migration). No concrete slot is reserved
  by the decision record. The implementation plan must take the then-next free
  CP slot, coordinate with `#1256` slice 3's CP carrier migration requirement,
  record the slot in the Day-2 Phase D migration table before use, and pin the
  immutable migration in `tests/fixtures/immutable-migrations.sha256`. Do not
  edit any historical migration or pinned hash.

### 3.2 Exact identity and never-materialised evidence

A volume may be auto-reclaimed only when **all** of the following hold in the
same `BEGIN IMMEDIATE` transaction:

1. **Create ownership marker:** `volume_desired_state.create_operation_id =
   :create_operation_id` (non-empty safe id), and `device_name='vda'` is
   required defense-in-depth (not a standalone predicate). `volume_kind` is
   never used as the identity predicate; boot rows may be NULL or `boot` as
   existing lineage.
2. **Exact create terminal failure provenance:** the referenced
   `operations` row has `operation_type IN ('CreateVm','create')`,
   `resource_kind='vm'`, `resource_id=:vm_id`, terminal `Failed` (or the
   #1015 submit-acked `Succeeded` row is being corrected to `Failed` in this
   same transaction), matching operation id, and an error class eligible for
   reclaim. Eligible means a terminal create failure that did not reach
   post-materialisation retention; `BOOT_DID_NOT_EXECUTE` (`#1036`) and any
   explicit materialised/retained failure code are **vetoes**.
3. **Volume identity/locator provenance:** `volume_id`, safe non-empty
   `owner_id`, node id, storage class, image type, migratable flag and linked
   export identity are read from the durable row; the agent shapes the same
   locator create used (local `{volume_id}.img`, LVM, or NFS cleanup-mode
   export identity; never guess a path). `expected_generation` is the current
   desired generation at read time; a fresh generation is reserved from the
   durable sequence for the tombstone.
4. **Lease veto:** **no** `volume_lease` row exists for the volume in any
   state, including released/fenced/suspect/expired history. Any row vetoes
   automatic reclaim and is not cascaded or modified.
5. **No competing ownership/lifecycle:** no child clone intent, no other
   non-terminal or `Succeeded` volume operation on the volume, no attach/
   detach/resize/snapshot marker owned by another operation, and no existing
   `DeleteVolume` other than the deterministic reclaim operation being
   created. A volume attached/observed for any VM other than the failed create
   VM is vetoed. An observed row for the failed VM is not proof of a
   materialised VM and must not cause blind row deletion; it means the
   journaled `DeleteVolume` must run and drain/refuse handles safely.
6. **Delete-first tolerance:** the predicate must not require
   `attached_vm_id=:vm_id` or `desired_status='Pending'`. If `DeleteVm`
   completed first (leaving `Desired='Detached'`, `attached_vm_id=NULL` at a
   later generation), the marker plus failed create operation still identifies
   the boot volume and the journal still converges from the current generation.
7. **Artifact/cleanup proof:** the only proof that permits row/tombstone
   convergence is the journaled `DeleteVolume` operation reaching terminal
   `Succeeded` through the agent/stord destroy contract. `stord` destroy is
   idempotent: an absent carrier is success; an existing or partial artifact is
   destroyed; an open session or NFS held witness refuses. A pre-dispatch
   `ProbeVolumeArtifact` may be used for diagnostics but cannot replace the
   journaled delete and must never be the sole basis for deleting rows.

No matching evidence => fail closed: terminalise the create failure as today
but do not detach/delete the volume; retain it with the Failed operation as the
repair signal.

## 4. Chosen design (Option A refined)

### 4.1 Trigger and atomic transaction

Hook reclamation into the create terminal acknowledgment/correction
transactions, not an observed-state re-drive pass:

- `OperationRepository::complete_create_vm_failed` and
  `complete_create_effect_failed` keep their guarded status writes. In the
  same `BEGIN IMMEDIATE` transaction, after winning the terminal transition:
  1. Select candidate boot volumes by
     `volume_desired_state.create_operation_id = input.operation_id`,
     `device_name='vda'`, and volume id, regardless of current attachment
     status (covers delete-first). Never scan all `Pending` volumes attached
     to the VM.
  2. Evaluate all §3.2 guards. On any failure, leave the row unchanged, record
     the retention reason in structured logs (and the operation's failure
     message/audit as appropriate), and commit only the status transition.
  3. On eligibility: reserve fresh generation `G` from the durable sequence;
     read current generation `D`; set `desired_status='Deleting'`,
     `desired_generation=G`, updated actor/time; retire only this failed VM's
     desired attachment evidence if still present, using the existing
     attachment evidence helpers, never another VM's/lease history.
  4. Insert exactly one `DeleteVolume` operation with deterministic idempotency
     key `create-reclaim:{create_operation_id}:{volume_id}`, resource kind
     `volume`, resource id `volume_id`, status `Accepted`, `requested_by`
     naming the system/orchestrator, `desired_generation=G`,
     `expected_generation=D`, and a durable correlation carrying the create
     operation id/purpose for narrow qualification. Use the operation table's
     idempotency-key uniqueness/CAS so an existing row is reused or the
     transaction is a no-op; no second operation is ever inserted.
- If the volume is already in the exact create-reclaim `Deleting` state with
  the deterministic operation, replay is a no-op (no token/generation bump).
- If `BOOT_DID_NOT_EXECUTE` or another materialised-retention outcome occurred,
  do not journal `DeleteVolume`; keep the existing #1036/#792 attached row for
  `DeleteVm` to drain.
- Keep the failed create operation row as the operator-visible signal. Do not
  auto-delete the VM row/repair history.

### 4.2 Delete-first and concurrent ordering

- **DeleteVm completes first:** `complete_delete_vm_succeeded` detaches/retains
  as #792/#972 today, preserving the immutable create marker. A later create
  failure correction uses the marker, not `attached_vm_id`, reads the current
  generation, and journals the single reclaim `DeleteVolume`.
- **Create correction first, then DeleteVm:** the create-reclaim tombstone owns
  the volume. `complete_delete_vm_succeeded` must recognize an existing
  create-reclaim tombstone/operation and skip overwriting its
  `desired_status`/`desired_generation` (it may retire only unrelated VM
  evidence without a generation bump). It must never mint a competing detach
  generation or create a duplicate operation.
- **Concurrent writers:** both paths run under `BEGIN IMMEDIATE`; guarded
  operation status writes and deterministic idempotency keys make the loser a
  no-op. Replaying the failed-create correction after the reclaim operation
  exists never bumps generations or inserts another `DeleteVolume`.

### 4.3 Execution qualification and absent-artifact proof

Normal volume delete remains strictly `volume_kind='data'`-only. Add a narrow,
durable-qualified path for create-reclaim boot volume deletion only on
Core-managed nodes; legacy/absent-authority behavior remains unchanged or
typed refusal until separately qualified:

- **CP orchestrator `DeleteVolume` arm:** on a Core-managed node, accept a
  non-`data` volume only when
  the operation is exactly the deterministic create-reclaim operation, its
  durable volume row has matching `create_operation_id` + `device_name='vda'`,
  the create operation is terminal `Failed`/corrected-failed, the tombstone
  `desired_status='Deleting'` and generation match the operation, and the §3.2
  lease/competitor guards hold. It must still resolve NFS cleanup-mode export
  identity, recheck any live lease, and send the same generation/owner/class
  fields as a normal delete.
- **Agent/Core boundary:** carry the create-reclaim identity explicitly (an
  additive optional proto field on `DeleteVolumeRequest` and matching field in
  Core `MutationCommand::DeleteVolume`, with any mechanical shared-adapter
  mapping carrying the field only for Core-managed validation; regenerate via
  `cargo build`, never hand-edit). Core operation validation and the Core
  runtime accept a boot/NULL `volume_kind` **only** when that identity is a
  safe non-empty id and matches the Core-managed operation purpose; all
  existing expected-generation, authoritative observation, attachment/handle,
  path safety, locator, and lease-witness gates remain. Unmarked boot deletes
  are refused as today. Legacy/absent-authority boot deletes remain unchanged
  or typed refusal until separately qualified; do not authorize a legacy
  direct-stord boot-reclaim path in this slice.
- **Generation/backfill:** use the existing `ObserveVolumeGeneration` backfill
  before dispatch on the Core-managed path so pre-upgrade volume observations
  cannot deterministically fail after tombstoning. An unobserved or mismatched
  generation still fails closed at the agent/runtime. Legacy/absent-authority
  behavior remains unchanged or typed refusal.
- **Destroy semantics:** `stord` refuses open sessions and NFS held witnesses
  and delegates to backend destroy; local/LVM/NFS destroy treats an already
  absent carrier as success and removes an existing carrier (including partial
  materialisation at the documented locator). Partial `.part`/materialised
  artifacts therefore converge through the journaled operation, not row
  deletion. A refusal leaves the operation retrying/repair-visible; no blind
  row/tombstone deletion occurs.

## 5. Audit, observability, and error behavior

- Durable audit is the transaction's `operations` row (terminal `CreateVm`
  failure plus `DeleteVolume` with deterministic key/correlation) and retained
  terminal volume tombstone (Option A). Every automatic decision logs
  structured `tracing` fields: create operation id, VM id, volume id,
  generation, deterministic key, guard/retention reason, and outcome.
- No `println!`, no panics in service/store paths; use `chv-errors` and store
  errors. Do not fabricate success in logs when a guard retains the volume.
- Retention logs must distinguish: no marker/legacy row, marker mismatch,
  `BOOT_DID_NOT_EXECUTE`/materialised retention, lease present, competing
  operation/dependent, already reclaimed/replayed, and missing/unsafe node or
  locator provenance.

## 6. Tests and required evidence

### 6.1 Store/transaction tests (`chv-controlplane-store`)

- Both `complete_create_vm_failed` and `complete_create_effect_failed`:
  marked boot volume transitions to `Deleting` at a fresh generation and
  journals exactly one deterministic `DeleteVolume`; no `Detached` orphan.
- Replay of either completion: guarded status no-op, no second `DeleteVolume`,
  no generation bump; concurrent/lost-race writer mutates nothing.
- Marker is exact: a second `Pending`/unobserved attached volume without the
  marker survives; mismatch `device_name`, `volume_kind`, volume id, or create
  operation id refuses; no VM-wide `attached_vm_id` query frees unrelated rows.
- Lease veto: live, expired-held, released, fenced, and suspect `volume_lease`
  rows all veto reclaim and are unchanged; no lease history cascade.
- Retention across outcomes: `BOOT_DID_NOT_EXECUTE`, observed/materialised
  successful VM, #792 `DeleteVm` retain, and (`BOOT_DID_NOT_EXECUTE` replay)
  never journal `DeleteVolume` or alter attachment/tombstone state.
- Delete-first and reverse ordering: `DeleteVm` before correction converges
  from `Detached`; correction before `DeleteVm` leaves one tombstone/one
  operation and no generation overwrite; both replay idempotently.
- Partial materialisation: observed row/handle evidence still journals the
  journaled delete (no blind row delete); guard refusal keeps repair signal.
- Legacy/pre-marker rows: fail closed (no automatic reclaim); neither
  `volume_kind IS NULL` nor `Pending`+unobserved is used.

### 6.2 Service/agent/Core/runtime tests

- Orchestrator `DeleteVolume` dispatch: create-reclaim boot operation passes
  qualification, expected/desired generation, owner/class, NFS cleanup identity,
  lease recheck, and `ObserveVolumeGeneration` backfill; ordinary non-`data`
  DeleteVolume (including forged/unmarked boot) remains refused.
- Core operation validation/adapter/runtime: marked boot reclaim accepted only
  with safe create-reclaim identity; rejects missing/mismatched marker,
  missing/zero/mismatched generation, unsafe owner/path, attachment/handle,
  live lease, and normal boot delete; locator parity for local/LVM/NFS.
- Legacy/absent-authority `agent_server` delete path: unchanged or typed
  refusal until separately qualified; no boot-kind reclamation authority is
  granted by this slice.
- `stord`/backend tests: absent artifact destroy success (idempotent replay),
  existing/partial artifact removal, open-session refusal, NFS witness refusal
  (existing tests extended as needed).
- BFF `create_vm` transaction: marker written atomically with VM/volume/create
  operation; rollback writes no marker; idempotent/replay behavior unchanged.
- Migration (then-next free CP slot at implementation time, coordinated with
  `#1256` slice 3): forward open/rollback compatibility, immutable hash pin,
  CP migration pin checks; no hand-edited generated code after proto addition.

### 6.3 Validation ladder and PR evidence

Run targeted checks first (`cargo check -p <package>`, targeted `cargo nextest
run -p <package>`, clippy), then workspace required gates (`cargo nextest run
--workspace --no-fail-fast`, `cargo test --workspace --doc`, workspace clippy/
build, frontend build if touched) before completion. PR carries high-risk
data-protection disclosure and linked test names/output. No KVM/lab claim
unless an actual lane is run; these tests are unit/integration evidence only.

## 7. Risks, rollback, and non-claims

- **Irreversible destroy risk:** mitigated by exact create-op marker, terminal
  failed-create provenance, lease veto, competitor/dependent guards, path/generation
  gates, and `stord` session/witness refusal. Never destroy via a VM-wide or
  NULL-kind predicate; never auto-reclaim on a successful VM.
- **Partial materialisation ambiguity:** handled by journaled `DeleteVolume`
  and idempotent destroy; a failed/refused cleanup leaves the Failed create and
  volume operation visible rather than deleting rows. Product Option A keeps a
  tombstone; no hard-delete cascade.
- **Schema/parallel risk:** additive nullable marker only; one CP migration is
  approved at implementation time on the then-next free slot coordinated with
  `#1256` slice 3; never edit reserved/historical migrations. Rollback
  before deployment is clean (old binaries ignore the column; old #1015 detach
  behavior returns only if new code is reverted). If rolling back after a
  create-reclaim `DeleteVolume` is accepted, drain/terminalise those operations
  first because older Core/Core-runtime binaries reject boot-kind delete; do
  not leave accepted unexecutable operations. Additive column remains harmless;
  do not drop it destructively in a rollback.
- **Deployment ordering:** upgrade node agents/Core runtime before CP emits
  boot-reclaim `DeleteVolume`; older agents/runtime must fail closed/retry or
  retain for repair, never silently report destroy success. Coordinate via
  existing capability/version refusal if available; otherwise document the
  upgrade order and operation repair behavior.
- **Non-claims:** no guarantee of automatic cleanup for pre-marker rows, no
  hard-delete policy, no lease/authority history rewrite, no success claim
  without terminal `DeleteVolume` evidence, and no P7-5/P7-6 migration or
  qualification work is included.

## 8. Parallel safety with P7-5 and P7-6

- P7-5 owns Core `0018` and CP `0108_core_managed_migration_orchestration.sql`
  plus CP migration-orchestration/lifecycle files. P7-6 owns CP `0109_node_rehome_plans.sql`
  and drain/re-home lifecycle files. #974 must not edit historical migrations,
  including `0107`–`0109`; the approved additive CP migration must take the
  then-next free CP slot at implementation time, coordinate with `#1256` slice
  3, and update the migration slot table first.
- Prefer branch/worktree isolation and land #974 after P7-5/P7-6 (or rebase on
  their merged migrations). Expected shared conflict surface to minimize and
  disclose: `crates/chv-controlplane-store/src/operations.rs` (create failure
  hooks and DeleteVm completion), `crates/chv-controlplane-service/src/orchestrator.rs`
  (`DeleteVolume` dispatch/create-failure correction), BFF `handlers/vms.rs`
  create transaction, and proto/Core adapter/runtime delete qualification if
  the additive field is adopted. Avoid touching migration orchestration and
  re-home files unless required; if required, coordinate/rebase with P7-6.
- #974 is not a v0.4.0/stable-prep blocker; do not bundle it into P7-5/P7-6
  branches or claim their migration slots.

## 9. Bounded execution checklist

1. Recorded decision (2026-12-29): Option A, narrow Core-managed-only
   boot-kind reclaim qualification, legacy/absent-authority unchanged/typed
   refusal until separately qualified, #792 retention unchanged; record
   high-risk disclosure in the implementation PR.
2. At implementation time, reserve the then-next free CP slot coordinated with
   `#1256` slice 3, add the additive nullable creator marker, update the
   migration slot table/immutable migration pin, and update the BFF create
   transaction.
3. Implement store guards/deterministic journaling in both create-failure
   completions; add DeleteVm-order protection; add all store tests.
4. Extend CP dispatch/Core/runtime narrow Core-managed qualification and
   absent-artifact idempotent destroy tests; preserve #792/#1036/lease veto,
   normal data-only delete, and legacy/absent-authority unchanged/typed-refusal
   behavior.
5. Run targeted then full required validation, update #974 with exact tests and
   remaining gate status; do not close #1015/#792/#1036 or claim lab evidence.
