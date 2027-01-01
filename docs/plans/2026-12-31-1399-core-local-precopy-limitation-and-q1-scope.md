# Issue #1399 — Core-managed `local_precopy` limitation and Q1/W1.3 scope disposition (approved 2026-12-31)

**Date:** 2026-12-31
**Status:** **approved and effective 2026-12-31** for
[#1399](https://github.com/o3kio/chv/issues/1399), documentation-only.
Approved by repository maintainer `senolcolak` on 2026-12-31:
[maintainer decision comment](https://github.com/o3kio/chv/issues/1399#issuecomment-8266932078).
This disposition records an accepted limitation/scope narrowing under the
qualification policy in
[`2026-12-30-claim-approval-and-qualification-plan.md`](2026-12-30-claim-approval-and-qualification-plan.md)
§1.1–§1.2 and §5.3 (see the dated decision record in §2.1). It approves or
qualifies **no** capability, enablement, pin move, release status, or support
matrix; issue closure and the follow-up are recorded in §2 and §3. The
authoritative amendments (ADR-056 §11, cluster spec §14 item 6, contract
§3.5/§11 item 6) are made consistently in the same reviewed docs PR. It
changes no runtime code, proto/generated Rust, migration, configuration fence,
default-off gate, capability advertisement/enablement, release status, support
matrix, VMM pin, or advisory plan. No live lab/KVM/host-mutating command was
run to produce it.

**Status reconciliation (2027-01-01):** this approved 2026-12-31 decision is
unchanged and still effective. Current baseline is `origin/main@859136fc`
(merge of PR `#1429`), which includes PR `#1428`
[Q1/W1.3 live qualification evidence](../evidence/migration-tls-q1-qualification-1efaf7d0.md)
on tested baseline `1efaf7d0` and PR `#1427` clean-install CP-role firmware
fix. The `#1428` evidence records exercised narrowed Core-managed shared-storage
scope PASS, but W1.3/Q1 remains **NOT QUALIFIED / D1 STOP/PENDING** pending G1
approver dispositions, G2 review/security acceptance, G3 maintainer approval,
and D1; see the
[D1 decision request](2027-01-01-1246-d1-approval-decision-request.md). `#1396`
closed 2027-01-01 within its own scope (`#1426` fresh `1efaf7d0` evidence).
Statements below that describe `#1396` as open or the Q1 run as pending reflect
the 2026-12-31 drafting state and are superseded by this 2027-01-01 state and
the [issue closure ledger](../governance/ISSUE_CLOSURE_LEDGER.md).

**Baseline:** `origin/main@f4ada4ae` (branch
`docs/1399-decision-and-spec-amendment`; the original disposition was drafted
against `origin/main@edd5bb6a` on
`docs/1399-core-local-precopy-disposition`). Release truth is unchanged:
stable `v0.3.0`, candidate `v0.4.0-rc.23`, `qualified: false`; Cloud Hypervisor
remains pinned to v53.0 (`448af3d4…`) with the recorded advisory exposure and
[`2026-12-29-1246-v53-advisory-discharge-plan.md`](2026-12-29-1246-v53-advisory-discharge-plan.md)
in force; multi-host remains `[CODE-SUPPORTED, UNQUALIFIED]`; `#1050` remains
OPEN/NO-GO. See [`docs/release/status.yaml`](../release/status.yaml).

**Tracking issue:** [#1399](https://github.com/o3kio/chv/issues/1399) (closed
2026-12-31 with this approved limitation/scope disposition)
**Related:**
[#1246](https://github.com/o3kio/chv/issues/1246),
[#1262](https://github.com/o3kio/chv/issues/1262),
[#1416](https://github.com/o3kio/chv/issues/1416) (open follow-up for item 2,
the missing `receiver_url` CLI/BFF carrier),
[#1050](https://github.com/o3kio/chv/issues/1050),
[ADR-033](../specs/adr/033-live-migration-shared-storage.md),
[ADR-050](../specs/adr/050-retire-legacy-authority.md),
[ADR-056](../specs/adr/056-migration-memory-stream-tls.md),
[`live-migration-cluster-spec.md`](../specs/cluster/live-migration-cluster-spec.md),
[`chv-live-migration-v1`](../specs/contracts/chv-live-migration-v1.md),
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

Issue #1399 also records item 2: the supported `chvctl`/BFF surface has no
`receiver_url` carrier (`chvctl migrate start --receiver-url` is rejected), so
an explicit-endpoint `unix:` (or explicit `tcp:`) migration cannot be driven
end-to-end through `chvctl`/BFF. That is a separate open gap/limitation tracked
by open follow-up issue
[#1416](https://github.com/o3kio/chv/issues/1416); this disposition does not
satisfy it, and no code change is authorized.

The constraint is recorded in the authoritative design/spec/code as follows:

- **Core-managed design scope and no-downgrade rule:**
  [`core-managed-live-migration-design.md`](../specs/cluster/core-managed-live-migration-design.md)
  §3.1 defines the layered Core/CP model for shared-storage live migration;
  §3.4 defines the Core `MigrateVm` mode as "`shared_storage_memory` only for
  this family"; §4 (including the "No legacy downgrade / mixed version"
  invariant) requires fail-closed refusal and forbids silent
  `local_precopy`/legacy replay or pause-first downgrade (also contract §7
  rules 2/5); §8 P7-4 requires unknown-mode/authority-mismatch refusal with
  "no silent downgrade to pause-first/legacy"; and §9 repeats "no silent
  legacy/ pause-first downgrade".
- **Cluster spec mode/pause-first semantics and separate TLS leg:**
  [`live-migration-cluster-spec.md`](../specs/cluster/live-migration-cluster-spec.md)
  §7.1 makes `shared_storage_memory` explicit while absent mode means legacy
  `local_precopy`; §7.2 lists `MIGRATION_PAUSE_FIRST_UNSUPPORTED`; §7.3
  rejects `pause_first` with `shared_storage_memory` and keeps the legacy #656
  gate (`pause_first=true` only) for `local_precopy`. Before this approved
  amendment, §14 item 6 required a separate nested-KVM evidence leg for
  `local_precopy` `tcp:` TLS, stated shared-storage evidence does not
  substitute for it, said that until recorded "`local_precopy` `tcp:` TLS
  remains explicitly unqualified/blocked with no encrypted-migration claim
  covering that path," and stated "Keep #1246 open without this evidence."
  As amended in this PR by the approved 2026-12-31 limitation decision, §14
  item 6 keeps the unqualified/blocked/no-encrypted-claim fence and the
  non-substitution rule, records Core-managed pause-first `local_precopy` as
  out of current Core-managed qualification scope and the separate leg as not a
  prerequisite for shared-storage qualification/#1246 closure/pin, and keeps
  #1246 open until its other shared-storage/D-CL7/security/advisory/
  provenance/independent-review/approval gates pass.
- **Contract qualification wording:** [`chv-live-migration-v1`](../specs/contracts/chv-live-migration-v1.md)
  §3.5 and §11 item 6 originally required qualification evidence to cover
  `shared_storage_memory` and `local_precopy` `tcp:` paths separately, state
  shared-storage evidence does not qualify the `local_precopy` path, and keep
  `local_precopy` `tcp:` TLS explicitly unqualified/blocked until separate
  evidence is recorded. As amended in this PR by the approved limitation
  decision, they require qualification evidence for each claimed `tcp:` path
  (a `local_precopy` `tcp:` claim requires its own separate evidence), keep the
  unqualified/blocked/no-encrypted-claim fence and non-substitution rule, and
  record the accepted limitation/scope disposition, the non-prerequisite rule
  for `local_precopy` evidence, and the requirement for a separate ADR/security
  decision and separately recorded evidence before any future Core-managed
  `local_precopy` support or encrypted-migration claim.
- **ADR-056 TLS scope and qualification expectation:** ADR-056 §1 applies
  native mTLS to every `tcp:` migration, shared-storage and pause-first
  `local_precopy` alike, and this amendment leaves that mandatory TLS rule
  unchanged. Before this amendment, §11 required a separately recorded TCP
  `local_precopy` nested-KVM qualification leg and stated that if it is not
  recorded, that path "remains explicitly unqualified/blocked and no
  encrypted-migration claim may cover that path." As amended in this PR by the
  approved limitation decision, §11
  records Core-managed pause-first `local_precopy` as out of current
  Core-managed qualification scope and its separate `tcp:` leg as not a
  prerequisite for Core-managed `shared_storage_memory` qualification, #1246
  closure, or a conditional pin decision, while keeping the unqualified/
  blocked/no-encrypted-claim fence and requiring a separate ADR/security
  decision plus separately recorded nested-KVM evidence for any future
  Core-managed `local_precopy` support or encrypted-migration claim for that
  path.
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

## 2. Approved disposition / limitation (effective 2026-12-31)

1. **Approved and effective: Core-managed `local_precopy` pause-first is out
   of current Core-managed qualification scope.** This includes any
   Core-managed pause-first `local_precopy` `tcp:` full-stack leg. It is
   removed from the required executable Q1/W1.3 acceptance target and is not a
   prerequisite for Core-managed `shared_storage_memory` qualification, #1246
   closure, or a conditional pin decision. The approval/spec-amendment gate in
   item 8 is satisfied by the 2026-12-31 maintainer decision and the consistent
   authoritative amendments in this PR.
2. **Required executable qualification target for W1.3/Q1: Core-managed
   shared-storage memory** at production-default TLS through the full stack
   `chvctl → BFF → CP → agent → stord/nwd`, including actual stord/CP lease
   handling, successful cutover, cancellation, failure/cleanup paths, and the
   existing D-CL7/TLS/isolation/mismatched-CA/rotation-ordering evidence
   requirements. This target remains gated on a clean fixed baseline:
   `f4ada4ae` already includes the W1.1/W1.2 fixes (`#1380`) and the
   `#1395`–`#1398` product fixes (`#1404`/`#1405`/`#1406`, with `#1412`/`#1415`
   follow-ups); `#1395`/`#1397`/`#1398` were closed, while `#1396` was then open
   pending fresh fixed-baseline live rerun/qualification evidence (`#1411`/
   `#1414` were partial/failed, not qualification). **2027-01-01 state update:**
   that run was executed on tested baseline `1efaf7d0` and merged in `#1428`
   with exercised narrowed Core-managed shared-storage scope PASS; `#1396`
   closed 2027-01-01 via `#1426`, and `#1427` fixed clean-install CP-role
   firmware provisioning. The target remains gated on complete
   archive/host-guard provenance (or recorded approver dispositions), fresh
   advisory/CVE and security-regression checks, G1/G2/G3/D1 approval (plus
   advisory-discharge plan §5 exit criteria), and it is **not** qualified by
   this document or `#1428`.
3. **`local_precopy` `tcp:` TLS remains explicitly separate,
   unqualified/blocked per ADR-056 §11** (as amended, and cluster spec §14
   item 6 / contract §3.5/§11 item 6). It is not satisfied by shared-storage
   evidence. Per the approved limitation it is not a prerequisite for
   Core-managed shared-storage qualification, #1246 closure, or a conditional
   pin decision. No encrypted-migration claim covers that path. Absence of
   separate `local_precopy` evidence keeps that path explicitly
   unqualified/blocked.
4. **`unix:` legacy `local_precopy` behavior is unchanged.** No new claim,
   enablement, removal, or qualification is made for that path, and no
   config/default/fence behavior is changed. The `unix:` unchanged check in
   W1.3/Q1 is satisfied by existing automated/legacy regression evidence (for
   example the existing `unix:` local-precopy/TLS-skip and legacy regression
   tests), not by a Core-managed full-stack migration leg. End-to-end `unix:`
   legacy migration proof through `chvctl`/BFF remains blocked by the item 2
   `receiver_url` carrier gap (open follow-up
   [#1416](https://github.com/o3kio/chv/issues/1416)) and is out of current
   scope/follow-up.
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
7. **Issue #1399 item 2 — no supported `receiver_url` CLI/BFF carrier (open
   limitation/follow-up, tracked by #1416).** There is no supported
   `chvctl`/BFF CLI or request field carrying an explicit `receiver_url`;
   `chvctl migrate start --receiver-url` is rejected. The `unix:`/
   explicit-endpoint CLI/BFF gap therefore remains open as follow-up issue
   [#1416](https://github.com/o3kio/chv/issues/1416) and is not a satisfied
   acceptance item. No CLI/BFF/proto/code change is authorized or proposed by
   this document; any future carrier requires its own reviewed additive
   implementation/contract change and tests.
8. **Approval and authoritative-spec amendment (completed 2026-12-31).**
   Maintainer approval of this limitation/scope change was recorded on
   2026-12-31 under the claim approval plan
   ([decision comment](https://github.com/o3kio/chv/issues/1399#issuecomment-8266932078)),
   and this same reviewed docs PR consistently amends ADR-056 §11,
   [`live-migration-cluster-spec.md`](../specs/cluster/live-migration-cluster-spec.md)
   §14 item 6 (replacing "Keep #1246 open without this evidence" so #1246
   remains open until its other shared-storage/D-CL7/security/advisory/
   provenance/independent-review/approval gates pass), and
   [`chv-live-migration-v1`](../specs/contracts/chv-live-migration-v1.md)
   §3.5/§11 item 6. `local_precopy` `tcp:` TLS remains explicitly
   unqualified/blocked with no encrypted-migration claim covering it, shared
   storage evidence does not substitute, and any future Core-managed
   `local_precopy` support or encrypted-migration claim for that path requires
   a separate ADR/security decision and its own separately recorded nested-KVM
   qualification evidence. `#1399` is closed; `#1416` is the open follow-up
   for item 2.

### 2.1 Maintainer/G3 decision record (2026-12-31)

```text
Claim / issue: #1399 — Core-managed pause-first `local_precopy` limitation and Q1/W1.3 qualification-scope disposition (documentation-only governance decision; no capability claim).
Requested tier and scope: No qualification tier claimed. Accepted limitation/scope disposition: Core-managed pause-first `local_precopy` is out of current Core-managed qualification scope; the W1.3/Q1 executable target is Core-managed `shared_storage_memory` at production-default TLS (still gated and unqualified).
Exclusions / accepted limitations: `local_precopy` `tcp:` TLS remains explicitly separate, unqualified/blocked, and not a prerequisite for Core-managed `shared_storage_memory` qualification, #1246 closure, or a conditional pin decision; shared-storage evidence does not substitute and no encrypted-migration claim covers that path; `unix:` legacy behavior remains unchanged/unqualified; #1416 is the open follow-up for the missing `receiver_url` CLI/BFF carrier; future Core-managed `local_precopy` support requires a separate ADR/security decision and implementation/qualification plan.
Candidate baseline / commit / tree: `origin/main@f4ada4ae` (branch `docs/1399-decision-and-spec-amendment`; original disposition drafted against `origin/main@edd5bb6a`). No candidate tree is qualified.
Implementation PR(s): This reviewed docs PR on branch `docs/1399-decision-and-spec-amendment` (authoritative ADR-056 §11, cluster spec §14 item 6, and contract §3.5/§11 item 6 amendments plus plan reconciliation). Prior PR #1401 (limitation/Q1-narrowing proposal docs) merged 2026-12-31; it is not qualification. No runtime/code/proto/migration PR.
Evidence doc(s) and archive hashes: Governance references only: this disposition, ADR-056, `live-migration-cluster-spec.md`, `chv-live-migration-v1`, and the claim approval/qualification plan. Existing 2026-12-31 W1.3 evidence remains unqualified/FAIL as recorded; no new qualification archive or hashes.
Host/kernel, artifact hashes, commands, pass/fail totals: None; documentation-only decision. No live lab/KVM/host-mutating command was run to produce this decision.
High-risk disclosure and independent review: Documentation/scope-governance change only; no code/proto/migration/runtime/config/default/TLS/seccomp/pin/status change; no capability qualified. Maintainer record requires independent high-risk review on the docs PR before merge; that review is tracked on the PR and is not claimed as completed here.
Migration/schema/rollback notes: None; no migration, schema, upgrade, or rollback change.
Capability token / advertisement decision (if any): None; all default-off gates stay off; no capability advertisement/enablement; `live-migration.memory-stream-tls` and pin/status are unchanged.
Maintainer approver(s) and date: `senolcolak`, 2026-12-31 — https://github.com/o3kio/chv/issues/1399#issuecomment-8266932078
Security/data-protection approver (if required): Not required for this documentation-only limitation/scope disposition (no runtime or boundary change); maintainer security/high-risk note requires independent docs-PR review before merge. No separate security approver is claimed.
Release/status changes required: None; stable `v0.3.0`, candidate `v0.4.0-rc.23`, `qualified: false` unchanged; Cloud Hypervisor pin remains v53.0 with the advisory-discharge plan in force; `#1050` remains OPEN/NO-GO.
Issue closure decision and follow-up issues: #1399 is closed on the accepted limitation/scope disposition; #1416 is open to track item 2 (supported `receiver_url` CLI/BFF carrier). #1246 remains open/unqualified; #1262 has no adopted row.
```

## 3. Reconciliation with #1399, W1.3, and Q1

- **Issue #1399:** this document is the approved and effective disposition for
  #1399 that narrows the qualification scope and records the accepted
  limitation. Maintainer approval was granted by `senolcolak` on 2026-12-31
  ([comment](https://github.com/o3kio/chv/issues/1399#issuecomment-8266932078));
  #1399 is closed. The authoritative spec/ADR/contract amendments are recorded
  in this PR.
- **Issue #1399 item 2:** no supported `receiver_url` CLI/BFF carrier;
  `chvctl migrate start --receiver-url` is rejected. The `unix:`/
  explicit-endpoint CLI/BFF gap remains open as follow-up issue
  [#1416](https://github.com/o3kio/chv/issues/1416) (see §2 item 7); no code
  change is authorized.
- **W1.1/W1.2 and post-W1.3 fixes:** resolved on baseline `f4ada4ae` by merged
  PR `#1380` (W1.1/W1.2 fixes, regression coverage, and independent review) and
  merged fixes `#1404`/`#1405`/`#1406` for `#1395`–`#1398` with `#1412`/`#1415`
  follow-ups. `#1395`/`#1397`/`#1398` are closed; `#1396` closed 2027-01-01 on
  fresh `1efaf7d0` evidence (`#1426`), and `#1427` fixed clean-install CP-role
  firmware provisioning. Stable-state update: the `#1428` Q1/W1.3 evidence on
  `1efaf7d0` records exercised narrowed Core-managed shared-storage scope PASS;
  W1.3/Q1 remains **NOT QUALIFIED** until G1/G2/G3/D1 and advisory-discharge
  exit criteria pass.
- **W1.3:** under the approved disposition, the rerun target is Core-managed
  shared-storage memory only (production-default TLS full stack with stord/CP
  lease handling and cutover/failure/cleanup evidence). The pause-first
  `local_precopy` `tcp:` bullet is removed as a required target and recorded
  as out of Core-managed scope / separately unqualified-blocked. The `unix:`
  unchanged check is satisfied by existing automated/legacy regression
  evidence, not a Core-managed full-stack migration leg; end-to-end `unix:`
  legacy CLI/BFF proof remains blocked by item 2 (`#1416`). The D-CL7, refusal,
  isolation, ordering, provenance, advisory/security, independent-review, and
  conditional pin-move gates are unchanged.
- **Q1 procedure, stop conditions, and non-claims:** under the approved
  disposition, the Q1 full-stack step requires the Core-managed shared-storage
  memory target only; `local_precopy` `tcp:` remains explicitly
  separate/unqualified/blocked and is not a prerequisite, and shared-storage
  evidence does not substitute for it. Stopping conditions include any attempt
  to qualify Core-managed `local_precopy` by weakening the shared-storage-only
  authority fence/lane, default-off gate, or config fence, and any attempt to
  read the limitation as an encrypted-migration claim. `#1246` closure remains
  gated on its other shared-storage/D-CL7/security/advisory/provenance/
  independent-review/approval gates; it is not qualified or closed here.
  `#1262` remains tied to a qualified re-pin decision and no independent code
  lane.
- **Issue status table:** with the approved disposition and authoritative
  amendments recorded in this PR, the `#1246` row removes the Core-managed
  `local_precopy` prerequisite and records the separate unqualified/blocked
  status; its qualification/closure state remains unqualified/unapproved/open.

## 4. Explicit non-claims

- This is a documentation-only approved limitation/scope decision record; it
  approves or qualifies **no** capability, moves no pin, closes no advisory,
  and changes no code, proto, migration, config fence, default-off gate, test,
  release status, support matrix, capability token, or capability enablement.
  The authoritative wording changes are limited to the reviewable spec/ADR/
  contract amendments in this PR.
- The 2026-12-31 G3 maintainer decision by `senolcolak` approves only this
  limitation/scope disposition. No qualification result is claimed for `#1246`,
  `#1262`, `#1050`, `#871`, `#1253`, or any other issue. The amended
  authoritative wording is effective with this docs PR and removes separate
  `local_precopy` `tcp:` evidence as a prerequisite for shared-storage
  qualification/#1246 closure/pin, but `#1246` remains open/unqualified until
  its other gates pass.
- Core-managed shared-storage memory migration is **not** qualified by this
  record; the 2026-12-30 and 2026-12-31 full-stack attempts recorded failures/
  gaps, and all W1.3/Q1 gates remain open.
- `local_precopy` `tcp:` TLS is not qualified, not enabled, and not claimed;
  shared-storage evidence does not substitute for its separate ADR-056 §11
  leg. No plaintext fallback, `--seccomp` weakening, `unix:` behavior change,
  or migration-authority downgrade is proposed or approved.
- `#1246` and `#1262` remain open; `#1399` is closed with this approved
  limitation; `#1416` remains open for the `receiver_url` CLI/BFF carrier;
  `#1050` remains OPEN/NO-GO; legacy compatibility remains frozen/single-host
  and unchanged. No release claim or support-matrix change follows.

## 5. Required follow-up

1. **Completed 2026-12-31:** maintainer approval of this limitation disposition
   was recorded by `senolcolak`
   ([comment](https://github.com/o3kio/chv/issues/1399#issuecomment-8266932078)),
   and ADR-056 §11 / cluster spec §14 item 6 / contract §3.5/§11 item 6 were
   amended consistently in this reviewed docs PR. The prior separate
   `local_precopy` `tcp:` evidence prerequisite for shared-storage-only
   qualification/#1246 closure/pin is replaced by the approved limitation; that
   path remains unqualified/blocked with no encrypted-migration claim.
2. On fixed baseline `f4ada4ae`—which includes merged W1.1/W1.2 fixes
   (`#1380`) and merged `#1395`–`#1398` product fixes (`#1404`/`#1405`/`#1406`,
   with `#1412`/`#1415` follow-ups)—execute the narrowed W1.3/Q1 Core-managed
   shared-storage full-stack and D-CL7/security evidence package with preserved
   failures, provenance, and fresh advisory/CVE checks, and close `#1396` only
   if its own fresh fixed-baseline live rerun evidence passes. **2027-01-01
   update:** the `#1428` evidence merged the exercised narrowed scope on
   `1efaf7d0` (PASS for exercised scope, NOT QUALIFIED pending G1/G2/G3/D1);
   `#1396` closed 2027-01-01 via `#1426`; `#1427` fixed the clean-install
   CP-role firmware defect. Remaining steps are the
   [D1 decision request](2027-01-01-1246-d1-approval-decision-request.md) gates
   and any bounded rerun review requires.
3. Track issue #1399 item 2 (no supported `receiver_url` CLI/BFF carrier;
   `chvctl migrate start --receiver-url` rejected) in open follow-up issue
   [#1416](https://github.com/o3kio/chv/issues/1416), including the `unix:`/
   explicit-endpoint CLI/BFF gap; no code change is authorized here.
4. If anyone later wants Core-managed `local_precopy`, start with a separate
   ADR/security decision and reviewed implementation/qualification plan per
   §2 item 5; do not implement it via fence/default weakening or an
   unsatisfiable qualification prerequisite.
5. Keep `local_precopy` `tcp:` TLS tracked separately as unqualified/blocked
   per ADR-056 §11 and cluster spec §14 item 6 until its own evidence and
   claim decision exist; under this approved limitation and the authoritative
   amendments recorded in this PR, do not treat it as a shared-storage blocker,
   but also do not claim it or treat shared-storage evidence as substituting
   for it.
6. Keep v53.0 and the advisory-discharge plan in force if any W1.3/Q1 gate
   fails; revisit `#1262` only at the qualified re-pin decision; keep all
   default-off gates off and `#1050` OPEN/NO-GO.
