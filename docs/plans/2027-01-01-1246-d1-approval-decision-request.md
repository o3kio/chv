# Issue #1246 Q1/W1.3 G2/G3/D1 approval decision request (2027-01-01)

**Date:** 2027-01-01
**Status:** **decision request only; no approval is granted by this document.**
It records the current gate state and the exact decisions needed before any
qualification claim, Cloud Hypervisor pin move, advisory disposition, `#1262`
row change, or issue closure. It changes no production code, proto/generated
Rust, migration, capability token, default-off gate, VMM pin, release status,
support matrix, or issue state. No live lab/KVM command was run to produce it.

**Baseline:** `origin/main@859136fc` (merge of PR `#1429`; includes `#1428`
Q1/W1.3 evidence and `#1427` clean-install firmware fix). The tested product
baseline recorded by the evidence is `origin/main@1efaf7d0` (tree
`0066d92e54b2f821db77d264b808b28d3544a7cb`). The custom candidate Cloud
Hypervisor is `987a2323621bdde5c13db1e53a5f69796d862eb0d44530713aca890e91af7f02`
(`ch-remote`
`474a08058bd1e2d41d5b15b6e96f4cda532c7dd0513e8246cb1a566007af8f64`); host pin
remains v53.0
`448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc`.

**Release truth:** stable `v0.3.0`, candidate `v0.4.0-rc.23`, Stage C window
open since 2026-12-18 (earliest possible close 2027-01-08), `qualified: false`;
multi-host is `[CODE-SUPPORTED, UNQUALIFIED]`; Cloud Hypervisor remains pinned
to v53.0 (`448af3d4…`) with the
[`#1246` v53.0 advisory-discharge plan](2026-12-29-1246-v53-advisory-discharge-plan.md)
in force. `#1050` remains OPEN/NO-GO. See
[`docs/release/status.yaml`](../release/status.yaml).

