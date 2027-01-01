# Wave 12 — qualification plan for code-supported but unqualified open issues (2026-12-31)

**Status:** planning and governance document only. This record reconciles the open-issue inventory, priority lanes, executable qualification
procedures, evidence requirements, stop conditions, and non-claims for CHV capabilities that are code-supported but not qualified. It changes no
production code, proto/generated Rust, migration, capability token, advertisement, default-off gate, installer behavior, qualification claim,
approval, enablement, issue closure, VMM pin, release status, or release tag. No live lab/KVM/host-mutating qualification command was run to
produce it.

**Status reconciliation (2027-01-01):** Current baseline is
`origin/main@859136fc` (merge of PR `#1429`), which includes PR `#1428`
[Q1/W1.3 live qualification evidence](../evidence/migration-tls-q1-qualification-1efaf7d0.md)
on tested product baseline `1efaf7d0` and PR `#1427` clean-install
control-plane firmware fix. The `#1428` evidence records live PASS for the
exercised narrowed Core-managed shared-storage Q1 scope, but W1.3/Q1 is **NOT
QUALIFIED / D1 STOP/PENDING** because G1 approver dispositions for
unexecuted/residual items, G2 independent high-risk review plus
security/data-protection approver acceptance, G3 maintainer approval, and the
D1 pin/advisory decision (including advisory-discharge plan §5 exit criteria)
are pending; see the
[D1 decision request](2027-01-01-1246-d1-approval-decision-request.md).
`#1396` closed 2027-01-01 within its own scope (`#1426` fresh `1efaf7d0`
evidence; `#1427` QFB firmware fix). The next step for Lane 1/Q1 is the
G1/G2/G3/D1 decision path, not a default full-stack rerun. Dated 2026-12-31
statements below are preserved as historical context; this 2027-01-01 state
and the [issue closure ledger](../governance/ISSUE_CLOSURE_LEDGER.md) control.

**Baseline:** `origin/main@f4ada4ae` (historical post-merge baseline when this
plan was written; the original 2026-12-31 inventory was drafted against
`origin/main@edd5bb6a`, `Merge pull request #1391 from o3kio/fix/1246-migration-projection-state`,
and that historical baseline is preserved here). That baseline includes merged
PRs `#1380` (W1.1/W1.2), `#1404`/`#1405`/`#1406` (fixes for `#1396`–`#1398`),
and `#1412`/`#1415` follow-ups; open issue/PR state was checked on 2026-12-31.
Current baseline `859136fc` adds `#1425` (product fixes through `1efaf7d0`),
`#1426` (`#1396` closure), `#1427`, and `#1428`. Open PRs are not merged work.
Committed migration heads: Core
`0020_iso_media_boot_order_operations.sql`, Control plane `0120_volume_attachment_identity.sql` (`0117` #1350, `0118` #974, `0119` #1256, `0120`
attachment identity), Monitoring `0002_checks.sql`, nwd-core `0003_add_peer_vteps_column.sql`. Any future migration takes the then-next free
slot after re-reading heads; no slot is reserved here and no historical migration may be edited.

