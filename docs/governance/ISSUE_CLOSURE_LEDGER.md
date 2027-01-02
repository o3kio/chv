# Open issue closure ledger

> **Status (2027-01-02):** living governance ledger for open issues. It records
> one recommended disposition, next action, and closure condition per open
> issue. It does not close issues, approve claims, qualify capabilities, enable
> tokens, or change release status by itself. The checker validates its format
> in `make docs-check`; maintainers still record closure decisions and update
> the issue and ledger in the same pull request.

**Ledger snapshot:** 23 open issues checked against GitHub on 2027-01-02 at
baseline `origin/main@1a8135c0` (merge of PR `#1433`; includes the offline
`#480` run-bundle skeleton initializer).

**Authoritative policy:** the
[claim approval and qualification plan](../plans/2026-12-30-claim-approval-and-qualification-plan.md)
(claim vocabulary, G0–G4 gates, and closure checklist), the
[Wave 12 qualification plan](../plans/2026-12-31-wave12-nonqualified-qa-qualification-plan.md)
(lane procedures and non-claims), the
[`#1399` limitation disposition](../plans/2026-12-31-1399-core-local-precopy-limitation-and-q1-scope.md),
[`AGENTS.md`](../../AGENTS.md) (qualification fix batching), and
[`CONTRIBUTING.md`](../../CONTRIBUTING.md) (pull request and high-risk rules).
Where an issue status block is stale, the current baseline and merged evidence
win.

## Purpose

Use this ledger to answer two questions per open issue:

- What is the single next action that moves it toward closure?
- What exact condition allows a maintainer to close it?

The ledger lists open issues only. When an issue closes, remove its row and
update the snapshot count and date in the same pull request. Record the closure
evidence in the issue, the closing pull request, or a dated decision record.
Do not close an issue from unit tests, an unmerged pull request, or a partial
qualification run.

## Disposition vocabulary

| Disposition | Meaning |
|---|---|
| `close-after-verification` | Product work is merged and only one bounded clean verification, evidence merge, and review remain before closure. |
| `decision-needed` | A maintainer decision is the next step. The decision approves a bounded lane, accepts a limitation, or records a scope disposition. |
| `qualification-lane` | Keep open. Run the named qualification lane on a clean fixed baseline, then record the evidence and closure decision. |
| `tracker` | Epic or tracking umbrella. Keep it open until its child issues or entry gates close or are explicitly descoped. |
| `deferred` | Deferred, post-stable, design-first, or fenced. Record an explicit disposition with a revisit trigger, or close it as not planned for the current program. |

## Qualification fix batching

