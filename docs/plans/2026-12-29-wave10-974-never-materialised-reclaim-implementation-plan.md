# Wave 10 L10 — #974 never-materialised boot-volume reclamation implementation plan

**Status:** bounded implementation plan (2026-12-29), docs-only; records the
implementation shape for the Wave 9 maintainer decision. **No production code,
proto, migration, capability, status, or evidence change is made here.**
**Issue:** #974 (`bug`, `p2`, `data-protection`).
**Baseline:** `origin/main` at `e7def497`; CP migration head
`0116_vm_iso_media_boot_order.sql`, Core migration head
`0020_iso_media_boot_order_operations.sql`.
**Governing decision:** [Wave 9 maintainer decisions](2026-12-29-wave9-maintainer-decisions.md)
§2.2, which accepts the direction of the
[#974 reclamation plan](2026-12-24-974-never-materialised-boot-volume-reclamation-plan.md)
and records the product/data-protection ruling.
**Related plans:** [Wave 9 open-issue analysis](2026-12-29-wave9-open-issue-analysis-and-next-phase-plan.md)
§5, [Day-2 Phase D migration table](2026-12-24-day2-phase-d-migration-rehome-plan.md),
and the [#1256 slice-3 design](2026-12-29-1256-slice3-cpu-allocation-design.md)
(which also expects one additive CP carrier migration at implementation time).

This document is the implementation contract for a separate reviewed slice. It
does not implement #974, close #974/#1015/#792/#1036, reserve a migration slot,
or claim runtime/lab/KVM evidence. The implementation PR must carry the
high-risk data-protection disclosure required by `CONTRIBUTING.md`.

## 1. Recorded decision and hard boundaries

The 2026-12-29 ruling is binding:

1. **Option A tombstone.** A reclamation `DeleteVolume` that reaches terminal
   `Succeeded` leaves the standard volume tombstone: `volume_desired_state.
   desired_status = 'Deleting'`, the succeeded `DeleteVolume` operation, and
   the `volumes` row retained. The tombstone is excluded from `live_volumes`
   by the existing view predicate (migration `0088`). Do **not** hard-delete
   the `volumes`/`volume_desired_state` rows and do **not** cascade or rewrite
   `volume_lease`, authority, observed, or audit history.
2. **Narrow boot-kind authority only on Core-managed nodes.** Normal
   `DeleteVolume` remains `volume_kind = 'data'`-only in the operator route,
   CP dispatch, Core validation, adapter, and runtime. Boot-kind delete is
   authorized only for the deterministic internal create-reclaim operation on
   a Core-managed node, with the durable immutable create-transaction marker
   and the proven failed-create evidence below, through the journaled
   `DeleteVolume` lifecycle.
3. **Legacy/absent authority is unchanged or a typed refusal.** Do not widen
   legacy direct-stord boot delete or introduce a legacy boot-reclaim path.
   Legacy/absent-authority behavior stays as it is today or refuses with a
   typed error; it is not silently routed to the new path.
4. **Retention rules stay intact.** Preserve #792 detach-and-retain for
   materialised/successful VM boot volumes and `DeleteVm`, #1015's existing
   never-materialised release behavior for unmarked/legacy rows, #1036
   `BOOT_DID_NOT_EXECUTE` retention, and lease vetoes. Never automatically
   reclaim a successful, observed-as-materialised, or lease-held volume.
5. **No blind deletion or sweep.** No `volume_kind IS NULL`/`boot`,
   `device_name='vda'`, `Pending`, unattached, or unobserved predicate may by
   itself authorize row or artifact deletion. No background/heuristic artifact
   sweep is authorized.
6. **One additive CP migration only.** One nullable immutable marker column is
   approved in principle at implementation time. No Core migration is
   approved. No concrete slot is reserved by this plan.

### 1.1 Non-goals and non-claims

- No hard-delete policy, lease-cascade, authority-history rewrite, or operator
  boot-disk delete API/WebUI route.
- No change to #792 `complete_delete_vm_succeeded` retention semantics, #1015
  legacy release behavior, #1036 `BOOT_DID_NOT_EXECUTE` retention, normal
  data-volume delete semantics, or the `live_volumes` view.
- No acceptance of `RESOURCE_EXHAUSTED`/`INVALID_REQUEST` or any other error
  code as standalone proof that no artifact exists; partial materialisation is
  handled by the journaled destroy, not by asserting absence in SQL.
- No migration orchestration, node re-home, monitoring/nwd-core, or `#1256`
  slice-3 implementation; no claim of lab/KVM/production qualification.
- No closing keyword for #974 or any related issue in the implementation PR.

## 2. Verified baseline and the gaps this slice closes

The current code has the release half of #1015, but no row/artifact
reclamation path:

- `crates/chv-webui-bff/src/handlers/vms.rs::create_vm` inserts the optimistic
  boot `volumes` row (`volume_kind` NULL), the attached `volume_desired_state`
  row (`Pending`, `device_name='vda'`), and the `CreateVm` operation in one
  `BEGIN IMMEDIATE`. It does **not** persist which operation created the boot
  volume.
- `crates/chv-controlplane-store/src/operations.rs` defines
  `UNMATERIALIZED_ATTACHED_VOLUME_IDS_SQL` (`attached_vm_id=$vm AND
  desired_status='Pending' AND no volume_observed_state`) and
  `release_unmaterialized_create_volumes`. `complete_create_vm_failed` and
  `complete_create_effect_failed` call it in the terminal-status transaction,
  then `CLEAR_VOLUME_ATTACHMENT_SQL` detaches the row to `Detached` at a fresh
  generation. That leaves the orphan the issue reports. `UNMATERIALIZED_*` is
  not safe as a reclamation proof: the #1031 review showed a volume can be
  partially materialised while still matching `Pending` + no observed row, a
  VM-wide predicate catches unrelated volumes, and a lease row would be
  ignored.
- `complete_delete_vm_succeeded` also uses `CLEAR_VOLUME_ATTACHMENT_SQL`
  per affected volume for #792 retention. Delete-first ordering clears
  `attached_vm_id`, so any reclamation that requires current attachment cannot
  find the orphan afterwards.
- The BFF `delete_volume` route (`handlers/volumes.rs`) is `volume_kind='data'`-
  only and journals an idempotency-keyed `DeleteVolume` tombstone. The CP
  orchestrator `DeleteVolume` arm, `crates/cellhv-core-operations/src/lib.rs::
  validate_volume_command`, `crates/chv-agent-core/src/legacy_core_adapter.rs`,
  and `crates/chv-agent-runtime-ch/src/core_runtime.rs::delete_volume` all
  require `volume_kind='data'`. Core-managed boot deletion therefore has no
  product path.
- `crates/chv-stord-core/src/handlers.rs::destroy_volume` already treats an
  absent carrier as idempotent success and refuses open sessions and held NFS
  witnesses. That is the right convergence primitive.
- **Locator gap found by review:** Core `CreateVm` opens a local boot disk at
  the VM-directory locator `{runtime_dir}/vms/{vm_id}/{volume_id}.img` when the
  definition carries no explicit locator (`core_runtime.rs::
  storage_open_plan`), while the `DeleteVolume` carrier shapes a relative
  `{volume_id}.img` under stord's runtime dir (and LVM/NFS shapes from their
  class helpers). A boot-reclaim carrier that only reuses the relative shape
  would tombstone the row and miss the embedded artifact. The implementation
  must make the exact create locator provable and name it to the destroy; it
  must not guess a path or authorize an arbitrary path.

## 3. Durable immutable create-transaction marker and migration rules

### 3.1 Marker shape

Add exactly one nullable column on `volume_desired_state`:

```sql
ALTER TABLE volume_desired_state ADD COLUMN create_operation_id text;
```

This follows the existing per-volume operation-marker convention
(`clone_operation_id`, `resize_operation_id`, `snapshot_operation_id`,
`attachment_operation_id`). Choose one source of truth; do not also add a
second marker to `volumes` or dual-write one.

The same migration adds an immutability trigger so the marker can be written
only by the bootstrap insert and never updated, cleared, or backfilled:

- `BEFORE UPDATE OF create_operation_id` on `volume_desired_state` aborts when
  `OLD.create_operation_id IS NOT NEW.create_operation_id` (SQLite `IS NOT`
  is NULL-safe, so this also forbids `NULL -> non-NULL` and `non-NULL -> NULL`).
- No existing row is backfilled: pre-marker rows stay NULL and are treated as
  legacy/absent-authority (fail closed for the new reclaim path; existing
  legacy behavior unchanged).
- The BFF `create_vm` transaction writes the marker on its single optimistic
  boot volume, set to the exact same-transaction `CreateVm` `operation_id`
  (`create-vm-{vm_id}` key and `operation_id` already known before inserts).
  The VM/volume/desired-state/operation rows still commit atomically; a
  rolled-back create writes no marker. Other volume creators (`CreateVolume`,
  attach, clone/snapshot restore paths, test helpers) leave it NULL.

### 3.2 Slot, pin, and parallel-coordination rules

- Current heads are CP `0116` and Core `0020`. **In-flight #1350 claims CP
  `0117`.**
- At implementation time, after #1350 lands (or if it changes number, after the
  then-current head is confirmed), #974 takes the **then-next free CP slot**.
  This plan does not name or reserve that slot now.
