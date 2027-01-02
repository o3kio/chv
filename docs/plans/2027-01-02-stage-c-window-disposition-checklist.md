# rc.23 Stage C window disposition checklist (2027-01-02)

**Date:** 2027-01-02
**Baseline:** `origin/main@1a8135c0`
**Status:** **planning/checklist only.** This document does not decide, approve,
qualify, enable, close, restart, or invalidate a Stage C window, and it changes
no release status, release truth, capability tier, support matrix, issue
closure ledger, tag, or evidence file. No live commands were run to produce
it. It records the decision required from maintainers and the readiness checks
for each possible path without choosing or approving either.

**Release truth:** stable `v0.3.0`; candidate `v0.4.0-rc.23` at tag commit
`e057da25953f80c39783d9d1cd93594e56cc7300`; Stage C state `open` with
`opened_at` `2026-12-18T15:00:19Z`; candidate `qualified: false`. See
[`docs/release/status.yaml`](../release/status.yaml).

## Current facts

- The only recorded rc.23 Stage C day is day 1 from the clean install of the
  published rc.23 tarball on the nested-KVM test host `dev`
  ([`clean-install-day1.md`](../evidence/production-readiness/v0.4.0-rc23/clean-install-day1.md)).
  rc.23's exact-tag lanes passed, but the 21–30 day window is not complete and
  rc.23 remains unqualified.
- On 2027-01-02, a read-only status check found the host in a mixed
  artifact/schema state
  ([`day2-status-check.md`](../evidence/production-readiness/v0.4.0-rc23/day2-status-check.md)).
  `chv-controlplane` and `chv-agent` report later `main` commit `16edcdb4`
  (build 2026-12-22), while `chv-stord`, `chv-nwd`, and `chvctl` report
  `e057da25` (build 2026-12-17). The control-plane database is at migration
  count/max `104` (latest `vm observed power state`), with versions 101–104
  applied 2026-12-22; migration 104 came later from `eeb4c6d6` / #1191. The
  day-1 baseline was count/max `100` (latest `node agent credentials`).
- The 2027-01-02 observation is explicitly non-qualifying and cannot supply
  rc.23 day-2+ Stage C evidence on this host. The recorded evidence remains at
  day 1 only.
- **Timing implication:** the original earliest possible close of
  `2027-01-08` is no longer supported by day-2+ evidence on this host. A fresh
  clean install and window restart would start a new 21–30 day period (for
  example, `2027-01-23` earliest if day 1 is 2027-01-02). A successor RC
  requires its own exact-tag lanes and its own new window.
- This record does not state that the current window is automatically
  invalidated or restarted. Window and branch policy are in
  [`release-process.md`](../release/release-process.md); the open `#1246`
  decision context is in
  [`2027-01-01-1246-d1-approval-decision-request.md`](2027-01-01-1246-d1-approval-decision-request.md);
  the issue ledger is
  [`ISSUE_CLOSURE_LEDGER.md`](../governance/ISSUE_CLOSURE_LEDGER.md).

## Decision required from maintainers

Record one explicit, dated maintainer disposition with rationale and owner.
The fillable [Stage C window path decision record template](2027-01-02-stage-c-window-path-decision-record-template.md)
is **PENDING**, selects no path, and authorizes no live run or status change.

| Option | Disposition | Consequence |
|---|---|---|
| **A** | Fresh clean install of the exact published `v0.4.0-rc.23` artifact and window restart | New rc.23 Stage C window from the clean install; rc.23 remains unqualified until the new window completes. |
| **B** | Successor RC on frozen `release/0.4` with its own exact-tag lanes and new window | New `rc.N` tag, lanes, support matrix, and Stage C window; rc.23 becomes historical/non-qualifying. |
| **C** | Record another explicit disposition while keeping rc.23 unqualified | No qualification or close is implied; record the reason, timing, and next review trigger. |

## Path A — fresh rc.23 reinstall and window restart

- [ ] Record the maintainer decision for Path A, including the restart
      rationale, owner, and target host.
- [ ] Clean the host/state or perform a controlled reset with owner
      coordination; preserve the prior host observation and any failure logs
      separately.
- [ ] Verify the exact published rc.23 artifact and checksum
      (`chv-0.4.0-rc.23-linux-amd64.tar.gz`, SHA-256
      `6ded8fc5adc69e2bea36edc8775102f7749f1262e34cd468988a90fe311a6266`)
      and confirm the immutable tag still points to
      `e057da25953f80c39783d9d1cd93594e56cc7300`.