Qualification defects found in one campaign belong in one batch, not in a
sequence of fix-merge-rerun pull requests. The operating rules are in
[`AGENTS.md`](../../AGENTS.md#qualification-fix-batching-and-issue-closure-discipline).
In short:

1. Start one batch branch from the campaign baseline and build the lab
   candidate from that branch head.
2. Fix each discovered defect on the branch and add its focused regression
   test in the same branch.
3. Use a clean, reset lab state for each attempt. Preserve each failed attempt
   under one campaign evidence root.
4. Run full repository gates and independent high-risk review once on the
   finished batch, or earlier at a mandatory risk boundary.
5. Run live qualification against the reviewed branch head. Open one pull
   request with all fixes, tests, one consolidated evidence document, and one
   high-risk disclosure. Use `Closes #<issue>` only when the closure condition
   is met.

Split a fix out of the batch only for an independent issue or owner, a separate
security, authority, or migration boundary, or a diff too large to review
safely.

## Closing an issue

1. Confirm the closure condition in the ledger row below is met or an explicit
   maintainer limitation disposition is recorded. Use the closure checklist in
   the [claim approval and qualification plan](../plans/2026-12-30-claim-approval-and-qualification-plan.md) §5.3.
2. Confirm the evidence document, independent review, migration pinning, and
   security approvals that apply to the issue are merged or recorded.
3. Record the closure decision in the issue and link the evidence or decision
   record.
4. Use `Closes #<issue>` in the closing pull request. Remove the ledger row and
   update the snapshot date and count in that same pull request.
5. If the issue remains open, update its ledger row when the disposition, next
   action, or closure condition changes. Use `Part of #<issue>` or `Refs #<issue>`
   otherwise.

## Open issue ledger

| Issue | Disposition | Current truth / blocker | Next action | Closure condition |
|---|---|---|---|---|
| [#480](https://github.com/o3kio/chv/issues/480) | `qualification-lane` | Offline nested-lab harness, scenario validation, and evidence-prep tooling merged (`#1379`, `#1383`, `#1387`), and the offline `init-run-bundle` run-bundle skeleton initializer merged (`#1433`); these are offline tooling/skeleton only, not live evidence or qualification. Only partial three-node observations exist; no repeatable 3-/5-node live matrix exists. Issue status reconciled 2027-01-02. | Run the declared 3-/5-node nested-KVM matrix for migration, storage, network, fabric, failure, and chaos scenarios on a clean candidate with exclusive lab access, with reset attempts and evidence under `docs/evidence/cluster-1.0/`. | Maintainers accept the live matrix evidence with run IDs, host guards, and provenance; discovered product defects have batch fixes or tracked follow-ups. |
| [#865](https://github.com/o3kio/chv/issues/865) | `qualification-lane` | E03 access-mode VLAN realization is on `main` (`#896`), and the WebUI PR `#899` (closed tracking issue `#517`) merged; the `8021q` capability probe/preflight hardening merged in `#1406`. `network.vlan.enabled` remains default-off and unqualified, with no enablement decision. Issue status reconciled 2027-01-02. | Run the live 3-/5-node VLAN isolation lanes: same `(vlan_id, l2_segment_id)`, no-wrong-bridge captures, DHCP/MTU checks, and VLAN-backed migration after `#1246` on a clean candidate with exclusive lab access. Then record a separate `network.vlan.enabled` enablement decision. | Live isolation and qualification evidence is accepted, and maintainers record a separate `network.vlan.enabled` enablement decision. |
| [#866](https://github.com/o3kio/chv/issues/866) | `qualification-lane` | Core-managed stopped-volume snapshot/clone and running-VM hardening merged, with partial E04 evidence. Running-VM nested-KVM snapshot, agent restart mid-copy, cross-node attach/denial, paused-marker, and 3-/5-node lanes remain unrun. | Schedule the E04 qualification lane after lab readiness and `#1246`. Run nested-KVM running-VM, agent kill/restart, cross-node, and multi-node cases. | Live E04 evidence is accepted, the paused-marker limitation or behavior is dispositioned, and maintainers record the qualification decision. |
| [#869](https://github.com/o3kio/chv/issues/869) | `qualification-lane` | E07 interim NFS class implementation and partial evidence exist. `#1405` merged lease-witness promotion and source-hint retirement. State remains `[CODE-SUPPORTED, UNQUALIFIED]`. | Run the E07 matrix on the exclusive lab: nonzero `fsid`, different mount paths, same-export lifecycle, attach race with one winner, lease expiry, CP grant/takeover, standby/revocation, disconnect degraded health, active-I/O pause/stop with `write_unfenced`, and cross-host VMM. | Passing E07 evidence and review are merged, and maintainers record the qualification and any enablement decision. |
| [#870](https://github.com/o3kio/chv/issues/870) | `qualification-lane` | E08 offline local-to-NFS migration implementation and hermetic tests merged (`#1166`). Offline lab prep exists. Runtime 3-/5-node and cross-host lanes are unrun and depend on `#869` and the lab. | After E07 and lab readiness, run the 3-node copy/re-attach/start lane with different mount paths, the 5-node capacity-contention lane, and crash/reaper recovery lanes. Batch any defects. | Passing E08 runtime evidence covering checksum, commit, rollback, crash recovery, source retention, and `export_ref` portability is merged with the closure decision. |
| [#871](https://github.com/o3kio/chv/issues/871) | `qualification-lane` | E09 live migration v1 implementation and CP orchestration work merged. W1.3/Q1 evidence is merged (`#1428`) but not qualified (G1 approver dispositions for unexecuted/residual items, G2 review/security acceptance, G3 maintainer approval, and D1 pending). Full E09 matrix waits for `#1246`, E07/E08, lab readiness, and P7-5/P7-6 evidence. | Complete the [D1 decision request](../plans/2027-01-01-1246-d1-approval-decision-request.md) for W1.3/Q1 (`#1246`) first; request another live run only if review requires it. Then run E07 and E08, and run the E09 shared-storage matrix with failure/refusal, lease, no-plaintext, and D-CL7 checks. | The E09 matrix passes on the qualified `#1246` pin with E07/E08 and lab prerequisites, and maintainers record the separate enablement and closure decision. |
| [#875](https://github.com/o3kio/chv/issues/875) | `tracker` | E13 hardening, scale, chaos, and field qualification is a tracking epic. The tiered scope and exclusions record merged in `5a975b5b`. No E13 evidence pack, scale/chaos/security run, or field qualification exists. `#872`, `#873`, and `#1112` were closed as not planned on 2027-01-01 and are not open blockers. Status/migration heads reconciled 2027-01-02. | Keep the tracking role; maintainers declare the exact qualification tier and candidates, and schedule E13 evidence runs only after prerequisite lanes. | E13 tiered qualification and field evidence is accepted, or maintainers explicitly descope the remaining scope with recorded limitations. |
| [#974](https://github.com/o3kio/chv/issues/974) | `qualification-lane` | Option A never-materialised boot-volume reclamation merged (`#1370`, CP `0118`). `#1410` merged a concurrency regression. Coverage is unit and integration only. The label is `qualification-gated`. Status block reconciled 2027-01-02. | Run the Q4 full-stack data-protection matrix: failed create to delete reclamation, `#792` retention, guard/refusal matrix, crash/idempotency/rollback, and upgrade order. Obtain data-protection approval. | Passing Q4 live evidence, independent review, and data-protection/high-risk approver sign-off are merged. No capability token is required. |
| [#1050](https://github.com/o3kio/chv/issues/1050) | `tracker` | Legacy authority retirement remains OPEN/NO-GO. Many Core-managed paths landed. Row 16 waits for `#1203` enablement. Rows 5 and 6 wait for `#1246` and the lab. Q1 `#1428` evidence merged, but `#1246` remains NOT QUALIFIED pending G1/G2/G3/D1. Legacy compatibility remains. Status/migration heads reconciled 2027-01-02. | Keep OPEN/NO-GO and do not delete legacy handlers. Link the current child gates for `#1203`, `#1246`, `#871`, and P7-5/P7-6. Complete `#1203` O4 scoped enablement and qualify `#1246`, then run the lab for rows 5 and 6; no removal without authorization. | The named row gates close or maintainers record a revised retirement decision, with removal authorized and qualified. |
| [#1193](https://github.com/o3kio/chv/issues/1193) | `tracker` | Day-2 VM operations and ergonomics tracker. Many children closed. Current open children are `#1203`, `#1204`, `#1208`, `#1213`, and `#1350`. Tracking table/status reconciled 2027-01-02. | Drive the remaining open children to closure or explicit disposition, and keep the tracker open until they close or are dispositioned. | Every Day-2 child issue is closed or explicitly dispositioned, and the tracker acceptance criteria are met. |
| [#1203](https://github.com/o3kio/chv/issues/1203) | `qualification-lane` | Offline and online disk resize paths merged behind default-off gates. Durable attachment identity merged (`#1381`, CP `0120`), along with callsite migration (`#1386`), same-node placement (`#1392`), and non-lab controls (`#1393`). O3 live matrix and O4 scoped enablement remain. | Run the O3 live matrix on the exclusive lab: host-grown versus guest-device truth, restart/crash, lost-reply/ambiguous, device-pending retry, concurrent races, and CP `RetryPending` message disposition. Then make a separate O4 decision for `online-volume-resize` only. | Passing O3 evidence and the scoped O4 enablement or closure decision are recorded. Attach and NIC stay default-off until their own lanes pass. |
| [#1204](https://github.com/o3kio/chv/issues/1204) | `qualification-lane` | B4.1 create-time reservations (`#1364`) and default-off B4.2 live update path (`#1382`) merged. B4.3 non-lab prerequisites merged (`#1390`). Proto field is `live_compute_update_support = 24`. No B4.3 live run and no public token/UI/CLI exists. | Maintainers decide QP-3 and QP-6, and approve a bounded QP-1 internal enablement plus exclusive-lab B4.3 qualification run. Keep all live-compute gates default-off. | B4.3 nested-KVM evidence is accepted, the separate B4.4 enablement decision is recorded, and adopted slices meet acceptance criteria or are explicitly descoped. |
| [#1208](https://github.com/o3kio/chv/issues/1208) | `qualification-lane` | Streamed image upload implementation merged. `#1344` requalification passed 176/176 on a clean locked build. `#1409` added UI component tests. Missing closure gaps are exclusive `/dev/kvm` boot and matching-node create, live `chv-stord` restart, non-local delete, live fault/race rows, browser upload, and cap/resumable/raw non-claims. | [Decision](../plans/2027-01-02-open-decision-requests.md) A. After sign-off, run the five live gaps together on one clean candidate with exclusive KVM. Preserve failures and obtain independent review. | Merge reviewed live evidence for all five gaps and record the closure decision. No broader upload claim. |
| [#1213](https://github.com/o3kio/chv/issues/1213) | `qualification-lane` | Stopped-VM ISO media attach and boot-order edit implementation merged. Offline fixture builder and validator prep merged (`#1388`), but boot proof is not established. Both tokens remain default-off and unadvertised. | Use the `#1388` builder to produce a valid ISO fixture. Run the nested-KVM firmware enumeration and ordering proof, or record an explicit unsupported/no-op disposition for `boot-order-ordering`. Run direct-CP and installed-edge UI qualification, then separate token decisions. | Evidence or an accepted no-op limitation is merged, follow-ups for create-time parity and cloud-init editing are tracked, and separate enablement or hold decisions are recorded. |
| [#1244](https://github.com/o3kio/chv/issues/1244) | `tracker` | Next-generation Cloud Hypervisor (the VMM) control-plane roadmap epic. Child lanes remain open. Roadmap status/migration heads reconciled 2027-01-02. Current truth includes Stage C open with day-1 evidence only and the 2027-01-02 host drift check non-qualifying with a maintainer decision pending; `#1428` Q1 evidence not qualified pending G1/G2/G3/D1; and `#1433` offline initializer merged. | Keep the tracking role and start no independent code lane. | Child capabilities and decisions are complete or explicitly descoped, and roadmap acceptance criteria are met. |
| [#1246](https://github.com/o3kio/chv/issues/1246) | `qualification-lane` | Migration mTLS implementation merged. The `#1399` limitation decision and spec amendments merged (`#1417`). Post-W1.3 product fixes through `#1425` merged (`1efaf7d0`); `#1396` closed and `#1427` fixed clean-install firmware provisioning. PR `#1428` merged [Q1/W1.3 live qualification evidence](../evidence/migration-tls-q1-qualification-1efaf7d0.md) on `1efaf7d0`: exercised narrowed Core-managed shared-storage scope PASS, but **NOT QUALIFIED** because G1 approver dispositions for unexecuted/residual items and G2/G3/D1 are pending. Pin stays Cloud Hypervisor v53.0 with visible advisories and the v53.0 advisory-discharge plan in force. Status block and neighbor facts reconciled 2027-01-02. | Complete the [D1 decision request](../plans/2027-01-01-1246-d1-approval-decision-request.md): G2 independent high-risk review plus security/data-protection approver acceptance, G1 dispositions for unexecuted/residual items (S10 mixed-version peers/upgrade drain, in-flight rotation, live `unix:` blocked by `#1416`, `#1396` negative tombstone refusal, S21 source Start/Reboot/Resume refusal and legacy non-VLAN acceptance, S17 r4 archive residuals, witness/`source_migration_volume_reminders` semantics, Q1 disclosures), advisory-discharge plan §5 exit criteria (including whether r4 six-leg requalification remains valid or a fresh campaign is required), and G3 maintainer/D1 decision on custom patched v54.2, conditional pin/advisory change, and `#1262` revisit. No additional full-stack rerun is the default next action; request only a bounded rerun if review rejects the evidence or requires a post-`#1427` candidate. | G1 approver dispositions, G2 review/security acceptance, G3 maintainer approval, and D1 pass with recorded dispositions, advisory-discharge exit criteria disposition, and the closure checklist; maintainers either complete the conditional atomic pin move and advisory disposition or record an explicit accepted limitation. |
| [#1253](https://github.com/o3kio/chv/issues/1253) | `qualification-lane` | Direct-kernel boot implementation merged. Strong single-node evidence exists at an earlier commit. Post-hardening live legs, L2b snapshot/restore, a second image family, and cross-host migration remain. State is `[CODE-SUPPORTED, UNQUALIFIED]`. | Run the L2b full-stack snapshot/restore lane on current `main`, plus post-hardening lifecycle legs. Record a second image family or an explicit maintainer limitation. Run cross-host only after `#1246` and lab readiness. | Evidence or an explicit limitation disposition covers the remaining gaps. Cross-host migration requires a migration security review. |
| [#1256](https://github.com/o3kio/chv/issues/1256) | `qualification-lane` | Performance profile slices 1–2 and slice-3b carrier/inventory exist (`#1369`, migration `0119`). Bounded 2 MiB evidence exists. Slice-2 1 GiB pool and projection gaps remain. Remaining slice-3 stages and slice-4 NUMA work are unimplemented. Tokens stay default-off. | [Decision](../plans/2027-01-02-open-decision-requests.md) After named sign-off, defer remaining slice 3 until single-host slice 2 review and spare capacity after P0/P1. Fix and regression-test parallel-start projection before the exclusive 1 GiB run. Cross-node waits for #1246 and a separate lab. | Adopted slices are qualified or explicitly descoped with limitations, and separate `hugepage-accounting` and `cpu-allocation` enablement decisions are recorded. |
| [#1262](https://github.com/o3kio/chv/issues/1262) | `tracker` | Post-v53 Cloud Hypervisor feature tracking. Per-row dispositions are recorded: no row adopted, 11 deferred, and one won't-do. It stays open for the qualified re-pin decision. No independent code lane exists. | Keep tracking only. Revisit row dispositions only after the qualified `#1246` re-pin decision. | A qualified re-pin decision is recorded and every row disposition matches its acceptance criteria. |
| [#1345](https://github.com/o3kio/chv/issues/1345) | `decision-needed` | CSP and nginx-scope fixes merged (`#1356`, `#1361`). Same-origin console WebSocket smoke merged (`#1408`). The binary `[http_tls]` path serves basic UI and API. No live nginx-free serial-console or boot-log proof exists. The `#1345` limitation proposal merged as a draft (`#1389`). | [Decision](../plans/2027-01-02-open-decision-requests.md) C. Obtain named acceptance of the narrower direct WebUI/API scope and matching docs. Managed console and boot-log require the installed nginx edge and remain unqualified. | Merge the signed scope decision and aligned acceptance criteria and docs. Keep #1348 and #1350 separate. |
| [#1348](https://github.com/o3kio/chv/issues/1348) | `qualification-lane` | Managed console and boot-log relay merged (`#1372`) behind a default-off gate. Signing keys are manual and missing keys fail closed. State is `[CODE-SUPPORTED, UNQUALIFIED]`. Browser smoke merged (`#1408`). ADR-058 is proposed only. | Decide console signing-key provisioning and rotation plus the ADR-058 per-node trust direction. Run the live single-host Unix-socket and multi-host mTLS matrix: ticket/authz/revocation/rotation cases, old-agent refusal, drain/backpressure, limits, audit, and no-`:8444` exposure proof. | Live evidence, security/authz review, and the maintainer claim or enablement decision are recorded. The relay stays default-off until separate enablement. |
| [#1350](https://github.com/o3kio/chv/issues/1350) | `qualification-lane` | Node enrollment implementation merged (`#1371`, CP `0117`). State is `[CODE-SUPPORTED, UNQUALIFIED]`. ADR-058 and Phase 4 console trust, WebUI CSR migration, and legacy retirement are proposed or pending. No fresh-host two-node live evidence exists. | Run a fresh-host two-node nested-KVM campaign for the WebUI bundle and CLI one-liner flows, refusal matrix, zero-interruption checks, packaging, and upgrade. Obtain a maintainer and security disposition on ADR-058 Phase 4. | Live evidence and Phase 4/follow-up dispositions are recorded with security/authz and maintainer approval. Multi-host support remains unqualified until the E13 gate. |
| [#1416](https://github.com/o3kio/chv/issues/1416) | `deferred` | Follow-up from `#1399` item 2. No supported `receiver_url` carrier exists in `chvctl` or the backend-for-frontend (BFF). The `#1399` decision authorizes no code change. A carrier needs a reviewed additive contract, proto, CLI, and BFF plan preserving authority, TLS, D-CL7, and default-off gates. The unapproved [receiver_url carrier draft plan](../plans/2027-01-02-1416-receiver-url-carrier-draft-plan.md) exists as decision input only; it is not approved and authorizes no code. | [Decision](../plans/2027-01-02-open-decision-requests.md) B recommended pending named sign-off. Record sign-off and deferral on the issue. Revisit for an adopted legacy `unix:` CLI/BFF case or formally reopened Core `local_precopy` scope. | Merge the dated limitation and trigger, record them on the issue and remove/reconcile the ledger row and snapshot at deferred closure. No migration claim. |

## Related documents

- [Contributing and pull request workflow](../../CONTRIBUTING.md)
- [Agent operating rules](../../AGENTS.md)
- [Claim approval and qualification plan](../plans/2026-12-30-claim-approval-and-qualification-plan.md)
- [Wave 12 qualification plan](../plans/2026-12-31-wave12-nonqualified-qa-qualification-plan.md)
- [Open issue decision request packet (2027-01-02)](../plans/2027-01-02-open-decision-requests.md)
- [Test evidence tiers](../dev/test-evidence-tiers.md)
