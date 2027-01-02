# rc.23 Stage C window path decision record (TEMPLATE, PENDING)

**Date:** 2027-01-02
**Status:** **PENDING — template only; no path selected, not approved, not
signed, no live run, and no release/status change.** This document is a
fillable maintainer decision record for choosing the `v0.4.0-rc.23` Stage C
window path (Path A, B, or C) described in the
[Stage C window disposition checklist](2027-01-02-stage-c-window-disposition-checklist.md).
Every fillable field is `[PENDING]`; no path is selected and no live run or
status change is authorized by this template.

**Baseline:** `origin/main@92c2da37` (merge of PR `#1439`; template prepared
2027-01-02). **Related inputs:**
[Stage C window disposition checklist](2027-01-02-stage-c-window-disposition-checklist.md),
[day-1 evidence](../evidence/production-readiness/v0.4.0-rc23/clean-install-day1.md),
[2027-01-02 day-2 status observation](../evidence/production-readiness/v0.4.0-rc23/day2-status-check.md),
[`docs/release/status.yaml`](../release/status.yaml),
[release process](../release/release-process.md),
[`#1246` D1 approval decision request](2027-01-01-1246-d1-approval-decision-request.md),
[`#1246`/`#1262` D1 severity and pin decision record template](2027-01-02-1246-d1-severity-decision-record-template.md),
[issue closure ledger](../governance/ISSUE_CLOSURE_LEDGER.md),
[`AGENTS.md`](../../AGENTS.md), and [`CONTRIBUTING.md`](../../CONTRIBUTING.md).

## 1. Current truth (recorded, not decided by this template)

- **Release truth:** stable `v0.3.0`; candidate `v0.4.0-rc.23` at tag commit
  `e057da25953f80c39783d9d1cd93594e56cc7300`; Stage C state **open** since
  `2026-12-18T15:00:19Z`; candidate `qualified: false`. See
  [`docs/release/status.yaml`](../release/status.yaml).
- **Day-1 only:** the only recorded rc.23 Stage C day is day 1 from the clean
  install of the published rc.23 tarball on the nested-KVM test host `dev`
  ([day-1 evidence](../evidence/production-readiness/v0.4.0-rc23/clean-install-day1.md)).
  The 21–30 day window is not complete.
- **2027-01-02 drift observation is non-qualifying:** the read-only host status
  check found a mixed artifact/schema state (`chv-controlplane`/`chv-agent` at
  `16edcdb4`; `chv-stord`/`chv-nwd`/`chvctl` at `e057da25`; CP migrations
  count/max `104`). It cannot supply rc.23 day-2+ Stage C evidence. See
  [day-2 status observation](../evidence/production-readiness/v0.4.0-rc23/day2-status-check.md).
- **Earliest close not supported:** the original earliest possible close of
  `2027-01-08` is no longer supported by day-2+ evidence on this host. A fresh
  clean install and window restart would start a new 21–30 day period; a
  successor RC requires its own exact-tag lanes and its own new window.
- **Cloud Hypervisor:** pinned to v53.0 with the `#1246` advisory-discharge
  plan in force; `#1246` Q1/W1.3 remains **NOT QUALIFIED** and D1 **PENDING**.
  No path in this template is chosen and no pin move is authorized.
- This observation does not by itself invalidate or restart the current window.

## 2. Prerequisite: `#1246` pin/advisory decision

The Stage C path choice is linked to the pending
[`#1246`/`#1262` D1 severity and pin decision record template](2027-01-02-1246-d1-severity-decision-record-template.md).
If the signed `#1246` decision moves the Cloud Hypervisor pin (for example, a
patched v54.2 successor candidate) or otherwise requires a new product
artifact, that **implies Path B (successor RC)** with its own exact-tag lanes
and new Stage C window. Record the linked decision and whether a pin move is
involved; do not start a Stage C path that conflicts with it.

```text
Linked #1246/#1262 D1 decision record / date:         [PENDING]
Linked decision outcome (K | S):                      [PENDING]
Does the linked decision require a pin move?:         [PENDING]
Pin/artifact version and digest if a pin move:        [PENDING]
Stage C path implied by #1246 decision:               [PENDING]
```

## 3. Maintainer decision record (fillable)

Record one explicit, dated maintainer decision for Path A, B, or C from the
[Stage C window disposition checklist](2027-01-02-stage-c-window-disposition-checklist.md):