- Coordinate with `#1256` slice 3, which has an approved-in-principle additive
  CP carrier migration at implementation time. Whichever implementation PR is
  ready first takes the then-next free slot; the other rebases onto the new
  head and takes the following free slot. Never share or collide on a slot.
- Before opening the implementation PR: update the
  [Day-2 Phase D migration table](2026-12-24-day2-phase-d-migration-rehome-plan.md)
  with the actual slot outcome, add the migration file under
  `cmd/chv-controlplane/migrations/`, and add its SHA-256 to
  `tests/fixtures/immutable-migrations.sha256`. Never edit a historical
  migration or existing pinned hash. No Core migration is created.
- Migration is additive and forward-compatible: old binaries ignore the new
  nullable column and trigger. Do not add a `live_volumes` change; the existing
  view is keyed on the succeeded `DeleteVolume` operation, not this marker.

## 4. Safe reclamation evidence and guards

A volume is eligible for automatic create-reclaim only while running the
terminal create-failure transaction that won the guarded status transition.
Selection is by the durable marker, never by a VM-wide scan.

### 4.1 Exact selection predicate (inside `BEGIN IMMEDIATE`)

1. **Create ownership marker:** exactly one `volume_desired_state` row has
   `create_operation_id = :create_operation_id` (non-empty safe id), the
   referenced `volumes` row exists, and its desired `device_name='vda'` is
   checked as defence-in-depth, not as a standalone selector. Zero marked rows
   is legacy/unmarked; more than one marked row fails closed with a typed
   retention reason. `volume_kind` is never used as the identity predicate
   (boot rows may be NULL or `boot` by lineage).
