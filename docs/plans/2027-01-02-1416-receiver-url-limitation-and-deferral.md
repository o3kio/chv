# Issue #1416 — `receiver_url` CLI/BFF carrier limitation and deferral (approved 2027-01-02)

**Date:** 2027-01-02
**Status:** **approved and effective 2027-01-02** for
[#1416](https://github.com/o3kio/chv/issues/1416), documentation/governance
only. Approved by repository maintainer `senolcolak` on 2027-01-02:
[maintainer decision comment](https://github.com/o3kio/chv/issues/1416#issuecomment-8314043855).
This record accepts a documented limitation and defers the
`receiver_url` CLI/BFF carrier for the current program with an explicit revisit
trigger. It approves or qualifies **no** capability, enablement, pin move,
release status, or support matrix, and changes no code, contract, proto, CLI,
BFF, migration, configuration fence, default-off gate, or test. `#1416` closes
as **deferred/not planned for the current program** via the decision-closure
PR once merged. No live lab/KVM/host-mutating command was run to produce this
record.

**Baseline:** `origin/main@92c2da37` (merge of PR `#1439`; original decision
packet drafted against `origin/main@be2290b1`). Release truth is unchanged:
stable `v0.3.0`, candidate `v0.4.0-rc.23`, `qualified: false`; Stage C remains
open with day-1 evidence only and the 2027-01-02 host drift observation is
non-qualifying; Cloud Hypervisor remains pinned to v53.0 (`448af3d4…`) with the
[`#1246` v53.0 advisory-discharge plan](2026-12-29-1246-v53-advisory-discharge-plan.md)
in force; `#1246` Q1/W1.3 remains **NOT QUALIFIED / D1 STOP/PENDING**; `#1050`
remains OPEN/NO-GO. See [`docs/release/status.yaml`](../release/status.yaml).

**Tracking issue:** [#1416](https://github.com/o3kio/chv/issues/1416) (closes
as deferred/not planned for the current program via the decision-closure PR)
**Related:**
[#1399](https://github.com/o3kio/chv/issues/1399) (closed 2026-12-31 with the
Core `local_precopy` limitation/scope disposition; item 2 is this carrier gap),
[#1246](https://github.com/o3kio/chv/issues/1246),
[#1262](https://github.com/o3kio/chv/issues/1262),
[#1050](https://github.com/o3kio/chv/issues/1050),
[ADR-056](../specs/adr/056-migration-memory-stream-tls.md),
[`live-migration-cluster-spec.md`](../specs/cluster/live-migration-cluster-spec.md),
[`chv-live-migration-v1`](../specs/contracts/chv-live-migration-v1.md),
[`core-managed-live-migration-design.md`](../specs/cluster/core-managed-live-migration-design.md),
[claim approval and qualification plan](2026-12-30-claim-approval-and-qualification-plan.md),
[2027-01-02 open decision requests](2027-01-02-open-decision-requests.md),
[2026-12-31 `#1399` disposition](2026-12-31-1399-core-local-precopy-limitation-and-q1-scope.md),
[unapproved carrier draft plan](2027-01-02-1416-receiver-url-carrier-draft-plan.md),
[issue closure ledger](../governance/ISSUE_CLOSURE_LEDGER.md),
[`AGENTS.md`](../../AGENTS.md), and
[`CONTRIBUTING.md`](../../CONTRIBUTING.md).

## 1. Exact current limitation

No supported `receiver_url` carrier exists in `chvctl` or the
backend-for-frontend (BFF). `chvctl migrate start --receiver-url` is rejected
(and `chvctl vm migrate` has no such flag), and no BFF/API request field carries
an explicit migration receiver URL; the CP migration config already has a proto
`receiver_url` field, but the BFF adapter does not populate it. Therefore an
explicit-endpoint legacy `local_precopy` `unix:` (or caller-supplied `tcp:`)
migration cannot be driven end-to-end through the supported `chvctl`/BFF
surface.

- **Do not add a flag, field, fallback, or downgrade** to work around this
  limitation in the current program. A new destination input would expand the
  authority surface for a migration path outside the approved `#1399` scope.
- The approved 2026-12-31 [`#1399` limitation/scope disposition](2026-12-31-1399-core-local-precopy-limitation-and-q1-scope.md)
  remains in force: Core-managed pause-first `local_precopy` is out of current
  qualification scope, Core-managed migration remains
  `shared_storage_memory`-only, and `local_precopy` `tcp:` TLS remains
  separately unqualified/blocked with no encrypted-migration claim.
- Live legacy `unix:` CLI/BFF proof remains **unexecuted/unqualified/out of
  current scope** because the carrier is absent. Legacy `unix:` behavior itself
  is unchanged.
- The [2027-01-02 `receiver_url` carrier draft implementation plan](2027-01-02-1416-receiver-url-carrier-draft-plan.md)
  remains **unapproved decision input only** and authorizes no code.
- All existing fences, default-off gates, TLS/D-CL7 requirements, and
  capability advertisement states remain unchanged.

## 2. Approved disposition / limitation (effective 2027-01-02)

1. **Defer the `receiver_url` carrier for the current program and close
   `#1416` as deferred/not planned** with the revisit trigger in §3. This is a
   documented limitation, not a capability or qualification decision.
2. **No code, contract, proto, CLI, BFF, migration, config, gate, or test
   change** is authorized or made by this disposition. No migration slot is
   reserved, and no historical migration may be edited.
3. **Preserve authority and security boundaries unchanged:** Core-managed
   `shared_storage_memory`-only authority, mandatory ADR-056 native mTLS for
   every `tcp:` migration with no plaintext fallback, D-CL7 isolation,
   default-off gates, ticket/lease/Core fencing, and no silent
   legacy/pause-first downgrade.
4. **No `local_precopy` or `unix:` qualification, enablement, advertisement,
   support-matrix, pin, advisory, or release-status change follows.** The
   `#1399` limitation decision remains in force.
5. **Revisit only through the §3 trigger.** Any future carrier work starts with
   the Option A contract and security review, then a separately approved
   implementation plan, additive tests, and high-risk security/authority review
   before implementation.

## 3. Revisit trigger

Reconsider the carrier only when one of the following happens:

- a maintainer adopts a specific legacy `unix:` CLI/BFF acceptance case, **or**
- a maintainer formally reopens Core-managed `local_precopy` scope.

Start with the Option A contract/security review. Preserve
`shared_storage_memory`-only Core authority, mandatory ADR-056 TLS for every
`tcp:` migration, D-CL7 isolation, and default-off gates. Neither `unix:` nor
`local_precopy` is qualified by this record or by satisfying the trigger.
Revalidate current baseline, migration heads, and any prior draft plan before
starting new work; the draft plan is not pre-approved.

## 4. Decision record (2027-01-02)

```text
Claim / issue: #1416 — receiver_url CLI/BFF carrier limitation and deferral (documentation/governance only; no capability claim).
Requested tier and scope: No qualification tier claimed. Record the documented carrier limitation and close #1416 as deferred/not planned for the current program with the §3 revisit trigger.
Exclusions / accepted limitations: No supported receiver_url carrier exists in chvctl or the BFF; do not add a flag, field, fallback, or downgrade. Legacy unix: CLI/BFF live proof remains unexecuted/unqualified/out of current scope. #1399 limitation/scope disposition remains in force; local_precopy tcp: TLS remains separately unqualified/blocked; no local_precopy/unix qualification or enablement.
Candidate baseline / commit / tree: origin/main@92c2da37 (merge of PR #1439); original decision packet baseline be2290b1. No candidate tree is qualified.
Implementation PR(s): Decision-closure governance/docs PR only. No code, proto, CLI/BFF, migration, or contract PR.
Evidence doc(s) and archive hashes: Governance references only: this record, 2027-01-02 open decision requests, issue #1416 maintainer comment (https://github.com/o3kio/chv/issues/1416#issuecomment-8314043855), and docs/governance/ISSUE_CLOSURE_LEDGER.md. No live evidence archive or hashes.
Host/kernel, artifact hashes, commands, pass/fail totals: None; documentation-only decision. No live lab/KVM/host-mutating command was run to produce this decision.
High-risk disclosure and independent review: Documentation/governance limitation/deferral only; no code/contract/proto/CLI/BFF/migration/runtime/config/default/gate/pin/status change; no capability qualified. Review is tracked on the decision-closure PR.
Migration/schema/rollback notes: None; no migration, schema, upgrade, or rollback change. No migration slot reserved.
Capability token / advertisement decision (if any): None; all default-off gates stay off; no capability advertisement/enablement; migration defaults, pin, and release status are unchanged.
Maintainer approver(s) and date: senolcolak, 2027-01-02 — https://github.com/o3kio/chv/issues/1416#issuecomment-8314043855
Security/data-protection approver (if required): Not required for this documentation-only limitation/deferral (no runtime, boundary, or authority change); no separate security approver is claimed.
Release/status changes required: None; stable v0.3.0, candidate v0.4.0-rc.23 qualified: false, Stage C open with day-1 evidence only, Cloud Hypervisor pin v53.0 with the #1246 advisory-discharge plan in force, and #1050 OPEN/NO-GO are unchanged.
Issue closure decision and follow-up issues: Close #1416 as deferred/not planned for the current program with the §3 revisit trigger via the decision-closure PR; remove its ledger row and update the snapshot in that PR. No follow-up issue is opened; #1246/#1262 remain unchanged and governed by their existing records.
```

## 5. Explicit non-claims

- This is a documentation/governance-only limitation and deferral record. It
  approves or qualifies **no** capability, moves no pin, closes no advisory, and
  changes no code, contract, proto, CLI, BFF, migration, config fence,
  default-off gate, capability token, enablement, release status, or support
  matrix.
- **No `local_precopy` or `unix:` qualification or enablement** is claimed or
  authorized.
- The approved **`#1399` limitation stays in force**; this record changes none
  of its scope, scope-amendment, or non-claim rules.
- The **draft carrier plan remains unapproved decision input only** and
  authorizes no code.
- No live tests were run; no issue other than `#1416` is closed or changed by
  this disposition. `#1345` is handled by its own accepted Decision C record;
  `#1208` and `#1256` remain open; `#1246`/`#1262`/`#1348`/`#1350` remain
  unchanged and governed by their existing records.