- [ ] Install by clean install; confirm the new window-opening timestamp is
      recorded at install start as defined by the prior day-1 record.
- [ ] Verify all five binaries (`chv-controlplane`, `chv-agent`, `chv-stord`,
      `chv-nwd`, `chvctl`) report commit `e057da25`, build `2026-12-17`.
- [ ] Verify `chv-controlplane` database migrations have count/max `100`
      (latest description `node agent credentials`) and no later-`main`
      migrations are applied.
- [ ] Verify Cloud Hypervisor is `v53.0`; record host, KVM, kernel, and UEFI
      firmware facts plus the pre-install and post-install host guard output.
- [ ] Record the clean install as opening the new rc.23 Stage C window; do not
      reuse day-1 evidence from the prior window.
- [ ] Capture the day-1 lifecycle drill: #857 create → start/stop/start →
      delete, with guest-boot proof (console/login evidence) and explicit
      residuals.
- [ ] Preserve any failed attempt, cleanup evidence, and failure output under
      the campaign evidence root; do not rewrite or delete failures.
- [ ] Update `status.yaml`, generated status consumers, and the support matrix
      only in a separate reviewed change after the real events are recorded.
- [ ] Do not transfer prior day-1, day-2-observation, rc.22, or any other
      candidate evidence into the new window.

## Path B — successor RC on frozen `release/0.4`

- [ ] Record the maintainer decision for Path B, including why a successor RC
      is chosen instead of a fresh rc.23 reinstall/restart.
- [ ] Follow frozen `release/0.4` policy from
      [`release-process.md`](../release/release-process.md): backport only
      classified changes with an explicit window-restart decision; do not move
      or retag existing tags.
- [ ] Cut a new `rc.N` on the frozen branch via the documented release-process
      path; keep `release/0.4` containment checks for the new tag.
- [ ] Run exact-tag real-KVM 6/6 and fresh-host 4/4 on the new tag, preserving
      run IDs and artifacts; do not reuse rc.23 lane evidence.
- [ ] Publish the new support matrix for the successor RC, replacing the
      current matrix only through a separate reviewed change.
- [ ] Perform a clean install of the new artifact; record the new baseline,
      tag commit, host/KVM/kernel/firmware facts, migration count/max, and new
      Stage C window-opening timestamp.
- [ ] Capture day-1 lifecycle drill evidence on the new artifact and preserve
      failures and residuals.
- [ ] Record rc.23 as historical/non-qualifying; do not transfer rc.23 day-1 or
      day-2 observation evidence to the new candidate.
- [ ] Update `status.yaml`, generated status consumers, support matrix, and
      any ledger rows only in a separate reviewed change after real events.

## Shared prerequisites, evidence fields, and stop conditions

Every recorded attempt or event should capture: date/time UTC; host name,
kernel, KVM/nested-virt and `/dev/kvm` facts; artifact file, SHA-256, tag and
tag commit; all five binary versions/builds; Cloud Hypervisor version and UEFI
firmware digest; control-plane DB migration count/max/latest description;
install/start/stop/delete task IDs and results; guest-boot proof; residual
findings; host guard pre/post output; owner; and preserved failure paths.

Stop conditions (record and escalate, do not waive):

- Any binary not reporting the intended tag commit/build, or any mixed
  artifact/schema state.
- Any control-plane DB migration beyond the expected artifact baseline or with
  a forward-only migration not belonging to the artifact.
- Unexpected Cloud Hypervisor, firmware, host/KVM, or host-guard result.
- A clean install that does not open a new window or fails to reach health.
- Missing guest-boot proof, a failed lifecycle step, or undispositioned
  blocker-class defect.
- Any attempt to move a tag, reuse another candidate's evidence, or edit
  release truth/status to match an unrecorded outcome.

## Non-claims

- This checklist does not choose Path A, B, or C, does not approve or qualify
  rc.23 or any successor, and does not mark the current Stage C window
  invalidated, restarted, closed, or complete.
- It does not change `status.yaml`, generated consumers, support matrix,
  capability tiers, ledger, tags, or any evidence file.
- No live install, reset, qualification lane, VM drill, database write, or
  release operation was run for this document.
- Passing a checklist step or a single observation does not by itself
  establish Stage C completion, stable promotion, or field qualification.