2. **Exact creating-operation provenance:** the same transaction's
   `operations` row matches `operation_id`, is create-family for this VM
   (`CreateVm`/`create`, `resource_kind='vm'`, `resource_id=:vm_id`), and is
   the row being transitioned to terminal `Failed` (including #1015's
   submit-acked `Succeeded -> Failed` correction). Do not match the oldest
   `CreateVm` by VM alone; the marker + exact operation id is the identity.
3. **Never-materialised / retention classification:** the create must not be
   a materialised or retained outcome. `BOOT_DID_NOT_EXECUTE` (#1036) and any
   explicit materialised/successful-VM outcome are vetoes; `BOOT_DID_NOT_EXECUTE`
   keeps the existing attached-row retention for `DeleteVm`. A generic failure
   code (`INVALID_REQUEST`, `RESOURCE_EXHAUSTED`, `Internal`, etc.) is only a
   candidate signal, never proof of artifact absence. No observed volume row,
   absence of one, `Pending`, or `available` status may be used as proof by
   itself.
4. **Lease veto:** **any** `volume_lease` row for the volume in any state —
   held, expired-held, handoff, fenced, suspect, released, or historical —
   vetoes automatic reclaim. The row is left untouched; never cascade or
   modify lease history. (Normal operator `DeleteVolume` retains its contract
   rule-10 `destroy_lease_gate`; the automatic reclaim path is stricter and
   refuses before journaling if any lease row exists.)
5. **No competing ownership/lifecycle/dependency:** no child clone/snapshot
   intent or restored volume, no other non-terminal or `Succeeded` volume
   operation, no attach/detach/resize/snapshot marker owned by another
   operation, no existing `DeleteVolume` other than the deterministic reclaim
   operation being inserted/replayed, no attachment to another VM, and no
   enabled backup schedule or other reference guard that normal `DeleteVolume`
   would refuse. Attachment to the failed VM is not required (delete-first) and
   is not by itself disqualifying; observed/handle evidence for that same
   failed VM still routes through the journaled destroy so open sessions are
   refused/closed by the normal lifecycle, not ignored.
6. **Proven locator/provenance:** read `volume_id`, safe non-empty `owner_id`,
   node id, storage class, image type, migratable flag, export identity, and
   the creating VM id from durable rows. The delete must use the same locator
   family and exact embedded VM-directory locator that create used (§6.2). If
   the durable provenance cannot prove the supported create locator (for
   example an unsupported backend, unknown explicit locator, or unsafe id),
   fail closed and retain.
7. **Generation and tombstone shape:** read current desired generation `D`
   and reserve fresh `G` from the durable sequence; `expected_generation=D`,
   tombstone `desired_generation=G`, `desired_status='Deleting'`. A fresh
   generation is never row-local `+1`; replay is a no-op without a bump.
8. **Delete-first tolerance:** the selector must not require
   `attached_vm_id=:vm_id` or `desired_status='Pending'`. If `DeleteVm`
   completed first (#792 left `Detached`, `attached_vm_id=NULL` at a later
   generation), the marker + failed create operation still finds the boot
   volume and journals once from the current generation.

**No matching evidence => fail closed.** Terminalise the create failure as
today, do not detach/delete the row, and retain the Failed operation + volume
for repair; log the exact retention reason. For unmarked legacy/absent-authority
rows on a core-managed node, preserve the existing #1015 release/retention
behavior unchanged; only marked core-managed boot rows use the new path, and a
marked row that fails a guard must not fall back to blind detach/delete.

### 4.2 Why partial materialisation is safe here

The design does not claim a SQL predicate proves the artifact is absent.
Instead:

- The candidate may have a partially materialised local file, `.part`/temp
  residue, LVM LV, or NFS carrier because create failed after storage open.
- The only row-convergence proof is the journaled `DeleteVolume` reaching
  terminal `Succeeded` through the agent/stord destroy contract. Stord destroy
  is idempotent (absent carrier = success), removes an existing or partial
  artifact at the exact locator, and refuses open sessions/held witnesses;
  extend its tests (and backend destroy if needed) so partial create residue at
  the documented locator converges rather than leaking.
- A refused/failed destroy leaves the tombstone (`Deleting`) and the failed
  operation visible for retry/repair. It never hard-deletes the row, never
  cascades lease/authority history, and never declares success early.
- A pre-dispatch `ProbeVolumeArtifact` may be diagnostic only and must not
  replace the journaled delete or authorize row deletion.

## 5. Trigger, transaction, idempotency, and DeleteVm ordering

### 5.1 Hook both create terminal paths, not the observed-state re-drive scan

Change the store completions used by both legacy and core-managed create
failure paths:

- `OperationRepository::complete_create_vm_failed` (normal terminal failure).
- `OperationRepository::complete_create_effect_failed` (#1015 correction of a
  submit-acked `Succeeded` CreateVm).

In the same `BEGIN IMMEDIATE` transaction, after the guarded status write wins:

1. Select the marked boot volume by `create_operation_id = input.operation_id`
   (not by `attached_vm_id`, desired status, or observed row).
2. Evaluate every §4.1 guard. On veto, leave the volume and lease/authority
   history untouched and commit only the create status transition.
3. On eligibility: reserve fresh generation `G`, read `D`; transition the
   volume to the Option A tombstone (`desired_status='Deleting'`,
   `desired_generation=G`), retire only this failed VM's desired attachment
   evidence if still present (never another VM's evidence or any lease/history),
   and insert one `DeleteVolume` operation:
   - deterministic idempotency key
     `create-reclaim:{create_operation_id}:{volume_id}`;
   - `resource_kind='volume'`, `resource_id=volume_id`,
     `operation_type='DeleteVolume'`, status `Accepted`,
     `requested_by` naming the system/orchestrator, `desired_generation=G`,
     `expected_generation=D`, and correlation carrying the creating operation
     id/purpose for narrow qualification.
   - Rely on the existing `operations.idempotency_key` uniqueness/CAS and
     `ON CONFLICT`/replay handling; a concurrent or replayed writer reuses or
     no-ops and never inserts a second operation.
4. Keep the failed create operation row and VM repair history; do not delete
   them or the tombstone row. For `BOOT_DID_NOT_EXECUTE` or any
   materialised/retained outcome, journal no `DeleteVolume` and keep the
   existing attached-row behavior for `DeleteVm` to drain.

Replay rules:

- Replaying either completion after it won is a no-op: no second operation, no
  generation bump, no status overwrite.
- If the exact deterministic create-reclaim operation already exists, return
  the existing state without minting a new generation/token.
- Concurrent writers are serialized by `BEGIN IMMEDIATE` and guarded status
  writes; only the terminal-transition winner owns the side effect.

### 5.2 DeleteVm interactions

- **DeleteVm completes first:** `complete_delete_vm_succeeded` continues #792
  detach-and-retain for attached volumes (preserving the immutable marker).
  Later create-failure correction finds the row by marker, reads the current
  generation, and journals the single reclaim operation from `Detached`.
- **Reclaim accepted first:** `complete_delete_vm_succeeded` must recognize the
  exact create-reclaim tombstone/operation and skip overwriting its
  `desired_status`/`desired_generation`; it may retire unrelated VM evidence
  but must not mint a competing detach generation or duplicate `DeleteVolume`.
- **Tombstone completion:** use the existing `DeleteVolume` completion/tombstone
  lifecycle; terminal `Succeeded` retains the row as the standard tombstone
  (`desired_status='Deleting'`, excluded from `live_volumes`) and preserves
  audit/history. No dedicated hard-delete branch.

## 6. Thin boot-kind authority on Core-managed nodes only

### 6.1 CP dispatch and validation

Normal BFF/CP `DeleteVolume` remains data-only. In the CP orchestrator
`DeleteVolume` arm, add a narrow create-reclaim qualification branch that is
entered only when:

- the node resolves to exact Core-managed authority (legacy/absent/unknown
  authority is unchanged or typed refusal; never a direct-stord boot delete);
- the operation is the deterministic create-reclaim operation with matching
  correlation/identity and volume marker;
- the volume row has the matching `create_operation_id`, `device_name='vda'`,
  and the creating operation is terminal failed (as recorded);
- the Option A tombstone status/generation matches the operation, and all
  §4.1 lease/competitor/dependency/locator guards still hold at dispatch;
- expected/desired generations, safe owner/class, NFS cleanup export identity,
  and the existing `ObserveVolumeGeneration` backfill are handled exactly as
  for normal Core-managed `DeleteVolume`. Recheck any lease immediately before
  the destroy; for create-reclaim any lease row still vetoes (never release or
  cascade a row).

Ordinary non-`data` `DeleteVolume` (including forged/unmarked boot operations)
remains refused before dispatch. Recheck all guards at dispatch time as defense
in depth; do not trust accept-time DB state alone.

### 6.2 Proto, Core operation validation, adapter, runtime, and locator parity

- Add an additive optional boot-reclaim identity to
  `proto/controlplane/control-plane-node.proto::DeleteVolumeRequest` (for
  example the safe creating `operation_id` and creating VM id) and the matching
  optional fields to `MutationCommand::DeleteVolume` in
  `crates/cellhv-core-operations/src/lib.rs`. Regenerate generated code with
  `cargo build --workspace`; never hand-edit `gen/rust`. Unmarked requests are
  byte/behavior-compatible with today.
- Core `validate_volume_command`, the legacy Core adapter
  (`legacy_core_adapter.rs`), and `core_runtime.rs::delete_volume` accept a
  boot/NULL `volume_kind` **only** when the optional create-reclaim identity is
  present, safe, and matches the operation-purpose/subject; all existing
  expected/source-generation, known-backend, owner/path, attachment/handle,
  authoritative-observation, and lease-witness gates remain. Unmarked boot
  deletes stay refused as today.
- **Exact locator shaping:** for boot-reclaim on a Core-managed node, derive the
  destroy locator using the same rules as create, with the creating VM id:
  local embedded boot uses `{runtime_dir}/vms/{vm_id}/{volume_id}.img`
  canonicalized inside the VM runtime base (never an arbitrary caller path);
  LVM/NFS use the existing validated class helpers and exact export identity.
  If the durable create shape cannot be proven (explicit/unknown locator,
  unsupported backend, unsafe id), return a typed refusal and leave the row
  repair-visible. Stord must remove the existing/partial artifact at that exact
  locator or return idempotent success when absent; session and NFS-witness
  refusals remain fail-closed.
- Legacy/absent-authority agent delete paths remain unchanged or typed refusal;
  this slice grants no legacy boot-reclaim authority and no fallback from a
  Core-managed refusal to legacy direct-stord.

### 6.3 Deployment/upgrade gate

An older agent/Core runtime that does not understand boot-reclaim rejects
boot-kind delete and must not report success. Upgrade node agents/Core runtime
before CP emits create-reclaim `DeleteVolume`, or use an existing fail-closed
support/authority check at dispatch. Do not leave accepted operations
unexecutable on old runtimes; keep them retry/repair-visible if an upgrade is
incomplete. No new capability token is claimed by this plan; if implementation
finds existing capability/version evidence cannot express the gate, stop and
record the deployment-order dependency explicitly in the PR.

## 7. Typed errors, logging, and audit

- Use `chv-errors`/typed `StoreError`/`ChvError` and stable refusal/error
  codes, not generic internal errors or panics. Reuse existing contract codes
  where they apply (`STALE_GENERATION`, `NFS_LEASE_*`, `VolumeInUse`, existing
  validation codes). Add narrowly named typed refusal reasons for at least:
  missing/mismatched marker, unqualified/legacy authority, materialised/
  `BOOT_DID_NOT_EXECUTE` retention veto, any-lease veto, competing
  operation/dependency, unproven/mismatched locator, and generation/
  observation failure.
- Structured `tracing` fields on every decision: create operation id, VM id,
  volume id, marker, current/next generation, deterministic key, guard/retention
  reason, and outcome. Distinguish no-marker/legacy, marker mismatch,
  `BOOT_DID_NOT_EXECUTE`/materialised retention, lease present, competing
  operation/dependent, already-reclaimed/replayed, and unsafe/unproven node or
  locator. No `println!` in library/service crates and no fabricated success
  log when a guard retains the volume.
- Durable audit remains the `operations` rows (terminal failed create plus
  deterministic `DeleteVolume`) and the retained Option A tombstone; do not
  invent a second cleanup journal or delete audit history.

## 8. Regression, lab evidence, and high-risk disclosure

### 8.1 Required automated regressions (non-vacuous)

Store/transaction (`chv-controlplane-store` + BFF):

- Both create-failure completions with a marked boot volume transition to
  `Deleting` at a fresh generation and journal exactly one deterministic
  `DeleteVolume`; no `Detached` orphan; the operation key is stable.
- Replay of either completion, concurrent/lost-race writers, and an existing
  reclaim operation: one operation only, no generation bump/second delete.
- Marker exactness: a second `Pending`/unobserved attached volume without the
  marker survives; mismatched marker/operation/device/VM/volume refuses; no
  VM-wide query reclaims unrelated rows; rollback of `create_vm` writes no
  marker; marker trigger rejects update/clear/backfill.
- Lease veto matrix: held, expired-held, handoff, fenced, suspect, released,
  and historical `volume_lease` rows all veto and remain unchanged (no
  cascade).
- Retention matrix: `BOOT_DID_NOT_EXECUTE`, materialised/observed successful
  VM, #792 successful `DeleteVm`, and replays never journal reclaim; existing
  #1015 unmarked/legacy behavior remains unchanged.
- Delete-first and reverse order: `DeleteVm` before correction converges from
  `Detached`; correction before `DeleteVm` leaves one tombstone/one operation
  and no generation overwrite; both replay idempotently.
- Partial materialisation: observed row/handle evidence still journals the
  journaled delete; refusing cleanup retains the repair signal; Option A
  tombstone retained/excluded from `live_volumes` after Succeeded.
- Pre-marker/legacy rows fail closed for the new path and never use
  `volume_kind IS NULL` or `Pending`+unobserved as proof.

Service/agent/Core/runtime/stord:

- CP orchestrator create-reclaim dispatch passes only exact Core-managed
  qualification with marker/generation/owner/class/NFS cleanup identity,
  generation backfill, and lease recheck; forged/unmarked/non-data boot delete
  stays refused.
- Core validation/adapter/runtime: marked boot reclaim accepted only with safe
  matching identity; rejects missing/mismatched marker, zero/mismatched
  generation, unsafe owner/path, attachment/handle, live lease, normal boot
  delete, and unsupported locator; local embedded `vms/{vm_id}/{volume_id}.img`
  and LVM/NFS locator parity are proven.
- Legacy/absent-authority paths remain unchanged or typed refusal; no
  boot-kind authority or fallback leaks into legacy direct-stord.
- Stord/backend: absent-artifact idempotent success; existing/partial `.part`
  or carrier removal; open-session refusal; NFS held-witness refusal.
- Migration: forward open/rollback compatibility, trigger immutability, SHA
  pin in `tests/fixtures/immutable-migrations.sha256`, and
  `tests/test_migrations_immutable.py`; no historical migration edited.

### 8.2 Lab and PR evidence

- Run targeted checks first (`cargo check -p <package>`, targeted
  `cargo nextest run -p <package>`, `cargo clippy -p <package> --all-targets
  -- -D warnings`), then the required workspace gates: `cargo nextest run
  --workspace --no-fail-fast`, `cargo test --workspace --doc`, workspace clippy/
  build, `make docs-check` (or the docs link/immutable-migration checks), and
  `git diff --check`.
- A bounded Core-managed lab run (recorded under `docs/evidence/` before any
  closure claim) must demonstrate: deterministic pre-materialisation create
  failure + VM delete converges to one succeeded create-reclaim `DeleteVolume`,
  tombstone retained and excluded from `live_volumes`, no carrier/partial
  residue; a materialised/successful VM still follows #792
  detach-and-retain; a partial-materialisation failure converges through
  `DeleteVolume`; a held/released lease veto retains; delete-first ordering
  converges; and a legacy node is unchanged or typed-refused. Unit/integration
  evidence alone is not a KVM/lab qualification claim.
- High-risk disclosure in the implementation PR: destructive volume delete /
  data-loss path, lifecycle authority/idempotency and crash-recovery semantics,
  additive schema migration, and upgrade/rollback ordering, with linked test
  names/output and lab evidence (or explicit "not yet qualified" status).

## 9. Fail-closed behavior, rollback, and repair

- **Fail closed:** missing/mismatched marker, ambiguous/multiple marked rows,
  legacy/absent authority, any lease row, competing operation/dependency,
  unproven locator/backend, absent/mismatched generation observation,
  open-session or NFS-witness refusal, or any store/dispatch error retains the
  volume row and leaves the failed create/volume operation visible for repair.
  Never fall back to a blind row delete, artifact unlink, lease cascade, or
  legacy boot-reclaim path.
- **Before deployment:** old binaries ignore the nullable marker; reverting
  new code restores existing #1015 behavior only. Do not drop the additive
  column destructively in a rollback.
- **After reclaim operations exist:** if rolling back CP/Core/runtime after a
  create-reclaim `DeleteVolume` is accepted, first drain/terminalise those
  operations (or ensure the upgraded runtime remains in place); older
  Core/runtime binaries reject boot-kind delete and must not leave accepted
  unexecutable operations. If a reclaim operation is terminal `Failed`, keep
  its tombstone/repair-visible row; do not re-journal a duplicate or hard-delete
  the row. Any retry must use the same deterministic operation/key.

## 10. Bounded file scope and execution checklist

Expected implementation surface (no changes in this plan PR):

- CP additive migration `<then-next free slot>_volume_create_operation_identity.sql`
  plus `tests/fixtures/immutable-migrations.sha256`, and the Phase D table
  update at implementation time.
- `crates/chv-webui-bff/src/handlers/vms.rs` (marker write in `create_vm`).
- `crates/chv-controlplane-store/src/operations.rs` (selection/guards/journals,
  create completions, `DeleteVm` ordering, tests).
- `crates/chv-controlplane-service/src/orchestrator.rs` (narrow Core-managed
  dispatch qualification, validation/recheck, tests).
- `proto/controlplane/control-plane-node.proto`,
  `crates/cellhv-core-operations/src/lib.rs`,
  `crates/chv-agent-core/src/legacy_core_adapter.rs`,
  `crates/chv-agent-core/src/agent_server.rs` (additive identity, validation,
  legacy unchanged/typed refusal; regenerate proto).
- `crates/chv-agent-runtime-ch/src/core_runtime.rs` (boot-reclaim runtime
  validation/locator parity/generation and handle gates), plus stord/backend
  tests or partial-artifact destroy fix only if required by evidence.
- Respect shared conflict surfaces with `#1256` slice 3 and any in-flight
  migration/orchestration work; rebase on merge and never edit pinned history.

Checklist:

1. Confirm #1350's CP slot outcome and take the then-next free CP slot in
   coordination with `#1256` slice 3; update the migration table and immutable
   pin before use; add only the nullable immutable marker (no Core migration).
2. Write the marker atomically in BFF create; implement guarded store reclaim
   with deterministic operation, Option A tombstone, lease veto, delete-first
   and replay handling, and preserve #792/#1015/#1036/legacy behavior.
3. Add narrow Core-managed-only boot-kind qualification through CP/agent/Core
   with typed fake/marker/locator/generation guards and exact embedded locator
   parity; keep normal `DeleteVolume` data-only and legacy unchanged/refused.
4. Add all §8 regression tests, run targeted then full required validation, and
   perform the bounded lab verification before any closure/evidence claim.
5. Keep the PR disclosure and linked evidence explicit; do not close #974 or
   related issues with a closing keyword, push nothing from this planning
   deliverable, and make no status/capability/production claim beyond what the
   linked tests and evidence prove.
