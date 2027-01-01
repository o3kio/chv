# Deferred issue closure dispositions (approved 2027-01-01)

**Date:** 2027-01-01
**Status:** **approved and effective 2027-01-01** for
[#186](https://github.com/o3kio/chv/issues/186),
[#872](https://github.com/o3kio/chv/issues/872),
[#873](https://github.com/o3kio/chv/issues/873),
[#1024](https://github.com/o3kio/chv/issues/1024),
[#1028](https://github.com/o3kio/chv/issues/1028),
[#1051](https://github.com/o3kio/chv/issues/1051),
[#1112](https://github.com/o3kio/chv/issues/1112),
[#1255](https://github.com/o3kio/chv/issues/1255),
[#1257](https://github.com/o3kio/chv/issues/1257), and
[#1261](https://github.com/o3kio/chv/issues/1261), documentation/governance
only. Approved by repository maintainer `senolcolak` on 2027-01-01.

**Baseline:** `origin/main@74668573` (merge of PR `#1428`, branch
`docs/deferred-issue-closure-dispositions`).

**Scope:** documentation and governance only. This record closes the ten
listed backlog issues as **not planned for the current program** with explicit
revisit triggers. It makes **no** capability qualification, approval,
enablement, pin move, release status, support matrix, migration, proto,
runtime code, or gate change. Closing these issues as not planned for the
current program with explicit revisit triggers does **not** claim that the
underlying capabilities are qualified or supported; every existing fence,
default-off gate, limitation, qualification state, and release truth remains
in force.

**Authoritative policy and ledger:**
[`docs/governance/ISSUE_CLOSURE_LEDGER.md`](../governance/ISSUE_CLOSURE_LEDGER.md)
(open issue ledger and closure procedure),
[claim approval and qualification plan](2026-12-30-claim-approval-and-qualification-plan.md)
(claim vocabulary, G0–G4 gates, and closure checklist),
[Wave 12 qualification plan](2026-12-31-wave12-nonqualified-qa-qualification-plan.md)
(lane procedures and non-claims),
[`#1399` limitation disposition](2026-12-31-1399-core-local-precopy-limitation-and-q1-scope.md),
[`AGENTS.md`](../../AGENTS.md) (qualification fix batching and issue-closure
discipline), and [`CONTRIBUTING.md`](../../CONTRIBUTING.md) (pull request and
high-risk rules).

## 1. Dispositions

Each issue below is closed as **not planned for the current program** and
deferred with the stated revisit trigger. The closure decision is also
recorded in each issue, and the closing pull request uses `Closes #<issue>`
for all ten issues.

| Issue | Disposition | Current truth / reason | Revisit trigger | Closure evidence / decision |
|---|---|---|---|---|
| [#186](https://github.com/o3kio/chv/issues/186) | Close as not planned; deferred for current program with revisit trigger | VMware migration assessment and offline import are a backlog design proposal only. No VMware import code and no real vSphere fixture source exist. Not a v0.4.0 or cluster-1.0 dependency. | Deferred until after the `v0.4.0`/next-gen baseline + a separate maintainer naming decision + real vSphere fixtures + a named operator need + a reviewed offline inventory/export-manifest design (no live vCenter inventory). | Closed as not planned for the current program by maintainer `senolcolak` on 2027-01-01 (this record and closing PR). |
| [#872](https://github.com/o3kio/chv/issues/872) | Close as not planned; deferred for current program with revisit trigger | E10 rolling upgrade and host evacuation are unimplemented and unqualified. They wait for qualified E09 live migration. | Qualified E09 live migration and maintainer priority/approval. | Closed as not planned for the current program by maintainer `senolcolak` on 2027-01-01 (this record and closing PR). |
| [#873](https://github.com/o3kio/chv/issues/873) | Close as not planned; deferred for current program with revisit trigger | E11 backup and restore v1 remains fenced with `501 NOT_IMPLEMENTED`. No E11 migration slot is reserved. It waits for E04, E07, and E09. | E04/E07/E09 prerequisites + a reviewed bounded plan. | Closed as not planned for the current program by maintainer `senolcolak` on 2027-01-01 (this record and closing PR). |
| [#1024](https://github.com/o3kio/chv/issues/1024) | Close as not planned; deferred for current program with revisit trigger | YAML parser migration to `serde-saphyr` 3.x is deferred post-stable. The Dependabot ignore remains. No code or lockfile change landed. | Stable `v0.4.0` tagged post-stable window + a dedicated PR with strict numeric rejection, YAML contract tests, and Dependabot ignore removal. | Closed as not planned for the current program by maintainer `senolcolak` on 2027-01-01 (this record and closing PR). |
| [#1028](https://github.com/o3kio/chv/issues/1028) | Close as not planned; deferred for current program with revisit trigger | Dedicated `chv-stord` user is deferred post-stable. Option B remains in force through `v0.4.0`. No permission, unit, or ownership changes exist. | Stable `v0.4.0` tagged post-stable window + a named hardware validator + an Option A permission/upgrade/rollback/package-smoke plan. Option B stays in force through `v0.4.0`. | Closed as not planned for the current program by maintainer `senolcolak` on 2027-01-01 (this record and closing PR). |
| [#1051](https://github.com/o3kio/chv/issues/1051) | Close as not planned; deferred for current program with revisit trigger | Oversized-module refactor backlog. Not started. Opportunistic bounded extractions only on files not owned by active qualification/high-risk lanes; no behavior or qualification claim. | Opportunistic non-conflicting refactor capacity on files not owned by active qualification/high-risk lanes (inline-test extraction and `cellhv-core-store`/`cmd/chv-agent` wiring first); no behavior or qualification claim. | Closed as not planned for the current program by maintainer `senolcolak` on 2027-01-01 (this record and closing PR). |
| [#1112](https://github.com/o3kio/chv/issues/1112) | Close as not planned; deferred for current program with revisit trigger | E14 active-passive control-plane replication is design-only and held behind E09 M4 and E11 key-separation gates. No implementation, transport, S3, promotion, or HA/DR claim exists. | E09 M4 + E11 key-separation gates met or an explicit maintainer waiver + a reviewed ADR/plan. | Closed as not planned for the current program by maintainer `senolcolak` on 2027-01-01 (this record and closing PR). |
| [#1255](https://github.com/o3kio/chv/issues/1255) | Close as not planned; deferred for current program with revisit trigger | VFIO PCI passthrough is design-first and unstarted. No implementation claim exists. | Named operator need + an IOMMU/device lab + a reviewed ADR covering ownership/allowlist, IOMMU groups, migration/snapshot refusal, and pinning coverage + high-risk security review. | Closed as not planned for the current program by maintainer `senolcolak` on 2027-01-01 (this record and closing PR). |
| [#1257](https://github.com/o3kio/chv/issues/1257) | Close as not planned; deferred for current program with revisit trigger | virtio-fs host directory shares are design-first and unstarted. No named operator need exists. | Named operator need + a reviewed ADR for supervised `virtiofsd` lifecycle/sandboxing/allowlist/upgrade/snapshot/migration compatibility. | Closed as not planned for the current program by maintainer `senolcolak` on 2027-01-01 (this record and closing PR). |
| [#1261](https://github.com/o3kio/chv/issues/1261) | Close as not planned; deferred for current program with revisit trigger | AMD SEV-SNP confidential VMs with IGVM are design-first and unstarted. No hardware lab, attestation product decision, or ADR exists. | AMD SNP hardware/firmware lab + attestation product decision + a reviewed ADR/qualification lane. | Closed as not planned for the current program by maintainer `senolcolak` on 2027-01-01 (this record and closing PR). |

## 2. Decision record (2027-01-01)

```text
Claim / issue: #186, #872, #873, #1024, #1028, #1051, #1112, #1255, #1257, #1261 — deferred backlog closure dispositions (documentation/governance only; no capability claim).
Requested tier and scope: No qualification tier claimed. Close these ten issues as not planned for the current program with explicit revisit triggers.
Exclusions / accepted limitations: No capability qualification, approval, enablement, pin move, release status, support matrix, migration, proto, runtime code, or gate change. Closing these issues as not planned for the current program with explicit revisit triggers does not claim the underlying capabilities are qualified or supported. Existing fences (including E11 `501 NOT_IMPLEMENTED`, Option B `chv-stord` ownership, and all default-off gates) remain in force.
Candidate baseline / commit / tree: `origin/main@74668573` (merge of PR #1428; branch `docs/deferred-issue-closure-dispositions`). No candidate tree is qualified.
Implementation PR(s): This reviewed governance/docs PR on branch `docs/deferred-issue-closure-dispositions`. No runtime/code/proto/migration PR.
Evidence doc(s) and archive hashes: Governance references only: this disposition record and `docs/governance/ISSUE_CLOSURE_LEDGER.md`.
Host/kernel, artifact hashes, commands, pass/fail totals: None; documentation-only decision. No live lab/KVM/host-mutating command was run to produce this decision.
High-risk disclosure and independent review: Documentation/governance change only; no code/proto/migration/runtime/config/default/pin/status change; no capability qualified. Review is tracked on the PR.
Migration/schema/rollback notes: None; no migration, schema, upgrade, or rollback change.
Capability token / advertisement decision (if any): None; all default-off gates stay off; no capability advertisement/enablement; pin and release status are unchanged.
Maintainer approver(s) and date: `senolcolak`, 2027-01-01.
Security/data-protection approver (if required): Not required for this documentation-only disposition (no runtime or boundary change).
Release/status changes required: None; existing release truth is unchanged.
Issue closure decision and follow-up issues: Close #186, #872, #873, #1024, #1028, #1051, #1112, #1255, #1257, and #1261 as not planned for the current program with the revisit triggers in §1. Each decision is recorded in its issue and the closing PR uses `Closes #<issue>` for all ten.
```

## 3. Explicit non-claims

- This is a documentation/governance-only closure disposition. It approves or
  qualifies **no** capability, moves no pin, changes no release status,
  support matrix, migration, schema, proto, runtime code, config fence,
  default-off gate, capability token, or enablement.
- Closing these issues as not planned for the current program with explicit
  revisit triggers does **not** claim the underlying capabilities are
  qualified or supported. Revisit triggers must be satisfied before any
  future adoption, implementation, or qualification lane starts.
- All other open issues, their ledger rows, and their existing dispositions
  remain unchanged.
