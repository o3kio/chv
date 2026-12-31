# Wave 12 — qualification plan for code-supported but unqualified open issues (2026-12-31)

**Status:** planning and governance document only. This record reconciles the open-issue inventory, priority
lanes, executable qualification procedures, evidence requirements, stop conditions, and non-claims for CHV
capabilities that are code-supported but not qualified. It changes no production code, proto/generated Rust,
migration, capability token, advertisement, default-off gate, installer behavior, qualification claim, approval,
enablement, issue closure, VMM pin, release status, or release tag. No live lab/KVM/host-mutating qualification
command was run to produce it.

**Baseline:** `origin/main@edd5bb6a` (`Merge pull request #1391 from
o3kio/fix/1246-migration-projection-state`), reconciled against the open issues and open draft PRs visible on
2026-12-31; open PRs are not merged work. Committed migration heads: Core
`0020_iso_media_boot_order_operations.sql`, Control plane `0120_volume_attachment_identity.sql` (`0117` #1350,
`0118` #974, `0119` #1256, `0120` attachment identity), Monitoring `0002_checks.sql`, nwd-core
`0003_add_peer_vteps_column.sql`. Any future migration takes the then-next free slot after re-reading heads; no
slot is reserved here and no historical migration may be edited.

**Release truth ([`docs/release/status.yaml`](../release/status.yaml)):** stable `v0.3.0`, candidate
`v0.4.0-rc.23`, Stage C window open since 2026-12-18 (earliest possible close 2027-01-08), `qualified: false`.
Multi-host is `[CODE-SUPPORTED, UNQUALIFIED]`; single host is the only qualified/supported envelope. Cloud
Hypervisor remains pinned to v53.0 (`448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc`) with the
recorded advisory exposure and the
[#1246 v53 advisory-discharge plan](2026-12-29-1246-v53-advisory-discharge-plan.md) in force. Candidate v54.2
(`987a2323621bdde5c13db1e53a5f69796d862eb0d44530713aca890e91af7f02`) is a custom patched build, not upstream
release qualification, and is not pinned or qualified. `#1050` remains OPEN/NO-GO.

**Authoritative inputs:** the
[claim approval and qualification plan](2026-12-30-claim-approval-and-qualification-plan.md) (claim vocabulary,
G0–G4 gates, Q0–Q11 lanes, hard rules),
[gap-closure and implementation-progress plan](2026-12-30-gap-closure-and-implementation-progress-plan.md),
[W2/W3 live qualification preparation, runbooks, and Phase 4 decision brief](2026-12-30-w2-w3-qualification-prep.md),
[#1345 nginx-free serial-console limitation proposal](2026-12-30-1345-nginx-free-serial-console-limitation-proposal.md), [ADR-058](../specs/adr/058-console-trust-and-enrollment-hardening.md), the checked 2026-12-31 issue
bodies/comments, and linked evidence/lab docs below. Where an issue status block or older plan is stale, live
issue state and the current baseline win.

## 1. Scope, non-claims, and hard boundaries

This plan defines **what must be executed, observed, and reviewed** to turn a named code-supported open issue
into a qualified or explicitly limited disposition. It qualifies, approves, enables, and closes nothing.

1. **No qualification from code, unit/integration tests, partial runs, or unmerged worktrees.** Automated tests
   are prerequisites, not live results.
2. **Preserve evidence and failures.** Record exact commit/tree, host/kernel, `/dev/kvm`, package/binary
   sha256, commands, timestamps, raw outputs, pass/fail totals, attempt history, host-guard before/after, and
   archive checksums. Do not patch a binary, harness, DB, witness, or evidence file to force a pass.
3. **High-risk changes require disclosure and independent review.** Data-loss paths, isolation/sandboxing,
   mTLS/authz, lifecycle authority, migrations, privilege grants, and console/auth transport need linked
   disclosure, rollback path, and independent read-only review to `NO FINDINGS` (or recorded findings
   disposition) before approval.
4. **Default-off gates stay off until separate enablement approval:** `online-volume-resize`,
   `online-volume-attach`, `online-nic-attach`, `boot-order-ordering`, `iso-media-attach`, `cpu-allocation`, live-compute tokens/flags, and the managed console/boot-log relay remain default-off or unadvertised.
   Qualification does not enable them.
5. **Do not weaken boundaries to make a claim pass:** no `--seccomp false`, `log`, or `errno` qualification,
   no plaintext migration fallback, no `:8444` exposure or new node port, no `jwt.secret` distribution or hidden
   `/etc/chv/jwt_secret`, no CP-minted node private keys, and no silent downgrade of
   migration/bootstrap/console trust.
6. **Single live `/dev/kvm` lab slot.** Live/nested-KVM legs may not run concurrently without explicit exclusive
   `/dev/kvm` and deployment-root coordination. Build with the standard
   `cargo build --release --workspace --locked` profile; host workarounds or lockfile normalization are not
   qualification.
7. **Truthful closure and wording.** Keep issues open while evidence, review, enablement decisions, or
   limitation records are missing. Use `Refs #<issue>`/ `Part of #<issue>` unless closure is explicitly
   approved.

## 2. Open-issue inventory by qualification status (checked 2026-12-31)

All listed issues are **OPEN**. "Code-supported" means production code is merged and wired (possibly gated off);
it does **not** mean qualified, approved, enabled, or released.

| Issue | Current code-supported truth | Qualification status / remaining gap |
|---|---|---|
| [#1395](https://github.com/o3kio/chv/issues/1395) | P0 bug: shared-storage migration completes but NFS lease witness stays at source generation/epoch while CP/cache show destination epoch (spec §5.6 literal invariant mismatch). | Open; reviewed fix or explicit approver disposition, regression coverage, W1.3 rerun. Not fixed on baseline. |
| [#1396](https://github.com/o3kio/chv/issues/1396) | P0 bug: destination retry returns `MIGRATION_DEST_CONFLICT` after completed source or foreign cleaned pre-send staging tombstone. | Open; blocks W1.3 retry/failure qualification; reviewed disposition/fix and regression tests. Not fixed on baseline. |
| [#1397](https://github.com/o3kio/chv/issues/1397) | P0 data-protection bug: cleaned staging soft-deletes VM but removes attachment index rows, causing `chv-agent` startup integrity crash loop. | Open; disclosed lab DB recovery is not a fix. Open draft [PR #1402](https://github.com/o3kio/chv/pull/1402) proposes fix plus additive Core migration `0021`; unmerged and unqualified. |
| [#1398](https://github.com/o3kio/chv/issues/1398) | P1 bug: host without `8021q` fails nwd VLAN creation while inventory still advertises VLAN capabilities and remains schedulable; pre-send migration fails. | Open; product probe/preflight decision/fix and node3 module availability required. Not fixed on baseline. |
| [#1399](https://github.com/o3kio/chv/issues/1399) | P0 decision-blocked: Core-managed nodes refuse pause-first `local_precopy` (`tcp:`/`unix:`), legacy authority is fenced for multi-host, no supported `receiver_url` CLI/BFF carrier. | Open; explicit maintainer/security limitation or support decision plus authoritative spec/contract alignment. Open draft [PR #1401](https://github.com/o3kio/chv/pull/1401) proposes limitation/Q1 narrowing; unmerged and unapproved. |
| [#1246](https://github.com/o3kio/chv/issues/1246) | Migration mTLS implementation merged; pinned v53.0 advisory exposure; patched v54.2 candidate custom. | `[CODE-SUPPORTED, UNQUALIFIED]`; full-stack/D-CL7/advisory/security/independent-review gates and conditional pin decision open. P0 first lane. |
| [#1350](https://github.com/o3kio/chv/issues/1350) | Enrollment implementation merged (#1371, CP `0117`); joined nodes keep console disabled and no `jwt.secret`. | No real-host two-node qualification; Phase 4 per-node console trust, WebUI CSR migration, legacy retirement pending. `[CODE-SUPPORTED, UNQUALIFIED]`. |
| [#1348](https://github.com/o3kio/chv/issues/1348) | Managed console/boot-log relay merged (#1372), default-off, manual key provisioning, fail-closed without keys. | `[CODE-SUPPORTED, UNQUALIFIED]`; live single/multi-host matrix, authz/rotation/exposure proof, independent review pending. |
| [#1345](https://github.com/o3kio/chv/issues/1345) | CSP/nginx-scope fixes merged (#1356/#1361); binary `[http_tls]` basic UI/API capable. | Open; nginx-free serial-console proof not captured. Draft limitation proposal exists, not accepted. |
| [#974](https://github.com/o3kio/chv/issues/974) | Option A never-materialised boot-volume reclamation merged (#1370, CP `0118`), high-risk review done. | Unit/integration only; full-stack data-loss/reclamation matrix, crash/idempotency/rollback, data-protection approval pending. |
| [#1256](https://github.com/o3kio/chv/issues/1256) | Slices 1–2 implemented with bounded 2 MiB evidence; slice 3b carrier merged (#1369, CP `0119`); `cpu-allocation` default-off/unadvertised. | Not fully qualified; 1 GiB hugepages, parallel-start projection gap, remaining slices 3/4 implementation, cross-node after #1246. |
| [#1204](https://github.com/o3kio/chv/issues/1204) | B4.1 create-time reservations merged (#1364); B4.2 plan merged (#1367) awaiting approval; illustrative field 23 already taken by #1369. | Not qualified; B4.2–B4.4 implementation and nested-KVM qualification pending. |
| [#1203](https://github.com/o3kio/chv/issues/1203) | Offline path merged; online path merged behind default-off gates; bounded diagnostics/evidence; non-lab scoped controls merged (#1393). | Resize is scoped candidate only; attach/NIC unqualified; all three tokens default-off/unadvertised; remaining live matrix and O4 enablement pending. |
| [#1208](https://github.com/o3kio/chv/issues/1208) | Streamed image upload implemented; #1344 requalification 176/176 PASS on clean locked build. | Open for closure gaps: exclusive `/dev/kvm` boot/matching-node create, live stord restart, non-local delete, live fault/race rows, UI/browser upload, cap/resumable/raw non-claims. |
| [#1213](https://github.com/o3kio/chv/issues/1213) | Stopped-VM ISO media attach/boot-order implementation merged; DAC/UI flow passed; both tokens default-off/unadvertised. | Invalid ISO fixture and no firmware ordering discrimination; valid bootable ISO plus ordering proof or explicit unsupported/no-op record, direct-CP/edge UI qualification, enablement decisions pending. |
| [#1253](https://github.com/o3kio/chv/issues/1253) | Direct-kernel implementation merged; strong single-node lifecycle/restart evidence; #1302 fixes merged. | `[CODE-SUPPORTED, UNQUALIFIED]`; L2b snapshot/restore requalification, second genuine family or limitation, post-hardening legs, cross-host after #1246 pending. |
| [#480](https://github.com/o3kio/chv/issues/480) | Partial lab/entry-smoke/three-node observations only; nested-lab harness slice is offline/code only. | No repeatable 3-/5-node matrix or live-migration/storage/network/fabric/failure/chaos coverage. |
| [#866](https://github.com/o3kio/chv/issues/866) | Core-managed stopped-volume snapshot/clone and running-VM hardening merged; E04 evidence partial. | Running-VM nested-KVM, agent-kill/restart, cross-node/3-/5-node lanes, paused-marker disposition pending. |
| [#869](https://github.com/o3kio/chv/issues/869) | Interim NFS class implementation and partial three-host evidence merged. | `[CODE-SUPPORTED, UNQUALIFIED]`; nonzero-fsid/portable identity, multi-node lease race, cross-host attach, real-VMM `write_unfenced` pending. |
| [#870](https://github.com/o3kio/chv/issues/870) | Offline local→NFS migration implementation and hermetic tests merged. | Runtime 3-node copy/re-attach/start, 5-node capacity, kill/restart chaos pending; depends on #869 and lab. |
| [#871](https://github.com/o3kio/chv/issues/871) | Core migration substrate/legacy shared-storage lab evidence partial; P7-5/P7-6 CP orchestration/re-home open; #1246 blocker in force. | Not fully qualified; matrix after #1246, #869/#870, lab, P7-5/P7-6; no encrypted-migration claim covers unqualified paths. |

Related open tracking/context issues: [#1262](https://github.com/o3kio/chv/issues/1262) (no row adopted),
[#1050](https://github.com/o3kio/chv/issues/1050) (OPEN/NO-GO),
[#1244](https://github.com/o3kio/chv/issues/1244), [#1193](https://github.com/o3kio/chv/issues/1193), and
[#875](https://github.com/o3kio/chv/issues/875) are not qualification claims.

## 3. Priority lanes, dependencies, and exclusivity

Ordered lanes use the claim plan's Q-lane names for consistency:

1. **Lane 0 — W1.1/W1.2 prerequisite fixes (P0): #1395, #1396, #1397, #1398.** Block W1.3/#1246 full-stack
   retry/failure/cleanup qualification. Require reviewed fix/disposition, regression tests, high-risk disclosure
   where applicable, and independent review. #1398 also needs node3 `8021q` working as lab-environment setup;
   product advertisement/preflight still needs its own disposition/fix.
2. **Lane 1 — W1.3/Q1 (`#1246`/`#1262`, with `#1399` decision gate).** P0 first live lane; prerequisite for
   cross-host claims (`#1253`, `#1256`, `#871`, `#1050` rows 5/6). #1399 must be resolved for the claimed
   `local_precopy`/`unix:` scope; executable shared-storage full-stack target is separate.
3. **Lane 2 — W2/Q2 (`#1350`).** Two-node online enrollment live qualification; depends on clean
   candidate/packages and exclusive lab. Phase 4 per-node console trust/CSR/legacy retirement coordinates with
   Lane 3; joined-node console remains unavailable until Phase 4 is accepted.
4. **Lane 3 — W3/Q3 (`#1348`/`#1345`).** Managed console/boot-log live matrix and nginx-free serial-console
   proof or explicit limitation disposition. Depends on Lane 2 for joined-node/per-node trust shape if
   multi-node console is exercised.
5. **Lane 4 — W4/Q4 (`#974`).** High-risk data-protection reclamation full-stack qualification; data-protection
   approver required.
6. **Lane 5 — other qualification-gated issues, P1 then P2:** `#1256` (Q5), `#1204` (Q6), `#1203` (Q7), `#1208`
   (Q8), `#1213` (Q9), `#1253` (Q10), then Q11 `#480`/`#866`/`#869`/`#870`/`#871`. P2 implementation must not
   displace P0/P1 qualification; `#1256`/`#1204` slices need separate approval.
7. **Explicit decision lane — `#1399`.** Non-lab maintainer/security decision track parallel to Lane 1, gating
   Q1/W1.3 acceptance scope and #1246 closure/pin wording. No gate weakening or reinterpretation without
   approval and authoritative spec/ADR/contract amendment.

**Exclusivity:** one live `/dev/kvm` leg at a time across all lanes; non-lab
docs/decision/review/test/implementation work may parallelize. No live leg without lab-slot reservation and
before/after host guard; no evidence transfers between candidates, hosts, or tags.

## 4. Shared execution contract and evidence package

- **Candidate/artifacts:** clean worktree at named commit; record commit/tree, branch/PR, standard locked
  release build, toolchain, packages/binaries and sha256. Record nested-KVM nodes/roles/kernel/CPU/module facts,
  `/dev/kvm`, deployment roots, install path, and host guards. No uncommitted patches, diagnostic
  `--seccomp false`, temporary lockfile tweak, or hidden config workaround; preserve failed/wrong-table/refusal
  captures.
- **Host guard/raw evidence:** capture host identity/KVM, service PIDs/start times/restarts/active state,
  processes/listeners, config/PKI/edge hashes/mtimes, and data-tree presence/modes before/after. Record every
  command and raw stdout/stderr/exit status; mark missing captures explicitly. Keep raw artifacts outside the
  repo under a unique run root with manifest/checksums (`SHA256SUMS` or equivalent), archive path, and
  referenced host guards; evidence docs under `docs/evidence/` link exact candidate, commands, outcomes,
  failures, and archive provenance. Missing provenance is a residual requiring explicit approver disposition.
- **Secret scans:** counts only for secret values/tokens/private keys; cover `/etc/chv`, `/var/lib/chv`, temp
  roots, logs/journal, audit/DB dumps, evidence, process args, browser/edge logs as applicable.
- **Gates/review/stop:** complete G0–G4 per the claim plan and its claim record template. Common stop
  conditions: candidate/artifact mismatch; missing exclusive lab/host guard; any boundary weakening (seccomp,
  plaintext, `:8444`/new port, `jwt.secret`, CP-held node key, authority bypass); secret leak; failed required
  leg; missing independent review; undispositioned evidence gap. Stop, preserve, record, do not patch to pass.

## 5. Lane procedures, evidence, stop conditions, and non-claims

### 5.1 Lane 0 — prerequisite fixes: #1395, #1396, #1397, #1398

**Prerequisites:** baseline `edd5bb6a` or later clean candidate; separate reviewed fix PR(s) with disclosure for
migration/DB/data-protection/additive-migration work; node3 `8021q` available for W1.3 rerun; inventory must not
lie. Open draft PR #1402 and future fix PRs are not merged evidence until reviewed and merged.

**Procedure:** reproduce each defect on clean dedicated lab/regression harness with preserved evidence;
fix/disposition (#1395 witness/cache agreement or approved lazy-rewrite reconciliation;
#1396 reviewed completed-source/foreign-cleaned-tombstone disposition; #1397 consistent
cleaned-staging tombstone/attachment projections plus additive migration if needed; #1398 capability
probe/preflight or explicit disposition); run regression/upgrade/immutability tests; after merge re-run affected
W1.3 success, cancellation, failure-cleanup, and retry paths on exclusive lab. Record node3 module remediation
separately from product behavior.

**Evidence:** fix PRs/commits, disclosure, independent review, tests/migration pin/immutability, clean
candidate/host guard, preserved defect repro, post-fix CP lease
row/cache/witness/staging/attachment/agent-restart/migration outputs, no DB/evidence patching. If
#1397 uses Core `0021`, verify additive/pinned/rollback; do not assume number before merge.

**Stop:** fix weakens single-writer/authority/provenance, deletes evidence/provenance rows, hides missing
attachments only in tests, advertises VLAN capability without runtime support, or leaves stale-tombstone reuse
unsafe; test failure or missing review.

**Non-claims:** this plan fixes nothing; open PRs are not approvals; node3 module setup is not a product fix; no
W1.3 qualification from unit tests.

### 5.2 Lane 1 — W1.3/Q1: #1246/#1262

**Prerequisites:** Lane 0 fixes resolved; clean fixed baseline containing #1355/#1362/#1368/#1391 and current
stack; v54.2 candidate provenance/build/review accepted or qualified upstream tuple chosen; v53.0 and
advisory-discharge plan remain until conditional approval; #1399 disposition resolved or explicit instruction to
keep blocked; exclusive lab.

**Procedure:** follow [claim plan](2026-12-30-claim-approval-and-qualification-plan.md) Q1 and 2026-12-30 lab
gaps. Run production-default `chvctl → BFF → CP → agent → stord/nwd` full-stack Core-managed
`shared_storage_memory` migration on clean fixed baseline: CP preflight before journaling, successful cutover,
cancel, destination pre-send failure/cleanup/retry, lease/witness/CP/cache agreement, cleanup/reaper,
stale-source/wrong-CA refusal, rotation/CSR/advertise ordering, no plaintext/seccomp weakening, no side effects
on refusal. Run dedicated real cross-host D-CL7 TLS leg (not loopback) with packet/plaintext-canary checks and
isolation-absent refusal. Complete archive/host-guard provenance or record residual dispositions; refresh
advisory/CVE snapshot and security-regression evidence on exact candidate; obtain independent review; only then
request conditional atomic pin decision.

`local_precopy` `tcp:` TLS remains separately unqualified/blocked per ADR-056, cluster spec, and contract until
separate evidence or approved limitation/amendment; shared-storage evidence does not substitute. `unix:` legacy
behavior remains unchanged; end-to-end `unix:` CLI/BFF proof remains blocked by #1399's `receiver_url` gap and
out of current scope unless separately decided and implemented.

**Evidence:** exact candidate/tree/hashes including v54.2 provenance, host guards, full-stack and D-CL7
logs/markers/captures, TLS/plaintext scans, refusal/rotation/ordering/cleanup outputs, preserved failures,
archive checksums, fresh advisories/security evidence, independent review, G0–G3 records. If any gate fails,
stop and keep v53.0.

**Stop:** seccomp/plaintext/TLS/boundary weakening; missing full-stack or real cross-host D-CL7 leg; missing
advisory/CVE recheck or independent review; unresolved #1399 conflict with claimed scope; failing leg;
provenance residual without approved disposition.

**Non-claims:** no pin move/advisory closure/encrypted-migration claim/`#1262` row adoption/#1246 closure from
this plan or prior partial labs; v54.2 not qualified; fail-closed/negative runs are not passing qualification.

### 5.3 Lane 2 — W2/Q2: #1350 node enrollment

**Prerequisites:** release packages/tarball with join helper and migration `0117`; fresh two-node (optional
third) lab; isolated management network; exact candidate/artifacts/host guards; planned CP upgrade/migration
`0117` under documented release restart, never per add-host; clean baseline. Default installers still require
manual console key provisioning; joined nodes start `console_enabled=false` with no `jwt.secret`/hidden jwt
file; verify packaged `scripts/quick-install.sh` join-flag path as packaged.

**Procedure:** execute both protocols from [W2/W3 prep](2026-12-30-w2-w3-qualification-prep.md) §3.3–§3.4: (A)
WebUI Add host → one-time bundle → fresh-node install/join → ready; (B)
`chvctl node join-token create/list/revoke` → prompt-safe one-liner verified download/install → token-only CSR
`JoinNode` → ready. Run invitation/token lifecycle/refusal matrix (cancel/reissue, expiry, max-uses, revocation,
wrong/cancelled/tombstoned/legacy token, concurrent single-winner, CSR/advertise/wrong-node mismatch, refusal
consumes no token/no orphan credential) and zero-interruption checks: existing CP/agent/stord/nwd/nginx
PIDs/start times/restarts unchanged; continuous API/health/console probes succeed; no existing config/cert/nginx
change, CP migration/offline SQLite write/nginx reload/long write-lock stall; fresh-node preflight refuses
existing CHV host before mutation. Verify no `jwt.secret` in bundle/config/DB/logs/audit/command lines, no
hidden `/etc/chv/jwt_secret`, no CP-made node private key, no fixture/current-node key transfer, no new node
port, joined-node console unavailable, strict certificate-class compatibility, audit/metric logs,
upgrade/packaging smoke (`.deb`/`.rpm`/tarball/quick-install). Record Phase 4 follow-up without claiming it
qualified.

**Evidence:** pre/post host guards, listener/process snapshots, exact commands/outputs for both flows/refusals,
secret scans (counts only, zero leaks), migration/pin/upgrade outputs, package hashes, preserved failures,
archive manifest, independent security/authz review, G0–G3 records.

**Stop:** secret/key leak or hidden jwt material; CP-held node private key; existing-host mutation; CP/edge
interruption; per-add-host migration/restart; unknown token accepted; refusal consumes token with orphan
credential; new node port; joined-node console claim; missing review; packaging/upgrade failure.

**Non-claims:** no real-host qualification from merged PR/tests; no joined-node console or multi-host support
claim; no Phase 4 trust/CSR/legacy-retirement approval; WebUI Option B bootstrap compatibility remains open.

### 5.4 Lane 3 — W3/Q3: #1348/#1345 console and boot-log relay

**Prerequisites:** clean candidate with #1348 relay and #1345 CSP/nginx fixes; manual CP Ed25519 signing key and
agent verification keys per docs (installers do not auto-provision; missing keys fail closed); lab CP-only role
plus compute node(s) with existing agent mTLS `:9443`/UDS; exclusive lab; no `:8444` exposure/new port.

**Procedure:** execute [W2/W3 prep](2026-12-30-w2-w3-qualification-prep.md) §4.2–§4.8: single-host browser/CLI
console and boot-log over local agent UDS through installed edge and direct CP `[http_tls]`; multi-host
browser→BFF→`NodeClientPool`→agent mTLS `:9443` console/boot-log on separate node including unreachable-node
fail-closed `503 CONSOLE_ROUTE_UNAVAILABLE`; full ticket/authz/rotation/revocation matrix
(missing/wrong/malformed keys, key mismatch, HS256 rejection, audience/subject/node mismatch, expiry/leeway,
missing/replayed `jti`, path node mismatch, non-owner/non-admin authz, old agent/no `:8444` fallback, per-node
credential revocation, planned signing-key rotation/rollback cutover, legacy direct mode default-off/negative
boundary); limits/drain/backpressure/idle/scrollback/boot-log bounds/traversal/symlink/replay-set pressure;
audit/metric content-free checks and secret/log/URL scans; exposure proof (`console_bind = "127.0.0.1:8444"`
loopback-only, no new node port, firewall/listener/external scan). Run nginx-free direct binary `[http_tls]`
proof with nginx stopped/disabled/absent; if unavailable, record exact failure/limitation for maintainer
disposition, never weaken.

**Evidence:** candidate/artifact/config/key hashes and host guards, raw captures for
protocol/refusal/rotation/revocation/limit cases, listener/firewall/external-scan proof, audit/metric exports,
secret scans (counts only), nginx-free proof or concrete limitation proposal with exact
commands/logs/browser-vs-CLI scope, installed-edge comparison, preserved failures, archive manifest, independent
security/authz review, G0–G3 records.

**Stop:** ticket leak in URL/log/history/metrics/error; accepted
expired/replayed/cross-node/wrong-audience/wrong-subject ticket; any `:8444` fallback/exposure/new port; key
material on node; hidden legacy HS256/shared-secret fallback; softening `[CODE-SUPPORTED, UNQUALIFIED]` without
evidence; missing review.

**Non-claims:** no console/enablement claim from code or nginx-free basic UI smoke; no nginx-free serial-console
claim before proof or accepted limitation; no joined-node console claim; default-off gates/manual
keys/fail-closed remain.

### 5.5 Lane 4 — W4/Q4: #974 never-materialised boot-volume reclamation

**Prerequisites:** merged #1370/CP `0118` immutable migration/pin; clean full-stack lab with real
KVM/stord/NFS/lease and data-protection coverage; data-protection disclosure, rollback/upgrade order,
independent review; data-protection approver.

**Procedure:** follow [claim plan](2026-12-30-claim-approval-and-qualification-plan.md) Q4: deterministic
never-materialised create failure → VM delete → boot volume terminal `DeleteVolume` tombstone with no live
orphan; normal/materialised VM delete retains volumes (#792) and #1015/#1036 retention/lease vetoes preserved;
partially materialised create converges only through journaled `DeleteVolume`; guard/refusal matrix
(competing/dependent operations, backup, generation mismatch, provenance/authority absence, legacy/unmarked
boot-delete typed refusal, exact locator refusing symlink/sibling/alternate paths with LVM/NFS parity); stord
`.part`/conversion residue idempotent; absent artifact/open-session/NFS-witness fail-closed; replay/duplicate
ticks no duplicate cleanup; crash/restart and reverse-order `DeleteVm` convergence; upgrade ordering/migration
immutability/additive rollback.

**Evidence:** full-stack raw DB/operation/artifact/witness/log captures and host guards per matrix row,
preserved failures, migration pin/hash and upgrade output, data-protection disclosure/review, archive manifest,
G0–G3 records.

**Stop:** blind row/artifact delete; data loss/retention-rule violation; provenance/authority bypass;
symlink/alternate-path cleanup; duplicate/non-idempotent cleanup; migration edit; missing data-protection
approver/review.

**Non-claims:** unit/integration tests are not lab qualification; no capability token; no closure without lab
evidence and accepted residuals.

### 5.6 Lane 5 — other qualification-gated issues

Each uses the shared contract and the corresponding Q5–Q11 procedure in the
[claim plan](2026-12-30-claim-approval-and-qualification-plan.md):

- **#1256 (Q5):** requalify slice-2 parallel-start projection fix; provision real 1 GiB hugepage pool and prove
  1 GiB allocation/refusal, persistence, exhaustion/delete/withdrawal, snapshot/restore after #1253 L2b,
  cross-node only after #1246/independent lab; seek separate approval for remaining slice-3/4
  implementation/live qualification; keep `cpu-allocation` default-off/unadvertised. Evidence: clean host guard,
  2 MiB/1 GiB raw outputs, placement/payload/guest checks, preserved failures/review. Non-claims: bounded 2 MiB
  run is not full slice-2/3/4 qualification; no NUMA/virtio-mem/overcommit/enablement claim.
- **#1204 (Q6):** B4.2 needs separate approval of merged plan, renumbering illustrative
  `live_compute_update_support` from taken field `23`, no migration unless separately planned/pinned,
  default-off gates, high-risk disclosure, independent review. Then B4.3 nested-KVM qualification per plan
  (guest CPU/memory online/growth/ceiling/alignment, no-op/retry idempotence, lost-reply/ambiguous/host
  pressure, stop/start/snapshot/restore/migration fail-closed); B4.4 enablement only after evidence and separate
  decision. Non-claims: no live resize from B4.1/B4.2 tests; no overcommit/shrink/virtio-mem claim.
- **#1203 (Q7):** fix/disclose remaining Wave-7 defects (Core result projection, terminal-vs-retry, attachment
  identity/`image_type`); run remaining O3 live matrix on clean pinned v53.0 (restart/crash,
  lost-reply/ambiguous, partial retry, lifecycle race, broader storage/guest matrix); capability-specific resize
  enablement decision; attach/NIC separate and all three tokens default-off. Evidence: raw HTTP/DB/CH/guest/log
  outputs and independent review. Non-claims: no online attach/NIC/O4 enablement or non-local/other-class claim.
- **#1208 (Q8):** bounded closure-gap requalification on clean locked candidate with exclusive `/dev/kvm`: live
  boot/matching-node create, live stord restart, non-local delete end-to-end, live fault/race injection instead
  of SQLite seeding where required, UI/browser upload if scoped; preserve original non-claims (no resumable/raw
  upload etc.) and evidence archive. Non-claims: prior 176/176 PASS is bounded qualification; accepted
  limitations need decision.
- **#1213 (Q9):** valid independently bootable ISO fixture (GPT/MBR validation and standalone boot proof) with
  firmware boot-manager enumeration/selection for baseline/media-first/volume-first; if ordering not honored,
  record explicit unsupported/no-op limitation and keep `boot-order-ordering` unadvertised; direct-CP
  `[http_tls]` and installed-edge browser qualification on current CSP baseline; track create-time
  parity/cloud-init follow-ups; separate enablement decisions. Non-claims: no boot-order guarantee,
  ATAPI/CD-ROM/eject, live media, or nginx-free console claim.
- **#1253 (Q10):** L2b full-stack direct-kernel snapshot/restore on current main asserting exact boot
  identity/digest/cmdline/artifact paths/platform identity and typed refusals (missing/invalid/mismatched
  destination boot identity, missing artifact, digest mismatch, no firmware fallback, ADR-022 destination
  resolution), terminal `vm_snapshots`, observed-power gate; second genuine direct-kernel family or explicit
  limitation; post-hardening legs; cross-host only after #1246 and second-node/lab. Non-claims: single
  family/firmware regression does not establish second family/cross-host/migration/encrypted claim.
- **#480/#866/#869/#870/#871 (Q11):** establish repeatable 3-/5-node nested-KVM lab/harness (provisioning,
  enrollment, isolated networking/storage, host guards, cleanup, declared scenario matrix) first; then E04
  runtime lanes (running-VM snapshot/clone, agent SIGKILL/restart, cross-node/3-/5-node, paused-marker
  disposition); E07 NFS matrix (nonzero fsid, different mount paths, lease race single winner, cross-host
  attach, `write_unfenced`, disconnect/health/typed error, handoff/revocation); E08 after E07 (3-node real
  copy/re-attach/start on node-b, 5-node capacity, kill/restart mid-copy/rename); E09 only after E07/E08,
  qualified #1246/TLS, P7-5/P7-6, lab and 100-migration/blackout/failure/network-partition matrix, then separate
  enablement review. [Nested-lab runbook](../labs/nested-lab.md), [matrix](../labs/nested-lab-matrix.md), and
  [E07–E09 prep](../labs/e07-e08-e09-qualification-prep.md) are infrastructure/preparation, not qualification.
  Non-claims: no HA/auto-failover/multi-host/fleet/field claim; no encrypted migration from unqualified path.

### 5.7 Explicit decision lane — #1399

**Purpose:** resolve the unsatisfiable W1.3 Core-managed pause-first `local_precopy` (`tcp:`/`unix:`)
requirement and missing `receiver_url` carrier. Non-lab maintainer/security/authority decision; no KVM run.

**Procedure:** review #1399 evidence and open draft PR #1401 proposal; choose (a) explicit
limitation/out-of-scope disposition narrowing executable W1.3/Q1 to Core-managed `shared_storage_memory`,
recording `local_precopy` `tcp:` TLS as separately unqualified/blocked and the `receiver_url` CLI/BFF gap as
open follow-up, with authoritative ADR-056/cluster-spec/contract amendments through reviewed docs PRs; or (b)
reject limitation and require a separately reviewed Core-managed `local_precopy` and `receiver_url`
ADR/security/implementation/qualification plan without fence/default/gate weakening. Keep `unix:` legacy
behavior unchanged/unqualified; v53.0 and advisory-discharge plan remain until #1246 gates pass. Record dated
decision linked to #1399 and reconcile W1.3/Q1 plan language without editing historical migrations.

**Evidence/approval:** decision with approver(s), linked issue/PR, scope/exclusions/residuals, authoritative doc
changes if any, independent review for high-risk authority/security impact. **Stop:** switching lab to fenced
legacy authority, enabling live migration tokens, weakening authority/TLS/defaults, or claiming `unix:`
/`local_precopy` qualification without evidence. **Non-claims:** this plan, draft PR #1401, and #1399 approve no
disposition, do not qualify `local_precopy`, do not satisfy `receiver_url`, and do not close #1399.

## 6. Lab and environment gaps (truthful facts)

- **node3 lacks `8021q`:** kernel `6.8.0-147-generic` had no `8021q` module under
  `/lib/modules/.../kernel/net/8021q/`; `ip link add... type vlan` fails `Unknown device type`, yet node3
  advertises VLAN capabilities and remains healthy/schedulable (#1398). Module fix is lab prerequisite; product
  advertisement/preflight still needs fix or disposition.
- **Console keys are manually provisioned:** default installers do not provision hardened signing keys; missing
  keys fail closed `503 CONSOLE_ROUTE_UNAVAILABLE`. Joined nodes keep `console_enabled=false`, no `jwt.secret`
  /hidden jwt file, no console service/capability.
- **Enrollment HTTPS installer/edge/CA prerequisites:** online enrollment needs release helper/artifacts, HTTPS
  installer/package access and CA/trust prerequisites, isolated management network, and planned CP upgrade for
  migration `0117` under one release restart. Verify packaged quick-install/join flags and certificate-class
  compatibility live, not from source only.
- **Default-off gates remain off:** all listed tokens/relays/legacy direct mode stay off; qualification does not
  turn them on.
- **Pinned CH v53.0 vs candidate v54.2:** pin remains v53.0 with advisory exposure; v54.2 is custom patched
  candidate, not upstream release artifact, not pinned/qualified; no partial pin move/evidence transfer.
- **Release truth:** stable v0.3.0, candidate v0.4.0-rc.23, Stage C open since 2026-12-18 (earliest close
  2027-01-08), `qualified: false`; no stable promotion or `qualified: true` until gates/window complete.
- **Lab evidence roots:** preserved 2026-12-31 W1.3 rerun root `/tmp/opencode/qual-w13-rerun-20261231/` and
  2026-12-30 `/tmp/opencode/qual-1246-*` roots are raw observations only, not merged evidence, qualification, or
  approval; they need archive/host-guard provenance, independent review, and G0–G4 before any claim.

## 7. Reconciliation with G0–G4 and Q0–Q11

This plan preserves the [claim plan](2026-12-30-claim-approval-and-qualification-plan.md) G0–G4, approval record
template, closure checklist, and Q0–Q11 content. Mapping: Lane 0 → Q1/W1.3 prerequisites; Lane 1 → Q1; Lane 2 →
Q2; Lane 3 → Q3; Lane 4 → Q4; Lane 5 → Q5–Q11; `#1399` decision lane → Q0/governance with Q1 scope. The
2026-12-30 lab record and #1395–#1399 observations update current truth without granting approval. Where older
issue blocks state candidate/field/migration facts, this baseline plus re-reading heads at implementation
controls. No lane bypasses G1/G2/G3; no qualification, enablement, pin move, status change, or closure is
authorized. `#1399` needs its own G3/security decision and authoritative doc amendments; Phase 4 needs separate
ADR/implementation/evidence beyond this plan.

## 8. Recommended sequence, PR/merge policy, and closure discipline

1. **Immediate non-lab:** reconcile #1395–#1399 issue/PR state; review/merge only separately approved
   prerequisite fixes with disclosure/review; resolve #1399 disposition; prepare lane artifacts/runbooks/Claim
   Approval Records; reserve exclusive lab slots; keep default-off gates off.
2. **Fix-first gate:** land/review Lane 0 before any W1.3 full-stack rerun; fix node3 `8021q` as lab setup and
   separately fix/probe VLAN advertisement/preflight. Do not attempt W1.3 while #1395–#1398 remain.
3. **Live order:** Lane 1/Q1 first (highest-risk security/VMM blocker and cross-host prerequisite); then Lane
   2/Q2 and Lane 3/Q3 on same two-node lab boundary where possible; then Lane 4/Q4; interleave Lane 5 P1/P2
   non-lab prep without displacing P0/P1 live slots. Q11 lab/matrix before E07/E08/E09/E04 runtime; E09 last
   after E07/E08, #1246, P7-5/P7-6, and lab.
4. **PR/branch policy:** implementation/fix branches are separate from evidence/planning branches; never bundle
   fix, evidence, enablement, and release/status changes. Each PR states scope/non-claims, high-risk disclosure,
   linked evidence, rollback, and `Refs #<issue>`/ `Part of #<issue>` unless closure approved. Independent
   review to `NO FINDINGS` (or recorded disposition) is required before high-risk claims. Do not edit historical
   migrations or pinned fixtures; additive migrations only when required, with heads re-read, hashes pinned,
   upgrade/rollback tested.
5. **Enablement/closure:** no qualification from unit tests/code/partial runs/unmerged draft PRs; no default-off
   enablement without separate approval; no migration-history edits; no authority/TLS/seccomp/port/key
   weakening; no closure without approved disposition and merged evidence. Keep
   #1246/#1262/#1350/#1348/#1345/#974/#1256/#1204/#1203/#1208/#1213/#1253/#480/#866/#869/#870/#871/#1395–#1399
   open until their own gates/dispositions are recorded. Release/status/support-matrix updates only after all
   release gates and release-manager review.

## 9. Validation and explicit non-claims

Checked with applicable repository guards (documentation link checker on this file,
`scripts/check-release-status.py --check`, `git diff --check`) and contains no production, default, gate,
migration, pin, claim, approval, enablement, qualification, or issue-state change. It authorizes no live lab run
or command. Current-state statements are bounded to baseline `edd5bb6a` and checked 2026-12-31 issue/PR state;
future merged PRs must be re-verified.
