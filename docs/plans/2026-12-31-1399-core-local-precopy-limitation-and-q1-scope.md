# Issue #1399 — Core-managed `local_precopy` limitation and Q1/W1.3 scope disposition (2026-12-31)

**Date:** 2026-12-31
**Status:** recorded limitation/disposition for
[#1399](https://github.com/o3kio/chv/issues/1399); documentation-only.
Maintainer approval of this disposition is requested under the qualification
policy in
[`2026-12-30-claim-approval-and-qualification-plan.md`](2026-12-30-claim-approval-and-qualification-plan.md)
§1.1–§1.2 and §5.3; this document itself claims no G3 approval,
qualification, enablement, pin move, or issue closure. It changes no runtime
code, proto/generated Rust, migration, configuration fence, default-off gate,
capability advertisement/enablement, release status, support matrix, VMM pin,
or advisory plan. No live lab/KVM/host-mutating command was run to produce it.

**Baseline:** `origin/main@edd5bb6a` (branch
`docs/1399-core-local-precopy-disposition`). Release truth is unchanged:
stable `v0.3.0`, candidate `v0.4.0-rc.23`, `qualified: false`; Cloud Hypervisor
remains pinned to v53.0 (`448af3d4…`) with the recorded advisory exposure and
[`2026-12-29-1246-v53-advisory-discharge-plan.md`](2026-12-29-1246-v53-advisory-discharge-plan.md)
in force; multi-host remains `[CODE-SUPPORTED, UNQUALIFIED]`; `#1050` remains
OPEN/NO-GO. See [`docs/release/status.yaml`](../release/status.yaml).

**Tracking issue:** [#1399](https://github.com/o3kio/chv/issues/1399)
**Related:**
[#1246](https://github.com/o3kio/chv/issues/1246),
[#1262](https://github.com/o3kio/chv/issues/1262),
[#1050](https://github.com/o3kio/chv/issues/1050),
[ADR-033](../specs/adr/033-live-migration-shared-storage.md),
[ADR-050](../specs/adr/050-retire-legacy-authority.md),
[ADR-056](../specs/adr/056-migration-memory-stream-tls.md),
[`live-migration-cluster-spec.md`](../specs/cluster/live-migration-cluster-spec.md),
[`core-managed-live-migration-design.md`](../specs/cluster/core-managed-live-migration-design.md),
[`legacy-authority-retirement.md`](../specs/ops/legacy-authority-retirement.md),
[`mode-feature-matrix.md`](../specs/ops/mode-feature-matrix.md),
[claim approval and qualification plan](2026-12-30-claim-approval-and-qualification-plan.md),
[gap-closure and implementation-progress plan](2026-12-30-gap-closure-and-implementation-progress-plan.md),
and [Wave 9 maintainer decisions](2026-12-29-wave9-maintainer-decisions.md).

## 1. Why this disposition is needed

Core-managed live migration is explicitly a
**`shared_storage_memory`-only** family, while pause-first
`local_precopy` (including its `unix:` legacy path) is a legacy-authority
path. Under the current authority model, a required "Core-managed pause-first
`local_precopy` `tcp:` full-stack" qualification leg in W1.3/Q1 is internally
unsatisfiable: the requested mode is refused by the Core lane and the legacy
lane is fenced off for multi-host/cluster configs. Requiring that leg would
force either a nonexistent Core feature or a boundary/default/fence weakening,
both of which this disposition rejects.

The constraint is recorded in the authoritative design/spec/code as follows:

- **Core-managed design scope and no-downgrade rule:**
  [`core-managed-live-migration-design.md`](../specs/cluster/core-managed-live-migration-design.md)
  §3.1 defines the layered Core/CP model for shared-storage live migration;
  §3.4 defines the Core `MigrateVm` mode as "`shared_storage_memory` only for
  this family"; §3.2 and §4 (including the "No legacy downgrade / mixed
  version" invariant) require fail-closed refusal and forbid silent
  `local_precopy`/legacy replay or pause-first downgrade; §8 P7-4 requires
  unknown-mode/authority-mismatch refusal with "no silent downgrade to
  pause-first/legacy"; and §9 repeats "no silent legacy/ pause-first
  downgrade".
- **Contract mode/pause-first semantics and separate TLS leg:**
  [`live-migration-cluster-spec.md`](../specs/cluster/live-migration-cluster-spec.md)
  §7.1 makes `shared_storage_memory` explicit while absent mode means legacy
  `local_precopy`; §7.2 lists `MIGRATION_PAUSE_FIRST_UNSUPPORTED`; §7.3
  rejects `pause_first` with `shared_storage_memory` and keeps the legacy #656
  gate (`pause_first=true` only) for `local_precopy`; §14 item 6 requires a
  separate nested-KVM evidence leg for `local_precopy` `tcp:` TLS, states
  shared-storage evidence does not substitute for it, and says that until
  recorded "`local_precopy` `tcp:` TLS remains explicitly
  unqualified/blocked with no encrypted-migration claim covering that path."
- **ADR-056 TLS scope and qualification expectation:** ADR-056 §1 applies
  native mTLS to every `tcp:` migration, shared-storage and pause-first
  `local_precopy` alike, while §11 requires a separately recorded TCP
  `local_precopy` nested-KVM qualification leg and states that if it is not
  recorded, that path "remains explicitly unqualified/blocked and no
  encrypted-migration claim may cover that path."
- **Core/CP/agent refusals as built:** in
  `crates/chv-agent-core/src/legacy_core_adapter.rs`,
  `adapt_core_migrate_vm` refuses absent/UNSPECIFIED mode
  ("shared_storage_memory is required; absent migration mode cannot use the
  legacy pause-first fallback"), refuses `LocalPrecopy`
  ("local_precopy is legacy-only and unsupported for Core-managed migration"),
  and refuses `pause_first=true` with
  `MIGRATION_PAUSE_FIRST_UNSUPPORTED`; the CP `migrate_vm` admission in
  `crates/chv-controlplane-service/src/lifecycle.rs` refuses shared +
  `pause_first=true` with 409 `MIGRATION_PAUSE_FIRST_UNSUPPORTED`, refuses a
  `unix:` receiver URL with shared mode (legacy `local_precopy` only), and
  refuses `!shared_storage` on the Core lane with
  `MIGRATION_PRECONDITION_FAILED` ("core-managed nodes support shared-storage
  memory migration only; durable local_precopy/pause-first fallback is
  refused"); lane/authority mismatch fails closed as
  `MIGRATION_AUTHORITY_MODE_MISMATCH` without silent legacy fallback.
- **Legacy fence and single-host-only scope:**
  [`legacy-authority-retirement.md`](../specs/ops/legacy-authority-retirement.md)
  §1 records `AgentConfig::validate_authority_mode_features()` (ADR-050),
  which refuses `authority_mode = "legacy"` when `cluster.enabled`,
  `migration.live.enabled`, `storage.nfs.enabled`, `network.vlan.enabled`,
  `ha.enabled`, `backup.enabled`, or `deployment.topology = multi-host` is
  enabled. [`mode-feature-matrix.md`](../specs/ops/mode-feature-matrix.md)
  states `legacy` is deprecated, frozen, single-host, compatibility-only, and
  not a supported target for new features, multi-host deployments, or
  rollback. The retirement row 5 records the Core-managed path as
  shared-storage memory only and legacy behavior unchanged; `#1050` remains
  OPEN/NO-GO.

## 2. Recorded disposition / limitation

1. **Core-managed `local_precopy` pause-first is out of current Core-managed
   qualification scope.** This includes any Core-managed pause-first
   `local_precopy` `tcp:` full-stack leg. It is removed from the required
   executable Q1/W1.3 acceptance target and is not a prerequisite for the
   shared-storage claim.
2. **The required executable qualification target for W1.3/Q1 is
   Core-managed shared-storage memory** at production-default TLS through the
   full stack `chvctl → BFF → CP → agent → stord/nwd`, including actual
   stord/CP lease handling, successful cutover, cancellation,
   failure/cleanup paths, and the existing D-CL7/TLS/isolation/mismatched-CA/
   rotation-ordering evidence requirements. This target remains gated on the
   W1.1/W1.2 baseline fixes, complete archive/host-guard provenance (or
   recorded approver dispositions), fresh advisory/CVE and security-regression
   checks, independent review, and G0–G3/D1 approval; it is **not** qualified
   by this document.
3. **`local_precopy` `tcp:` TLS remains explicitly separate,
   unqualified/blocked per ADR-056 §11** (and cluster spec §14 item 6). It is
   not satisfied by shared-storage evidence and is not a prerequisite for
   shared-storage qualification. No encrypted-migration claim covers that
   path.
4. **`unix:` legacy `local_precopy` behavior is unchanged.** No new claim,
   enablement, removal, or qualification is made for that path, and no
   config/default/fence behavior is changed.
5. **Any future Core-managed `local_precopy` support requires an explicit
   ADR/security decision and a complete implementation plan** before code:
   covering the Core/CP authority and lane model, pause-first stop-the-world
   and blackout semantics, stord disk transfer/lease/standby handling,
   source-intent/no-source-resume fencing, cancellation/cleanup/reaper and
   crash recovery, TLS/D-CL7 transport requirements, additive schema/proto if
   needed, capability/default-off configuration gates, tests, and a separate
   nested-KVM qualification plan. It must not weaken authority fences,
   default-off gates, config fences, isolation, or TLS/preflight defaults.
6. **No boundary, default, or gate changes:** all default-off gates remain
   off; no runtime/proto/migration/config-fence/default change is authorized;
   v53.0 and the advisory-discharge plan remain in force; no pin move,
   advisory closure, `#1262` row adoption, or capability enablement follows.

## 3. Reconciliation with #1399, W1.3, and Q1

- **Issue #1399:** this document is the recorded disposition for #1399 that
  narrows the qualification scope and records the limitation. Maintainer
  approval is requested/proceeding under the claim approval plan's policy;
  issue state and any closure are managed separately and are not claimed here.
- **W1.1/W1.2:** unchanged. Both baseline full-stack defects still require
  their fixes, regression coverage, and independent review.
- **W1.3:** the rerun target is now Core-managed shared-storage memory only
  (production-default TLS full stack with stord/CP lease handling and
  cutover/failure/cleanup evidence). The pause-first `local_precopy` `tcp:`
  bullet is removed as a required target and explicitly recorded as out of
  Core-managed scope / separately unqualified-blocked. The D-CL7, refusal,
  isolation, ordering, provenance, advisory/security, independent-review,
  and conditional pin-move gates are unchanged.
- **Q1 procedure, stop conditions, and non-claims:** the Q1 full-stack step
  requires the Core-managed shared-storage memory target only; `local_precopy`
  `tcp:` remains explicitly separate/unqualified/blocked and is not a
  prerequisite; stopping conditions now also stop on any attempt to qualify
  Core-managed `local_precopy` by weakening the shared-storage-only authority
  fence/lane, default-off gate, or config fence. `#1262` remains tied to a
  qualified re-pin decision and no independent code lane.
- **Issue status table:** the `#1246` row removes the Core-managed
  `local_precopy` requirement and records the separate unqualified/blocked
  status; its qualification/closure state remains unqualified/unapproved/open.

## 4. Explicit non-claims

- This is a documentation-only limitation/disposition record; it approves or
  qualifies **no** capability, moves no pin, closes no advisory, and changes
  no code, proto, migration, config fence, default-off gate, test, release
  status, support matrix, or issue state.
- No G3 maintainer approval is claimed beyond the recorded scope here;
  maintainer approval is requested under the qualification policy. No
  qualification result is claimed for `#1246`, `#1262`, `#1050`, `#871`,
  `#1253`, or any other issue.
- Core-managed shared-storage memory migration is **not** qualified by this
  record; the 2026-12-30 full-stack attempt failed on the two baseline
  defects, and all W1.3/Q1 gates remain open.
- `local_precopy` `tcp:` TLS is not qualified, not enabled, and not claimed;
  shared-storage evidence does not substitute for its separate ADR-056 §11
  leg. No plaintext fallback, `--seccomp` weakening, `unix:` behavior change,
  or migration-authority downgrade is proposed or approved.
- `#1246` and `#1262` remain open; `#1050` remains OPEN/NO-GO; legacy
  compatibility remains frozen/single-host and unchanged. No release claim or
  support-matrix change follows.

## 5. Required follow-up

1. Complete W1.1/W1.2 fixes and independent review, then execute the narrowed
   W1.3/Q1 Core-managed shared-storage full-stack and D-CL7/security evidence
   package on the fixed baseline with preserved failures, provenance, and
   fresh advisory/CVE checks.
2. If anyone later wants Core-managed `local_precopy`, start with a separate
   ADR/security decision and reviewed implementation/qualification plan per
   §2 item 5; do not implement it via fence/default weakening or an
   unsatisfiable qualification prerequisite.
3. Keep `local_precopy` `tcp:` TLS tracked separately as unqualified/blocked
   per ADR-056 §11 and cluster spec §14 item 6 until its own evidence and
   claim decision exist; do not treat it as a shared-storage blocker.
4. Keep v53.0 and the advisory-discharge plan in force if any W1.3/Q1 gate
   fails; revisit `#1262` only at the qualified re-pin decision; keep all
   default-off gates off and `#1050` OPEN/NO-GO.
