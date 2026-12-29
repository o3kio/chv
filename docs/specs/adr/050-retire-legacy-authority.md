# ADR-050 — Retire the Legacy Lifecycle Authority Mode

## Status

**Proposed — 2026-12-16.** Decision record for
[issue #1050](https://github.com/o3kio/chv/issues/1050).

This record is a deprecation and retirement plan, not removal evidence. It
does not delete a legacy code path, does not collapse `AgentAuthorityMode`, and
does not claim that legacy mode is safe to remove today. The current readiness
verdict is **NO-GO**; the blocking parity gaps are tracked in
[`legacy-authority-retirement.md`](../ops/legacy-authority-retirement.md).

The 2026-12-29 maintainer decision
([decision record](../../plans/2026-12-29-wave9-maintainer-decisions.md) §4.2)
keeps `#1050` **OPEN/NO-GO** and records per-row dispositions: retain legacy
compatibility until the named backend/lab/evidence gates close, ship
deprecation/migration guidance, and set no removal date now. The 2027-06-30
target remains a gate and may slip only by amendment. No legacy handler is
deleted or removal authorized by that decision.

Relationship to existing decisions:

- **Extends** [ADR-016](016-evolve-chv-agent-into-cellhv-core.md): the
  `chv-agent`/CellHV Core single-runtime direction and the requirement that
  compatibility paths enter one authority. This ADR sets the retirement
  boundary for the legacy authority path.
- **Extends** [ADR-019](019-stable-core-host-identity-and-nodecache-authority.md):
  the stable host identity, NodeCache authority transition, and
  checksum-bound import/cutover remain the compatibility/migration route for
  existing legacy nodes. This ADR does not weaken those fail-closed rules.
- **Extends** [ADR-029](029-multi-host-dispatch.md): multi-host transport is
  new cluster-1.0 work and is fenced on the legacy authority path; existing
  single-host legacy compatibility is unchanged.
- **Uses** the existing maintainer removal target (`2027-06-30`) and exit
  criteria in the [authority-mode feature matrix](../ops/mode-feature-matrix.md).
  It **supersedes no ADR** and creates no new authority.
- **Related proposed design (not implemented):**
  [ADR-052](052-live-vm-cpu-memory-hotplug-reservations.md) defines a
  design-only create-time reservation model for future live CPU/memory
  updates. It changes no status, does not implement or advertise live resize,
  and leaves row 7 closed only for stopped/next-boot compute updates.
- **Related proposed design / O2a/O2b/O2c default-off implementation:**
  [ADR-053](053-online-volume-and-network-attachment.md) defines online
  attached volume resize, disk attach, and live NIC attach contracts. O2a
  implements only the online volume-resize carrier/stord/runtime path, O2b
  implements only the online disk-attach carrier/stord/runtime path, and O2c
  implements only the live NIC attach distinct Core/runtime path, each behind
  a default-false internal gate with no advertised compatibility token, no
  UI/CLI, and no live-KVM or guest-network qualification. It changes no
  qualification status, keeps online work core-managed/core-native only, and
  leaves rows 8/16 Open and `#1050` NO-GO.

The freeze rule and the retirement sequence below are decisions made by this
record. The target date is the maintainer target already recorded in the mode
matrix; this ADR does not claim that the date has arrived, that any feature
gate has passed, or that any qualification lane has completed.

## Context

`chv-agent` accepts three authority modes:

- `core-managed` — the shipped default and qualified single-authority
  composition; the legacy Controller gRPC surface remains as a compatibility
  adapter over the Core journal/executor.
- `core-native` — explicit opt-in standalone composition that returns before
  the legacy Controller/`AgentServer`/reconciler/console/metrics/supervisor
  stack.
- `legacy` — explicit opt-in compatibility mode that retains the legacy
  Controller-facing `AgentServer`, mutation-capable `Reconciler`, provider
  effectors, console, metrics, supervisor, and NodeCache authority.

The legacy path is no longer the default, but it has not been removed. New
work (cluster-1.0 features such as multi-host dispatch, live migration,
access-mode VLANs, interim NFS, HA, and backup) has continued to reach the
legacy path because the feature gates are independent of the authority mode.
That is the drift this ADR stops: **new work is core-managed only, and the
legacy path is frozen.**

### Readiness baseline (2026-12-16)

This baseline is a code and documentation truth statement, not a qualification
claim. The published support matrix remains artifact-scoped, and newer lab or
unit evidence is not transferred to an older candidate.

| Area | Current truthful state | Readiness |
|---|---|---|
| Legacy code removal / `AgentAuthorityMode` collapse | Not attempted in #1050. `AgentAuthorityMode::Legacy` and `Reconciler::new_legacy` remain selectable. | **NO-GO** |
| Core-managed standalone volume create | Row 1 local-only qualification (2026-12-18): Core-managed create works for backend class `local` raw `data` volumes with no NFS export linkage through the Core-journaled `CreateVolume` operation. Non-local classes remain refused on core-managed nodes and legacy-only. | Closed for local class only; blocking gap for non-local classes |
| Core-managed standalone volume resize | Row 16 local raw detached and offline-attached growth-only qualification (2026-12-18; B3 step 1 offline attached, 2026-12-23, #1203): Core-managed resize works for local raw `data` standalone volumes with no NFS export linkage, positive bounded growth-only sizes, and positive `expected_generation` through the Core-journaled `ResizeVolume` operation and operation-scoped stord path with no session/lease, either detached or attached to a VM proven `Stopped` in durable desired and observed state with explicit matching `attached_vm_id` (Core VM-subject lock; distinct resize oracle; no hot-plug/`vm.resize-disk`; shared `any_attachment` unchanged). Non-local classes (`lvm`, `ceph`, `iscsi`, `nfs`), qcow2/unknown images, and default online/running/paused/unobserved attached volumes remain refused on core-managed nodes and legacy-only; ADR-053 O2a implements online attached resize only behind a default-false internal gate with matching active-session safety; the agent does not advertise the capability token and CP/BFF require the owning node's exact durable capability report (additive CP migration `0107_node_feature_capabilities.sql`), with no qualification or UI/CLI. Status: **Open — local raw detached and offline-attached growth-only qualification; O2a online default-off/unqualified**. | Closed for local raw detached and offline-attached growth only; blocking gap for non-local classes and unqualified/default-off online resize |
| Core-managed volume delete | Implemented by #1080 (`6b1b66b0`): journaled `DeleteVolume`, orchestrator dispatch, executor/reclaim path, and tests. Delete-only; legacy parity remains incomplete while standalone create is open. | Closed for delete |
| Core-managed standalone volume snapshot delete | Implemented by #1103: journaled `DeleteVolumeSnapshot` (additive migration `0009_delete_volume_snapshot_operation.sql`), accept-time snapshot existence probe, generation/replay/authority fences, executor/stord operation-scoped deletion for detached standalone `data` volumes on the local carrier family. Legacy direct-stord behavior is preserved; non-local classes fail closed. | Closed for local carrier family; non-local classes refused |
| Core-managed standalone volume restore | Row 3 local detached raw qualification (2026-12-18): Core-managed restore works only for detached local raw `data` standalone volumes with no NFS export linkage, safe volume/owner IDs, canonical safe snapshot name (≤255 bytes), positive caller-observed `expected_generation` (≤`i64::MAX`) matching current desired generation, pre-journal snapshot-existence probe, and no attachments/leases/marker conflicts through the Core-journaled `RestoreVolume` operation and operation-scoped stord pending/committed claims (backend verified-restore capability required; committed claims retained 7 days with lazy expiry, pending never expired) with verified no-follow identity restore. Legacy direct-stord restore is preserved for explicit `legacy` nodes; missing/NULL/`core-native`/unknown authority fails closed. Non-local classes (`lvm`, `ceph`, `iscsi`, `nfs`), qcow2/unknown images, and attached volumes remain refused on core-managed nodes and legacy-only. Status: **Open — local detached raw qualification**. | Closed for detached local raw only; blocking gap for non-local/qcow2/attached classes |
| VM restore-snapshot | Row 4 narrow stopped-VM artifact qualification (2026-12-18; on `main` after the rc.23 cut, not in rc.22/rc.23): Core-managed `restore_snapshot` works only for a stopped VM (desired `Stopped`/`Created`, observed runtime absent/`Stopped`/`Created`/`Shutdown`) with a positive matching `expected_generation`, strict safe VM id/path, confined structural artifact/config validation (no integrity/memory/device/firmware compatibility claim), and durable restore markers for a private-staged fresh VMM restore (exact `Paused`) and controlled resume. Legacy direct-CH behavior is preserved for exact `legacy` (durable VM authority, historical request-node acceptance, dispatch to the effective VM placement node when `dispatch_node_id` is NULL); missing/NULL/`core-native`/unknown authority fails closed. P5-L4 (2026-12-20) exposes read-only VM `desired_generation` through `/v1/vms`, `/v1/vms/get`, `chvctl vm get`, and UI detail, and the Web UI restore sends the observed positive safe-integer value as `expected_generation` or fails closed when missing/zero/invalid (stale conflicts surface as 409). Running-VM restore, changed/unmatched attached-disk or device configurations, snapshot-integrity/memory/device/firmware compatibility, and broader cases remain explicitly unsupported/unqualified. No KVM/lab/release qualification. Status: **Open — narrow stopped-VM artifact qualification**. Volume restore is separately local-qualified under row 3 (**Open — local detached raw qualification**). | Narrow stopped-VM artifact qualification only; blocking gap for broader snapshot-restore cases |
| Live migration and CP re-homing | Core-managed `migrate_vm` returns `unimplemented`; the E09 two-node lab ran with `authority_mode = "legacy"` (recorded as a lane deviation). In core-managed mode the observe-only reconciler blocks drain and alerts (`drain_blocked`); no CP-driven re-home path is implemented. | Blocking gap |
| Core executor operation coverage | Executor supports VM create/update/delete/start/stop/reboot/pause/resume, attach/detach volume, volume snapshot/clone/delete, standalone volume snapshot delete (detached local-carrier `data` volumes only; non-local classes refused), local-qualified standalone `CreateVolume`, detached local raw `RestoreVolume` (non-local classes, qcow2/unknown images, and attached volumes refused; status **Open — local detached raw qualification**), local raw growth-only `ResizeVolume`, detached or attached to a VM proven `Stopped` in desired and observed state with explicit `attached_vm_id` (non-local classes, qcow2/unknown images, and online/non-stopped attached volumes refused; status **Open — local raw detached and offline-attached growth-only qualification**), VM snapshot (`SnapshotVm`), stopped-VM `RestoreSnapshot` (narrow structural artifact/config qualification, positive `expected_generation`, durable restore markers; status **Open — narrow stopped-VM artifact qualification**; no integrity/memory/device/firmware or KVM/release qualification), and compute-only `UpdateVm` (stopped/non-running next-boot config persistence; running live compute changes rejected typed before side effects, no live-resize capability claimed). `PauseVm`/`ResumeVm` are Core-routed through additive migration `0014_pause_resume_operations.sql`; the handler's current-epoch resume check persists a non-clearing operation-scoped resume fence authorization that only the matching executor operation may consume, with execution-acked terminal replay and bounded dispatch-error retry but no `CoreOperationKind`/`GetOperationStatus` mapping. Status: **Open — pause/resume Core-routed; remaining Row 9 effectors disposition required**; no KVM/lab/release qualification. `AttachNetwork` and `DetachNetwork` still return `Unsupported`. | Blocking gap / disposition required (network attach/detach; pause/resume qualification and remaining Row 9 effectors disposition; non-local/qcow2/attached standalone volume restore, broader VM snapshot-restore cases, and non-local/online-attached standalone volume resize) |
| Remaining legacy-only/unmigrated mutation surfaces | The remaining legacy-only/unmigrated mutation surfaces fail closed as `unimplemented` in core-managed mode (see the parity checklist inventory). Core-routed handlers submit to Core, and `apply_network_policy` is an accepted shared core-managed carve-out, so those surfaces are not fail-closed. Removal requires replacing, explicitly removing from the supported product surface, or documenting as intentionally unsupported before deleting the handlers. | Blocking gap / disposition required |
| Core-managed volume snapshot/clone copy dispatch / legacy copy replay and CP supervised lane | Row 10 (2026-12-20): core-managed `SnapshotVolume`/`CloneVolume` resolve durable authority fail-closed, carry a marked Core operation identity, and dispatch/replay/observe through Core without the legacy copy replay fence, capability, lane, replay marker, or legacy lane metrics; mixed-version/stale capability rows cannot route Core copies into legacy replay, and the agent advertises `legacy_copy_replay_v1` only for exact `legacy`. Explicit `legacy` compatibility retains unmarked keys, `legacy_copy_replay.rs`, the `legacy_copy_replay_v1` field (reserved per ADR-014), the CP `SupervisedLegacyCopy` lane, `[orchestrator.legacy_copy]` parsing, replay marker, and legacy metrics. Status: **Open — Core-managed copy path fenced; legacy compatibility retained**; removal of the legacy compatibility path remains a blocking gap for deleting legacy code. | Core-managed path implemented; legacy removal still blocking |
| NodeCache migration/cutover | `cellhv-nodecache-migration` plus the checksum-bound `StartupTransaction` import/cutover remain the supported path for existing legacy nodes. Some cache fields fail closed as unsupported; no automatic adoption or data deletion. | Retained compatibility path |
| Existing qualification/rollback claims | No published release has removed legacy, no deprecation release window has completed, and the compatibility matrix still needs a removal-era rollback statement. | Blocking gate |

## Decision

### 1. Deprecate legacy now; target retirement at the 2027-06-30 gate

Legacy mode is deprecated effective with the `v0.4.0` release line (the
current `VERSION` line is `0.4.0`; the release status page remains the source
of truth for what has actually published). The removal target is the
maintainer date already recorded in the mode matrix: **2027-06-30**.

The **target removal release is the first published release cut after
2027-06-30 whose maintainer go/no-go record shows every legacy exit criterion
and every parity-gap blocker closed or explicitly dispositioned.** No version
number is assigned to that release now, and the date may slip only by amending
this ADR with reasons. Being past the date does not remove legacy
automatically, and this ADR does not authorize a flag-day removal in #1050.

### 2. Freeze new features on the legacy path with an enforceable fence

New features are implemented and qualified in `core-managed` (or
`core-native` where explicitly decided) only. They are fenced on `legacy` at
config load, before secret materialization or startup side effects:

- `AgentConfig::validate_authority_mode_features()` in
  `crates/chv-config/src/lib.rs` is invoked by `load_agent_config()` and is
  public for programmatic configs. With `authority_mode = "legacy"` it fails
  closed (typed `ConfigError::Invalid`) when any of these are enabled:
  `cluster.enabled`, `migration.live.enabled`, `storage.nfs.enabled`,
  `network.vlan.enabled`, `ha.enabled`, `backup.enabled`, or
  `deployment.topology = multi-host`.
- The error names every fenced key and the remediation (`core-managed`). The
  fence is configuration-enforced, not merely documentation; targeted tests
  cover every gate, the combined error, single-host legacy acceptance, and
  core-managed/core-native acceptance.
- ADR-051/E14 (design-only) proposes a separate default-off
  `control_plane_replication.enabled` gate, not present in the current binary.
  When implemented it must also be added to this legacy fence; the program
  direction is then to retain `ha.enabled` only as a refusal/no-op
  compatibility gate. Until that implementation lands, the code fence above
  remains the as-built contract.
- This intentionally closes the previously exercised legacy multi-host and
  legacy live-migration lab configuration shape. Those lanes must run in
  `core-managed` once the migration parity gap is implemented; they cannot be
  re-enabled on legacy by config.

The fence does not remove legacy compatibility for existing single-host
nodes: a single-host `authority_mode = "legacy"` config with cluster-1.0 gates
off still loads, starts the compatibility adapter, logs the existing warning,
and keeps the NodeCache/import path available.

### 3. Track parity gaps to closure before deleting code

The blocking gaps are enumerated in
[`legacy-authority-retirement.md`](../ops/legacy-authority-retirement.md).
Each row is either **closed** with linked code/test evidence, **dispositioned**
by a recorded decision that the surface is intentionally unsupported (with the
call path removed or fenced), or **open** (blocking removal). The checklist is
the working inventory of legacy-only call paths; the mode matrix remains the
feature-by-mode contract.

The known baseline gaps that block this ADR are:

1. standalone volume create and standalone volume snapshot delete on
   core-managed nodes for non-local classes (local classes have Core-managed
   paths; `lvm`/`ceph`/`iscsi`/`nfs` remain legacy-only and refused by the
   Core snapshot-delete path);
2. standalone volume restore beyond the detached local raw row 3
   qualification and VM snapshot restore beyond the narrow stopped-VM artifact
   row 4 qualification (replace or explicitly remove from the supported
   surface);
3. Core-managed live migration and control-plane-driven re-homing/drain parity;
4. executor `AttachNetwork` and `DetachNetwork` (implement or explicitly
   scope out for the supported lifecycle);
5. every legacy gRPC-only mutation handler that is not given a Core
   replacement or an explicit unsupported disposition;
6. removal of the legacy copy replay capability and CP supervised copy lane
   after their explicit-legacy compatibility window closes (row 10 moved the
   core-managed `SnapshotVolume`/`CloneVolume` path off them, but the legacy
   fence/lane/config/metrics and reserved capability field remain for explicit
   `legacy` compatibility);
7. the removal-era migration/upgrade/rollback statement for existing legacy
   nodes and the compatibility matrix.

Pause/resume (Row 9) has a Core-routed slice through additive migration
`0014_pause_resume_operations.sql`, but it is not yet qualified: no
KVM/lab/release qualification is recorded, the legacy implementations remain,
and the other Row 9 effectors still fail closed as `unimplemented`. Row 9
remains open for disposition/qualification before deletion of the legacy
handlers.

### 4. Removal sequence (not performed by this ADR)

Removal lands only as a separate reviewed change after the go/no-go gate:

1. **Gate closure and announcement.** All seven mode-matrix exit criteria are
   met and cited; all checklist rows are closed or dispositioned; at least one
   published minor release has shipped the deprecation and migration guidance
   in `CHANGELOG.md` and release notes; the compatibility/rollback matrix no
   longer lists `legacy` as a supported target; a maintainer records the
   removal decision and date.
2. **Code removal.** Delete the legacy mutation authority and its branches:
   the mutation-capable `Reconciler` provider path (`Reconciler::new_legacy`
   and its `reconcile_networks`/`reconcile_volumes`/`reconcile_vms` effectors),
   the legacy `AgentServer` effectors that remain after compatibility
   replacement, legacy-only adapter and copy-replay call paths once Core
   covers the supported lifecycle, and the legacy walk/reconcile arms that no
   longer have a caller. Shared Controller-facing surfaces used by
   `core-managed` are decoupled rather than blindly deleted.
3. **Mode collapse.** Collapse `AgentAuthorityMode` by removing the `Legacy`
   variant after no supported configuration selects it. A stale
   `authority_mode = "legacy"` config must then fail closed at startup with an
   explicit migration error, not silently fall through to another mode.
   Removing the enum variant is not a schema migration; historical
   `node_inventory.authority_mode = 'legacy'` rows and retained NodeCache
   archives are preserved, never rewritten or deleted by the upgrade.
4. **Proto/schema discipline.** Any proto or schema cleanup follows ADR-014
   and the additive-migration rules. No existing migration is edited; if a
   schema change is ever needed it is additive/new and guarded. Wire fields
   that must remain compatible are retained or reserved rather than reused.
5. **No automatic data motion.** Removal never auto-deletes or force-migrates
   VMs, volumes, NodeCache files, or archives.

### 5. Existing legacy nodes and rollback boundary

Existing legacy nodes keep the compatibility path until they complete the
reviewed migration:

- The supported transition is the checksum-bound NodeCache import/cutover via
  `cellhv-nodecache-migration` and `StartupTransaction`, not a raw
  `authority_mode` edit. Unsupported or malformed caches fail closed for
  operator recovery; no field is silently discarded.
- While legacy remains supported on single-host nodes, an operator may keep
  the node on legacy or perform the documented cutover; legacy remains an
  explicit opt-in with a warning. Rolling back **after** a cutover is governed
  by the startup-authority/checksum rules, not by flipping the config string.
- After legacy removal, rollback to the removal release is a binary/package
  revert only if the operator still has a pre-removal compatibility path and
  has not relied on a new schema or data format; state that pre-removal
  binaries cannot read remains roll-forward-only. The removal PR must record
  the exact rollback boundary before merge.

## Truthfulness and qualification rules

1. This ADR, the checklist, and the mode matrix MUST NOT describe legacy as
   removed, `AgentAuthorityMode` as collapsed, or any parity gap as closed
   without linked code/test evidence.
2. Unit tests, CI, and nested-KVM lab lanes are not qualification claims. No
   support-matrix tier changes in this ADR.
3. Every removal or migration-path change is a high-risk lifecycle/storage/
   migration change under `CONTRIBUTING.md` and requires PR disclosure plus
   linked verification evidence.
4. The maintainer go/no-go record for the removal release must state the
   verdict, date, target release, closed/dispositioned checklist rows, and
   remaining risks. A NO-GO keeps the compatibility path in place.

## Consequences

### Positive

- New cluster-1.0 features can no longer multiply the authority-mode matrix or
  silently depend on the deprecated mutation path.
- Legacy compatibility for existing single-host nodes is preserved while the
  migration/import checksum path remains the supported transition.
- The remaining removal work is an explicit, testable checklist instead of an
  implicit claim that "core-managed is the default" means legacy is gone.

### Negative and risks

- Fencing `migration.live.enabled` and multi-host on legacy means those
  capabilities are unavailable on legacy and currently have a known
  core-managed gap (notably `migrate_vm` and CP re-homing). The capability is
  fail-closed until the Core path lands; the existing E09 lab lane does not
  become a supported path by keeping the legacy gate.
- Legacy code remains in-tree until the gate closes, carrying maintenance and
  review cost. The fence limits new feature growth but does not remove that
  cost.
- A calendar target can slip if migration/re-homing, volume create/restore, or
  executor network work is not completed and qualified; the remedy is an
  explicit ADR amendment, not silent removal or a fabricated readiness claim.

## Related documents

- [Authority-mode feature matrix](../ops/mode-feature-matrix.md)
- [Legacy authority retirement inventory and parity checklist](../ops/legacy-authority-retirement.md)
- [ADR-052: Live VM CPU and Memory Hotplug Reservations and Update Model](052-live-vm-cpu-memory-hotplug-reservations.md)
- [ADR-053: Online Volume Resize, Disk Attach, and NIC Attach](053-online-volume-and-network-attachment.md)
- [CellHV Core legacy gRPC adapter](../cellhv-core-legacy-grpc-adapter.md)
- [CellHV Core startup authority coordinator](../cellhv-core-startup-authority.md)
- [CellHV NodeCache migration contract](../cellhv-nodecache-migration.md)
- [CellHV Core native authority mode](../cellhv-core-native-authority-mode.md)
- [Compatibility matrix](../ops/compatibility-matrix.md)
- [v0.4.0-rc.18 support matrix](../../release/v0.4.0-rc.18-support-matrix.md)