**Issues:** [#1246](https://github.com/o3kio/chv/issues/1246) (claim) and
[#1262](https://github.com/o3kio/chv/issues/1262) (tracking). `#1399` is
closed with the approved
[Core `local_precopy` limitation/Q1 scope disposition](2026-12-31-1399-core-local-precopy-limitation-and-q1-scope.md);
follow-up `#1416` closed deferred on 2027-01-02 with no supported
`receiver_url` CLI/BFF carrier (see the
[#1416 limitation and deferral record](2027-01-02-1416-receiver-url-limitation-and-deferral.md)).
Live `unix:` CLI/BFF remains unexecuted/unqualified/out of current scope because
that carrier is absent.

**Current-truth note (2027-01-02, later baseline):** the
[D1 severity and pin decision record template](2027-01-02-1246-d1-severity-decision-record-template.md)
is PENDING and selects no outcome; the
[Stage C window path decision record template](2027-01-02-stage-c-window-path-decision-record-template.md)
is PENDING and selects no path. The gate state below is otherwise unchanged.

**Authoritative inputs:**
[Q1/W1.3 evidence](../evidence/migration-tls-q1-qualification-1efaf7d0.md),
the [claim approval and qualification plan](2026-12-30-claim-approval-and-qualification-plan.md)
(claim vocabulary, G0–G4 gates, closure checklist), the
[Wave 12 qualification plan](2026-12-31-wave12-nonqualified-qa-qualification-plan.md)
§5.2, the
[`#1246` v53.0 advisory-discharge plan](2026-12-29-1246-v53-advisory-discharge-plan.md)
§5 exit criteria, the [issue closure ledger](../governance/ISSUE_CLOSURE_LEDGER.md),
and [`CONTRIBUTING.md`](../../CONTRIBUTING.md) (high-risk disclosure rule).

## 1. Current gate state

The `#1428` evidence document records **PASS for the exercised narrowed
Core-managed shared-storage scope, but W1.3/Q1 is NOT QUALIFIED; D1 STOP /
PENDING**:

| Gate | Current state |
|---|---|
| G0 — Claim request | Draft prepared in the evidence package (`attempts/12-s19-claim-approval-record/`); not approved. |
| G1 — Evidence qualification | Exercised live/deterministic gates and archive manifest complete with failures preserved; approver dispositions for unexecuted/residual items remain pending. |
| G2 — Technical/security review | **PENDING** full independent high-risk review and security/data-protection approver acceptance; only the candidate provenance review is `NO FINDINGS`. |
| G3 — Maintainer approval | **NOT REQUESTED / NOT GRANTED** (named maintainer approver(s)). |
| D1 — Q1 decision | **NOT PASSED**; stop rule holds. Cloud Hypervisor remains pinned to v53.0. |

Exercised live evidence covered the narrowed Core-managed shared-storage matrix
(shared-storage migration with PCAP/plaintext scans, pre-send cancel,
destination pre-send failure/cleanup/retry, isolation and mismatched-CA
refusals, rotation/advertise ordering, orphan sweep, cleanup-pending/reaper
convergence, D-CL7 direct-CH TLS/wrong-CA/boundary/seccomp/guest continuity,
exact-candidate host security regression, and fresh advisory snapshot). Raw
evidence root: `/tmp/opencode/qual-w13-q1-1efaf7d0-20270101/`, 990-entry
manifest hash `73c47e280a47252143f5ac530387969ada86d44d61c077954d2172f65134302f`.

Related current state:

- `#1396` was closed on 2027-01-01 on its separate scope.
- `#1427` fixed clean control-plane-role firmware provisioning found by the
  QFB campaign (`BOOT_ARTIFACT_UNAVAILABLE` on a clean CP-only install). That
  fix is post-baseline for the `1efaf7d0` Q1 evidence and is not a Q1
  qualification.
- No pin move, advisory closure, `#1262` row adoption, capability enablement,
  or `#1246` closure has occurred.

## 2. Decisions requested

| ID | Decision requested | Needed disposition / evidence reference |
|---|---|---|
| **D-1** | Accept or reject the custom patched v54.2 candidate as the qualification candidate, or choose an alternative upstream release tuple. | Candidate `987a2323…` is upstream v54.2 plus a `vmm/src/seccomp_filters.rs` `SYS_restart_syscall` patch; it is not an upstream release artifact. Provenance review is `NO FINDINGS`; advisory snapshot has no recorded affected range for the candidate **per this snapshot only**. Also disposition the candidate/provenance residual `ADR-056` §12/r4 wording handling requested in the evidence (§6 item 1). No advisory closure or CVE-fix qualification is implied. |
| **D-2** | Disposition every unexecuted live item in the narrowed scope. | S10 live mixed-version N-1 peer deployment (new CP/old agent or old CP/new agent), rollout upgrade, in-flight upgrade drain, and old-CP/new-agent identity (deterministic contract only); live rotation during an in-flight migration (deterministic contract plus running-VM S9 only); live Core-managed `unix:` CLI/BFF (`#1416` closed deferred 2027-01-02 with no supported `receiver_url` carrier; live proof unexecuted/unqualified/out of current scope; deterministic regression only); live `#1396` malformed/mismatched/self/non-staging tombstone refusal (deterministic only; S21); live source Start/Reboot/Resume refusal and legacy non-VLAN acceptance (S21, `NOT EXECUTED`). |
| **D-3** | Disposition archive/provenance residuals and Q1 disclosure items. | S17 r4 archive 12-row residual matrix (Q1 has its own 990-entry manifest, scripts, host guards, and markers; r4 archive unchanged and no r4 evidence transferred); Q1 witness-expiry and stale `source_migration_volume_reminders` semantics (called `source_reminders` in the evidence's §6 list; see the `#1396` QFB evidence and `crates/cellhv-nodecache-migration/src/lib.rs`); Lane 0 `NOT EXECUTED` non-claims; and Q1 disclosures (secret quarantine/redaction, preserved failures, external lab-stop incident, post-S9 operator deletion with stale CP rows left unpatched, PCAP drops/gaps, uncaptured wrong-CA leg, empty S15 mgmt/storage captures, analyzer adaptations). |
| **D-4** | Accept the post-baseline `#1427` firmware-provisioning fix without a new Q1 run, or require a bounded rerun on a baseline containing it. | Q1's `05a` failed before any VM/row due to missing CP-role firmware; `05b` remediated it in-lab with provenance. `#1427` merged the product fix after the Q1 baseline. |
| **D-5** | Record the G2 technical/security outcomes. | Full independent high-risk review of the evidence package and migration TLS/authority/seccomp/pin surfaces to `NO FINDINGS` or recorded findings disposition, **and** security/data-protection approver acceptance of the candidate/advisory snapshot/security evidence. Candidate provenance review alone does not satisfy G2. |
| **D-6** | Record the advisory-discharge plan §5 exit-criteria disposition for the candidate. | Confirm criterion 1 provenance/reproducibility/digests/independent review; decide whether the r4 six-leg requalification campaign on product baseline `a806cf8b` with the same candidate digest satisfies criterion 2 for Q1 on `1efaf7d0`, or require a fresh six-leg campaign on the current baseline (Q1 ran host-side security regression, not a six-leg requalification); record criterion 3 fresh advisory/CVE re-check and security regression status without claiming closure; record criterion 4 production-default TLS qualification status and criterion 5 atomic pin move/resolution-line requirements. |
| **D-7** | Record the G3 maintainer and D1 decision. | Named maintainer approver(s) decide either to approve W1.3/Q1 qualification plus the conditional atomic pin/advisory decision and `#1262` revisit, or to stop and keep v53.0 plus the advisory-discharge plan. |

## 3. If D1 is approved

Only after G1 approver dispositions, G2/G3/D1, the advisory-discharge plan
§5 exit criteria, and the claim plan §5.3 closure checklist pass:

1. Record the completed Claim Approval Record (see §5) with the exact candidate
   and product-baseline digests, approved scope/exclusions, accepted
   residuals, and approver(s).
2. Move every class-(i) Cloud Hypervisor pin reference **atomically in one
   reviewed change**, with checksum, installer, preflight, docs, and the new
   resolution-line update in the advisory-discharge plan. No partial pin move
   or evidence transfer between candidates; leave historical evidence
   unchanged.
3. Record the advisory disposition only for the qualified tuple and only for
   what the evidence proves; do not claim advisory closure or CVE-fix
   qualification beyond that tuple.
4. Revisit `#1262` per-row `adopt`/`defer`/`won't-do` dispositions at the
   qualified re-pin decision; no row is adopted outside that decision.
5. Close `#1246` only when its acceptance criteria and closure checklist are
   satisfied. Keep default-off capability gates off; no capability enablement
   or release-status change follows automatically.

## 4. If D1 is not approved

Record the failing/missing gate and preserve all evidence:

- Keep Cloud Hypervisor pinned to v53.0 and the
  [`#1246` advisory-discharge plan](2026-12-29-1246-v53-advisory-discharge-plan.md)
  in force; no partial pin move, partial closure, or evidence transfer.
- Keep `#1246` and `#1262` open with the reason and any follow-up.
- If review finds a product defect or requires a post-`#1427` candidate,
  start one QFB batch branch from the campaign baseline, fix/test/review once,
  and run a bounded lane per the qualification fix batching rules; do not patch
  evidence, binaries, DB rows, or gates to force a pass.

## 5. Claim approval record to complete after G2/G3

```text
Claim / issue: #1246 (Q1/W1.3); tracking #1262
Requested tier and scope: Qualified narrowed Core-managed shared-storage
  migration memory-stream TLS scope (see 2026-12-31 #1399 disposition);
  no local_precopy tcp: or unix: encrypted-migration claim.
Exclusions / accepted limitations: [record D-1..D-4 dispositions]
Tested product baseline / commit / tree: 1efaf7d0 / 0066d92e...; test evidence
  merged in #1428 (current baseline origin/main@859136fc)
Candidate Cloud Hypervisor digest: 987a2323621bdde5c13db1e53a5f69796d862eb0d44530713aca890e91af7f02
  (custom patched v54.2; ch-remote 474a08058bd1e2d41d5b15b6e96f4cda532c7dd0513e8246cb1a566007af8f64);
  host pin remains v53.0 448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc
Implementation PR(s): product fixes through #1425; evidence PR #1428; QFB
  firmware fix #1427 if accepted by D-4
Evidence doc(s) and archive hashes: docs/evidence/migration-tls-q1-qualification-1efaf7d0.md;
  archive SHA256SUMS 73c47e280a47252143f5ac530387969ada86d44d61c077954d2172f65134302f
Host/kernel, artifact hashes, commands, pass/fail totals: see evidence doc §2-§5
High-risk disclosure and independent review: [record G2 review outcome]
Advisory-discharge plan §5 exit criteria: [record D-6 outcome]
Migration/schema/rollback/upgrade notes: no migration or pin change until D1
Capability token / advertisement decision: none; default-off gates stay off
Maintainer approver(s) and date: [pending G3]
Security/data-protection approver (if required): [pending G2]
Release/status changes required: pin/advisory/docs per approved decision only
Issue closure decision and follow-up issues: close #1246 only if checklist
  passes; #1262 tracking remains until its own criteria/decision
```

## 6. Explicit non-claims

- This document is a decision request only. It does not approve, qualify,
  enable, advertise, close, re-pin, or release anything.
- W1.3/Q1 remains **NOT QUALIFIED**; Cloud Hypervisor remains pinned to v53.0
  with visible advisories and the advisory-discharge plan in force.
- No capability token, default-off gate, `#1262` row, issue closure, or
  release status changes by this document.
- Under the approved `#1399` disposition, Core-managed `local_precopy` `tcp:`
  remains separately unqualified/blocked and is not satisfied by shared-storage
  evidence; live `unix:` CLI/BFF remains unexecuted/unqualified/out of current
  scope because `#1416` closed deferred on 2027-01-02 with no supported
  `receiver_url` carrier (see the
  [#1416 limitation and deferral record](2027-01-02-1416-receiver-url-limitation-and-deferral.md)).