**Release truth ([`docs/release/status.yaml`](../release/status.yaml)):** stable `v0.3.0`, candidate `v0.4.0-rc.23`, Stage C window open since
2026-12-18 (earliest possible close 2027-01-08), `qualified: false`. Multi-host is `[CODE-SUPPORTED, UNQUALIFIED]`; single host is the only
qualified/supported envelope. Cloud Hypervisor remains pinned to v53.0 (`448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc`) with
the recorded advisory exposure and the [#1246 v53 advisory-discharge plan](2026-12-29-1246-v53-advisory-discharge-plan.md) in force. Candidate
v54.2 (`987a2323621bdde5c13db1e53a5f69796d862eb0d44530713aca890e91af7f02`) is a custom patched build, not upstream release qualification, and is
not pinned or qualified. `#1050` remains OPEN/NO-GO.

**Authoritative inputs:** the [claim approval and qualification plan](2026-12-30-claim-approval-and-qualification-plan.md) (claim vocabulary,
G0–G4 gates, Q0–Q11 lanes, hard rules),
[gap-closure and implementation-progress plan](2026-12-30-gap-closure-and-implementation-progress-plan.md),
[W2/W3 live qualification preparation, runbooks, and Phase 4 decision brief](2026-12-30-w2-w3-qualification-prep.md),
[#1345 nginx-free serial-console limitation proposal](2026-12-30-1345-nginx-free-serial-console-limitation-proposal.md),
[ADR-058](../specs/adr/058-console-trust-and-enrollment-hardening.md), the checked 2026-12-31 issue bodies/comments, and linked evidence/lab
docs below. Where an issue status block or older plan is stale, live issue state and the current baseline win.

## 1. Scope, non-claims, and hard boundaries

This plan defines **what must be executed, observed, and reviewed** to turn a named code-supported open issue into a qualified or explicitly
limited disposition. It qualifies, approves, enables, and closes nothing.

1. **No qualification from code, unit/integration tests, partial runs, or unmerged worktrees.** Automated tests are prerequisites, not live
   results.
2. **Preserve evidence and failures.** Record exact commit/tree, host/kernel, `/dev/kvm`, package/binary sha256, commands, timestamps, raw
   outputs, pass/fail totals, attempt history, host-guard before/after, and archive checksums. Do not patch a binary, harness, DB, witness, or
   evidence file to force a pass.
3. **High-risk changes require disclosure and independent review.** Data-loss paths, isolation/sandboxing, mTLS/authz, lifecycle authority,
   migrations, privilege grants, and console/auth transport need linked disclosure, rollback path, and independent read-only review to
   `NO FINDINGS` (or recorded findings disposition) before approval.
4. **Default-off gates stay off until separate enablement approval:** `online-volume-resize`, `online-volume-attach`, `online-nic-attach`,
   `boot-order-ordering`, `iso-media-attach`, `cpu-allocation`, live-compute tokens/flags, and the managed console/boot-log relay remain
   default-off or unadvertised. Qualification does not enable them.
5. **Do not weaken boundaries to make a claim pass:** no `--seccomp false`, `log`, or `errno` qualification, no plaintext migration fallback,
   no `:8444` exposure or new node port, no `jwt.secret` distribution or hidden `/etc/chv/jwt_secret`, no CP-minted node private keys, and no
   silent downgrade of migration/bootstrap/console trust.
6. **Single live `/dev/kvm` lab slot.** Live/nested-KVM legs may not run concurrently without explicit exclusive `/dev/kvm` and deployment-root
   coordination. Build with the standard `cargo build --release --workspace --locked` profile; host workarounds or lockfile normalization are not
   qualification.
7. **Truthful closure and wording.** Keep issues open while evidence, review, enablement decisions, or limitation records are missing. Use
   `Refs #<issue>`/`Part of #<issue>` unless closure is explicitly approved.

## 2. Open-issue inventory by qualification status (checked 2027-01-01)

Current GitHub state (checked 2027-01-01): `#1395`, `#1396`, `#1397`, `#1398`,
and `#1399` are **CLOSED**; `#1396` closed 2027-01-01 on fresh `1efaf7d0`
evidence (`#1426`) with `#1427` fixing the clean-install CP-role firmware
defect found by the QFB campaign. PR `#1428` merged the Q1/W1.3 evidence on
`1efaf7d0`: exercised narrowed Core-managed shared-storage scope PASS, but
W1.3/Q1 is **NOT QUALIFIED** pending G1 approver dispositions, G2
review/security acceptance, G3 maintainer approval, and D1. Unless a row
states otherwise, listed issues remain **OPEN**. The historical inventory
below was originally drafted against baseline `edd5bb6a` before
`#1404`/`#1405`/`#1406` merged; rows `#1395`–`#1399` are reconciled to the
2027-01-01 state. "Code-supported" means production code is merged and wired
(possibly gated off); it does **not** mean qualified,
approved, enabled, or released.

| Issue | Current code-supported truth | Qualification status / remaining gap |
|---|---|---|
| [#1395](https://github.com/o3kio/chv/issues/1395) | P0 bug: shared-storage migration completes but NFS lease witness stays at source generation/epoch while CP/cache show destination epoch (spec §5.6 literal invariant mismatch). | **Closed 2026-12-31**; fix merged in [PR #1405](https://github.com/o3kio/chv/pull/1405) on baseline `f4ada4ae`; partial live verification [#1411](https://github.com/o3kio/chv/pull/1411) passed shared-storage witness-promotion/source-hint-retirement checks within executed scope, not qualification. Superseded in part by `#1428` Q1/W1.3 evidence on `1efaf7d0` (exercised narrowed scope PASS; W1.3/Q1 NOT QUALIFIED pending G1/G2/G3/D1). |
| [#1396](https://github.com/o3kio/chv/issues/1396) | P0 bug: destination retry returns `MIGRATION_DEST_CONFLICT` after completed source or foreign cleaned pre-send staging tombstone. | **Closed 2027-01-01** within its own scope; product fixes merged in [PR #1404](https://github.com/o3kio/chv/pull/1404) plus follow-ups [#1412](https://github.com/o3kio/chv/pull/1412)/[#1415](https://github.com/o3kio/chv/pull/1415); fresh `1efaf7d0` live verification merged in [#1426](https://github.com/o3kio/chv/pull/1426) ([evidence](../evidence/migration-1396-retry-live-1efaf7d0.md)); [#1427](https://github.com/o3kio/chv/pull/1427) fixed clean-install CP-role firmware provisioning found by the QFB campaign. W1.3/Q1 retry/failure paths were exercised in `#1428` (narrowed scope; not qualified pending G1/G2/G3/D1). |
| [#1397](https://github.com/o3kio/chv/issues/1397) | P0 data-protection bug: cleaned staging soft-deletes VM but removes attachment index rows, causing `chv-agent` startup integrity crash loop. | **Closed 2026-12-31**; fix merged in [PR #1404](https://github.com/o3kio/chv/pull/1404) on baseline `f4ada4ae` (supersedes closed unmerged [PR #1402](https://github.com/o3kio/chv/pull/1402)); partial live verification [#1411](https://github.com/o3kio/chv/pull/1411) passed pre-send cleanup/agent-restart integrity within executed scope, not qualification. Superseded in part by `#1428` Q1/W1.3 evidence on `1efaf7d0` (exercised narrowed scope PASS; W1.3/Q1 NOT QUALIFIED pending G1/G2/G3/D1). |
| [#1398](https://github.com/o3kio/chv/issues/1398) | P1 bug: host without `8021q` fails nwd VLAN creation while inventory still advertises VLAN capabilities and remains schedulable; pre-send migration fails. | **Closed 2026-12-31**; product fix merged in [PR #1406](https://github.com/o3kio/chv/pull/1406) (gates VLAN advertisement and preflight on `8021q` support) on baseline `f4ada4ae`; partial live verification [#1411](https://github.com/o3kio/chv/pull/1411) passed node3 capability withholding/synchronous refusal within executed scope, not qualification. Node3 `8021q` module remains a lab-environment prerequisite for any W1.3 rerun. |
| [#1399](https://github.com/o3kio/chv/issues/1399) | P0 decision-resolved: Core-managed nodes refuse pause-first `local_precopy` (`tcp:`/`unix:`), legacy authority is fenced for multi-host, no supported `receiver_url` CLI/BFF carrier. | **Closed 2026-12-31** with the maintainer-approved limitation/scope disposition ([decision comment](https://github.com/o3kio/chv/issues/1399#issuecomment-8266932078), approver `senolcolak`): Core-managed pause-first `local_precopy` is out of current Core-managed qualification scope, `local_precopy` `tcp:` TLS remains separately unqualified/blocked with no encrypted-migration claim, and it is not a prerequisite for shared-storage qualification/#1246 closure/pin. PR #1401 merged; authoritative ADR-056 §11 / cluster spec §14 item 6 / contract §3.5/§11 item 6 amendments are recorded in the 2026-12-31 docs PR. Open follow-up [#1416](https://github.com/o3kio/chv/issues/1416) tracks the `receiver_url` CLI/BFF carrier; no capability qualified. |
| [#1246](https://github.com/o3kio/chv/issues/1246) | Migration mTLS implementation merged; pinned v53.0 advisory exposure; patched v54.2 candidate custom. | `[CODE-SUPPORTED, UNQUALIFIED]`; `#1428` merged Q1/W1.3 evidence on `1efaf7d0` (exercised narrowed Core-managed shared-storage scope PASS) but G1 approver dispositions, G2 review/security acceptance, advisory-discharge exit criteria, G3 maintainer approval, and D1 conditional pin decision remain open. P0 first decision lane. |
| [#1350](https://github.com/o3kio/chv/issues/1350) | Enrollment implementation merged (#1371, CP `0117`); joined nodes keep console disabled and no `jwt.secret`. | No real-host two-node qualification; Phase 4 per-node console trust, WebUI CSR migration, legacy retirement pending. `[CODE-SUPPORTED, UNQUALIFIED]`. |
| [#1348](https://github.com/o3kio/chv/issues/1348) | Managed console/boot-log relay merged (#1372), default-off, manual key provisioning, fail-closed without keys. | `[CODE-SUPPORTED, UNQUALIFIED]`; live single/multi-host matrix, authz/rotation/exposure proof, independent review pending. |
| [#1345](https://github.com/o3kio/chv/issues/1345) | CSP/nginx-scope fixes merged (#1356/#1361); binary `[http_tls]` basic UI/API capable. | Open; nginx-free serial-console proof not captured. Limitation proposal exists, not accepted. |
| [#974](https://github.com/o3kio/chv/issues/974) | Option A never-materialised boot-volume reclamation merged (#1370, CP `0118`), high-risk review done. | Unit/integration only; full-stack data-loss/reclamation matrix, crash/idempotency/rollback, data-protection approval pending. |
| [#1256](https://github.com/o3kio/chv/issues/1256) | Slices 1–2 implemented with bounded 2 MiB evidence; slice 3b carrier merged (#1369, CP `0119`); `cpu-allocation` default-off/unadvertised. | Not fully qualified; 1 GiB hugepages, parallel-start projection gap, remaining slices 3/4 implementation, cross-node after #1246. |
| [#1204](https://github.com/o3kio/chv/issues/1204) | B4.1 create-time reservations merged (#1364); B4.2 implementation merged (#1382, default-off internal live-compute path); B4.3 non-lab prerequisites merged (#1390); proto field is `NodeInventory.live_compute_update_support = 24`. | Not qualified; B4.3 nested-KVM qualification, QP-3/QP-6 maintainer decisions, and separate B4.4 enablement pending; default-off gates not qualification. |
| [#1203](https://github.com/o3kio/chv/issues/1203) | Offline path merged (#1226); online path merged (#1231) behind default-off gates; durable attachment identity store/CP migration `0120` merged (#1381); CP attach/resize callsite identity migration/replay/terminal refusal merged (#1386); same-node VM placement merged (#1392); non-lab scoped resize controls merged (#1393); bounded diagnostics/evidence exists. | Resize remains scoped candidate only; attach/NIC unqualified; all three tokens default-off/unadvertised; remaining O3 live matrix and separate O4 scoped enablement decision pending. |
| [#1208](https://github.com/o3kio/chv/issues/1208) | Streamed image upload implemented; #1344 requalification 176/176 PASS on clean locked build. | Open for closure gaps: exclusive `/dev/kvm` boot/matching-node create, live stord restart, non-local delete, live fault/race rows, UI/browser upload, cap/resumable/raw non-claims. |
| [#1213](https://github.com/o3kio/chv/issues/1213) | Stopped-VM ISO media attach/boot-order implementation merged; DAC/UI flow passed; offline ISO fixture builder/validator prep merged (#1388, structural only); both tokens default-off/unadvertised. | Structural fixture prep is not boot proof; standalone firmware boot and boot-manager ordering proof or explicit unsupported/no-op record, direct-CP/edge UI qualification, enablement decisions pending. |
| [#1253](https://github.com/o3kio/chv/issues/1253) | Direct-kernel implementation merged; strong single-node lifecycle/restart evidence; #1302 fixes merged. | `[CODE-SUPPORTED, UNQUALIFIED]`; L2b snapshot/restore requalification, second genuine family or limitation, post-hardening legs, cross-host after #1246 pending. |
| [#480](https://github.com/o3kio/chv/issues/480) | Partial lab/entry-smoke/three-node observations only; offline nested-lab harness/scenario/evidence-prep slices merged (#1379/#1383/#1387). | Offline tooling is not qualification/run evidence; no live repeatable 3-/5-node matrix or live-migration/storage/network/fabric/failure/chaos coverage. |
| [#866](https://github.com/o3kio/chv/issues/866) | Core-managed stopped-volume snapshot/clone and running-VM hardening merged; E04 evidence partial. | Running-VM nested-KVM, agent-kill/restart, cross-node/3-/5-node lanes, paused-marker disposition pending. |
| [#869](https://github.com/o3kio/chv/issues/869) | Interim NFS class implementation and partial three-host evidence merged. | `[CODE-SUPPORTED, UNQUALIFIED]`; nonzero-fsid/portable identity, multi-node lease race, cross-host attach, real-VMM `write_unfenced` pending. |
| [#870](https://github.com/o3kio/chv/issues/870) | Offline local→NFS migration implementation and hermetic tests merged. | Runtime 3-node copy/re-attach/start, 5-node capacity, kill/restart chaos pending; depends on #869 and lab. |
| [#871](https://github.com/o3kio/chv/issues/871) | Core migration substrate/legacy shared-storage lab evidence partial; P7-5/P7-6 CP orchestration/re-home open; #1246 qualification pending G1/G2/G3/D1. | Not fully qualified; `#1428` exercised narrowed Core-managed shared-storage scope PASS but `#1246` remains unqualified; matrix after #1246, #869/#870, lab, P7-5/P7-6; no encrypted-migration claim covers unqualified paths. |

Related open tracking/context issues: [#1262](https://github.com/o3kio/chv/issues/1262) (no row adopted),
[#1050](https://github.com/o3kio/chv/issues/1050) (OPEN/NO-GO), [#1244](https://github.com/o3kio/chv/issues/1244),
[#1193](https://github.com/o3kio/chv/issues/1193), and [#875](https://github.com/o3kio/chv/issues/875) are not qualification claims.

## 3. Priority lanes, dependencies, and exclusivity

Ordered lanes use the claim plan's Q-lane names for consistency:

1. **Lane 0 — post-W1.3 fix reconciliation and live qualification (P0): `#1395`–`#1398`.** Resolved and closed: W1.1/W1.2 fixes merged in `#1380`;
   product fixes for `#1395`–`#1398` merged in `#1404`/`#1405`/`#1406` with `#1412`/`#1415` follow-ups; `#1395`/`#1397`/`#1398` closed 2026-12-31;
   `#1396` closed 2027-01-01 on fresh `1efaf7d0` evidence (`#1426`) with QFB firmware fix `#1427`. Lane 0's former live rerun prerequisite on W1.3
   was exercised in the `#1428` Q1 campaign; remaining unexecuted Lane 0/S21 items are listed in the D1 decision request for approver disposition.
2. **Lane 1 — W1.3/Q1 (`#1246`/`#1262`, with `#1399` decision resolved).** P0 first decision lane; prerequisite for cross-host claims (`#1253`, `#1256`,
   `#871`, `#1050` rows 5/6). The `#1428` Q1/W1.3 evidence on `1efaf7d0` records exercised narrowed Core-managed shared-storage scope PASS, but W1.3/Q1
   is **NOT QUALIFIED** pending G1 approver dispositions, G2 review/security acceptance, advisory-discharge plan §5 exit criteria disposition, G3
   maintainer approval, and D1; see the [D1 decision request](2027-01-01-1246-d1-approval-decision-request.md). #1399 is resolved/closed by the
   approved 2026-12-31 limitation/scope disposition; `local_precopy` `tcp:` remains separately unqualified/blocked and not a prerequisite.
3. **Lane 2 — W2/Q2 (`#1350`).** Two-node online enrollment live qualification; depends on clean candidate/packages and exclusive lab. Phase 4
   per-node console trust/CSR/legacy retirement coordinates with Lane 3; joined-node console remains unavailable until Phase 4 is accepted.
4. **Lane 3 — W3/Q3 (`#1348`/`#1345`).** Managed console/boot-log live matrix and nginx-free serial-console proof or explicit limitation
   disposition. Depends on Lane 2 for joined-node/per-node trust shape if multi-node console is exercised.
5. **Lane 4 — W4/Q4 (`#974`).** High-risk data-protection reclamation full-stack qualification; data-protection approver required.
6. **Lane 5 — other qualification-gated issues, P1 then P2:** `#1256` (Q5), `#1204` (Q6), `#1203` (Q7), `#1208` (Q8), `#1213` (Q9), `#1253`
   (Q10), then Q11 `#480`/`#866`/`#869`/`#870`/`#871`. P2 implementation must not displace P0/P1 qualification; `#1256` slice-3/4 work, `#1204`
   B4.3/B4.4, and separate enablement decisions still need approval.
7. **Resolved decision lane — `#1399`.** Non-lab maintainer decision completed 2026-12-31 (approver `senolcolak`, [decision comment](https://github.com/o3kio/chv/issues/1399#issuecomment-8266932078)):
   accepted limitation/scope disposition effective with the authoritative ADR-056/cluster-spec/contract amendments in the 2026-12-31 docs PR;
   #1399 closed, #1416 open follow-up for `receiver_url`. No gate weakening or reinterpretation; no capability qualified.

**Exclusivity:** one live `/dev/kvm` leg at a time across all lanes; non-lab docs/decision/review/test/implementation work may parallelize. No
live leg without lab-slot reservation and before/after host guard; no evidence transfers between candidates, hosts, or tags.

## 4. Shared execution contract and evidence package

- **Candidate/artifacts:** clean worktree at named commit; record commit/tree, branch/PR, standard locked release build, toolchain,
  packages/binaries and sha256. Record nested-KVM nodes/roles/kernel/CPU/module facts, `/dev/kvm`, deployment roots, install path, and host
  guards. No uncommitted patches, diagnostic `--seccomp false`, temporary lockfile tweak, or hidden config workaround; preserve
  failed/wrong-table/refusal captures.
- **Host guard/raw evidence:** capture host identity/KVM, service PIDs/start times/restarts/active state, processes/listeners, config/PKI/edge
  hashes/mtimes, and data-tree presence/modes before/after. Record every command and raw stdout/stderr/exit status; mark missing captures
  explicitly. Keep raw artifacts outside the repo under a unique run root with manifest/checksums (`SHA256SUMS` or equivalent), archive path, and
  referenced host guards; evidence docs under `docs/evidence/` link exact candidate, commands, outcomes, failures, and archive provenance.
  Missing provenance is a residual requiring explicit approver disposition.
- **Secret scans:** counts only for secret values/tokens/private keys; cover `/etc/chv`, `/var/lib/chv`, temp roots, logs/journal, audit/DB
  dumps, evidence, process args, browser/edge logs as applicable.
- **Gates/review/stop:** complete G0–G4 per the claim plan and its claim record template. Common stop conditions: candidate/artifact mismatch;
  missing exclusive lab/host guard; any boundary weakening (seccomp, plaintext, `:8444`/new port, `jwt.secret`, CP-held node key, authority
  bypass); secret leak; failed required leg; missing independent review; undispositioned evidence gap. Stop, preserve, record, do not patch to
  pass.

## 5. Lane procedures, evidence, stop conditions, and non-claims

### 5.1 Lane 0 — post-W1.3 fixes and live qualification: #1395–#1398

**Prerequisites and 2027-01-01 state:** W1.1/W1.2 are resolved by merged PR `#1380`; product fixes for `#1395`–`#1398` are merged in
`#1404`/`#1405`/`#1406` with `#1412`/`#1415` follow-ups; `#1395`/`#1397`/`#1398` closed 2026-12-31; `#1396` closed 2027-01-01 on fresh
`1efaf7d0` live verification (`#1426`) with `#1427` fixing the clean-install CP-role firmware defect found by the QFB campaign. The `#1428`
Q1/W1.3 evidence on `1efaf7d0` exercised destination failure/cleanup/retry within the narrowed scope (PASS for exercised scope, NOT
QUALIFIED pending G1/G2/G3/D1); remaining unexecuted Lane 0/S21 items need approver disposition. Node3 `8021q` remains lab-environment setup
for any bounded rerun; inventory must not lie. Historical note: PR `#1402` was closed unmerged and superseded by `#1404`; future fix PRs are
not merged evidence until reviewed and merged.

**Procedure:** the original 2026-12-31 plan called for reproducing each defect on a clean dedicated lab/regression harness, merging reviewed
fixes/dispositions (#1395 witness/cache agreement; #1396 reviewed completed-source/foreign-cleaned-tombstone disposition; #1397 consistent
cleaned-staging tombstone/attachment projections; #1398 capability probe/preflight), and running regression/upgrade/immutability tests. That
product-fix stage is complete (`#1404`/`#1405`/`#1406` with `#1412`/`#1415` follow-ups; `#1395`/`#1397`/`#1398` closed 2026-12-31; `#1396`
closed 2027-01-01 via `#1426`). The former remaining rerun was executed by the `#1428` Q1/W1.3 campaign for the exercised narrowed scope;
remaining unexecuted Lane 0/S21 items are listed in the
[D1 decision request](2027-01-01-1246-d1-approval-decision-request.md) for disposition, and no default additional rerun is scheduled. Record
node3 module remediation separately from product behavior.

**Evidence:** merged fix PRs/commits (`#1404`/`#1405`/`#1406` and follow-ups `#1412`/`#1415`), disclosures, independent reviews, tests,
clean fixed-baseline candidate/host guard, preserved defect reproductions, `#1426` `#1396` evidence, and the `#1428` Q1/W1.3 evidence
package with fresh post-fix CP lease row/cache/witness/staging/attachment/agent-restart/migration outputs and no DB/evidence patching.
`#1411`/`#1414` remain partial/failed rerun evidence, not qualification; Q1 qualification awaits G1/G2/G3/D1.

**Stop:** fix weakens single-writer/authority/provenance, deletes evidence/provenance rows, hides missing attachments only in tests, advertises
VLAN capability without runtime support, or leaves stale-tombstone reuse unsafe; test failure or missing review.

**Non-claims:** this plan fixes nothing; open PRs are not approvals; node3 module setup is not a product fix; no W1.3 qualification from unit
tests.

### 5.2 Lane 1 — W1.3/Q1: #1246/#1262

**Prerequisites and 2027-01-01 state:** Lane 0 product fixes merged (`#1404`/`#1405`/`#1406` with `#1412`/`#1415` follow-ups;
`#1395`/`#1397`/`#1398` closed 2026-12-31; `#1396` closed 2027-01-01 via `#1426`; `#1427` clean-install CP-role firmware fix); clean fixed
baseline `1efaf7d0` contained `#1355`/`#1362`/`#1368`/`#1380`/`#1391` and current stack. PR `#1428` merged the Q1/W1.3 campaign on
`1efaf7d0`: exercised narrowed Core-managed shared-storage scope PASS, NOT QUALIFIED pending G1 approver dispositions, G2 review/security
acceptance, advisory-discharge plan §5 exit criteria disposition, G3 maintainer approval, and D1. v54.2 candidate provenance/build/review
acceptance or alternative upstream tuple remains a maintainer decision; v53.0 and advisory-discharge plan remain until conditional approval;
#1399 limitation/scope disposition approved/effective 2026-12-31 with authoritative amendments; exclusive lab for any bounded rerun.

**Procedure:** follow [claim plan](2026-12-30-claim-approval-and-qualification-plan.md) Q1 and 2026-12-30 lab gaps. The required production-default
`chvctl → BFF → CP → agent → stord/nwd` full-stack Core-managed `shared_storage_memory` matrix (CP preflight before journaling, successful
cutover, cancel, destination pre-send failure/cleanup/retry, lease/witness/CP/cache agreement, cleanup/reaper, stale-source/wrong-CA refusal,
rotation/CSR/advertise ordering, no plaintext/seccomp weakening, no side effects on refusal; dedicated real cross-host D-CL7 TLS leg with
packet/plaintext-canary checks and isolation-absent refusal; archive/host-guard provenance or residual dispositions; fresh advisory/CVE
snapshot and exact-candidate security-regression evidence; independent review) was executed in `#1428` except explicitly listed unexecuted/
residual items. Complete the [D1 decision request](2027-01-01-1246-d1-approval-decision-request.md) (G1/G2/G3/D1 and advisory-discharge exit
criteria); request a bounded rerun only if review rejects the evidence or requires a post-`#1427` candidate; only then request conditional
atomic pin decision.

Per the approved 2026-12-31 #1399 limitation/scope disposition, `local_precopy` `tcp:` TLS remains separately unqualified/blocked per amended
ADR-056 §11, cluster spec §14 item 6, and contract §3.5/§11 item 6 with no encrypted-migration claim; shared-storage evidence does not substitute,
and the separate `local_precopy` leg is not a prerequisite for Core-managed shared-storage qualification, #1246 closure, or a conditional pin
decision. `unix:` legacy behavior remains unchanged/unqualified; end-to-end `unix:` CLI/BFF proof remains blocked by the `receiver_url` carrier
gap tracked in open follow-up #1416 and out of current scope unless separately decided and implemented. Any future Core-managed `local_precopy`
support or encrypted-migration claim for that path requires a separate ADR/security decision and separately recorded evidence.

**Evidence:** exact candidate/tree/hashes including v54.2 provenance, host guards, full-stack and D-CL7 logs/markers/captures, TLS/plaintext
scans, refusal/rotation/ordering/cleanup outputs, preserved failures, archive checksums, fresh advisories/security evidence, independent review,
G0–G3 records. If any gate fails, stop and keep v53.0.

**Stop:** seccomp/plaintext/TLS/boundary weakening; missing full-stack or real cross-host D-CL7 leg; missing advisory/CVE recheck or independent
review; claiming beyond or contradicting the approved #1399 limitation/scope disposition (including treating the limitation or shared-storage
evidence as qualifying `local_precopy` `tcp:` or as an encrypted-migration claim for it); failing leg; provenance residual without approved disposition.

**Non-claims:** no pin move/advisory closure/encrypted-migration claim/`#1262` row adoption/#1246 closure from this plan or prior partial labs;
v54.2 not qualified; fail-closed/negative runs are not passing qualification.

### 5.3 Lane 2 — W2/Q2: #1350 node enrollment

**Prerequisites:** release packages/tarball with join helper and migration `0117`; fresh two-node (optional third) lab; isolated management
network; exact candidate/artifacts/host guards; planned CP upgrade/migration `0117` under documented release restart, never per add-host; clean
baseline. Default installers still require manual console key provisioning; joined nodes start `console_enabled=false` with no `jwt.secret`
/hidden jwt file; verify packaged `scripts/quick-install.sh` join-flag path as packaged.

**Procedure:** execute both protocols from [W2/W3 prep](2026-12-30-w2-w3-qualification-prep.md) §3.3–§3.4: (A) WebUI Add host → one-time bundle →
fresh-node install/join → ready; (B) `chvctl node join-token create/list/revoke` → prompt-safe one-liner verified download/install → token-only
CSR `JoinNode` → ready. Run invitation/token lifecycle/refusal matrix (cancel/reissue, expiry, max-uses, revocation,
wrong/cancelled/tombstoned/legacy token, concurrent single-winner, CSR/advertise/wrong-node mismatch, refusal consumes no token/no orphan
credential) and zero-interruption checks: existing CP/agent/stord/nwd/nginx PIDs/start times/restarts unchanged; continuous API/health/console
probes succeed; no existing config/cert/nginx change, CP migration/offline SQLite write/nginx reload/long write-lock stall; fresh-node preflight
refuses existing CHV host before mutation. Verify no `jwt.secret` in bundle/config/DB/logs/audit/command lines, no hidden `/etc/chv/jwt_secret`,
no CP-made node private key, no fixture/current-node key transfer, no new node port, joined-node console unavailable, strict certificate-class
compatibility, audit/metric logs, upgrade/packaging smoke (`.deb`/`.rpm`/tarball/quick-install). Record Phase 4 follow-up without claiming it
qualified.

**Evidence:** pre/post host guards, listener/process snapshots, exact commands/outputs for both flows/refusals, secret scans (counts only, zero
leaks), migration/pin/upgrade outputs, package hashes, preserved failures, archive manifest, independent security/authz review, G0–G3 records.

**Stop:** secret/key leak or hidden jwt material; CP-held node private key; existing-host mutation; CP/edge interruption; per-add-host
migration/restart; unknown token accepted; refusal consumes token with orphan credential; new node port; joined-node console claim; missing
review; packaging/upgrade failure.

**Non-claims:** no real-host qualification from merged PR/tests; no joined-node console or multi-host support claim; no Phase 4
trust/CSR/legacy-retirement approval; WebUI Option B bootstrap compatibility remains open.

### 5.4 Lane 3 — W3/Q3: #1348/#1345 console and boot-log relay

**Prerequisites:** clean candidate with #1348 relay and #1345 CSP/nginx fixes; manual CP Ed25519 signing key and agent verification keys per docs
(installers do not auto-provision; missing keys fail closed); lab CP-only role plus compute node(s) with existing agent mTLS `:9443`/UDS;
exclusive lab; no `:8444` exposure/new port.

**Procedure:** execute [W2/W3 prep](2026-12-30-w2-w3-qualification-prep.md) §4.2–§4.8: single-host browser/CLI console and boot-log over local
agent UDS through installed edge and direct CP `[http_tls]`; multi-host browser→BFF→`NodeClientPool`→agent mTLS `:9443` console/boot-log on
separate node including unreachable-node fail-closed `503 CONSOLE_ROUTE_UNAVAILABLE`; full ticket/authz/rotation/revocation matrix
(missing/wrong/malformed keys, key mismatch, HS256 rejection, audience/subject/node mismatch, expiry/leeway, missing/replayed `jti`, path node
mismatch, non-owner/non-admin authz, old agent/no `:8444` fallback, per-node credential revocation, planned signing-key rotation/rollback
cutover, legacy direct mode default-off/negative boundary); limits/drain/backpressure/idle/scrollback/boot-log
bounds/traversal/symlink/replay-set pressure; audit/metric content-free checks and secret/log/URL scans; exposure proof (`console_bind = "127.0.0.1:8444"` loopback-only, no new node port, firewall/listener/external scan). Run nginx-free direct binary `[http_tls]` proof with nginx
stopped/disabled/absent; if unavailable, record exact failure/limitation for maintainer disposition, never weaken.

**Evidence:** candidate/artifact/config/key hashes and host guards, raw captures for protocol/refusal/rotation/revocation/limit cases,
listener/firewall/external-scan proof, audit/metric exports, secret scans (counts only), nginx-free proof or concrete limitation proposal with
exact commands/logs/browser-vs-CLI scope, installed-edge comparison, preserved failures, archive manifest, independent security/authz review,
G0–G3 records.

**Stop:** ticket leak in URL/log/history/metrics/error; accepted expired/replayed/cross-node/wrong-audience/wrong-subject ticket; any `:8444`
fallback/exposure/new port; key material on node; hidden legacy HS256/shared-secret fallback; softening `[CODE-SUPPORTED, UNQUALIFIED]` without
evidence; missing review.

**Non-claims:** no console/enablement claim from code or nginx-free basic UI smoke; no nginx-free serial-console claim before proof or accepted
limitation; no joined-node console claim; default-off gates/manual keys/fail-closed remain.

### 5.5 Lane 4 — W4/Q4: #974 never-materialised boot-volume reclamation

**Prerequisites:** merged #1370/CP `0118` immutable migration/pin; clean full-stack lab with real KVM/stord/NFS/lease and data-protection
coverage; data-protection disclosure, rollback/upgrade order, independent review; data-protection approver.

**Procedure:** follow [claim plan](2026-12-30-claim-approval-and-qualification-plan.md) Q4: deterministic never-materialised create failure → VM
delete → boot volume terminal `DeleteVolume` tombstone with no live orphan; normal/materialised VM delete retains volumes (#792) and #1015/#1036
retention/lease vetoes preserved; partially materialised create converges only through journaled `DeleteVolume`; guard/refusal matrix
(competing/dependent operations, backup, generation mismatch, provenance/authority absence, legacy/unmarked boot-delete typed refusal, exact
locator refusing symlink/sibling/alternate paths with LVM/NFS parity); stord `.part`/conversion residue idempotent; absent
artifact/open-session/NFS-witness fail-closed; replay/duplicate ticks no duplicate cleanup; crash/restart and reverse-order `DeleteVm`
convergence; upgrade ordering/migration immutability/additive rollback.

**Evidence:** full-stack raw DB/operation/artifact/witness/log captures and host guards per matrix row, preserved failures, migration pin/hash
and upgrade output, data-protection disclosure/review, archive manifest, G0–G3 records.

**Stop:** blind row/artifact delete; data loss/retention-rule violation; provenance/authority bypass; symlink/alternate-path cleanup;
duplicate/non-idempotent cleanup; migration edit; missing data-protection approver/review.

**Non-claims:** unit/integration tests are not lab qualification; no capability token; no closure without lab evidence and accepted residuals.

### 5.6 Lane 5 — other qualification-gated issues

Each item inherits the shared contract in §4 and the corresponding Q5–Q11 procedure in the
[claim plan](2026-12-30-claim-approval-and-qualification-plan.md). In every item below, "Evidence: §4 fields" means exact commit/tree,
host/kernel/`/dev/kvm`, artifact/package/fixture sha256, commands, raw stdout/stderr, pass/fail totals, preserved failures, before/after host
guards, archive/checksums, independent review, and G0–G3 records. Item-specific additions, stop conditions, and non-claims follow.

- **#1256 (Q5) — Prerequisites:** clean candidate containing merged #1284/#1297/#1321/#1327/#1337/#1369; separately approved plan for remaining
  slice-3/4 implementation; provision a real 1 GiB hugepage pool; `#1253` L2b requalification before snapshot/restore; cross-node only after
  #1246 plus an independent lab node. **Procedure/Evidence:** §4 fields plus requalify the slice-2 parallel-start projection fix; prove 1 GiB
  allocation/refusal, persistence, exhaustion/delete/withdrawal; re-run 2 MiB regression, snapshot/restore after L2b, placement/payload/guest
  checks, and preserved failures; keep `cpu-allocation` default-off/unadvertised. **Stop:** enabling/advertising `cpu-allocation`; using a
  fake/unavailable hugepage pool; unapproved slice-3/4 scope; cross-node without #1246/independent lab. **Non-claims:** bounded 2 MiB run is not
  full slice-2/3/4 qualification; no NUMA/virtio-mem/overcommit/enablement/cross-node claim.

- **#1204 (Q6) — Prerequisites:** baseline with B4.1 #1364, default-off B4.2 #1382 (`NodeInventory.live_compute_update_support = 24`), and B4.3
  non-lab prerequisites #1390; [B4.3 qualification prep](2026-12-30-1204-b4-3-qualification-prep.md),
  [non-lab prerequisites](2026-12-30-1204-b4-3-nonlab-prerequisites.md), and
  [QP-5 lab fault-injection harness design](2026-12-30-1204-b4-3-lab-fault-injection-harness-design.md); maintainer decisions for QP-3
  (reservation-bearing CP/BFF carrier/route scope) and QP-6 (second-node/CP full-stack snapshot/migration boundary); separately reviewed QP-1
  lab-only default-off enablement implementation and offline-built QP-4 guest image with recorded digest; **blocking QP-5:** the design doc is
  design-only and requires a separately reviewed, approved, and hashed lab-only harness implementation before any S7/S8 positive rows—if
  unavailable, mark S7/S8, lost-reply, ambiguous-outcome, and host-pressure rows `BLOCKER`, not `PASS`; exclusive nested-KVM lab.
  **Procedure/Evidence:** §4 fields plus run the B4.3 nested-KVM matrix from the prep plan (guest CPU/memory online, growth/ceiling/alignment,
  no-op/retry idempotence, lost-reply/ambiguous/host pressure, stop/start/snapshot/restore/migration fail-closed), verifying production-default
  refusals on a default build and using only a separately hashed reviewed lab-enabled candidate; B4.4 enablement only after reviewed B4.3
  evidence, QP-3/QP-6 decisions, and a separate decision. **Stop:** enabling default-off live compute; alternate env/hidden-flag enablement;
  weakening stopped-only/paused refusals; unresolved QP-3/QP-6, QP-5 harness, or G0–G4; treating QP-5 design/prep, B4.2/#1390 non-lab tests,
  or QP-2/QP-4 prep as qualification; recording S7/S8/lost-reply/ambiguous/host-pressure rows `PASS` without the approved hashed QP-5 harness;
  overcommit/shrink/virtio-mem/migration claims. **Non-claims:** B4.1/B4.2/#1390 code, tests, QP-1 design, QP-2 alignment validator, QP-4
  image recipe, and QP-5 design/prep are not B4.3 qualification; no live-compute token/UI/CLI/CP flow or B4.4 enablement; no
  overcommit/shrink/virtio-mem/migration support claim.

- **#1203 (Q7) — Prerequisites:** clean pinned v53.0 candidate containing #1226/#1231/#1381/#1386/#1392/#1393; immutable CP migration `0120` pin;
  `online-volume-resize` scoped candidate policy; all three gates default-off/unadvertised; exclusive `/dev/kvm`; attach/NIC treated as separate
  lanes. **Procedure/Evidence:** §4 fields plus O3 full-stack nested-KVM local raw `data` growth-only online-resize matrix: host storage-grown/
  device-exposed versus guest rescan/filesystem-growth truth; lost-reply/ambiguous outcomes; storage-grown/device-pending partial same-operation
  retry; concurrent lifecycle races; agent/stord/CP restart recovery and inspection; broader guest/filesystem/storage variants within scope;
  production-default 501/400/409 refusal/no-drift checks; disclose/fix any new live defect separately; no automatic destructive retry. O4
  enablement only by separate maintainer decision after evidence. **Stop:** enabling/advertising a token or O4 without evidence/decision;
  auto-retrying partial/ambiguous outcomes; claiming guest-visible capacity from host growth; claiming attach/NIC/non-local/qcow2/detach/replace;
  weakening gate, identity, or placement checks. **Non-claims:** merged code/tests/#1393 controls are not qualification; no O4/token, attach/NIC,
  non-local/qcow2, filesystem-growth, or `#1050` row-16 claim.

- **#1208 (Q8) — Prerequisites:** clean locked candidate with existing bounded 176/176 evidence baseline; exclusive `/dev/kvm`; scoped
  closure-gap list and preserved non-claims; no capability/default changes. **Procedure/Evidence:** §4 fields plus bounded closure-gap
  requalification: live boot/matching-node create, live stord restart, non-local delete end-to-end, live fault/race injection instead of SQLite
  seeding where live behavior is required, UI/browser upload if in scope; preserve original non-claims and evidence archive. **Stop:**
  closing/qualifying while gaps remain; DB seeding as a substitute for live fault/race proof; missing matching-node/boot proof; secret/path leak;
  weakening checksum/quota/path confinement. **Non-claims:** prior 176/176 PASS is bounded qualification only; no resumable/raw-upload, capacity,
  or unrun UI claim; accepted limitations need explicit decision; no closure from this plan.

- **#1213 (Q9) — Prerequisites:** baseline with #1325/#1330/#1342/#1343/#1356/#1361 and #1388 offline ISO builder/validator prep
  (`scripts/labs/iso-fixture/iso_fixture.py`, [prep doc](../labs/iso-fixture-boot-proof-prep.md)); build a valid independently bootable ISO with
  manifest/sha256; clean direct-CP `[http_tls]`/installed-edge baseline; exclusive `/dev/kvm`. **Procedure/Evidence:** §4 fields plus fixture
  manifest/hashes and standalone firmware boot proof; firmware boot-manager enumeration/selection for baseline/media-first/volume-first; if
  ordering is not honored, record an explicit unsupported/no-op limitation and keep `boot-order-ordering` unadvertised; direct-CP and
  installed-edge browser qualification on current CSP baseline; track create-time parity/cloud-init follow-ups; separate enablement decisions.
  **Stop:** presenting structural validation as boot proof; claiming ordering without discrimination; invalid/truncated fixture; enabling
  tokens/weakening CSP. **Non-claims:** #1388 is offline structural prep only, not boot proof; no boot-order guarantee, ATAPI/CD-ROM/eject,
  live-media, nginx-free console, or token-enablement claim.

- **#1253 (Q10) — Prerequisites:** current main with #1281 and #1302/#1317 fixes; clean nested-KVM lab; exclusive slot; a second genuine
  direct-kernel family image or explicit maintainer limitation record; cross-host only after #1246 plus a second node/lab.
  **Procedure/Evidence:** §4 fields plus L2b full-stack direct-kernel snapshot/restore asserting exact boot identity/digest/cmdline/artifact
  paths/platform identity, typed refusals (missing/invalid/mismatched destination boot identity, missing artifact, digest mismatch, no firmware
  fallback, ADR-022 destination resolution), terminal `vm_snapshots`, observed-power gate; second family or limitation; post-hardening
  cloud-init/userspace/networking/firmware legs; cross-host after #1246. **Stop:** claiming from single-family/firmware regression; cross-host
  without #1246/second node; weakening no-firmware-fallback or observed-power gates; untruthful snapshot state; claiming encrypted migration.
  **Non-claims:** single family/firmware regression does not establish second family, cross-host, migration, or encrypted-migration claims;
  earlier Wave 6/7 partial runs are not full qualification.

- **#480 (Q11) — Prerequisites:** baseline offline tooling #1379/#1383/#1387 (`scripts/labs/nested-lab/`,
  [nested-lab runbook](../labs/nested-lab.md), [matrix](../labs/nested-lab-matrix.md), [evidence prep](../labs/nested-lab-evidence-prep.md));
  live host with nested KVM, exclusive `/dev/kvm`, host guards and cleanup; declared scenario matrix. **Procedure/Evidence:** §4 fields plus
  scenario IDs/run IDs and establish/run repeatable live 3-/5-node provisioning, enrollment, isolated networking/storage, fabric, failure/chaos,
  and cleanup/no-leak matrix; record each row pass/refusal/blocker; ordering for E07/E08/E09/E04 follows their dependencies. **Stop:** treating
  offline validators/dry runs as live evidence; missing host guard/cleanup; resource leaks; running E08/E09 at scale before prerequisites; claims
  before the matrix completes. **Non-claims:** offline prep only is not qualification; no HA/auto-failover/fleet/field/multi-host support claim;
  `#480` stays open.

- **#866 (Q11/E04) — Prerequisites:** live 3-/5-node lab/harness from #480; clean candidate; exclusive `/dev/kvm`; E04 remains local-only
  (D-CL9); cross-node/shared-storage/E11 backup out of scope. **Procedure/Evidence:** §4 fields plus running-VM nested-KVM snapshot/clone with
  guest memory/disk integrity and resume; agent SIGKILL/restart mid-copy and between snapshot/resume; `InspectRequired`/recovery and no second
  writer; `.part`/orphan/capacity handling; 3-node concurrency and 5-node/no-second-writer/cross-node attach denial; paused-marker disposition
  (implement or explicit non-goal). **Stop:** claiming E04 qualification from stopped-volume/hermetic tests; second writer or corrupt artifact;
  unrecorded `.part` orphan; claiming shared-storage/E11 backup; missing review. **Non-claims:** stopped-volume/hermetic hardening and partial
  E04 are not running-VM/cross-node/3-/5-node qualification; no backup/E11/HA or paused-marker claim.

- **#869 (Q11/E07) — Prerequisites:** live 3-/5-node nested lab from #480; NFS export with nonzero fsid and different absolute mount paths per
  node; clean candidate with #886/#929/#1161; exclusive `/dev/kvm`. **Procedure/Evidence:** §4 fields plus same-export
  create/attach/detach/destroy; simultaneous attach race with exactly one winner; lease expiry alone does not transfer authority; CP
  grant/takeover; standby open only under `handoff_prepared` and revoked on failed cutover; disconnect → degraded health + typed error;
  active-I/O expiry pauses then stops VM and reports `write_unfenced` if neither succeeds; portable `export_ref` identity. **Stop:** zero-fsid
  making identity vacuous; claiming from unit/hermetic evidence; allowing two writers; hiding lease/health failure; claiming strategic storage;
  missing review. **Non-claims:** `nfs` remains interim/single-export; no strategic/Ceph/iSCSI/HA claim; partial three-host evidence is not full
  qualification; `#869` stays open.

- **#870 (Q11/E08) — Prerequisites:** #869 E07 runtime proofs (portable identity, lease race, cross-host attach) complete; #480 lab; #1166
  implementation; nonzero fsid/different mount paths; exclusive `/dev/kvm`. **Procedure/Evidence:** §4 fields plus 3-node real export copy with
  real-byte checksums and re-attach/start on a second node with different mount paths; 5-node concurrent-copy capacity pressure; CP+agent+stord
  kill/restart mid-copy and between rename/swap; committed-final recovery/no corrupt committed volume; reaper convergence; rollback/source
  retention. **Stop:** running before E07 proofs; online/running copy; data loss or corrupt commit; zero-fsid identity assumption; missing
  kill/restart legs; claiming from hermetic tests. **Non-claims:** no online/live migration, qcow2→raw conversion, backup/restore, or
  cross-cluster copy; no qualification from hermetic tests; `#870` stays open.

- **#871 (Q11/E09) — Prerequisites:** qualified/evidenced E07 #869 and E08 #870; #1246 qualification/pin decision and TLS/security gates; #480
  lab; P7-5/P7-6 implementation/qualification; clean pinned candidate; exclusive lab. **Procedure/Evidence:** §4 fields plus 3-/5-node E09
  matrix: 100 consecutive migrations under CPU/memory/network/disk load, zero integrity failures, blackout p99 ≤ 5 s (target ≤ 1 s) with
  `blackout_clock_verified`, concurrent drain, network partition during preflight; failure cases (destination crash pre-cutover rollback;
  failure at/after `send_migration` → `NeedsAttention`, no source resume across CP restart; kill CP after cutover →
  `reaper_resume_state = blocked`; cancel idempotence; `pause_first=true` typed refusal); separate enablement review before live-migration
  tokens. **Stop:** running before E07/E08/#1246/P7-5/P7-6; seccomp/plaintext/TLS weakening; claiming encrypted migration; missing
  blackout/memory integrity; advertising tokens without review; missing review. **Non-claims:** no HA/auto-failover/multi-host/fleet/field
  claim; no encrypted migration from an unqualified path; partial legacy/v54.2 lab evidence is not qualification; `#871` stays open.

### 5.7 Resolved decision lane — #1399

**Purpose:** resolution of the unsatisfiable W1.3 Core-managed pause-first `local_precopy` (`tcp:`/`unix:`) requirement and missing
`receiver_url` carrier. Non-lab maintainer/security/authority decision; no KVM run.

**Outcome (2026-12-31):** maintainer `senolcolak` approved the limitation/scope disposition
([decision comment](https://github.com/o3kio/chv/issues/1399#issuecomment-8266932078)): option (a), narrowing executable W1.3/Q1 to
Core-managed `shared_storage_memory`; Core-managed pause-first `local_precopy` is out of current Core-managed qualification scope;
`local_precopy` `tcp:` TLS remains separately unqualified/blocked with no encrypted-migration claim and shared-storage evidence does not
substitute, and it is not a prerequisite for shared-storage qualification, `#1246` closure, or a conditional pin decision. PR #1401 merged;
the authoritative ADR-056 §11 / cluster spec §14 item 6 / contract §3.5/§11 item 6 amendments and W1.3/Q1 plan reconciliation are recorded in
the 2026-12-31 reviewed docs PR (see the
[approved disposition](2026-12-31-1399-core-local-precopy-limitation-and-q1-scope.md) §2.1 for the G3 decision record). `#1399` is closed;
open follow-up [#1416](https://github.com/o3kio/chv/issues/1416) tracks the missing `receiver_url` CLI/BFF carrier. `unix:` legacy behavior
remains unchanged/unqualified; v53.0 and the advisory-discharge plan remain in force until #1246 gates pass. Any future Core-managed
`local_precopy` support or encrypted-migration claim for that path requires a separate ADR/security decision and implementation/qualification
plan without fence/default/gate weakening; no historical migrations were edited.

**Evidence/approval:** dated G3 maintainer decision and §2.1 claim approval record in the approved disposition; merged PR #1401; authoritative
doc amendments in the reviewed docs PR; #1416 open follow-up; independent high-risk review required on the docs PR before merge.
**Stop:** switching lab to fenced legacy authority, enabling live migration tokens, weakening authority/TLS/defaults, contradicting the
approved limitation/scope wording, or claiming `unix:`/`local_precopy` qualification or an encrypted-migration claim for `local_precopy` `tcp:`
without its own evidence and decision. **Non-claims:** the #1399 decision approves no capability and qualifies no migration path, including
`local_precopy`; it does not satisfy the `receiver_url` carrier requirement (#1416 remains open), does not qualify or close #1246, and does not
change v53.0, advisory statuses, default-off gates, or release status.

## 6. Lab and environment gaps (truthful facts)

- **node3 lacks `8021q`:** kernel `6.8.0-147-generic` had no `8021q` module under `/lib/modules/.../kernel/net/8021q/`;
  `ip link add... type vlan` fails `Unknown device type`, yet node3 advertises VLAN capabilities and remains healthy/schedulable (#1398). Module
  fix is a lab-environment prerequisite for future W1.3 reruns; the product capability-advertisement/preflight fix merged in PR `#1406` on
  baseline `f4ada4ae` and `#1398` is closed, with `#1411` partial verification only (not qualification).
- **Console keys are manually provisioned:** default installers do not provision hardened signing keys; missing keys fail closed
  `503 CONSOLE_ROUTE_UNAVAILABLE`. Joined nodes keep `console_enabled=false`, no `jwt.secret`/hidden jwt file, no console service/capability.
- **Enrollment HTTPS installer/edge/CA prerequisites:** online enrollment needs release helper/artifacts, HTTPS installer/package access and
  CA/trust prerequisites, isolated management network, and planned CP upgrade for migration `0117` under one release restart. Verify packaged
  quick-install/join flags and certificate-class compatibility live, not from source only.
- **Default-off gates remain off:** all listed tokens/relays/legacy direct mode stay off; qualification does not turn them on.
- **Pinned CH v53.0 vs candidate v54.2:** pin remains v53.0 with advisory exposure; v54.2 is custom patched candidate, not upstream release
  artifact, not pinned/qualified; no partial pin move/evidence transfer.
- **Release truth:** stable v0.3.0, candidate v0.4.0-rc.23, Stage C open since 2026-12-18 (earliest close 2027-01-08), `qualified: false`; no
  stable promotion or `qualified: true` until gates/window complete.
- **Lab evidence roots:** the merged 2027-01-01 Q1/W1.3 evidence is
  [migration-tls-q1-qualification-1efaf7d0.md](../evidence/migration-tls-q1-qualification-1efaf7d0.md) (tested `1efaf7d0`; raw root
  `/tmp/opencode/qual-w13-q1-1efaf7d0-20270101/`, 990-entry manifest hash `73c47e280a47252143f5ac530387969ada86d44d61c077954d2172f65134302f`).
  Preserved 2026-12-31 W1.3 rerun root `/tmp/opencode/qual-w13-rerun-20261231/` and 2026-12-30 `/tmp/opencode/qual-1246-*` roots are raw
  observations only, not merged evidence, qualification, or approval. Merged evidence PRs `#1411` (`6fc44948`) and `#1414` (`61704a86`) are
  partial/failed post-W1.3 fix verification; `#1426` records `#1396` live verification on `1efaf7d0` and `#1396` closed 2027-01-01. Q1 remains
  NOT QUALIFIED pending G1/G2/G3/D1.

## 7. Reconciliation with G0–G4 and Q0–Q11

This plan preserves the [claim plan](2026-12-30-claim-approval-and-qualification-plan.md) G0–G4, approval record template, closure checklist, and
Q0–Q11 content. Mapping: Lane 0 → W1.3 post-fix live qualification/Q1 prerequisites; Lane 1 → Q1; Lane 2 → Q2; Lane 3 → Q3; Lane 4 → Q4; Lane 5 → Q5–Q11; `#1399` resolved
decision lane → Q0/governance with Q1 scope (approved/effective 2026-12-31; authoritative amendments in the 2026-12-31 docs PR). The 2026-12-30
lab record, #1395–#1399 observations, `#1426` `#1396` evidence/closure, `#1427` QFB firmware fix, and `#1428` Q1/W1.3 evidence update current
truth without granting qualification approval; on baseline `859136fc`, `#1395`–`#1399` are closed, `#1396` closed 2027-01-01, and Q1/W1.3
remains NOT QUALIFIED pending G1/G2/G3/D1. Where older issue blocks state candidate/field/migration facts, this baseline (and re-reading heads at implementation) controls. No lane bypasses G1/G2/G3; no qualification,
enablement, pin move, status change, or closure is authorized for any other issue. `#1399` has its dated G3 limitation/scope decision and
authoritative doc amendments; Phase 4 needs separate ADR/implementation/evidence beyond this plan.

## 8. Recommended sequence, PR/merge policy, and closure discipline

1. **Immediate non-lab:** `#1395`/`#1397`/`#1398` closed 2026-12-31 and `#1396` closed 2027-01-01 on fresh `1efaf7d0` evidence (`#1426`);
   `#1427` fixed clean-install CP-role firmware provisioning; `#1399` is closed with the approved 2026-12-31 limitation/scope disposition and
   `#1416` is the open `receiver_url` follow-up; `#1428` merged Q1/W1.3 evidence on `1efaf7d0` (exercised narrowed scope PASS; NOT QUALIFIED).
   Next is the [D1 decision request](2027-01-01-1246-d1-approval-decision-request.md): G1/G2/G3/D1 and advisory-discharge exit criteria
   dispositions. Prepare lane artifacts/runbooks/Claim Approval Records; reserve exclusive lab slots; keep default-off gates off.
2. **Live-evidence gate:** W1.1/W1.2 (`#1380`), post-W1.3 product fixes (`#1404`/`#1405`/`#1406` with `#1412`/`#1415` follow-ups), and
   `#1425` are merged; Q1/W1.3 evidence is merged in `#1428` on `1efaf7d0` (exercised narrowed scope PASS) and `#1396` closed 2027-01-01.
   Do not claim W1.3/#1246 qualification until G1/G2/G3/D1 and advisory-discharge exit criteria pass; do not treat `#1411`/`#1414`
   partial/failed reruns as qualification. Request a bounded rerun only if review rejects `#1428` or requires a post-`#1427` candidate.
3. **Live order:** Lane 1/Q1 decision path completes first (highest-risk security/VMM blocker and cross-host prerequisite); then Lane 2/Q2 and Lane 3/Q3 on same two-node
   lab boundary where possible; then Lane 4/Q4; interleave Lane 5 P1/P2 non-lab prep without displacing P0/P1 live slots. Q11 lab/matrix before
   E07/E08/E09/E04 runtime; E09 last after E07/E08, #1246, P7-5/P7-6, and lab.
4. **PR/branch policy:** implementation/fix branches are separate from evidence/planning branches; never bundle fix, evidence, enablement, and
   release/status changes. Each PR states scope/non-claims, high-risk disclosure, linked evidence, rollback, and `Refs #<issue>`/
   `Part of #<issue>` unless closure approved. Independent review to `NO FINDINGS` (or recorded disposition) is required before high-risk claims.
   Do not edit historical migrations or pinned fixtures; additive migrations only when required, with heads re-read, hashes pinned,
   upgrade/rollback tested.
5. **Enablement/closure:** no qualification from unit tests/code/partial runs/unmerged PRs; no default-off enablement without separate approval;
   no migration-history edits; no authority/TLS/seccomp/port/key weakening; no closure without approved disposition and merged evidence. Keep
   #1246/#1262/#1350/#1348/#1345/#974/#1256/#1204/#1203/#1208/#1213/#1253/#480/#866/#869/#870/#871 open until their own
   gates/dispositions are recorded; #1395/#1396/#1397/#1398 are closed with merged fixes/evidence and the `#1428` Q1/W1.3 evidence remains
   unqualified pending G1/G2/G3/D1; #1399 is closed with its approved limitation/scope disposition and #1416 remains open for the
   `receiver_url` carrier. Release/status/support-matrix updates only after all release gates and release-manager review.

## 9. Validation and explicit non-claims

Checked with applicable repository guards (documentation link checker on this file, `scripts/check-release-status.py --check`,
`git diff --check`) and contains no production, default, gate, migration, pin, claim, approval, enablement, qualification, or issue-state
change. It authorizes no live lab run or command. Current-state statements are bounded to baseline `origin/main@859136fc` and checked
2027-01-01 issue/PR state (see the status reconciliation block at the top); the original inventory was drafted against `edd5bb6a` and
historical baseline notes are preserved; future merged PRs must be re-verified.
