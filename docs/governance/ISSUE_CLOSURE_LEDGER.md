# Open issue closure ledger

> **Status (2027-01-01):** living governance ledger for open issues. It records
> one recommended disposition, next action, and closure condition per open
> issue. It does not close issues, approve claims, qualify capabilities, enable
> tokens, or change release status by itself. The checker validates its format
> in `make docs-check`; maintainers still record closure decisions and update
> the issue and ledger in the same pull request.

**Ledger snapshot:** 34 open issues checked against GitHub on 2027-01-01 at
baseline `origin/main@2e593c41` (merge of PR `#1423`).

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
| [#186](https://github.com/o3kio/chv/issues/186) | `deferred` | Backlog design proposal only. No VMware import code and no vSphere fixture source. Not a v0.4.0 or cluster-1.0 dependency. | Record a current-program disposition: close as not planned with a revisit trigger, or keep in backlog until maintainer rulings and a real vSphere lab exist. | A recorded deferred or not-planned disposition with revisit trigger is merged, or an approved design, implementation, and qualified fixture lane later completes the acceptance criteria. |
| [#480](https://github.com/o3kio/chv/issues/480) | `qualification-lane` | Offline nested-lab harness, scenario validation, and evidence-prep tooling merged (`#1379`, `#1383`, `#1387`). Only partial three-node observations exist; no repeatable 3-/5-node live matrix. | Run the declared 3-/5-node nested-KVM matrix for migration, storage, network, fabric, failure, and chaos scenarios with reset attempts and evidence under `docs/evidence/cluster-1.0/`. | Maintainers accept the live matrix evidence with run IDs, host guards, and provenance; discovered product defects have batch fixes or tracked follow-ups. |
| [#865](https://github.com/o3kio/chv/issues/865) | `qualification-lane` | E03 access-mode VLAN realization is on `main` (`#896`, `#517`), and the `8021q` probe/preflight hardening merged in `#1406`. `network.vlan.enabled` remains default-off. The issue text still claims no realization code. | Update the stale issue wording. Then run the live 3-/5-node VLAN isolation lanes: same `(vlan_id, l2_segment_id)`, no-wrong-bridge captures, DHCP/MTU checks, and VLAN-backed migration after `#1246` and the lab. | Live isolation and qualification evidence is accepted, and maintainers record a separate `network.vlan.enabled` enablement decision. |
| [#866](https://github.com/o3kio/chv/issues/866) | `qualification-lane` | Core-managed stopped-volume snapshot/clone and running-VM hardening merged, with partial E04 evidence. Running-VM nested-KVM snapshot, agent restart mid-copy, cross-node attach/denial, paused-marker, and 3-/5-node lanes remain unrun. | Schedule the E04 qualification lane after lab readiness and `#1246`. Run nested-KVM running-VM, agent kill/restart, cross-node, and multi-node cases. | Live E04 evidence is accepted, the paused-marker limitation or behavior is dispositioned, and maintainers record the qualification decision. |
| [#869](https://github.com/o3kio/chv/issues/869) | `qualification-lane` | E07 interim NFS class implementation and partial evidence exist. `#1405` merged lease-witness promotion and source-hint retirement. State remains `[CODE-SUPPORTED, UNQUALIFIED]`. | Run the E07 matrix on the exclusive lab: nonzero `fsid`, different mount paths, same-export lifecycle, attach race with one winner, lease expiry, CP grant/takeover, standby/revocation, disconnect degraded health, active-I/O pause/stop with `write_unfenced`, and cross-host VMM. | Passing E07 evidence and review are merged, and maintainers record the qualification and any enablement decision. |
| [#870](https://github.com/o3kio/chv/issues/870) | `qualification-lane` | E08 offline local-to-NFS migration implementation and hermetic tests merged (`#1166`). Offline lab prep exists. Runtime 3-/5-node and cross-host lanes are unrun and depend on `#869` and the lab. | After E07 and lab readiness, run the 3-node copy/re-attach/start lane with different mount paths, the 5-node capacity-contention lane, and crash/reaper recovery lanes. Batch any defects. | Passing E08 runtime evidence covering checksum, commit, rollback, crash recovery, source retention, and `export_ref` portability is merged with the closure decision. |
| [#871](https://github.com/o3kio/chv/issues/871) | `qualification-lane` | E09 live migration v1 implementation and CP orchestration work merged. W1.3 is not qualified. Full E09 matrix waits for `#1246`, E07/E08, lab readiness, and P7-5/P7-6 evidence. | Finish the clean W1.3/Q1 run first. Then run E07 and E08, and run the E09 shared-storage matrix with failure/refusal, lease, no-plaintext, and D-CL7 checks. | The E09 matrix passes on the qualified `#1246` pin with E07/E08 and lab prerequisites, and maintainers record the separate enablement and closure decision. |
| [#872](https://github.com/o3kio/chv/issues/872) | `deferred` | E10 rolling upgrade and host evacuation are unimplemented and unqualified. They wait for qualified E09. | Keep fenced. Record an explicit deferred disposition with a qualified-E09 revisit trigger. Refresh stale migration-head references opportunistically. | The deferred disposition is recorded, or implementation and qualification complete after E09. |
| [#873](https://github.com/o3kio/chv/issues/873) | `deferred` | E11 backup and restore v1 remains fenced with `501 NOT_IMPLEMENTED`. No E11 migration slot is reserved. It waits for E04, E07, and E09. | Keep fenced. Record an explicit deferred disposition with an E04/E07/E09 revisit trigger. Refresh stale migration-head references opportunistically. | The deferred disposition is recorded, or implementation and qualification complete after the prerequisite epics. |
| [#875](https://github.com/o3kio/chv/issues/875) | `tracker` | E13 hardening, scale, chaos, and field qualification is a tracking epic. The tiered scope and exclusions record merged in `5a975b5b`. No E13 evidence pack, scale/chaos/security run, or field qualification exists. | Refresh the stale status block and migration heads. Keep the tracking role and schedule E13 evidence runs only after prerequisite lanes. | E13 tiered qualification and field evidence is accepted, or maintainers explicitly descope the remaining scope with recorded limitations. |
| [#974](https://github.com/o3kio/chv/issues/974) | `qualification-lane` | Option A never-materialised boot-volume reclamation merged (`#1370`, CP `0118`). `#1410` merged a concurrency regression. Coverage is unit and integration only. The `decision-blocked` label is stale. | Ask maintainers to confirm the label change to `qualification-gated`. Run the Q4 full-stack data-protection matrix: failed create to delete reclamation, `#792` retention, guard/refusal matrix, crash/idempotency/rollback, and upgrade order. Obtain data-protection approval. | Passing Q4 live evidence, independent review, and data-protection/high-risk approver sign-off are merged. No capability token is required. |
| [#1024](https://github.com/o3kio/chv/issues/1024) | `deferred` | YAML parser migration to `serde-saphyr` 3.x is deferred post-stable. The Dependabot ignore remains until the migration. No code or lockfile change landed. | Keep deferred until stable `v0.4.0` is tagged. Record the post-stable disposition. Then land one pull request with strict numeric rejection, YAML contract tests, and Dependabot ignore removal. | The deferred disposition is recorded, or the post-stable migration pull request merges with tests and removed ignore rule. |
| [#1028](https://github.com/o3kio/chv/issues/1028) | `deferred` | Dedicated `chv-stord` user is deferred post-stable. Option B remains in force. No permission, unit, or ownership changes exist. | Keep deferred until post-`v0.4.0`. Record the post-stable disposition. Then plan Option A permission, upgrade, rollback, and package smoke lanes. | The deferred disposition is recorded, or the post-stable dedicated-user implementation and qualification complete. |
| [#1050](https://github.com/o3kio/chv/issues/1050) | `tracker` | Legacy authority retirement remains OPEN/NO-GO. Many Core-managed paths landed. Row 16 waits for `#1203` enablement. Rows 5 and 6 wait for `#1246` and the lab. Legacy compatibility remains. | Refresh the stale status block and migration heads. Link the current child gates for `#1203`, `#1246`, `#871`, and P7-5/P7-6. Keep OPEN/NO-GO and do not delete legacy handlers. | The named row gates close or maintainers record a revised retirement decision, with removal authorized and qualified. |
| [#1051](https://github.com/o3kio/chv/issues/1051) | `deferred` | Pure-refactor backlog for oversized modules. Not started. Opportunistic non-conflicting extraction only, with no behavior or qualification claim. | Record an explicit deferred or backlog disposition with a revisit trigger. Continue only as non-conflicting reviewed refactor pull requests. | The deferred disposition is recorded, or the targeted modules are split through reviewed behavior-preserving pull requests. |
| [#1112](https://github.com/o3kio/chv/issues/1112) | `deferred` | E14 active-passive control-plane replication is design-only and held behind E09 M4 and E11 key-separation gates. No implementation, transport, S3, promotion, or HA/DR claim exists. | Keep deferred. Refresh the stale status block and migration heads. Do not start work until the gates are met or maintainers record a waiver. | The deferred disposition is recorded, or a reviewed ADR/plan, implementation, and qualification complete after the gates. |
| [#1193](https://github.com/o3kio/chv/issues/1193) | `tracker` | Day-2 VM operations and ergonomics tracker. Many children closed. Open children include `#1203`, `#1204`, `#1208`, and `#1213`. The tracking table is stale. | Refresh the tracking table with current child states. Keep the tracker open until remaining children close or are dispositioned. | Every Day-2 child issue is closed or explicitly dispositioned, and the tracker acceptance criteria are met. |
| [#1203](https://github.com/o3kio/chv/issues/1203) | `qualification-lane` | Offline and online disk resize paths merged behind default-off gates. Durable attachment identity merged (`#1381`, CP `0120`), along with callsite migration (`#1386`), same-node placement (`#1392`), and non-lab controls (`#1393`). O3 live matrix and O4 scoped enablement remain. | Run the O3 live matrix on the exclusive lab: host-grown versus guest-device truth, restart/crash, lost-reply/ambiguous, device-pending retry, concurrent races, and CP `RetryPending` message disposition. Then make a separate O4 decision for `online-volume-resize` only. | Passing O3 evidence and the scoped O4 enablement or closure decision are recorded. Attach and NIC stay default-off until their own lanes pass. |
| [#1204](https://github.com/o3kio/chv/issues/1204) | `qualification-lane` | B4.1 create-time reservations (`#1364`) and default-off B4.2 live update path (`#1382`) merged. B4.3 non-lab prerequisites merged (`#1390`). Proto field is `live_compute_update_support = 24`. No B4.3 live run and no public token/UI/CLI exists. | Maintainers decide QP-3 and QP-6, and approve a bounded QP-1 internal enablement plus exclusive-lab B4.3 qualification run. Keep all live-compute gates default-off. | B4.3 nested-KVM evidence is accepted, the separate B4.4 enablement decision is recorded, and adopted slices meet acceptance criteria or are explicitly descoped. |
| [#1208](https://github.com/o3kio/chv/issues/1208) | `decision-needed` | Streamed image upload implementation merged. `#1344` requalification passed 176/176 on a clean locked build. `#1409` added UI component tests. Missing closure gaps are exclusive `/dev/kvm` boot and matching-node create, live `chv-stord` restart, non-local delete, live fault/race rows, browser upload, and cap/resumable/raw non-claims. | Maintainers decide between one bounded clean-lab closure-gap run and explicit acceptance of the residual limitations. Record the decision and non-claims in the issue. | Bounded gap evidence is merged, or a dated closure decision accepts the residual limitations. No broader claim beyond the proven upload path follows. |
| [#1213](https://github.com/o3kio/chv/issues/1213) | `qualification-lane` | Stopped-VM ISO media attach and boot-order edit implementation merged. Offline fixture builder and validator prep merged (`#1388`), but boot proof is not established. Both tokens remain default-off and unadvertised. | Use the `#1388` builder to produce a valid ISO fixture. Run the nested-KVM firmware enumeration and ordering proof, or record an explicit unsupported/no-op disposition for `boot-order-ordering`. Run direct-CP and installed-edge UI qualification, then separate token decisions. | Evidence or an accepted no-op limitation is merged, follow-ups for create-time parity and cloud-init editing are tracked, and separate enablement or hold decisions are recorded. |
| [#1244](https://github.com/o3kio/chv/issues/1244) | `tracker` | Next-generation Cloud Hypervisor (the VMM) control-plane roadmap epic. Child lanes remain open. The status block is stale against current heads, merged child pull requests, and plans. | Refresh the roadmap status block with current child states, baseline, and heads. Keep the tracking role and start no independent code lane. | Child capabilities and decisions are complete or explicitly descoped, and roadmap acceptance criteria are met. |
| [#1246](https://github.com/o3kio/chv/issues/1246) | `qualification-lane` | Migration mTLS implementation merged. The `#1399` limitation decision and spec amendments merged (`#1417`). Product fixes through `#1423` merged on baseline `2e593c41`. Prior W1.3 live reruns are partial or failed. Pin stays Cloud Hypervisor v53.0 with visible advisories. | Run one clean-lab qualification campaign on the fixed baseline for Core-managed shared-storage full-stack migration: success, cancel, failure, cleanup, and `#1396` retry paths. Complete archive provenance, fresh advisory/CVE and security regression, and independent review. Then make the conditional pin and advisory decision. | The W1.3 evidence, review, and closure checklist pass; maintainers either complete the conditional atomic pin move and advisory disposition or record an explicit accepted limitation. |
| [#1253](https://github.com/o3kio/chv/issues/1253) | `qualification-lane` | Direct-kernel boot implementation merged. Strong single-node evidence exists at an earlier commit. Post-hardening live legs, L2b snapshot/restore, a second image family, and cross-host migration remain. State is `[CODE-SUPPORTED, UNQUALIFIED]`. | Run the L2b full-stack snapshot/restore lane on current `main`, plus post-hardening lifecycle legs. Record a second image family or an explicit maintainer limitation. Run cross-host only after `#1246` and lab readiness. | Evidence or an explicit limitation disposition covers the remaining gaps. Cross-host migration requires a migration security review. |
| [#1255](https://github.com/o3kio/chv/issues/1255) | `deferred` | VFIO PCI passthrough is design-first and unstarted. It needs an ADR and IOMMU/device lab with high-risk disclosure. No implementation claim exists. | Record a not-planned disposition for the current program with a revisit trigger, or revisit after a named operator need and device lab exist. | The deferred disposition is recorded, or an ADR, implementation, and qualification complete after the named need and lab. |
| [#1256](https://github.com/o3kio/chv/issues/1256) | `decision-needed` | Performance profile slices 1–2 and slice-3b carrier/inventory exist (`#1369`, migration `0119`). Bounded 2 MiB evidence exists. Slice-2 1 GiB pool and projection gaps remain. Remaining slice-3 stages and slice-4 NUMA work are unimplemented. Tokens stay default-off. | Maintainers decide whether to approve a bounded remaining slice-3 implementation and qualification lane without displacing P0/P1 work. Schedule slice-2 requalification. Record separate token enablement decisions. | Adopted slices are qualified or explicitly descoped with limitations, and separate `hugepage-accounting` and `cpu-allocation` enablement decisions are recorded. |
| [#1257](https://github.com/o3kio/chv/issues/1257) | `deferred` | virtio-fs host directory shares are design-first and unstarted. They need an ADR for supervised `virtiofsd` lifecycle, sandboxing, allowlist, upgrade, and snapshot/migration compatibility. | Record a not-planned disposition for the current program with a revisit trigger, or revisit after a named operator need exists. | The deferred disposition is recorded, or an ADR, implementation, and qualification complete after the named need. |
| [#1261](https://github.com/o3kio/chv/issues/1261) | `deferred` | AMD SEV-SNP confidential VMs with IGVM are design-first and unstarted. They need AMD SNP hardware and firmware lab, an attestation product decision, and an ADR/qualification lane. | Record a not-planned disposition for the current program with a revisit trigger, or revisit after hardware and product decisions exist. | The deferred disposition is recorded, or an ADR, implementation, and qualification complete after hardware and product decisions. |
| [#1262](https://github.com/o3kio/chv/issues/1262) | `tracker` | Post-v53 Cloud Hypervisor feature tracking. Per-row dispositions are recorded: no row adopted, 11 deferred, and one won't-do. It stays open for the qualified re-pin decision. No independent code lane exists. | Keep tracking only. Revisit row dispositions only after the qualified `#1246` re-pin decision. | A qualified re-pin decision is recorded and every row disposition matches its acceptance criteria. |
| [#1345](https://github.com/o3kio/chv/issues/1345) | `decision-needed` | CSP and nginx-scope fixes merged (`#1356`, `#1361`). Same-origin console WebSocket smoke merged (`#1408`). The binary `[http_tls]` path serves basic UI and API. No live nginx-free serial-console or boot-log proof exists. The `#1345` limitation proposal merged as a draft (`#1389`). | Maintainers decide between the Option A live direct-binary `[http_tls]` proof plan and explicit acceptance of the Option B/C documented limitation. Update acceptance criteria and docs. Do not use `:8444` or a new node port. | The decision and matching acceptance-criteria or docs update are merged. For Option A, live proof evidence is also merged. |
| [#1348](https://github.com/o3kio/chv/issues/1348) | `qualification-lane` | Managed console and boot-log relay merged (`#1372`) behind a default-off gate. Signing keys are manual and missing keys fail closed. State is `[CODE-SUPPORTED, UNQUALIFIED]`. Browser smoke merged (`#1408`). ADR-058 is proposed only. | Decide console signing-key provisioning and rotation plus the ADR-058 per-node trust direction. Run the live single-host Unix-socket and multi-host mTLS matrix: ticket/authz/revocation/rotation cases, old-agent refusal, drain/backpressure, limits, audit, and no-`:8444` exposure proof. | Live evidence, security/authz review, and the maintainer claim or enablement decision are recorded. The relay stays default-off until separate enablement. |
| [#1350](https://github.com/o3kio/chv/issues/1350) | `qualification-lane` | Node enrollment implementation merged (`#1371`, CP `0117`). State is `[CODE-SUPPORTED, UNQUALIFIED]`. ADR-058 and Phase 4 console trust, WebUI CSR migration, and legacy retirement are proposed or pending. No fresh-host two-node live evidence exists. | Run a fresh-host two-node nested-KVM campaign for the WebUI bundle and CLI one-liner flows, refusal matrix, zero-interruption checks, packaging, and upgrade. Obtain a maintainer and security disposition on ADR-058 Phase 4. | Live evidence and Phase 4/follow-up dispositions are recorded with security/authz and maintainer approval. Multi-host support remains unqualified until the E13 gate. |
| [#1396](https://github.com/o3kio/chv/issues/1396) | `close-after-verification` | Product fixes merged through `#1423` on baseline `2e593c41`: `#1404`, `#1412`, `#1415`, `#1418`, `#1419`, `#1421`, `#1422`, and `#1423`. Earlier live reruns (`#1411`, `#1414`) are partial or failed, not qualification. | Run one clean-lab verification campaign on `2e593c41` or a batch head for completed-source migration back, retry after pre-send cleanup, and malformed or mismatched tombstone refusal. Fix any new defect on the batch branch with a regression test and rerun. Open one consolidated evidence pull request with `Closes #1396`. | A clean-baseline passing evidence pull request is merged with independent review and the issue records the closure decision. |
| [#1416](https://github.com/o3kio/chv/issues/1416) | `decision-needed` | Follow-up from `#1399` item 2. No supported `receiver_url` carrier exists in `chvctl` or the backend-for-frontend (BFF). The `#1399` decision authorizes no code change. A carrier needs a reviewed additive contract, proto, CLI, and BFF plan preserving authority, TLS, D-CL7, and default-off gates. | Maintainers decide whether to approve a reviewed carrier implementation plan or record it as a documented limitation and close it as deferred. If approved, implement additively with tests and high-risk review. | The maintainer disposition is recorded. If approved, the reviewed plan, implementation, and tests merge with `Closes #1416`. No `local_precopy` qualification claim follows. |

## Related documents

- [Contributing and pull request workflow](../../CONTRIBUTING.md)
- [Agent operating rules](../../AGENTS.md)
- [Claim approval and qualification plan](../plans/2026-12-30-claim-approval-and-qualification-plan.md)
- [Wave 12 qualification plan](../plans/2026-12-31-wave12-nonqualified-qa-qualification-plan.md)
- [Test evidence tiers](../dev/test-evidence-tiers.md)