- **Path A** — fresh clean install of the exact published `v0.4.0-rc.23`
  artifact and Stage C window restart.
- **Path B** — successor RC on frozen `release/0.4` with its own exact-tag
  lanes and new Stage C window.
- **Path C** — another explicit disposition while keeping rc.23 unqualified.

```text
Decision date (UTC):                                  [PENDING]
Named maintainer approver(s):                         [PENDING]
Selected path (A | B | C):                            [PENDING]
Rationale for selected path:                          [PENDING]
Decision owner:                                       [PENDING]
Target host / host facts:                             [PENDING]
Candidate / tag / tag commit:                         [PENDING]
Artifact file and SHA-256:                            [PENDING]
Product baseline / commit:                            [PENDING]
Cloud Hypervisor version / pin reference:             [PENDING]
Evidence root / preservation plan:                    [PENDING]
Start / window-opening timestamp (if A or B):         [PENDING]
Revisit / next review trigger (if C):                 [PENDING]
Linked #1246/#1262 D1 decision record / date:         [PENDING]
```

### Path A fields (fresh rc.23 reinstall and window restart)

```text
Clean install owner / coordination plan:              [PENDING]
Prior host observation and failure logs preserved at: [PENDING]
Exact rc.23 tag commit verified:                      [PENDING]
Exact published artifact checksum verified
  (chv-0.4.0-rc.23-linux-amd64.tar.gz, SHA-256
  6ded8fc5adc69e2bea36edc8775102f7749f1262e34cd468988a90fe311a6266): [PENDING]
All five binaries report e057da25 / 2026-12-17:       [PENDING]
CP migration count/max 100 verified:                  [PENDING]
New window-opening timestamp recorded:                [PENDING]
Day-1 lifecycle drill evidence and residuals:         [PENDING]
Separate status/support-matrix update PR:             [PENDING]
```

### Path B fields (successor RC on frozen `release/0.4`)

```text
Reason Path B is chosen over fresh rc.23 reinstall:    [PENDING]
New rc.N tag and tag commit:                          [PENDING]
release/0.4 containment / backport classification:    [PENDING]
Exact-tag real-KVM 6/6 run IDs / artifacts:           [PENDING]
Fresh-host 4/4 run IDs / artifacts:                   [PENDING]
New support matrix PR:                                [PENDING]
Clean install and day-1 lifecycle drill evidence:     [PENDING]
rc.23 recorded as historical/non-qualifying:          [PENDING]
New Stage C window-opening timestamp:                 [PENDING]
Separate status/support-matrix/ledger update PR:      [PENDING]
```

### Path C fields (explicit other disposition, rc.23 stays unqualified)

```text
Disposition statement:                                [PENDING]
Reason and timing:                                    [PENDING]
Owner:                                                [PENDING]
Next review trigger / date:                            [PENDING]
Evidence / references:                                [PENDING]
```

## 4. Stop conditions

Record and escalate; do not waive:

- Any binary not reporting the intended tag commit/build, or any mixed
  artifact/schema state.
- Any control-plane DB migration beyond the expected artifact baseline or with
  a forward-only migration not belonging to the artifact.
- Unexpected Cloud Hypervisor, firmware, host/KVM, or host-guard result.
- A clean install that does not open a new window or fails to reach health.
- Missing guest-boot proof, a failed lifecycle step, or an undispositioned
  blocker-class defect.
- Any attempt to move a tag, reuse another candidate's or prior window's
  evidence, or edit release truth/status to match an unrecorded outcome.
- Any Stage C path or pin move that conflicts with the linked `#1246`/`#1262`
  decision record or lacks the required approval.

## 5. Explicit non-claims

- This is a **PENDING template only**. It does not select Path A, B, or C,
  approve or qualify rc.23 or any successor, or mark the current Stage C window
  invalidated, restarted, closed, or complete.
- No live install, reset, qualification lane, VM drill, database write, pin
  move, tag move, or release operation is authorized or was run for this
  document.
- It changes no `status.yaml`, generated status consumer, support matrix,
  capability tier, issue closure ledger, tag, or evidence file.
- Passing a checklist step or a single observation does not by itself establish
  Stage C completion, stable promotion, or field qualification.
- `#1246` Q1/W1.3 remains NOT QUALIFIED and D1 PENDING; the Cloud Hypervisor
  pin remains v53.0 with the advisory-discharge plan in force; `#1416` closed
  deferred on 2027-01-02 with no supported `receiver_url` carrier.
