# Open issue decisions (approved 2027-01-02)

**Date:** 2027-01-02
**Original decision-packet baseline:** `origin/main@be2290b1` (includes `#1434` Stage C window disposition checklist, `#1435` Q1 G2 review packet, `#1437` decision packet, and `#1438` unapproved `#1416` draft plan).
**Current implementation baseline:** `origin/main@92c2da37` (merge of PR `#1439`).
**Status:** **approved and effective 2027-01-02** for the four decisions
(#1208 Decision A, #1256 slice-3 deferral and slice-2 live deferral, #1345
Decision C, and #1416 Decision B), documentation/governance only. Approved by
repository maintainer `senolcolak` on 2027-01-02. Maintainer sign-off evidence:

- `#1208` Decision A: [decision comment](https://github.com/o3kio/chv/issues/1208#issuecomment-8314043892)
- `#1256` deferral: [decision comment](https://github.com/o3kio/chv/issues/1256#issuecomment-8314043881)
- `#1345` Decision C: [decision comment](https://github.com/o3kio/chv/issues/1345#issuecomment-8314043877)
- `#1416` Decision B: [decision comment](https://github.com/o3kio/chv/issues/1416#issuecomment-8314043855)

This is scope/priority governance only: no live tests, qualification, claim
approval, capability enablement, Cloud Hypervisor pin move, Stage C window
restart, or release-status change follows from these dispositions. The options
below preserve the original rationale and conditions. `#1345` and `#1416`
close via the decision-closure PR once merged; `#1208` and `#1256` remain open
until their evidence/closure requirements are met. Links are relative to this
document under `docs/plans/`.

## Current release and repository truth

- Stable `v0.3.0`; candidate `v0.4.0-rc.23` (tag commit `e057da25`) is **unqualified** (`qualified: false`). Stage C is **open** (opened `2026-12-18T15:00:19Z`) with **day-1 evidence only**; the window is not complete and `docs/release/status.yaml` is unchanged.
- The 2027-01-02 host status observation found a mixed artifact/schema state on `dev` (`chv-controlplane`/`chv-agent` at `16edcdb4`; `chv-stord`/`chv-nwd`/`chvctl` at `e057da25`; CP migrations max `104`). It is a **non-qualifying** read-only observation and cannot supply rc.23 day-2+ Stage C evidence. See [day2-status-check.md](../evidence/production-readiness/v0.4.0-rc23/day2-status-check.md).
- **Maintainer decision pending** between a fresh clean reinstall of the exact published rc.23 artifact with a Stage C window restart and a successor RC on frozen `release/0.4`; see the [Stage C window disposition checklist](2027-01-02-stage-c-window-disposition-checklist.md). The [Stage C window path decision record template](2027-01-02-stage-c-window-path-decision-record-template.md) is PENDING and selects no path. **No default live run is scheduled.**
- Cloud Hypervisor remains pinned to **v53.0** (`448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc`) with the [`#1246` v53.0 advisory-discharge plan](2026-12-29-1246-v53-advisory-discharge-plan.md) in force. `#1246` Q1/W1.3 remains **NOT QUALIFIED / D1 STOP/PENDING** per the [D1 decision request](2027-01-01-1246-d1-approval-decision-request.md), [G2 review packet](2027-01-02-1246-q1-g2-review-packet.md), and PENDING [D1 severity decision record template](2027-01-02-1246-d1-severity-decision-record-template.md).
- Migration heads: Core `0020`, control plane `0120`, monitoring `0002`, nwd-core `0003`; next free slots Core `0021`, CP `0121` (no slot reserved by this packet).
- Multi-host and all default-off gates remain `[CODE-SUPPORTED, UNQUALIFIED]`; authoritative policy is the [claim approval and qualification plan](2026-12-30-claim-approval-and-qualification-plan.md) (including §5.3 closure checklist) and the [issue closure ledger](../governance/ISSUE_CLOSURE_LEDGER.md).

---

## 1. `#1208` — streamed image upload closure disposition

**Issue:** [#1208](https://github.com/o3kio/chv/issues/1208) · **Original ledger:** `decision-needed`.

**Current truth.** Streamed image upload implementation, recovery, and safe delete/reclaim are merged. `#1344` requalification passed **176/176** (0 FAIL) on a clean standard locked build. `#1409` added UI component tests. Those do **not** close the recorded live gaps: exclusive `/dev/kvm` live boot and matching-node template/VM create, live `chv-stord` process restart, non-local delete end-to-end, live crash/race fault injection (existing rows were SQLite-seeded), and browser upload. `#1408` is a console WebSocket smoke, **not** an upload proof. Remaining non-claims include 100 GiB cap beyond metadata boundary, resumable upload, and raw upload.

**Options / disposition choices.**

- **A — one bounded clean-lab closure-gap run:** exact candidate/artifact, exclusive `/dev/kvm`, covering live boot/matching-node create, live `chv-stord` restart, non-local delete, live fault/race, and browser upload; then merge evidence and obtain review before closure.
- **B — dated explicit acceptance** of the residual limitations/non-claims with **no broader claim** beyond the proven upload path; then close.

**What each choice authorizes / changes (and does not).**

- **A** authorizes only the bounded gap run and evidence/review; no production fixes inside the run, capability-token changes, broader storage-class/cross-node claims, or closure before review. Any product defect is split into a separately disclosed fix slice with regression tests (QFB rules).
- **B** authorizes only a dated limitation record and issue/ledger closure; it changes no code, evidence, capability, or claim, and states which gaps remain unproven (no resumable/raw/browser/non-local claim unless separately proven).
- Neither option enables or advertises a capability or changes release status.

**Evidence / review / approval requirements.** Option A: exact candidate/tree, artifact/package hashes, host/KVM/kernel, host guards before/after, commands, raw logs, preserved failures, archive manifest/checksums, and independent read-only review; no SQLite seeding as live fault proof; no boundary weakening. Option B: dated decision record with scope, exclusions, rationale, and named approver in the issue/decision record. Both must meet claim plan §5.3.

**Closure condition.** Bounded gap evidence is merged and reviewed, **or** a dated closure decision explicitly accepts the residual limitations. No claim beyond the proven upload path follows.

**Decision A (approved 2027-01-02).** Approved by maintainer `senolcolak`
([decision comment](https://github.com/o3kio/chv/issues/1208#issuecomment-8314043892)).
Run the five missing live checks together on
one clean, locked build in the next exclusive slot after P0/P1 work. The
176 passing checks cannot tell us whether an interrupted upload leaves a
usable image or whether reclamation works across nodes. Accept no gaps.

Before starting, record the candidate SHA, tree, package digest, lab owner
and exclusive KVM lease. Use disposable storage outside Stage C. Upload
through the browser, create a matching-node template and VM and boot it.
Exercise a real stord restart, live crash and concurrent delete races, and
non-local deletion. Verify recovered state, data integrity and reclamation
after each case. Preserve failed attempts. A missing topology or skipped
case keeps the row open. Route defects through QFB. Require the evidence
and independent review above before closure. Keep all existing non-claims.
`#1208` remains **open** pending the bounded live gap run, merged evidence,
and independent review; no broader upload, storage, capability, pin, or
release claim follows.

---

## 2. `#1256` — performance profiles next step

**Issue:** [#1256](https://github.com/o3kio/chv/issues/1256) · **Original ledger:** `decision-needed`.

**Current truth.** Slices 1–2 are implemented with bounded **2 MiB** live evidence (`#1304`). PR `#1337` (`506157e6`, `2e0c963d`, `8239df42`) already merged the immediate parallel-start winner BFF projection fix and regression tests; the deferred slice-2 live run must still re-verify immediate winner projection and refused-VM fail-closed behavior on the clean exclusive host. Remaining slice-2 gaps: real 1 GiB hugepage pool/allocation/refusal/persistence/exhaustion/delete/withdrawal unqualified, cross-node migration blocked on `#1246` + independent multi-node lab, and post-`#1253` L2b snapshot/restore requalification. Slice 3b carrier/inventory is merged (`#1369`, CP migration `0119`) and adds internal field `cpu_topology_inventory = 23`; the other related internal fields are `compute_reservation_support = 22` from `#1204` B4.1 (`#1364`) and `live_compute_update_support = 24` from `#1204` B4.2 (`#1382`). Slice 3b is inventory/carrier only: no create/update acceptance, CH pinning payload, dedicated resolution, or remaining slice-3 stages (3a/3c–3f) are implemented; slice 4 NUMA/zones is unimplemented/deferred. `cpu-allocation` is default-off/unadvertised; `hugepage-accounting` is a fail-closed compatibility token only.

**Options / disposition choices.** Decisions may combine but remain separate rulings:

1. **Slice 3 implementation/qualification:** approve a bounded implementation and qualification lane for the remaining reviewed slice-3 stages **only with capacity that does not displace P0/P1 qualification lanes**, **or** defer slice 3 with a revisit trigger. This does not approve slice 4.
2. **Slice-2 requalification:** schedule (or defer with rationale) the bounded slice-2 live requalification (re-verify immediate winner projection and refused-VM fail-closed behavior, real 1 GiB pool/allocation/refusal, persistence, exhaustion/delete/withdrawal, 2 MiB baseline, snapshot/restore after `#1253` L2b, cross-node only after `#1246` + lab).
3. **Enablement:** separate later decisions for `cpu-allocation` and `hugepage-accounting`; neither is granted here.

**What each choice authorizes / changes (and does not).**

- Approving slice 3 authorizes implementation behind default-off gates and a later bounded nested-KVM qualification run; it does not reserve a migration slot (take then-next free slot after re-reading heads; pin immutable migrations; no Core migration unless a reviewed plan proves necessary), advertise `cpu-allocation`, enable `dedicated` broadly before stage 3f semantics, or start slice 4. Stage 3f/dedicated resolution stays gated until semantics are complete.
- Deferring slice 3 keeps current code/defaults unchanged and requires a dated revisit trigger; it does not close `#1256` while adopted slices remain unproven.
- Scheduling slice-2 requalification authorizes only that bounded lane on an exclusive lab slot; no defaults or claims change.
- No token, default-off gate, release status, or support-matrix row changes.

**Evidence / review / approval requirements.** Clean locked candidate, pinned CH v53.0, exclusive `/dev/kvm`, exact artifacts, host guards, preserved failures, archive/checksums, named guest matrix, `taskset -p`/`lscpu` and placement/refusal/restore/migration checks, and independent review; high-risk disclosure if a change touches authority/isolation/lifecycle/migration. Token enablement is a separate decision with linked evidence.

**Closure condition.** Adopted slices are qualified or explicitly descoped with recorded limitations, and separate `hugepage-accounting` and `cpu-allocation` enablement decisions are recorded. Closing `#1256` does not enable any token.

**Deferral (approved 2027-01-02).** Approved by maintainer `senolcolak`
([decision comment](https://github.com/o3kio/chv/issues/1256#issuecomment-8314043881)).

**Slice 3.** Defer the remaining slice 3 stages. The inventory carrier alone
cannot enforce placement. Revisit at the first capacity review after
independent review of the single-host slice 2 results, provided an exclusive
slot remains free after P0/P1 commitments. Slice 4 stays deferred. Both
`cpu-allocation` and `hugepage-accounting` remain default-off and unadvertised,
and no migration slot is reserved.

**Slice 2.** Defer the live run until an exclusive host with a real 1 GiB
pool is available. PR `#1337` (`506157e6`, `2e0c963d`, `8239df42`) already
merged the immediate parallel-start winner BFF projection fix and regression
tests. On the clean exclusive host, the deferred run must re-verify immediate
winner projection and refused-VM fail-closed behavior alongside the 2 MiB
baseline, real 1 GiB pool/allocation/refusal/persistence/exhaustion/delete/
withdrawal, and post-`#1253` L2b snapshot/restore. Keep cross-node checks
blocked on `#1246` and an independent multi-node lab. Record them as
outstanding even if single-host checks pass. `#1256` remains open.

**Enablement.** Keep both tokens off and unadvertised pending separate
decisions. Reserve no migration slot. Slice 4 stays deferred.

---

## 3. `#1345` — nginx-free serial-console disposition

**Issue:** [#1345](https://github.com/o3kio/chv/issues/1345) · **Original ledger:** `decision-needed`.

**Current truth.** CSP and nginx-scope fixes merged (`#1356`, `#1361`); same-origin console WebSocket smoke merged (`#1408`). The binary `[http_tls]` path serves basic WebUI/API. **No live nginx-free serial-console or boot-log proof exists.** The [draft limitation proposal](2026-12-30-1345-nginx-free-serial-console-limitation-proposal.md) merged as `#1389` is not the approved disposition and is not current product documentation; the approved disposition is Decision C below. Managed console/boot-log relay remains `[CODE-SUPPORTED, UNQUALIFIED]`, default-off, manual-key, and fail-closed.

**Options / disposition choices.**

- **A — live direct-binary `[http_tls]` proof** on a clean candidate with nginx absent/not in path, on an exclusive lab slot; no `:8444` or new node port; prove listener ownership, WebUI/API/CSP/HSTS, browser and `chvctl` serial console + boot-log, authz/ticket refusals, audit/metrics/secret scans, and installed-edge comparison.
- **B — explicit documented installed-edge limitation:** managed serial console and boot-log require the installed proxy-only nginx TLS edge (or named equivalent), while basic WebUI/API remains nginx-free; update acceptance criteria/docs.
- **C — narrower support statement** (same truth, smaller claim): nginx-free direct binary mode supports only basic WebUI/API and does not support serial console/boot-log; managed console requires the installed edge.
- **D — rejected:** expose `:8444`, add a port, per-node `IP:8444` maps, `?proxied=false`, legacy direct mode, or shared-secret fallback.

**What each choice authorizes / changes (and does not).**

- **A** authorizes only the bounded live proof and evidence/review; it does not enable the managed relay, change defaults, expose `:8444`, add a port, or close `#1348`. If proof cannot be captured, stop and bring exact candidate/commands/logs back for a B/C decision; do not weaken boundaries.
- **B** authorizes a dated limitation record plus matching deployment/operations/acceptance-criteria updates; it does **not** claim direct binary serial console works and does not qualify or enable the relay.
- **C** authorizes only the narrower truthful support statement and matching docs; it is not a code defect fix and does not qualify or enable anything.
- **D** remains rejected and is listed only to rule it out.
- None of A/B/C closes or qualifies `#1348`/`#1350`, enables the managed console gate, or changes joined-node console posture.

**Evidence / review / approval requirements.** Option A: exact candidate/package/config/key hashes, host guards, nginx-absent/listener/firewall proof, browser and CLI captures, exact refusal codes, content-free audit/metrics, secret/log/URL scans, preserved failures, archive/checksums, independent security/authz review, and maintainer claim/limitation decision. Options B/C: dated maintainer decision with rationale, exact scope (browser/CLI/boot-log, package vs manual install), why the limitation is safe, unchanged security boundaries, and docs/acceptance-criteria edits; no live run is claimed. All must meet claim plan §5.3.

**Closure condition.** The maintainer decision and matching acceptance-criteria/docs update are merged. For Option A, live proof evidence is also merged and reviewed. `#1348` remains open for its separate live relay matrix and enablement decision.

**Decision C (approved and accepted 2027-01-02).** Approved by maintainer
`senolcolak`
([decision comment](https://github.com/o3kio/chv/issues/1345#issuecomment-8314043877)).
Limit direct binary support to basic WebUI/API. The same-origin route and
#1408 smoke establish routing only. Neither proves guest serial I/O or
boot-log retrieval. Narrowing the documented scope avoids a second live matrix
while the managed relay itself remains unqualified.

**Narrowed support boundary.** Direct binary `[http_tls]` supports **basic
WebUI/API only**. Browser and `chvctl` serial console and boot-log access
require the installed proxy-only nginx TLS edge. The edge alone does **not**
enable or qualify the managed relay. There is no `:8444` exposure, no new node
port, and no legacy fallback under this support statement. Keep the existing
ticket, mTLS and capability checks, joined-node defaults and fail-closed
routing. Reject Option D in full. `#1348` and `#1350` remain separate.

**Acceptance criteria and docs.** For package, quick and manual installs using
direct `[http_tls]`, exclude browser and `chvctl` serial console and boot-log
access from support. Require the installed proxy-only nginx TLS edge for
managed console and boot-log use. Align
[deployment](../DEPLOYMENT-ARCHITECTURE.md),
[operations](../OPERATIONS.md), the [edge example](../examples/nginx/README.md),
and current deployment/packaging/install docs. Reconsider direct support only
with reviewed Option A evidence. `#1345` closes as part of the decision-closure
PR once merged.

---

## 4. `#1416` — `receiver_url` carrier disposition (`#1399` item 2)

**Issue:** [#1416](https://github.com/o3kio/chv/issues/1416) · **Original ledger:** `decision-needed`.

**Current truth.** No supported `receiver_url` carrier exists in `chvctl` or the backend-for-frontend (BFF): `chvctl migrate start --receiver-url` is rejected and no BFF/API field carries it. The approved 2026-12-31 `#1399` limitation/scope disposition ([record](2026-12-31-1399-core-local-precopy-limitation-and-q1-scope.md)) remains in force, places Core-managed pause-first `local_precopy` out of current qualification scope, and **authorizes no code change** now. `local_precopy` `tcp:` TLS remains separately unqualified/blocked; live legacy `unix:` CLI/BFF proof remains unexecuted/unqualified/out of current scope because this carrier is absent.

**Draft plan (decision input only).** The [2027-01-02 #1416 receiver_url carrier draft implementation plan](2027-01-02-1416-receiver-url-carrier-draft-plan.md) is **unapproved** and is decision input only; it authorizes no code.

**Options / disposition choices.**

- **A — approve a reviewed additive contract/proto/CLI/BFF carrier plan first,** then implement with tests and high-risk review.
- **B — record a documented limitation** and close as **deferred** with an explicit revisit trigger.

**What each choice authorizes / changes (and does not).**

- **A** authorizes plan preparation and review only; implementation starts only after the plan is separately approved. The plan must preserve Core-managed `shared_storage_memory`-only authority, typed/default-safe `receiver_url` validation, no silent legacy/pause-first downgrade, ADR-056 mandatory TLS for every `tcp:` migration, D-CL7 isolation, default-off gates, and unchanged unqualified `unix:` legacy behavior. Additive schema/proto only if required; no historical migration edits; no migration slot reserved (take then-next free slot after re-reading heads). It does not qualify `local_precopy` or `unix:` or enable any migration capability.
- **B** authorizes a dated limitation record, exact revisit trigger, and closure as deferred/not planned for the current program; it changes no code, contract, proto, CLI, BFF, migration, gate, or claim.
- **Neither option** yields a `local_precopy` or `unix:` qualification claim, changes `#1399`'s limitation decision, or enables/advertises migration.

**Evidence / review / approval requirements.** Option A: reviewed contract/proto/CLI/BFF plan with threat/authority/TLS/default-off analysis; implementation with targeted and workspace tests, `make docs-check`, migration immutability checks if additive migrations are required, high-risk disclosure, and independent security/authority review to `NO FINDINGS` or recorded findings disposition. Option B: dated maintainer decision with scope, revisit trigger, and non-claims recorded in the issue and closure record. Both must meet claim plan §5.3.

**Closure condition.** Maintainer disposition is recorded. If Option A: the reviewed plan, implementation, and tests merge with `Closes #1416`. If Option B: the dated limitation/deferral record merges and the ledger/issue are updated. No `local_precopy`/`unix:` qualification claim follows either way.

**Decision B (approved 2027-01-02).** Approved by maintainer `senolcolak`
([decision comment](https://github.com/o3kio/chv/issues/1416#issuecomment-8314043855)).
The disposition is recorded in the
[2027-01-02 #1416 receiver_url limitation and deferral record](2027-01-02-1416-receiver-url-limitation-and-deferral.md).
Defer the carrier for this program. Neither `chvctl` nor the BFF/API accepts a
migration receiver URL. Do not add a flag, field or fallback. A new destination
input would expand the authority surface for a path outside the approved #1399
scope.

Revisit when a maintainer adopts a specific legacy `unix:` CLI/BFF acceptance
case or formally reopens Core-managed `local_precopy` scope. Start with the
Option A contract and security review. Preserve Core `shared_storage_memory`
only, mandatory ADR-056 TLS for every `tcp:` migration, D-CL7 isolation and
default-off gates. Neither `unix:` nor `local_precopy` is qualified. The
limitation and trigger are recorded on #1416; `#1416` closes as deferred/not
planned as part of the decision-closure PR once merged, and the ledger row and
snapshot are updated accordingly.

---

## 5. Related decisions prepared elsewhere (linked, not duplicated)

- **`#1246` / `#1262` Q1/W1.3 D1 + G2:** complete the [D1 decision request](2027-01-01-1246-d1-approval-decision-request.md) and [Q1 G2 independent high-risk review packet](2027-01-02-1246-q1-g2-review-packet.md). The [D1 severity decision record template](2027-01-02-1246-d1-severity-decision-record-template.md) is PENDING, selects no outcome, and approves nothing. W1.3/Q1 remains NOT QUALIFIED; pin stays v53.0 until all gates pass.
- **Release Stage C:** use the [Stage C window disposition checklist](2027-01-02-stage-c-window-disposition-checklist.md) for the fresh exact rc.23 reinstall/window restart vs successor RC decision. The [Stage C window path decision record template](2027-01-02-stage-c-window-path-decision-record-template.md) is PENDING, selects no path, and authorizes no live run or status change. This packet does not choose or restart a window.
- **`#1348` / `#1350` W2/W3 live lanes and Phase 4 trust decisions:** see [W2/W3 qualification prep §4–§5](2026-12-30-w2-w3-qualification-prep.md) for console signing-key provisioning/rotation, ADR-058 per-node console trust, WebUI CSR migration, legacy retirement, and joined-node console posture. Those decisions and any qualification evidence remain pending.

## 6. Explicit non-claims

- These decisions set scope and priorities only. No live tests were run. Qualification, claim approval, enablement, pin move, Stage C restart and release decisions remain separate; nothing in this record approves them.
- Release truth remains: stable `v0.3.0`; candidate `v0.4.0-rc.23` unqualified; Stage C open with day-1 evidence only; the 2027-01-02 host drift observation is non-qualifying; no default live run is authorized; Cloud Hypervisor pinned v53.0 with the `#1246` advisory-discharge plan in force.
- `#1208` (approved Decision A) and `#1256` (approved slice-3 deferral and slice-2 live deferral) remain **open** until their respective evidence and closure requirements are met. `#1345` closes on the accepted Decision C boundary as part of the decision-closure PR once merged, and `#1416` closes as deferred/not planned with its [dated limitation/deferral record](2027-01-02-1416-receiver-url-limitation-and-deferral.md) in the same PR. `#1348`/`#1350`/`#1246`/`#1262` remain unchanged and governed by their existing records, including the PENDING decision-record templates.
