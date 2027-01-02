# Issue #1246 / #1262 — D1 severity and pin decision record (TEMPLATE, PENDING)

**Date:** 2027-01-02
**Status:** **PENDING — template only; not approved, not signed, no live run,
no release/status change, and no outcome selected.** This document is a
fillable decision-record template for the
[`#1246`](https://github.com/o3kio/chv/issues/1246) /
[`#1262`](https://github.com/o3kio/chv/issues/1262) Q1/W1.3 G2/G3/D1 decision.
Every fillable field is `[PENDING]`; no disposition, approver, or outcome is
recorded by this template.

**Baseline:** `origin/main@92c2da37` (merge of PR `#1439`; template prepared
2027-01-02). **Related inputs:**
[2027-01-01 D1 approval decision request](2027-01-01-1246-d1-approval-decision-request.md),
[2027-01-02 Q1 G2 independent high-risk review packet](2027-01-02-1246-q1-g2-review-packet.md),
[Q1/W1.3 evidence](../evidence/migration-tls-q1-qualification-1efaf7d0.md),
[`#1246` v53.0 advisory-discharge plan](2026-12-29-1246-v53-advisory-discharge-plan.md),
[approved `#1399` limitation/scope disposition](2026-12-31-1399-core-local-precopy-limitation-and-q1-scope.md),
[claim approval and qualification plan](2026-12-30-claim-approval-and-qualification-plan.md),
[Stage C window path decision record template](2027-01-02-stage-c-window-path-decision-record-template.md),
[issue closure ledger](../governance/ISSUE_CLOSURE_LEDGER.md),
[`docs/release/status.yaml`](../release/status.yaml),
[`CONTRIBUTING.md`](../../CONTRIBUTING.md), and
[`AGENTS.md`](../../AGENTS.md).

## 1. Current truth (recorded, not decided by this template)

- **W1.3/Q1 is NOT QUALIFIED.** The `#1428` evidence records PASS for the
  exercised narrowed Core-managed shared-storage scope, but G1 approver
  dispositions, G2 review/security acceptance, G3 maintainer approval, and D1
  remain open.
- **D1 is PENDING** and the stop rule holds. G2 remains PENDING (candidate
  provenance review only, `NO FINDINGS`); G3 is not requested/granted.
- **Cloud Hypervisor is pinned to v53.0**
  (`448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc`) with
  visible advisories and the
  [`#1246` v53.0 advisory-discharge plan](2026-12-29-1246-v53-advisory-discharge-plan.md)
  in force.
- The **custom patched v54.2 candidate** is documented in the existing
  [G2 review packet](2027-01-02-1246-q1-g2-review-packet.md) §1:
  `987a2323621bdde5c13db1e53a5f69796d862eb0d44530713aca890e91af7f02`
  (`ch-remote`
  `474a08058bd1e2d41d5b15b6e96f4cda532c7dd0513e8246cb1a566007af8f64`), not an
  upstream release artifact and not adopted or qualified.
- No pin move, advisory closure, `#1262` row adoption, capability enablement,
  or `#1246` closure has occurred.

## 2. Required named approvers

This decision requires **both** a named independent G2 reviewer and a named
security/data-protection approver, plus the named maintainer/G3 approver(s)
under the claim approval plan.

```text
Named independent G2 reviewer name / role:           [PENDING]
Independent from evidence authorship?:               [PENDING — must be separate]
G2 reviewer review date / scope (commit/archive):    [PENDING]
Named security/data-protection approver name / role: [PENDING]
Security/data-protection approval date / scope:      [PENDING]
Named maintainer/G3 approver(s) / date:              [PENDING]
```

## 3. Security/data-protection owner statement — v53.0 advisories for v0.4.0

Fillable statement by the named security/data-protection approver on whether
the v53.0 advisory exposure is acceptable residual risk for `v0.4.0`:

```text
Advisory snapshot / reference date / source:          [PENDING]
v53.0 advisories reviewed (list IDs/severity):        [PENDING]
Are v53.0 advisories acceptable residual for v0.4.0?: [PENDING]
Rationale / risk acceptance conditions:               [PENDING]
Compensating controls / exposure limits:              [PENDING]
Discharge-plan requirements accepted or changed:      [PENDING]
Statement owner name / role / date:                   [PENDING]
Statement signature:                                  [PENDING]
```

## 4. G2 findings severity classification and disposition fields

Record each G2 finding with severity and disposition. Repeat the row per
finding; all fields are `[PENDING]` until human review is recorded.

| Finding ID | Surface / evidence reference | Severity classification (critical/high/medium/low/info) | Finding / question | Required disposition / follow-up | Accepted residual? (yes/no + rationale) | Reviewer |
|---|---|---|---|---|---|---|
| `[PENDING]` | `[PENDING]` | `[PENDING]` | `[PENDING]` | `[PENDING]` | `[PENDING]` | `[PENDING]` |

Additional G2 disposition fields:

```text
Findings count by severity:                           [PENDING]
Open/required-fix findings and owners:                [PENDING]
Accepted residuals and rationale:                     [PENDING]
G2 overall outcome (NO FINDINGS / findings disposition): [PENDING]
No-boundary-weakening verification:                   [PENDING]
Archive integrity re-verified read-only:              [PENDING]
```

## 5. D-1..D-7 disposition fields

These map to the seven decisions in the
[D1 approval decision request](2027-01-01-1246-d1-approval-decision-request.md)
§2. Each disposition is independent and remains `[PENDING]`.

| ID | Decision requested | Disposition | Rationale / conditions / evidence reference |
|---|---|---|---|
| **D-1** | Accept or reject the custom patched v54.2 candidate (or choose an alternative upstream release tuple) and disposition the ADR-056 §12/r4 wording residual. | `[PENDING]` | `[PENDING]` |
| **D-2** | Disposition every unexecuted live item in the narrowed scope (S10 mixed-version peers/upgrade drain, in-flight rotation, live `unix:` CLI/BFF with `#1416` closed deferred on 2027-01-02 and no supported carrier, live `#1396` negative tombstone refusal, S21 source Start/Reboot/Resume refusal and legacy non-VLAN acceptance). | `[PENDING]` | `[PENDING]` |
| **D-3** | Disposition archive/provenance residuals and Q1 disclosure items (S17 r4 12-row residual matrix with no evidence transfer, Q1 witness/stale `source_migration_volume_reminders` semantics, Lane 0 non-claims, and Q1 disclosures including secret quarantine/redaction, preserved failures, incident, operator deletion, PCAP gaps, wrong-CA capture gap, empty S15 captures, analyzer adaptations). | `[PENDING]` | `[PENDING]` |
| **D-4** | Accept the post-baseline `#1427` firmware-provisioning fix without a new Q1 run, or require a bounded rerun on a baseline containing it. | `[PENDING]` | `[PENDING]` |
| **D-5** | Record the G2 technical/security outcomes (independent high-risk review and security/data-protection approver acceptance). | `[PENDING]` | `[PENDING]` |
| **D-6** | Record the advisory-discharge plan §5 exit-criteria disposition for the candidate (provenance/reproducibility/digests/review; whether r4 six-leg requalification satisfies criterion 2 or a fresh campaign is required; fresh advisory/CVE re-check and security regression; production-default TLS qualification; atomic pin-move/resolution-line requirements). | `[PENDING]` | `[PENDING]` |
| **D-7** | Record the G3 maintainer and D1 decision (approve W1.3/Q1 qualification plus conditional atomic pin/advisory decision and `#1262` revisit, or stop and keep v53.0 plus the advisory-discharge plan). | `[PENDING]` | `[PENDING]` |

## 6. Conditional outcome selection

These outcomes map to the two D-7 branches in the
[D1 approval decision request](2027-01-01-1246-d1-approval-decision-request.md)
§2. Neither outcome approves or qualifies anything by itself, and no outcome
permits W1.3/Q1 approval while Cloud Hypervisor stays pinned to v53.0.

Select **one** conditional outcome after the named G2 reviewer and
security/data-protection approver record their statements, and all D-1..D-7
dispositions are filled in. Do not select or act on either outcome before then.

- **(K) Stop / keep v53.0 (D-7 stop branch).** Keep Cloud Hypervisor pinned to
  v53.0 with the advisory-discharge plan in force; accept the recorded v53.0
  advisory residual for `v0.4.0` under the named security/data-protection
  statement and record the explicit accepted limitation. **W1.3/Q1 remains NOT
  QUALIFIED**; no pin move, advisory closure, qualification claim, capability
  enablement, or `#1246` closure occurs, and `#1246`/`#1262` remain open with
  follow-ups recorded.
- **(S) Require/approve a patched v54.2 successor-RC campaign (D-7 approval
  path only after all gates).** Any W1.3/Q1 approval outcome requires the
  patched v54.2 candidate (as documented or a named alternative) and an
  **atomic pin move**, after a **fresh six-leg campaign on the current
  baseline**, **TLS requalification**, and a **new Stage C window** under the
  release process. No evidence transfer from prior campaigns; no partial pin
  move; no Stage C reuse; no qualification claim before all claim gates and the
  pin move are recorded.

```text
Selected conditional outcome (K | S):                 [PENDING]
Outcome rationale:                                    [PENDING]
Named independent G2 reviewer sign-off:               [PENDING]
Named security/data-protection approver sign-off:     [PENDING]
Named maintainer/G3 approver sign-off and date:       [PENDING]
Required claim/qualification gate changes:            [PENDING]
Required pin/advisory/release actions and owners:     [PENDING]
Required Stage C path and window decision link:       [PENDING]
Follow-up issues / owners / revisit trigger:          [PENDING]
Residual limitations and non-claims:                  [PENDING]
```

For outcome **(S)**, also fill:

```text
Fresh six-leg campaign baseline and evidence root:    [PENDING]
TLS requalification scope and owner:                  [PENDING]
Atomic pin-move PR / change scope:                    [PENDING]
New Stage C window path decision record:              [PENDING]
```

## 7. Final decision record block

```text
Record ID:                                            [PENDING]
Decision date:                                        [PENDING]
Baseline / candidate commit / tree:                   [PENDING]
Named independent G2 reviewer / date:                 [PENDING]
Named security/data-protection approver / date:       [PENDING]
Named maintainer/G3 approver(s) / date:               [PENDING]
Advisory-discharge plan §5 exit-criteria outcome:     [PENDING]
Selected conditional outcome (K | S):                 [PENDING]
Migration/schema/rollback notes:                      [PENDING]
Capability token / advertisement decision:            [PENDING]
Release/status changes required:                      [PENDING]
Issue closure decision and follow-up issues:          [PENDING]
```

## 8. Explicit non-claims

- This is a **PENDING template only**. No conditional outcome (K or S), D1
  disposition, G2 finding disposition, advisory acceptance, pin move, or
  qualification claim is selected, approved, or recorded by it.
- It does not change any code, proto, migration, config/default fence, gate,
  capability token, evidence file, pin, release status, support matrix, issue
  state, or claim. No live lab/KVM/host-mutating command was run.
- W1.3/Q1 remains **NOT QUALIFIED**; D1 remains **PENDING**; G2 remains
  **PENDING**; G3 is not granted; Cloud Hypervisor remains pinned to **v53.0**
  with advisories and the advisory-discharge plan in force; the custom patched
  v54.2 candidate is not adopted or qualified; `#1399` limitation remains in
  force; `#1416` closed deferred on 2027-01-02 with no supported
  `receiver_url` carrier, and live `unix:` CLI/BFF remains
  unexecuted/unqualified/out of current scope.
- A selected outcome (if later signed) authorizes only the actions written in
  that signed decision and still requires the applicable claim-plan gates,
  review, and separate pin/release approvals.
