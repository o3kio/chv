# Claim approval and qualification plan (2026-12-30)

**Status:** planning and governance document only. This document defines how
the remaining open CHV capability claims are approved, qualified, enabled, and
closed. It changes no production code, proto/generated Rust, migration,
capability advertisement/enablement, qualification claim, issue closure,
release status, or release tag. No claim is approved or qualified by this
document; each claim still requires its own reviewed evidence and recorded
maintainer decision.

**Status reconciliation (2027-01-01):** Current baseline is
`origin/main@859136fc` (merge of PR `#1429`), which includes PR `#1428`
[Q1/W1.3 live qualification evidence](../evidence/migration-tls-q1-qualification-1efaf7d0.md)
on tested product baseline `1efaf7d0` and PR `#1427` clean-install
control-plane firmware fix. The `#1428` evidence records live PASS for the
exercised narrowed Core-managed shared-storage Q1 scope, but W1.3/Q1 is **NOT
QUALIFIED / D1 STOP/PENDING** because G1 approver dispositions for
unexecuted/residual items, G2 independent high-risk review plus
security/data-protection approver acceptance, G3 maintainer approval, and D1
(pin/advisory decision, including advisory-discharge plan §5 exit criteria) are
pending; see the
[D1 decision request](2027-01-01-1246-d1-approval-decision-request.md).
`#1396` closed 2027-01-01 within its own scope (`#1426` fresh `1efaf7d0`
evidence; `#1427` QFB firmware fix). The default next step for Q1 is the
G1/G2/G3/D1 decision path, not another full-stack rerun. Dated 2026-12-30/31
statements below are preserved as historical context; this 2027-01-01 state
and the [issue closure ledger](../governance/ISSUE_CLOSURE_LEDGER.md) control.

**Baseline:** `origin/main@93c7afe9` (merge of PR `#1373`, which includes the
post-Wave-11 merges `#1369`–`#1373`). Committed migration heads on this
baseline are:

- Core: `0020_iso_media_boot_order_operations.sql`
  (`crates/cellhv-core-store/migrations`)
- Control plane: `0119_vm_cpu_allocation_carrier.sql`
  (`cmd/chv-controlplane/migrations`) — `0117` is `#1350`, `0118` is `#974`,
  `0119` is `#1256`
- Monitoring: `0002_checks.sql` (`cmd/chv-controlplane/monitoring-migrations`)
- nwd-core: `0003_add_peer_vteps_column.sql`
  (`crates/chv-nwd-core/migrations`)

Release truth is unchanged: stable `v0.3.0`, candidate `v0.4.0-rc.23`,
Stage C window opened 2026-12-18 (earliest close 2027-01-08), `qualified:
false`; multi-host remains `[CODE-SUPPORTED, UNQUALIFIED]`. See
[`docs/release/status.yaml`](../release/status.yaml).

**Current baseline (2027-01-01):** `origin/main@859136fc` (merge of `#1429`)
includes `#1380` (W1.1/W1.2), `#1404`/`#1405`/`#1406` with `#1412`/`#1415`
follow-ups, `#1425` (product fixes through `1efaf7d0`), `#1426` (`#1396` live
verification and closure), `#1427` (clean-install CP-role firmware fix), and
`#1428` (Q1/W1.3 evidence on `1efaf7d0`). GitHub state checked 2027-01-01:
`#1395`–`#1399` are closed; `#1246` remains OPEN/CODE-SUPPORTED/UNQUALIFIED
pending G1/G2/G3/D1. Historical baselines `93c7afe9` and `f4ada4ae` below are
preserved as of their dates; `#1396` was still open at the 2026-12-31 snapshot.

**Authoritative inputs:** [`CONTRIBUTING.md`](../../CONTRIBUTING.md)
(high-risk disclosure rule), the
[Wave 9 maintainer decisions](2026-12-29-wave9-maintainer-decisions.md), the
[Wave 11 open-issue analysis plan](2026-12-29-wave11-open-issue-analysis-and-next-phase-plan.md),
the approved [issue #1399 Core `local_precopy` limitation and Q1 scope disposition](2026-12-31-1399-core-local-precopy-limitation-and-q1-scope.md) (approved and effective 2026-12-31 by maintainer `senolcolak`, [decision comment](https://github.com/o3kio/chv/issues/1399#issuecomment-8266932078); authoritative ADR-056 §11 / cluster spec §14 item 6 / contract §3.5/§11 item 6 amendments recorded in the 2026-12-31 docs PR; see its §2 and §2.1),
the [`#1246` r4 evidence](../evidence/vmm-requalification/v54.2-restart-syscall-patched-requal-r4/README.md),
the [`#1246` advisory-discharge plan](2026-12-29-1246-v53-advisory-discharge-plan.md),
the [`#1262` dispositions](../specs/ops/cloud-hypervisor-reference.md#post-v53-upstream-feature-tracking-1262),
the [`#1348` transport safety analysis](2026-12-29-1348-console-transport-safety-analysis.md),
the [`#1350` node enrollment plan](2026-12-29-webui-node-enrollment-plan.md),
the [`#1256` slice-3 design](2026-12-29-1256-slice3-cpu-allocation-design.md),
the [`#1204` B4.2 implementation plan](2026-12-29-wave11-1204-b4-2-implementation-plan.md),
and the evidence docs for `#1208`, `#1213`, `#1203`, `#1253`, and `#1256`.

## 1. Claim vocabulary and hard rules

### 1.1 Separate the four questions

A capability can be in a different state for each question. Do not collapse
them into one "done" label.

| Question | Meaning | Required artifact |
|---|---|---|
| **Implemented / code-supported** | Production code is merged and wired (or explicitly gated off). | Merged reviewed PR(s), tests, disclosure. Does **not** permit a qualification, enablement, or support claim. |
| **Qualified** | Reviewed evidence proves the stated behavior at a named tier in the release tier legend (`CI-VERIFIED`, `CONTAINER-VERIFIED`, `KVM-VERIFIED`, `MULTI-HOST-VERIFIED`). | Evidence doc under `docs/evidence/` with exact candidate/commit, host/kernel, artifact hashes, commands, outcomes, preserved failures, archive/host-guard provenance, and independent review. |
| **Approved** | A maintainer (and the required security/data-protection approver) explicitly accepts the claim, its scope, exclusions, and residuals, and authorizes the next action (claim, merge, pin move, enablement, or closure). | Dated decision record in `docs/plans/` or the issue, signed by the required approver(s), linking the evidence and any accepted residuals. Approval is not evidence and cannot substitute for a missing qualification run. |
| **Enabled / advertised** | A default-off capability token, advertisement, UI/CLI control, or gate is turned on for the qualified scope. | Separate capability-specific enablement decision with linked evidence; default-off gates stay off until then. |
| **Released / supported** | The claim is reflected in the support matrix, release notes/status, and release gates for an immutable candidate/tag. | `docs/release/status.yaml` and consumer blocks updated, release gates passed, no evidence transfer between tags. |

**Closed** means the issue's acceptance criteria are met, or maintainers
explicitly record an accepted limitation/non-claim disposition. It does not
follow automatically from implementation or a partial evidence run.

### 1.2 Non-negotiable rules

1. **No qualification claim from unit/integration tests, partial harness
   runs, uncommitted worktrees, or code alone.** Passing automated tests is
   necessary but is never a live qualification.
2. **Evidence must be attributable and reproducible.** Record exact commit
   and tree, host/kernel, `/dev/kvm`, binary/artifact hashes, commands,
   durations, markers, logs, DB/artifact hashes, pass/fail totals, attempt
   history, and host-guard before/after. Preserve failed attempts; do not
   patch an evidence binary or harness to turn a failure into a pass.
3. **High-risk changes require disclosure and linked evidence.** Data-loss
   paths, isolation/sandboxing, mTLS/authz, lifecycle authority, migrations,
   privilege grants, and console/auth transport must state the risk, the
   verification evidence, and the rollback path per
   [`CONTRIBUTING.md`](../../CONTRIBUTING.md). Independent read-only review
   to `NO FINDINGS` (or recorded findings disposition) is required before
   approval of high-risk claims.
4. **Default-off gates remain off until separate enablement approval.**
   `online-volume-resize`, `online-volume-attach`, `online-nic-attach`,
   `boot-order-ordering`, `iso-media-attach`, `cpu-allocation`, live-compute
   tokens/flags, and the managed console/boot-log relay stay default-off or
   unadvertised until their own evidence and enablement ruling pass.
5. **Do not weaken boundaries to make a claim pass.** No `--seccomp false`,
   `log`, or `errno` qualification, no plaintext migration fallback, no
   `:8444` exposure or new node port, no `jwt.secret` distribution to joined
   nodes, no CP-minted node private keys, and no silent downgrade of
   migration/bootstrap/console trust.
6. **Migration discipline.** Never edit historical migrations or pinned
   fixtures. New migrations are additive, pinned, and recorded in the phase-D
   table. Take the then-next free slot at implementation time after
   re-reading the head; no later slot is reserved by this plan. Current heads
   on 2027-01-01 are Core `0020` and CP `0120` (next free Core `0021`, CP
   `0121`); the `93c7afe9` baseline list above is historical (`0119` was the
   then-head).
7. **Lab exclusivity.** Live qualification legs may not run concurrently
   without explicit exclusive `/dev/kvm` and deployment-root coordination.
   Build with the standard `cargo build --release --workspace --locked`
   release profile; temporary lockfile normalization, diagnostic flags, or
   host-side workarounds are not qualification.
8. **Truthful closure.** Keep issues open while acceptance criteria, evidence
   review, enablement decisions, or required limitation records are missing.
   `Refs #<issue>` / `Part of #<issue>` is used unless closure is explicitly
   approved.

## 2. Approval gates and roles

Every claim follows the same gate sequence. A gate may be recorded as "not
requested" only when the decision is explicitly not to enable or claim the
capability.

| Gate | Owner | Required outcome |
|---|---|---|
| **G0 — Claim request** | Claim owner | Written claim statement with scope and exclusions, requested tier, candidate/baseline, current implementation status, evidence links, migration/proto impact, capability/token status, risk disclosure, and rollback. |
| **G1 — Evidence qualification** | Qualification operator + independent verifier | Evidence package satisfies §1.2 and the lane's acceptance matrix; host guard and archive provenance recorded; all failures preserved; no production shortcut. |
| **G2 — Technical / security review** | Independent reviewer + security/data-protection approver as applicable | Review to `NO FINDINGS` or recorded disposition; high-risk disclosure checked; no boundary weakening; migration immutability verified. |
| **G3 — Maintainer approval** | Named maintainer approver(s) | Dated decision accepting the claim scope, exclusions, residuals, and (if requested) next action: claim, pin move, enablement, or closure. |
| **G4 — Enablement / release** | Claim owner + release manager | If enabling/claiming: capability-specific gate/token decision, docs/status/support-matrix/CHANGELOG update, `make docs-check`, release gates; issue closure only after G3/G4 conditions are met. |

**Approval record template** — every approved claim should have a record with:

```text
Claim / issue:
Requested tier and scope:
Exclusions / accepted limitations:
Candidate baseline / commit / tree:
Implementation PR(s):
Evidence doc(s) and archive hashes:
Host/kernel, artifact hashes, commands, pass/fail totals:
High-risk disclosure and independent review:
Migration/schema/rollback/upgrade notes:
Capability token / advertisement decision (if any):
Maintainer approver(s) and date:
Security/data-protection approver (if required):
Release/status changes required:
Issue closure decision and follow-up issues:
```

Roles used below are functional, not new project offices: claim owner,
qualification operator/lab owner, independent reviewer, security/high-risk
approver, release manager, and maintainer approver. One person may hold more
than one role where repository policy permits, but evidence authorship and
independent review remain separate.

## 3. Claim inventory and current truth (baseline `93c7afe9`)

### 3.1 Post-baseline merged work that changed the inventory

| PR | Issue(s) | What is merged | What it does **not** claim |
|---|---|---|---|
| `#1371` | `#1350` | WebUI Add host, pending invitations, `chvctl node join-token`, `chv-node-join`, installer join-bundle/join-token modes, token-only CSR enrollment, CP migration `0117`. | No real-host/two-node/nested-KVM lab qualification; no multi-host support claim; Phase 4 per-node console trust/CSR migration/legacy retirement remain open. |
| `#1370` | `#974` | Option A never-materialised boot-volume reclamation implementation, CP migration `0118`, guards/exact-locator cleanup, regression tests. | Unit/integration tests only; not lab/KVM-qualified; no capability token or release claim. |
| `#1369` | `#1256` | Slice 3b CPU topology/SMT/offline/isolated inventory and allocation carrier, additive internal proto field `23`, CP migration `0119`. | No create/update acceptance, no CPU pinning/exclusivity enforcement, no capability advertisement; `cpu-allocation` remains default-off/unadvertised; slice 3 is not qualified. |
| `#1372` | `#1348`, `#1345` | Managed console/boot-log relay through the BFF over existing agent mTLS/UDS, CP-only Ed25519 node-bound tickets, additive `ConsoleService` RPCs, default-off gate, typed old-agent/refusal behavior, no new node port; installer/docs updated. | `[CODE-SUPPORTED, UNQUALIFIED]`; live single-host UDS/multi-host mTLS, ticket replay/cross-node rejection, key provisioning/rotation, revocation, drain, backpressure, no-`:8444` firewall evidence remain outstanding. Default installers do not provision console signing keys; missing keys fail closed with `503 CONSOLE_ROUTE_UNAVAILABLE`. |
| `#1373` | `#1246`, `#1262` | Fixed-baseline r4 six-leg campaign at leg/harness tier and root/non-root adapter/runtime-level production-default TLS evidence; `#1262` final per-row dispositions recorded. | Full L1 exits not satisfied: no live full-stack `chvctl → BFF → CP → agent → stord/nwd` TLS orchestration, no live CP preflight-before-journaling/`migration_intent`, no live CP rotation/CSR/advertise ordering, and no dedicated D-CL7 cross-host migration. Pin stays v53.0; no advisory closure or `#1246` closure; no `#1262` row adopted. |

### 3.2 Active claim candidates

| Issue(s) | Claim dimension | Current truthful state | Requested next claim / tier | Remaining qualification gates | Approval / decision required |
|---|---|---|---|---|---|
| `#1246`, `#1262` | Cloud Hypervisor migration memory-stream mTLS; VMM pin; advisory exposure | Implementation merged; r4 six-leg PASS at leg/harness tier; TLS PASS at adapter/runtime tier root+non-root; pin v53.0 with two high-severity advisories visible; `#1262` dispositions recorded (no adopt; 11 defer; `cpus.kvm_hint_realtime` won't-do). PR `#1428` merged 2027-01-01 Q1/W1.3 evidence on tested baseline `1efaf7d0`: exercised narrowed Core-managed shared-storage scope PASS (shared-storage migration with PCAP/plaintext scans, pre-send cancel, destination failure/cleanup/retry, isolation/mismatched-CA refusals, rotation/advertise ordering, orphan sweep, cleanup-pending/reaper convergence, D-CL7 direct-CH TLS/wrong-CA/boundary/seccomp/guest continuity, host security regression, fresh advisory snapshot); `#1396` closed 2027-01-01; `#1427` fixed clean-install CP-role firmware provisioning. | Production-default migration TLS claim at the qualified pin envelope; conditional atomic pin move and advisory closure. | Complete the [D1 decision request](2027-01-01-1246-d1-approval-decision-request.md): G1 approver dispositions for unexecuted/residual items (S10 mixed-version peers/upgrade drain, in-flight rotation, live `unix:` blocked by `#1416`, `#1396` negative tombstone refusal, S21 source Start/Reboot/Resume refusal and legacy non-VLAN acceptance, S17 r4 archive residuals, witness/`source_migration_volume_reminders` semantics, Q1 disclosures), G2 independent high-risk review plus security/data-protection approver acceptance, advisory-discharge plan §5 exit criteria (including r4 six-leg requalification disposition), and G3 maintainer/D1 decision. Under the approved 2026-12-31 [issue #1399 limitation/scope disposition](2026-12-31-1399-core-local-precopy-limitation-and-q1-scope.md), Core-managed pause-first `local_precopy` is out of current Core-managed qualification scope and `local_precopy` `tcp:` TLS remains separately unqualified/blocked per ADR-056 §11, is not satisfied by shared-storage evidence, and is not a prerequisite; `#1246` remains open/unqualified until all gates pass. Issue #1399 is closed; issue #1399 item 2 (`receiver_url` CLI/BFF carrier) is tracked by open follow-up #1416. | G2 review/security acceptance and G3 maintainer approval of candidate/pin move/claim (and advisory-discharge exit criteria disposition); interim stay on v53.0 + advisory-discharge plan if any gate is missing or fails. |
| `#1350` | WebUI Add-host and CLI one-liner node enrollment | Implementation merged (`#1371`), CP migration `0117`, automated Rust/UI/installer/packaging tests and independent review. | Live two-node nested-KVM qualification of both enrollment flows and zero-interruption invariants; no general multi-host support claim. | Fresh-host package/tarball/helper join, WebUI bundle flow, token-only CSR one-liner, refusal matrix (expired/wrong-node/cancelled/active/tombstone/legacy/max-uses/concurrent), pre-`0117` upgrade with planned CP restart, packaging smoke, PID/start-time/`NRestarts`/continuous-probe/in-flight-VM evidence, no `jwt.secret`/CP-held key/new port; Phase 4 per-node console trust, WebUI CSR migration, legacy retirement. | Security/authz review + maintainer approval for live qualification claim; keep multi-host support unqualified until E13-style gate; close only after evidence and Phase 4 disposition. |
| `#1348`, `#1345` | Managed serial console and boot-log relay; nginx-free WebUI/console path | Relay implementation merged (`#1372`); CSP/nginx/browser smoke fixes merged (`#1356`/`#1361`); current state `[CODE-SUPPORTED, UNQUALIFIED]`; keys manual, missing keys fail closed; legacy direct mode default-off. | Live single-host UDS and multi-host mTLS console/boot-log qualification; supported nginx-free serial-console path or explicit limitation acceptance. | Live browser/CLI end-to-end through the BFF edge and direct `[http_tls]`; cross-node ticket rejection/replay/expiry/audience/node binding; key provisioning/rotation/revocation; old-agent/missing-capability typed refusal with no `:8444` fallback; VM stop/delete drain; reconnect/backpressure; frame/idle/scrollback/boot-log bounds; content-free audit/metrics; firewall proof that `:8444` is not exposed and no new port exists; verify direct-CP/installed-edge CSP/browser flow on current baseline. | Security/authz review + maintainer claim/enablement decision; close `#1348`/`#1345` only after live evidence and accepted nginx-free/limitation decision. |
| `#974` | Never-materialised boot-volume reclamation (data-loss path) | Implementation merged (`#1370`), CP migration `0118`, guards/exact locator/cleanup/regression tests, high-risk disclosure, independent review. | KVM/full-stack qualification of the reclamation safety matrix; no capability token claim. | Full-stack deterministic failed-create → VM delete reclamation; materialised boot-volume retention (`#792`); partially materialised `DeleteVolume` convergence; lease/competing/dependency/backup/generation/provenance guards; `#1015`/`#1036` retention; legacy/unmarked typed refusal; symlink/sibling/alternate-locator refusal; stord partial residue cleanup and idempotent replay; crash/restart recovery; upgrade ordering agents/Core before CP emits create-reclaim; migration immutability and rollback verification. | Data-loss/high-risk approver + maintainer approval of lab evidence and closure/claim. |
| `#1256` | Per-VM performance profiles: hugepages and CPU allocation/topology | Slices 1–2 implemented and automated-tested; bounded 2 MiB live evidence (`#1304`); slice 3b carrier/inventory merged (`#1369`, CP `0119`, proto field `23`); slice 3 remaining stages and slice 4 not implemented; `hugepage-accounting` is a fail-closed compatibility token; `cpu-allocation` default-off/unadvertised. | Slice 2 live qualification completion; slice 3 implementation/qualification; separate enablement decisions per token; slice 4 stays deferred. | Slice 2: 1 GiB hugepage pool/allocation/refusal, snapshot/restore after `#1253` L2b, cross-node after `#1246` + multi-node lab, parallel-start BFF project/truthfulness check, guest 128 MiB panic limitation recorded. Slice 3: implement remaining model/Core/runtime/CP/BFF/migration/dedicated stages per accepted design, then live topology/SMT/offline/isolated, explicit affinity, exclusive allocation, no-overlap, `taskset -p`/`lscpu`, restore/migration re-pin/mismatch refusal, legacy/direct refusal, withdrawal/freshness. Slice 4: defer/design separately. | Maintainer approval for slice 3 implementation capacity (not displacing P0/P1) and separate enablement decisions for `hugepage-accounting`/`cpu-allocation`; no token advertised from tests or slice 3b alone. |
| `#1204` | B4 live CPU/memory update (ADR-052) | B4.1 create-time reservations merged (`#1364`), internal support field `22`, no durable CP carrier, no B4.2 live execution, no token/qualification; B4.2 implementation plan merged (`#1367`) awaiting separate approval. | Approve B4.2 implementation (default-off internal gates, CAS/progress/refusal), then B4.3 nested-KVM qualification, then separate B4.4 enablement decision. | B4.2 implementation must renumber its planned internal `NodeInventory.live_compute_update_support = 23` because field `23` is now `cpu_topology_inventory` (`#1369`); use then-next free field after re-reading proto, additive `ResizeVmRequest.expected_generation = 7`, no migration unless separately approved. B4.3: nested-KVM guest CPU online/ACPI memory online, growth/ceiling/alignment, no-op/retry, partial/lost-reply/ambiguous, host memory pressure, stop/start/snapshot/restore/migration behavior, pinned CH/guest matrix. B4.4: tokens/UI/CLI/CP only after evidence. | Maintainer approval to start B4.2 implementation; security/data-loss review and maintainer approval for B4.3 claims; separate B4.4 enablement decision. No token/flag/UI claim before then. |
| `#1203` | B3 online disk resize/attach and online NIC attach | Offline resize merged; online path merged behind default-off gates; `#1351` production-default refusal PASS and diagnostic live resize/XFS/ext4/fault/race/retry scenarios; `#1334` hermetic seams only. `online-volume-resize` (local raw `data`, growth-only, attached running VM) is a scoped candidate; attach/NIC unqualified; all tokens default-off/unadvertised. | Complete O3 live matrix and make a capability-specific staged O4 enablement decision (likely `online-volume-resize` first); no claim for attach/NIC without their own evidence. | Durable attachment-identity/token work, capability policy, UI/CLI controls per qualified scope; live restart/crash/agent-stord-CP inspection, lost-reply/ambiguous, storage-grown/device-pending partial retry, concurrent lifecycle race, broader guest/filesystem/storage matrix; CP partial `RetryPending` message observation fixed or documented; non-local/other classes stay out of scope. | Maintainer enablement decision per capability after evidence; high-risk review; update `#1050` row 16 only for qualified scope; keep attach/NIC off. |
| `#1208` | Streamed image upload through BFF to stord with checksum and safe delete/reclaim | Implementation merged; requalification `#1344` passed 176/176 on clean locked build; issue open for bounded closure gaps. | Close `#1208` only after bounded gap requalification or explicit maintainer acceptance of residual non-claims. | Exclusive `/dev/kvm` live boot and matching-node template/VM create; live `chv-stord` process restart; non-local delete end-to-end; real crash/race fault injection instead of SQLite-seeded rows; UI/browser upload; 100 GiB cap boundary/non-resumable/raw-upload non-claims recorded. | Maintainer closure decision after evidence review; no capability claim from the existing partial matrix beyond its scope. |
| `#1213` | ISO/CD-ROM media attach and boot-order edit | Stopped-VM implementation merged (`#1325`/`#1330`); non-root DAC refusal and UI smoke PASS; CSP fixed (`#1356`/`#1361`); `iso-media-attach`/`boot-order-ordering` default-off/unadvertised; boot-order firmware discrimination unproven (invalid fixture, all boots picked Ubuntu `Boot0007`). | Qualify `iso-media-attach`; prove or explicitly reject `boot-order-ordering`; run direct-CP/installed-edge UI qualification on current baseline. | Valid independently bootable ISO fixture (GPT/MBR valid, standalone boot proof, firmware boot-manager enumeration) showing ISO vs OS disk selection; if firmware does not honor ordering, keep `boot-order-ordering` unadvertised/no-op; direct-CP/installed-edge browser qualification using fixed serving path; create-time parity/cloud-init follow-up issues; keep naming truthful (no ATAPI/CD-ROM/eject claim). | Separate capability enablement decision per token; maintainer acceptance of unsupported/no-op outcome if firmware proof fails; close only after evidence + follow-ups tracked. |
| `#1253` | ADR-022 direct-kernel boot (kernel + initramfs + cmdline) | Code-supported/unqualified; lifecycle, cloud-init/userspace marker, network policy, reboot/stop-start, full `chv-agent` restart, Ubuntu/Debian firmware regression proven in prior evidence; Debian direct-kernel typed `BOOT_IMAGE_UNSUPPORTED`; snapshot/restore requalification and cross-host remain. | Complete residual qualification or record explicit limitation; keep code-supported/unqualified until then. | L2b live snapshot/restore on current main after `#1302` (exact boot identity/digest/cmdline/artifact paths/platform identity; typed missing/invalid/mismatched destination identity/artifact/digest refusal; no firmware fallback; terminal `vm_snapshots` lifecycle; observed-power gate); second genuine direct-kernel family or explicit maintainer limitation record; post-hardening cloud-init/network/firmware/full-agent-restart legs; timing/unsynced crash-consistency limits; cross-host migration/artifact distribution only after `#1246` + second node/lab. | Maintainer closure decision after evidence or explicit limitation record; migration security review for cross-host. |
| `#480` | Repeatable 3/5-node nested-virt lab and full-stack multi-node scenario | Partial lab smoke only; no declared repeatable topology/harness matrix. | Establish enabling lab infrastructure; no qualification claim until scenario matrix evidence is linked. | Provisioning/package/service enrollment, isolated networking/storage, host-guard/cleanup, 3-node and 5-node topology, declared scenario matrix with pass/fail/run IDs under `docs/evidence/cluster-1.0/`. | Maintainer acceptance of lab matrix/evidence; keep open until linked evidence. |
| `#869`, `#870`, `#871` | E07 NFS storage class, E08 offline volume migration, E09 live migration | E07 NFS interim lab-only/unqualified; E08/E09 blocked on lab/`#1246`/prerequisites; no new implementation push. | Qualify E07 first, then E08, then E09 matrix; each requires its own evidence and token-enablement review where applicable. | E07: nonzero `fsid`, different absolute mount paths, same-export lifecycle, simultaneous attach race, lease expiry without authority transfer, CP grant/takeover, standby only under `handoff_prepared`/revocation on failed cutover, NFS disconnect degraded health/typed error, active-I/O expiry pause/stop + `write_unfenced`, cross-host real-VMM. E08 after E07/lab; E09 after E07/E08/`#1246` pin/TLS/P7-5/P7-6 lab and separate token-enablement review. | Maintainer approval at each stage; no E09 live-migration or multi-host support claim without matrix and token review. |
| `#875`, `#1193`, `#1244`, `#1050`, `#1112`, `#1262` | Field qualification scope, Day-2/CH-capability trackers, legacy authority, E14 replication, post-v53 CH tracking | Tracking/epic or gate-held; `#1262` dispositions recorded with no adoption; `#1050` remains OPEN/NO-GO; `#1112` held behind E09 M4 + E11 key-separation; no qualification claim. | Keep tracking role; record dated dispositions and dependencies; close only when child claim criteria/exit conditions are met. | `#875`: explicit tiered qualification scope/exclusions; no field-qualification claim. `#1050`: row 16 only after `#1203` enablement; rows 5/6 wait for `#1246` + lab; no legacy deletion. `#1112`: no implementation/transport/HA/DR until gates. `#1262`: revisit only at qualified re-pin decision; no independent code lane. | Maintainer decisions per tracker; tracking issues stay open while children remain. |

### 3.3 Deferred / design-only / no active qualification claim

These remain open or dispositioned as deferred/design-first. They do not enter
the active qualification queue in this plan; revisiting one requires a named
operator need, a reviewed design/implementation plan, and the relevant lab and
security gates.

| Issue | Claim disposition / guard |
|---|---|
| `#186` | VMware migration assessment/offline import deferred until real vSphere fixtures and offline inventory/export-manifest scope exist; no live vCenter claim. |
| `#865` | E03 VLAN-aware cluster networking deferred; no partial VLAN code; revisit after 3/5-node uplink lab. |
| `#866` | E04 snapshot/clone qualification-gated; prior bounded work does not establish running-VM nested-KVM/cross-node/concurrency completion; wait for lab/`#1246`. |
| `#872` | E10 rolling upgrade/evacuation waits for qualified E09; no implementation/claim now. |
| `#873` | E11 backup/restore v1 hard-fenced (`501 NOT_IMPLEMENTED`); bounded plan only after E04/E07/E09 prerequisites. |
| `#1024` | YAML parser `serde-saphyr` 3.x deferred post-stable; own PR with strict numeric rejection and YAML-contract tests. |
| `#1028` | Dedicated `chv-stord` user deferred post-stable; Option B retained through v0.4.0 stable; Option A needs validator/permission migration/rollback/smoke. |
| `#1051` | Opportunistic bounded refactor on non-conflicting files only; avoid active high-risk lane files; no behavior/qualification claim. |
| `#1255` | VFIO PCI passthrough design-first; deferred until named operator need + IOMMU/device lab; no ADR/implementation/claim now. |
| `#1257` | virtio-fs host directory shares deferred; no named need; external `virtiofsd` lifecycle/sandboxing/packaging unplanned. |
| `#1261` | AMD SEV-SNP/IGVM deferred pending AMD SNP hardware/firmware lab and attestation product decision; no ADR/claim now. |

## 4. Detailed qualification lanes

Lanes use the following work products:

- one evidence document under `docs/evidence/` per lane/campaign, plus the
  archived raw evidence outside the repo and its checksum/provenance record;
- a Claim Approval Record (§2) once G1/G2 pass;
- only after approval: the applicable code/docs/status/migration/token
  changes, using a separately reviewed branch/PR and `Refs #<issue>`.

### Q1 — `#1246` / `#1262`: VMM migration mTLS, pin, and advisories (P0, first)

**Prerequisite to:** cross-host migration claims (`#1253`, `#1256`, `#871`,
`#1050` rows 5/6), `#1257`/E09-related lab work, and any multi-host
qualification that depends on a qualified migration TLS pin.

**Current truth (2027-01-01):** r4 six-leg campaign passed at leg/harness tier
on product baseline `a806cf8b`; root/non-root adapter/runtime TLS passed. PR
`#1428` merged 2027-01-01 Q1/W1.3 evidence on tested baseline `1efaf7d0`:
exercised narrowed Core-managed shared-storage scope PASS, but W1.3/Q1 is
**NOT QUALIFIED** because G1 approver dispositions, G2 independent
review/security approval, G3 maintainer approval, and D1 remain pending; full
L1 exit criteria and advisory-discharge plan §5 exit criteria are not yet
recorded as satisfied. Pinned Cloud Hypervisor remains v53.0 (`448af3d4…`)
with two high-severity advisories visible; the patched v54.2 candidate is a
custom build (`987a2323…`) outside the recorded vulnerable ranges only per the
fresh snapshot; `#1262` rows have final dispositions with no row adopted.
`#1396` closed 2027-01-01; `#1427` fixed clean-install CP-role firmware
provisioning. See the
[D1 decision request](2027-01-01-1246-d1-approval-decision-request.md).

**Lab evidence added 2026-12-30 (historical partial evidence, not
qualification):** on three nested-KVM lab nodes running baseline `93c7afe9`
with the candidate v54.2 staged separately, a dedicated unmanaged direct-CH
cross-host D-CL7 migration passed TLS record/plaintext-scan, isolation, and
guest-continuity checks. Wrong-CA refusal, live CP isolation-preflight refusal,
restart-triggered rotation, and advertise/inventory ordering refusal were also
captured. A full-stack Core-managed shared-storage migration attempt failed
pre-send on two baseline defects (`NFS_LEASE_HELD` operation-id mismatch and a
destination-absent cleanup deadlock); those defects were fixed by `#1380` and
superseded by the 2027-01-01 Q1 evidence below. See §6 for the evidence index
and limitations.

**Qualification procedure:**

1. **Candidate decision:** confirm the patched v54.2 candidate provenance and
   independent review are accepted, or choose a later upstream release that
   contains both `SYS_open`/`SYS_stat` fixes and `SYS_restart_syscall` in both
   migration rule sets. Record exact source tag/commit, patch, build
   instructions, binary hashes, and review. Do not weaken seccomp.
2. **Fixed-baseline full-stack run (executed 2027-01-01 on tested baseline
   `1efaf7d0`; evidence merged in PR `#1428`; approved narrowed scope per the
   2026-12-31 issue #1399 decision):** the Q1 campaign ran on clean fixed
   baseline `1efaf7d0` (containing `#1355`, `#1362`, `#1368`, `#1380`, `#1391`,
   and product fixes through `#1425`; `#1396` closed 2027-01-01 via `#1426`;
   `#1427` merged the post-baseline clean-install CP-role firmware fix). It
   recorded live PASS for the exercised narrowed Core-managed shared-storage
   scope, but Q1 is **NOT QUALIFIED** pending G1 disposition of
   unexecuted/residual items, G2 review/security approval, G3 maintainer
   approval, advisory-discharge plan §5 exit criteria disposition, and D1. The
   required scope below remains the qualification target; if G2 rejects the
   evidence or requires a post-`#1427` candidate, run a bounded rerun on a
   clean fixed baseline containing the accepted fixes. Required scope: run
   the full `chvctl → BFF → CP → agent → stord/nwd` production-default TLS
   path for **Core-managed shared-storage memory migration** with actual
   stord/CP lease handling and successful cutover, cancellation, and
   failure/cleanup paths. Prove CP preflight before journaling/
   `migration_intent` with no side effects on refusal, CP-orchestrated
   rotation/CSR/advertise ordering, old/new peer compatibility, mismatched-CA
   refusal with source `Running`/resumable and attributable diagnostics,
   cleanup/orphan sweep, `unix:` unchanged (satisfied by existing automated/
   legacy regression evidence, not a Core-managed full-stack migration leg;
   end-to-end `unix:` legacy CLI/BFF proof remains blocked by open follow-up
   #1416 for the missing `receiver_url` carrier and is out of current
   scope/follow-up), and no plaintext fallback under production-default
   seccomp.
   Under the approved [issue #1399 disposition](2026-12-31-1399-core-local-precopy-limitation-and-q1-scope.md)
   (approved and effective 2026-12-31 by maintainer `senolcolak`,
   [decision comment](https://github.com/o3kio/chv/issues/1399#issuecomment-8266932078)),
   Core-managed pause-first `local_precopy` is out of current qualification
   scope: the Core lane admits `shared_storage_memory` only and refuses
   `local_precopy`/absent mode and pause-first, while legacy is fenced off for
   multi-host/cluster configs. `local_precopy` `tcp:` TLS remains explicitly
   separate unqualified/blocked per ADR-056 §11 (as amended), cluster spec §14
   item 6 (as amended), and contract §3.5/§11 item 6 (as amended); shared-storage
   evidence does not substitute and no encrypted-migration claim covers that
   path, and it is not a prerequisite for Core-managed shared-storage
   qualification, `#1246` closure, or a conditional pin decision. `#1246`
   remains open/unqualified until its other shared-storage/D-CL7/security/
   advisory/provenance/independent-review/approval gates pass. Issue #1399 is
   closed; issue #1399 item 2 (no supported `receiver_url` CLI/BFF carrier;
   `chvctl migrate start --receiver-url` rejected) remains an open follow-up
   tracked by #1416; no code change is authorized. Any future Core-managed
   `local_precopy` support or encrypted-migration claim for that path requires a
   separate ADR/security decision and full implementation/qualification plan
   without weakening authority fences or defaults.
3. **Dedicated D-CL7 cross-host run:** execute a real cross-host/inter-host
   network migration (not loopback inside one namespace) with D-CL7 isolation
   enforcement, packet capture/raw-payload scan showing TLS records and zero
   plaintext guest canaries, and boundary refusal when isolation is absent.
   A loopback adapter run does not satisfy this.
4. **Evidence-package completion:** preserve and verify all leg logs, markers,
   binary hashes, host guards, and checksums. Close the disclosed r4 archive
   gaps (top-level `SHA256SUMS`, campaign scripts/overlays, final host guard,
   root `tls-local` host-guard pair, separate non-root marker files, serial
   results/artifacts) or obtain an explicit approver disposition for each
   residual; preserve failed attempts and known residuals (serial E3
   socket-late, M4.5 harness race, analyzer reassembly-gap limitation).
5. **Security/advisory gate:** fresh advisory/CVE snapshot and runtime
   security-regression evidence on the exact candidate; independent review;
   record that the custom candidate is not an upstream release artifact until
   that changes. Do not claim advisory closure until the qualified tuple
   closes the exposure.
6. **Conditional pin decision:** only after all gates pass, maintainers may
   approve an atomic move of every class-(i) pin reference and all checksum/
   installer/preflight/docs updates in one reviewed change, then close
   `#1246`. If any gate fails, stop, keep v53.0 and the advisory-discharge
   plan in force, record the failure, and make no partial closure or pin move.
7. **`#1262`:** at a qualified re-pin decision, revisit the recorded per-row
   adopt/defer/won't-do dispositions; no row is adopted or implemented before
   that decision and no independent `#1262` code lane starts. Keep `#1262`
   open for its tracking role until its acceptance criteria/decision record
   are accepted.

**Stop conditions:** missing full-stack Core-managed shared-storage or D-CL7
leg; any attempt to weaken, omit, or contradict the approved 2026-12-31 #1399
limitation/scope wording or its authoritative amendments; any attempt to
qualify Core-managed `local_precopy` by weakening the shared-storage-only
authority fence/lane, default-off gate, or config fence; treating the approved
limitation or shared-storage evidence as an encrypted-migration claim for
`local_precopy` `tcp:`; any seccomp/plaintext weakening; missing advisory/CVE
re-check; missing independent review; any failing leg. Under the approved
disposition, `local_precopy` `tcp:` remains separately unqualified/blocked and
is neither a prerequisite for shared-storage qualification/#1246 closure/pin
nor a substitute for it. There is no partial pin move and no evidence transfer
from r2/r4 to another candidate.

### Q2 — `#1350`: node enrollment (P1)

**Current truth:** implementation merged in `#1371` with CP migration `0117`,
automated tests, and independent review. No real-host/two-node/nested-KVM
qualification is claimed; joined nodes keep console disabled; multi-host
remains `[CODE-SUPPORTED, UNQUALIFIED]`. Phase 4 (per-node console trust,
WebUI CSR migration, legacy bootstrap retirement) is a separate follow-up.

**Qualification procedure:**

1. **Lab setup:** two-node (and optionally three-node) nested-KVM lab with
   release packages/tarball and `chv-node-join` helper; fresh hosts; exact
   candidate/commit and artifact hashes; host guards; isolated management
   network; CP migration `0117` applied by the documented planned release
   upgrade (one expected CP restart for the release, never per add-host).
2. **Both enrollment flows:** (a) WebUI Add host → invitation/bundle →
   fresh-node install/join → node ready; (b) `chvctl node join-token
   create/list/revoke` → prompt-safe one-liner verified download/install →
   token-only CSR `JoinNode` → node ready. Include cancel/reissue and
   token max-uses/expiry/revocation.
3. **Zero-interruption proof:** existing CP/agent/stord/nwd/nginx PIDs,
   start times, and `NRestarts` unchanged; continuous API/health/console
   probes succeed; an in-flight VM operation/console is unaffected; no
   existing config/cert/nginx change, no CP migration, no offline SQLite
   write, no nginx reload, no long SQLite write-lock stall; only the new host
   is touched. Fresh-host preflight refuses existing CHV hosts before any
   stop/wipe/network/config change.
4. **Security/refusal matrix:** expired/wrong-node/cancelled/revoked/active/
   tombstone/legacy tokens; max-uses/concurrent single-winner; CSR/advertise
   mismatch; wrong/tombstoned node id; no token consumption on refusal/no
   orphan credential; no `jwt.secret` in bundle/config or hidden
   `/etc/chv/jwt_secret` materialization; no CP-held node private key; no
   fixture/current-node key transfer; no new node port; joined node console
   unavailable; strict certificate-class policy and documented
   `CHV_STRICT_NODE_CERT_CLASS` compatibility window; audit/log/DB/URL secret
   scan.
5. **Upgrade/packaging:** upgrade from pre-`0117` database and old token rows
   under the planned CP restart; migration immutability/pinning; `.deb`,
   `.rpm`, tarball, quick-install and package smoke; helper included in
   release artifacts; single-host feature gate remains honestly unavailable.
6. **Phase 4 follow-up:** coordinate with Q3 for per-node console trust
   (ADR-029 §6.1), migrate WebUI bundle flow to token-only CSR, retire legacy
   bootstrap tooling/route with compatibility policy, and run 3-node
   join/rotation/revocation/reboot/console-trust evidence after its ADR and
   threat-model tests. Do not claim joined-node console or multi-host support
   before Phase 4/appropriate E13 gate.

**Approval:** maintainers + security/authz approver accept the live
qualification scope; close `#1350` only after evidence and Phase 4/follow-up
dispositions are recorded.

### Q3 — `#1348` / `#1345`: console and boot-log relay (P1)

**Current truth:** relay implementation merged in `#1372` over existing
agent mTLS/UDS with CP-only Ed25519 node-bound tickets, same-origin BFF
bridge, no new node port, default-off gate, typed old-agent refusal
(`503 CONSOLE_ROUTE_UNAVAILABLE`), content-free audit/metrics, installer/docs
updates. Default installers do not provision signing keys; missing keys fail
closed. `#1345` CSP/bootstrap and nginx-scope fixes are merged (`#1356`/
`#1361`). Remaining claim is `[CODE-SUPPORTED, UNQUALIFIED]`.

**Qualification procedure:**

1. **Live transports:** single-host browser → edge/BFF → local agent UDS
   console and boot-log; multi-host browser → edge/BFF → `NodeClientPool` →
   existing agent mTLS `:9443` console and boot-log on a separate node.
   Include direct control-plane `[http_tls]` and installed-edge/nginx paths,
   plus the CSP/login browser smoke fixed by `#1356`/`#1361`.
2. **Ticket/authz matrix:** CP-only Ed25519 signing/verification keys
   provisioned per docs; node-bound claims (`node_id`, audience, subject,
   expiry, `jti`); cross-node ticket rejection; replay/expiry/audience/
   subject/node mismatch and wrong `vm_id`/path `node_id` refusal; revoked or
   rotated node credentials/certs stop access; key rotation/rollback;
   missing/invalid keys fail closed; no legacy symmetric key/fallback; no
   ticket in URL/logs/metrics/errors; legacy direct mode remains explicit
   default-off opt-in.
3. **Compatibility and resources:** old agent/missing `console.rpc-v1` returns
   typed unavailable, no `:8444` fallback; VM stop/delete closes stream and
   releases admission lease/PTY tasks; reconnect/backpressure bounded; frame
   limit/resize/idle/scrollback/connection-rate limits; boot-log bounded
   tail/cursor, no path input, traversal/symlink refusal, empty-log and
   truncation semantics; content-free audit rows for issue/attach/close/
   boot-log read.
4. **Exposure proof:** firewall/listener/process checks show `console_bind =
   "127.0.0.1:8444"` remains loopback and is never exposed, no new node port
   exists, and nginx no longer requires per-node `:8444` map entries.
5. **`#1345` closure criterion:** demonstrate a supported nginx-free
   serial-console path through the managed BFF/relay, or obtain an explicit
   maintainer acceptance of the documented direct-mode limitation. Do not
   claim nginx-free serial console from code alone.

**Approval:** security/authz review and maintainer claim/enablement decision;
keep managed relay/legacy gates default-off until the evidence and decision
exist; close `#1348` and `#1345` only when their acceptance criteria and this
evidence are met.

### Q4 — `#974`: never-materialised boot-volume reclamation (P1/P2, high-risk data)

**Current truth:** implementation merged in `#1370` with CP migration `0118`,
Option A tombstone, immutable create-operation marker, guards, exact locator,
stord partial-residue cleanup, regression coverage, high-risk disclosure, and
independent review. Unit/integration only; not lab/KVM-qualified.

**Qualification procedure:**

1. **Full-stack failure/reclamation matrix:** deterministic failed create
   before any artifact materializes → VM delete → boot volume reaches
   terminal `DeleteVolume` tombstone, no live orphan; normal/materialised VM
   delete retains volumes per `#792`; `#1015`/`#1036` retention and lease
   vetoes preserved; partially materialised create converges through the
   journaled `DeleteVolume` lifecycle, never a blind row/artifact delete.
2. **Guard and refusal matrix:** competing/dependent operations, backup,
   generation mismatch, provenance/authority absence, legacy/unmarked
   boot-delete typed refusal; exact local VM-directory locator rejects
   symlinks, sibling-VM directories, sibling artifacts, and alternate files;
   LVM/NFS locator parity; stord `.part`/conversion residue cleanup is
   idempotent; absent artifact/open-session/NFS-witness behavior fails closed
   where required; no boot-kind fallback into legacy direct-stord.
3. **Crash/idempotency/rollback:** replay/duplicate ticks create no duplicate
   cleanup operation; crash/restart recovery; reverse-order `DeleteVm`
   convergence; upgrade ordering (agents/Core runtimes before CP emits
   create-reclaim); migration `0118` immutability/pinning and additive-only
   rollback verified; data-protection disclosure and linked evidence
   reviewed.
4. **Approval/closure:** record Claim Approval Record with data-loss/high-risk
   approver and maintainer sign-off; no capability token is added; close
   `#974` only after lab evidence and accepted residual/non-claim
   disposition.

### Q5 — `#1256`: performance profiles, hugepages, CPU allocation (P2)

**Current truth:** slices 1–2 implemented; bounded 2 MiB live evidence in
`#1304`; slice 3b merged (`#1369`, CP `0119`, proto field `23`) is
inventory/carrier only; remaining slice-3 model/Core/runtime/CP/dedicated
stages and slice 4 are not implemented; `cpu-allocation` is default-off/
unadvertised; slice 2 gaps remain explicit.

**Qualification procedure:**

1. **Slice 2 requalification:** fix/verify the recorded parallel-start
   CP/BFF projection/truthfulness gap; provision a real 1 GiB hugepage pool
   (documenting boot-time reservation/fragmentation) and prove 1 GiB
   allocation/refusal, stop/start persistence, reservation exhaustion/delete/
   withdrawal; re-run snapshot/restore after `#1253` L2b; prove cross-node
   migration preservation only after `#1246` and an independent multi-node/
   shared-storage lab; record guest 128 MiB panic and other non-claims
   truthfully.
2. **Slice 3 implementation gate:** maintainers approve capacity only if it
   does not displace P0/P1 qualification lanes. Implement the remaining
   accepted-design stages (model/contract, Core durable allocation/admission,
   runtime payload/restore, CP/BFF/placement/migration carriers, dedicated
   resolution) behind default-off gates; keep stage 3f/dedicated resolution
   gated until semantics are complete; take no new migration unless the
   approved design requires it and the slot is re-read/pinned then.
3. **Slice 3 live qualification:** on nested-KVM with the pinned CH and named
   guest matrix, prove topology/SMT/offline/isolated inventory, explicit
   affinity, exclusive allocation/no overlap, placement refusal on
   insufficient/withdrawn/stale CPUs, `taskset -p` on vCPU threads, guest
   `lscpu` topology, stop/start/respawn reuse after admission, restore
   normalization/mismatch refusal, migration preflight/re-pin/refusal and
   staging release, legacy/direct typed refusal, and default-off/unadvertised
   token behavior. Slice 4 NUMA/zones remains deferred with `numa-aligned`
   refused until a separate design/qualification.
4. **Approval/enablement:** separate maintainer decision for any
   `cpu-allocation` or `hugepage-accounting` advertisement/enablement change;
   close `#1256` only when adopted slices are proven or maintainers
   explicitly descope a slice with recorded limitations.

### Q6 — `#1204`: B4 live CPU/memory update (P2)

**Current truth:** B4.1 create-time reservations merged (`#1364`); no durable
CP carrier, no live `/vm.resize` execution, no new operation kind, no
capability token, no live KVM qualification; reservation-bearing CP/BFF specs
remain failed closed. B4.2 plan merged (`#1367`) and awaits separate approval.

**Qualification procedure:**

1. **Approve/implement B4.2:** maintainers approve implementation of the
   merged B4.2 plan (default-off internal gates, Core `UpdateVm` authority,
   durable per-dimension progress events, `ResizeVmRequest.expected_generation
   = 7`, fail-closed pending-resize/migration behavior, old-agent support
   proof). On the current baseline, the plan's illustrative internal
   `NodeInventory.live_compute_update_support = 23` must be renumbered to the
   then-next free additive field because `#1369` took field `23`; no
   migration unless separately planned/pinned.
2. **B4.2 review gates:** automated full repository gates, high-risk
   disclosure, independent review `NO FINDINGS`, default-off gates verified,
   no token/UI/CLI/CP live enablement, no legacy fallback, no snapshot or
   migration support claim from B4.2 tests.
3. **B4.3 nested-KVM qualification:** pinned CH/guest matrix proving guest
   CPU online/enumeration, ACPI memory online/growth/ceiling/alignment,
   no-op/retry idempotence, partial/lost-reply/ambiguous handling, host
   memory pressure/refusal, stop/start preservation, snapshot/restore and
   migration fail-closed behavior; `virtio-mem` requires a separate lane.
4. **B4.4 enablement:** only after B4.3 evidence and a separate maintainer
   decision, enable tokens (`live-update-vcpus`, `live-update-memory`) and
   CP/BFF/UI/CLI live flows with enforced CAS/409 semantics and truthful
   scope. No overcommit guarantee or shrink claim; update `#1050` rows
   only for qualified scope; close `#1204` only when all adopted slices and
   enablement conditions are satisfied.

### Q7 — `#1203`: online volume resize/attach/NIC (P1)

**Current truth:** `#1351` production-default refusal matrix PASS and
diagnostic live resize/fault/race/retry evidence; `#1334` hermetic seams
only. `online-volume-resize` (local raw `data`, growth-only, attached running
VM) is a scoped candidate; attach and NIC remain unqualified; all three
tokens default-off/unadvertised. No O4 enablement or UI/CLI online verb yet.

**Qualification procedure:**

1. **Enablement prerequisites:** separately reviewed work for durable
   attachment-identity/token handling, capability policy, and capability-
   specific UI/CLI controls for the qualified scope; do not bundle attach or
   NIC enablement into resize.
2. **Remaining O3 live matrix:** on a clean fixed baseline and pinned CH
   v53.0, run restart/crash of agent/stord/CP, lost-reply/ambiguous outcome,
   storage-grown/device-pending partial retry, concurrent lifecycle race,
   broader guest/filesystem/storage cases, and verify no state drift or
   duplicate work. Address or document the CP partial `RetryPending` UX/message
   observation; external fault injection remains a disclosed harness seam,
   not a production feature claim.
3. **Capability-specific decision:** maintainers review the evidence and
   make a staged O4/token/UI/CLI enablement decision for only the qualified
   local-raw growth-only resize scope (guest filesystem growth remains the
   operator's responsibility; non-local/other classes and online detach stay
   out of scope). Keep `online-volume-attach` and `online-nic-attach`
   default-off/unadvertised until their own failure/ambiguous/rollback and
   live matrices pass. Update `#1050` row 16 only for the qualified scope;
   close `#1203` only after evidence + decision.

### Q8 — `#1208`: streamed image upload closure (P1)

**Current truth:** `#1344` requalification 176/176 PASS on clean locked
build; issue open for bounded closure gaps recorded in the issue/evidence
doc (exclusive `/dev/kvm` boot/matching-node create, live stord restart,
non-local delete end-to-end, real crash/race fault injection, UI/browser
upload, cap/resumable/raw non-claims).

**Qualification procedure:**

1. Run a bounded closure-gap requalification on a clean fixed baseline with
   exclusive `/dev/kvm`, covering the listed missing rows without SQLite
   seeding where live fault/race injection is required; do not modify
   production binaries or patch the harness to force passes. If a product
   defect appears, stop and split a separately disclosed fix slice with
   regression tests.
2. Record exact scope, non-claims (e.g., no resumable/raw upload or
   cross-node replication claim unless tested), host guard, archive hashes,
   and independent review. For any gap maintainers choose not to test,
   record an explicit accepted limitation before closure.
3. Close `#1208` only after the evidence is merged and the closure decision
   accepts the remaining limitations; no capability-token or release claim is
   implied by closing a bug/feature evidence loop beyond the proven upload
   path.

### Q9 — `#1213`: ISO media and boot-order (P1)

**Current truth:** stopped-VM attach/boot-order implementation merged;
non-root DAC refusal and UI smoke PASS; CSP fixes merged; both tokens
default-off/unadvertised. Firmware boot-order discrimination is unproven due
to invalid ISO fixture and all boots choosing Ubuntu `Boot0007`.

**Qualification procedure:**

1. **Valid fixture/firmware proof:** create a valid independently bootable
   ISO fixture (GPT/MBR validation, standalone boot proof) and capture
   firmware boot-manager enumeration/serial evidence showing selection of ISO
   vs OS disk under baseline/media-first/volume-first. If pinned firmware does
   not predictably honor ordering, keep `boot-order-ordering` unadvertised and
   record the edit as unsupported/no-op rather than claiming success.
2. **UI/edge qualification on current baseline:** run direct-CP `[http_tls]`
   and installed-edge browser qualification for ISO attach/boot-order flows
   using the current CSP/serving fixes; do not claim nginx-free console from
   this lane unless Q3 supports it.
3. **Enablement/closures:** separate maintainer enablement decision for
   `iso-media-attach` (focused product/DAC/UI flow) and for
   `boot-order-ordering` only with firmware behavioral proof. Keep truthful
   naming (“ISO media (read-only disk)”; no ATAPI/CD-ROM/eject, cloud-init
   edit, live media, or boot-success guarantee claim). Open/submit separate
   follow-up issues for create-time parity and cloud-init editing; close
   `#1213` only after evidence, enablement decisions (or explicit hold
   unadvertised/no-op), and follow-ups are tracked.

### Q10 — `#1253`: direct-kernel residual qualification (P1/P2)

**Current truth:** code-supported/unqualified; strong single-node lifecycle,
networking, firmware regression, and full `chv-agent` restart evidence;
Debian direct-kernel typed refusal (not a second family); snapshot/restore
L2b and cross-host remain.

**Qualification procedure:**

1. **L2b snapshot/restore:** live full-stack snapshot/restore on current main
   after `#1302`; assert exact boot identity/digest/cmdline/artifact paths/
   platform identity; exercise typed refusals for missing/invalid/mismatched
   destination boot identity, missing artifact, digest mismatch, no firmware
   fallback, and ADR-022 §9 destination resolution; verify terminal
   `vm_snapshots` lifecycle and observed-power gate.
2. **Second family / limitations:** provide a second genuine direct-kernel
   image family or record an explicit maintainer limitation; re-run
   post-hardening cloud-init/userspace/network/firmware legs and record
   firmware full-agent-restart, timing, and unsynced crash-consistency
   limits truthfully.
3. **Cross-host:** only after `#1246` qualification/pin and a second node/
   artifact-distribution lab; prove migration/restore destination artifact/
   identity resolution and typed refusals. No seccomp/plaintext bypass.
4. **Approval/closure:** maintainer closure decision after evidence or
   explicit limitation record; keep `#1253` open until gaps are proven or
   accepted; migration security review for cross-host.

### Q11 — `#480` / `#869` / `#870` / `#871` and multi-host/storage/fleet claims

**Current truth:** single-host remains the only qualified deployment
profile; multi-host is code-supported/unqualified; E07 NFS interim lab-only;
E08/E09 gated on prerequisites/lab/`#1246`; no field qualification claim.

**Qualification procedure:**

1. **`#480` lab first:** establish repeatable 3-node and 5-node nested-KVM
   topology/harness with provisioning, package/service enrollment, isolated
   networking/storage, host guards, cleanup, and a declared scenario matrix
   with pass/fail/run IDs under `docs/evidence/cluster-1.0/`. This is enabling
   infrastructure, not a capability claim.
2. **`#869` E07 NFS:** run the declared NFS qualification matrix (nonzero
   `fsid`, different absolute mount paths, same-export lifecycle, simultaneous
   attach race with exactly one winner, lease expiry without authority
   transfer, CP grant/takeover, standby only under `handoff_prepared`/
   revocation on failed cutover, disconnect degraded health/typed error,
   active-I/O expiry pause/stop + `write_unfenced`, cross-host real VMM).
   Close only when evidence passes; no new code unless defects are found.
3. **`#870` E08:** run after E07/lab with declared offline volume migration
   matrix; separate review.
4. **`#871` E09:** only after E07/E08, `#1246` qualified pin/TLS, P7-5/P7-6
   lab evidence, and lab baseline; run the shared-storage live-migration
   qualification matrix (including pause-first refusal/negative-check scope
   only, not a Core-managed pause-first stop-the-world migration leg — see the
   approved [issue #1399 disposition](2026-12-31-1399-core-local-precopy-limitation-and-q1-scope.md);
   failure/refusal paths, leases, no plaintext, D-CL7) and then a separate
   token-enablement review. Do not claim live/concurrent-write migration,
   multi-host support, HA, or automatic failover.
5. **`#875` / `#1050` / `#1112`:** maintain explicit tiered qualification
   scope/exclusions; keep `#1050` OPEN/NO-GO and legacy compatibility until
   named row gates close; keep `#1112` implementation/HA/DR held behind E09
   M4 + E11 key-separation gates. No qualification claim from tracking docs.

## 5. Sequencing, decisions, and closure discipline

### 5.1 Recommended order

1. **Q0 — reconciliation (immediate):** confirm current baseline/migration
   heads, reconcile issue status blocks with `#1369`–`#1373`, create Claim
   Approval Records for each lane, reserve exclusive lab slots, and keep all
   default-off gates off.
2. **Q1 (`#1246`/`#1262`) first:** highest-risk security/VMM blocker and
   prerequisite to cross-host migration. Run full-stack Core-managed
   shared-storage memory TLS and dedicated D-CL7 legs on the fixed baseline
   under the approved 2026-12-31 [issue #1399 disposition](2026-12-31-1399-core-local-precopy-limitation-and-q1-scope.md)
   and its authoritative spec/ADR/contract amendments; then conditional pin
   move/advisory decision. Do not run other live lab legs concurrently without
   exclusive `/dev/kvm`/deployment-root coordination.
3. **Parallel non-lab planning while Q1 runs:** Q2/Q3/Q4/Q5/Q6/Q7/Q8/Q9/Q10
   code/plan/evidence preparation and documentation; no live execution
   overlap. Complete Q2 (`#1350`) and Q3 (`#1348`/`#1345`) lab lanes using
   the same two-node lab boundary where possible, with Q3 depending on Q2
   for per-node console trust follow-up.
4. **Q4/Q5/Q6/Q7/Q8/Q9/Q10:** schedule by P0/P1 priority and exclusive lab
   capacity; do not let P2 implementation (Q5/Q6) displace P0/P1
   qualification. Q5 slice 3 and Q6 B4.2 implementation start only after
   explicit maintainer capacity/implementation approval.
5. **Q11 after lab/`#1246`:** `#480` lab first, then `#869`, `#870`, `#871`
   in order; cross-host legs for `#1253`/`#1256` follow `#1246` + independent
   multi-node lab.
6. **Deferred/design-only issues:** no qualification lane until their named
   need/prerequisite/gate is met; keep their current dispositions explicit.

### 5.2 Decision checkpoints

- **D0:** Claim Approval Records and lane owners accepted; baseline/issue
  truth reconciled; no capability changes.
- **D1:** `#1246` candidate/full-stack Core-managed shared-storage/D-CL7/security
  package accepted under the approved 2026-12-31 #1399 limitation/scope
  disposition and its authoritative ADR/spec/contract amendments recorded in
  the 2026-12-31 docs PR → conditional atomic pin move/advisory claim decision
  (`#1262` rows revisited). Under the approved disposition, `local_precopy`
  `tcp:` remains separately unqualified/blocked, is not satisfied by
  shared-storage evidence, and is not a prerequisite. If failed, STOP
  and retain v53.0 + advisory-discharge plan.
- **D2:** `#1350` and `#1348`/`#1345` live evidence accepted → enrollment/
  console claim decision; Phase 4 follow-up and any enablement separately.
- **D3:** `#974`, `#1208`, `#1213`, `#1203`, `#1253` evidence/limitations
  accepted → per-claim closure and per-token enablement decisions.
- **D4:** `#1256`/`#1204`/`#480`/`#869`/`#870`/`#871` staged decisions only
  after their prerequisites; release/status updates only after release-manager
  review and required gates.

### 5.3 Closure checklist

Before closing an issue or changing a claim/tier:

- [ ] Acceptance criteria met or explicit maintainer limitation disposition
      recorded; all follow-up items have issues.
- [ ] Evidence document merged under `docs/evidence/` with exact baseline,
      host/kernel/artifacts/hashes/commands/results and preserved failures.
- [ ] High-risk disclosure, independent review, migration immutability/
      pinning, and security/data-protection review (where applicable)
      complete.
- [ ] If enabling: capability-specific token/advertisement/UI/CLI decision
      recorded; defaults and compatibility behavior verified; no automatic
      enablement bundled across capabilities.
- [ ] If claiming a tier/release: `docs/release/status.yaml`, support matrix,
      CHANGELOG/docs checked with `python3 -B scripts/check-release-status.py
      --check` and `make docs-check`; candidate/tag immutability and release
      gates satisfied; no evidence transfer between candidates.
- [ ] Issue status/closure wording truthful (`Refs`/`Part of` unless closure
      explicitly accepted); no partial/overbroad claim left in docs.

## 6. Live lab execution record (2026-12-30)

This section records lab observations made while exercising Q1 on
`origin/main@93c7afe9`. It is **not** a merged evidence document, a
qualification claim, or an approval. Raw artifacts remain outside the
repository under `/tmp/opencode/qual-1246-fullstack-20261230/` and
`/tmp/opencode/qual-1246-dcl7-20261230/`; they still require archive
provenance/checksums, host guards, independent review, and the full G1–G4
gates before any claim.

### 6.1 Lab topology and artifacts

- Three nested-KVM nodes (`192.168.122.11`/`.12`/`.13`, names
  `node1`/`node2`/`node3`) all had `/dev/kvm`; control plane ran on `node2`
  only. Each node had management `mgmt0`, storage `storage0` (NFS export
  `/srv/chv-export` mounted at `/mnt/chv-shared`), and migration `migration0`
  (`10.77.0.11`/`.12`/`.13`). The E03 tenant uplink was a dummy-backed
  `bond0` (`mtu=1500`) with an access-mode migratable network.
- Baseline `93c7afe9` release binaries were installed; host pin
  `/usr/bin/cloud-hypervisor` stayed v53.0 sha256
  `448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc`.
  Candidate v54.2 was staged separately at `/opt/chv-qual/v54.2/` and selected
  through agent `chv_binary_path`; its binary sha256 was
  `987a2323621bdde5c13db1e53a5f69796d862eb0d44530713aca890e91af7f02`.
  All candidate/source/destination CH invocations retained default seccomp
  (`Seccomp: 2`, `Seccomp_filters: 1`, no `--seccomp` override).
- Dedicated migration TLS identities were generated from agent identities and
  signed by the lab migration CA (`CF:2E:D2:37:63:B1:8C:E7:B3:56:4E:FD:7E:FB:DD:F7:FC:C0:E5:76:C4:5C:D1:7B:13:AC:B6:F6:D6:4E:47:42`).
  Stord used dedicated mTLS certs on `10.77.0.N:50052`. No plaintext fallback
  was configured or used.

### 6.2 Full-stack Core-managed shared-storage attempt (baseline defect)

A Core-managed v54.2 VM (`qual-shm-2`, NFS raw volume) was created on
`node1`, booted, and ran guest heartbeats. A CP-orchestrated shared-storage
migration `node1 -> node2` failed pre-send with `MIGRATION_LEASE_CONFLICT`
(`NFS_LEASE_HELD`), parking the migration in `NeedsAttention` with
`core_cleanup_pending=1`.

Root causes recorded in
`/tmp/opencode/qual-1246-fullstack-20261230/08-baseline-defect-analysis.md`:

1. CP prepares the handoff ticket with `row.operation_id` (`MigrateVm-...`),
   while the destination Core agent uses deterministic operation id
   `migration:<migration_id>:destination` in `open_volume_standby`; the store
   rejects the replay as a different owner (`NFS_LEASE_HELD`).
2. After that refusal, destination `CancelMigration` fetches the VM before
   validating cancellation; because destination staging/VM was never created,
   it returns `resource vm ... was not found`, so cleanup cannot release the
   prepared ticket and the reaper retries the same failure.

The lab was recovered by stopping `node2` CP, backing up the database
(`/var/lib/chv/backups/controlplane.db.20261230115910.pre-manual-cleanup.bak`),
releasing only the failed handoff ticket and clearing
`core_cleanup_pending`, then restarting CP; the node1 lease resumed renewing.
These defects are preserved evidence, not patched in production code here. As
a result, **no full-stack CP-orchestrated successful migration** (and no
CP-orchestrated successful TLS/shared-storage qualification) was obtained on
`93c7afe9`.

### 6.3 Dedicated D-CL7 cross-host TLS migration

An unmanaged source VM was booted directly with candidate v54.2 CH on `node1`
and migrated directly to an unmanaged destination CH on `node2` over
`10.77.0.11 -> 10.77.0.12:49188` on `migration0`, outside agent VM
directories so existing lab agents were not stopped. The guest wrote a
boot/ready marker and heartbeats to an NFS result disk.

- **Wrong-CA refusal:** destination used a server certificate signed by an
  unrelated CA. Destination returned `RECEIVE_HTTP:500` with rustls
  `received fatal alert: UnknownCA`; source CH logged `invalid peer
  certificate: UnknownIssuer`. Source stayed `Running` and guest heartbeats
  continued (seq 202–204). Because the send API returns `204` before the
  asynchronous VMM failure is logged, refusal proof is the CH/destination
  error pair, not the send HTTP status.
- **Valid TLS migration:** with matching real lab TLS material, source send
  returned `204`, destination receive returned `204`, source CH exited, and
  destination CH reached `Running` (same config/disks/memory, seccomp `2`/`1`).
  Migration packet capture spanned `2026-12-30T12:24:09.330970Z` to
  `12:24:14.190191Z` (~4.86 s).
- **TLS analysis:** `node1` capture contained 562,478 packets / 766,170,011
  TCP payload bytes with zero gaps and parses as 47,136 TLS records
  (1 handshake ClientHello with supported_versions `0304` and cipher suites
  `1302/1301/1303`, 1 change_cipher_spec, 47,134 application_data; 0
  unparsed/invalid bytes). Reverse direction carried ServerHello handshake,
  change_cipher_spec, and 19 application_data records. `node2` capture
  independently observed the same connection/ClientHello/ServerHello;
  `node2` had kernel packet drops (27,773) and an incomplete reassembly, so
  the complete-record proof relies on the `node1` capture.
- **Plaintext/isolation scan:** zero hits for the full/partial canary,
  guest boot id, hostname, heartbeat/event/field markers, or guest script in
  every captured TCP payload on `migration0` at both nodes. Filtered captures
  for port `49188` on `mgmt0` and `storage0` had zero packets at both nodes.
  PCAP sha256: node1 `migration0`
  `88dd4d2ff5c2114dd90896f4f99a65eb38ced55c78ea891cc6741cfc709f0b96`;
  node2 `migration0`
  `db8fe8e5c298a02a19b43ffd2cded76cbfceee797d9427cec79349d3f436e1c7`;
  the four `mgmt0`/`storage0` captures all hash to the empty-pcap value
  `704e5e5b3234433c01fcfd1b20a306e77e985038120492dc53965c3edd38a4ea`.
- **Guest continuity:** result disk had 349 records (`boot` = 1,
  `alloc_begin` = 1, `ready` = 1, `heartbeat` = 346) with one boot id
  `aa0fcdb3-df20-463f-8240-e5044598dfb7`, marker
  `CHV1246_MIGRATION_CANARY_7B5E2D4A9C1F8E3B6D0A4C7F9E2B5D8A`, constant
  256 MiB allocated sha256
  `2c4578a6ce1d25dfb79fb4f619d4264125edda10f71b3390c4739a291bc219ed`,
  heartbeat seq 1–346 with no sequence gaps, and heartbeat timestamps
  continuing across the migration window (e.g. seq 238 at `12:24:02.189Z`
  through seq 250 at `12:24:33.223Z`).
- **Limitation:** this exercised the CH TLS stream + D-CL7 network boundary
  and manual unmanaged VM orchestration, not CP/agent/stord orchestration,
  stord disk transfer, or `local_precopy`. It is not full-stack qualification.

### 6.4 Refusal, rotation, and advertise-ordering observations

- **Live CP isolation preflight refusal:** setting `node2` CP
  `network_cidr="10.99.0.0/24"` caused Core-managed VM migrate to return HTTP
  `409 MIGRATION_NETWORK_UNISOLATED` naming migration address `10.77.0.11`
  outside the declared `/24`. Operations/migrations/volume-lease rows were
  unchanged before/after (28/1/2), and the VM stayed `Running` with guest
  heartbeats (`QUAL_HEARTBEAT ... uptime=402,407`). No migration intent was
  journaled.
- **Restart-triggered rotation:** aging
  `last_certificate_rotation_unix_ms` on `node3` and restarting the agent
  caused CP-mediated publication of a new complete identity generation with
  new serial/fingerprint/SAN; the agent listener reloaded the new node-server
  identity and drained the previous one while CP stayed healthy.
- **Advertise/inventory ordering:** on `node3`, adding alias `10.77.0.23`
  while changing `[migration] advertise_address` first produced CP refusal
  `migration_advertise_addr "10.77.0.23" ... does not match the node's
  reported migration address "10.77.0.13"`; after inventory converged to the
  new address, rotation succeeded with server SAN `DNS:node3, IP:10.77.0.23`.
  Restoring `10.77.0.13` produced the mirrored first-refusal/then-success
  ordering; `node3` was restored to `10.77.0.13` and healthy.
- **Scope limit:** these are restart-triggered rotation and advertise-ordering
  observations against live CP, not full CP-orchestrated rotation/CSR
  qualification or a complete CSR endpoint matrix.

### 6.5 Evidence index

Full-stack / lab record (`/tmp/opencode/qual-1246-fullstack-20261230/`):

| Evidence files | Purpose |
|---|---|
| `01-*`–`06-*` | VM create/console/boot and pre-migration snapshots for `qual-shm-2`. |
| `07-*`, `08-*` | Failed CP shared-storage migrate request/rows/logs and `08-baseline-defect-analysis.md`. |
| `09-*` | Controlled DB backup/manual failure recovery and post-recovery rows. |
| `10-*` | Node3 old-volume cleanup and disk-pressure recovery. |
| `11-*` | Live CP `MIGRATION_NETWORK_UNISOLATED` refusal, unchanged DB counts, guest heartbeat continuity. |
| `12-*` | Node3 restart-triggered rotation before/after generations, certs, and service logs. |
| `13-*` | Node3 advertise-address refusal/convergence/restoration ordering. |
| `14-*` | Deletion of the candidate `qual-shm-2` VM and post-delete filesystem state. |

Dedicated D-CL7 record (`/tmp/opencode/qual-1246-dcl7-20261230/`):

| Evidence files | Purpose |
|---|---|
| `00-*`–`04-*`, `07-*` | Artifact/cert hashes, TLS role material, source VM create/boot, guest ready marker. |
| `05-*`–`06-*` | Source guest rootfs/serial boot evidence. |
| `08-*`–`13-*` | Wrong-CA destination setup, seccomp check, receiver-ready state, source-before/send, and `UnknownIssuer`/`UnknownCA` refusal with continued heartbeats. |
| `14-*`–`19-*` | Valid destination create, pre-run snapshots, captures/receiver start, send/poll results, and post-migration source/destination evidence. |
| `20-*`–`21-*` | Capture stop summaries and remote/host PCAP sha256 records. |
| `22-*` | TLS record/handshake analysis JSON for node1 and node2. |
| `23-*`, `24-*` | Raw scan and expanded plaintext-pattern scan JSON; `scan_plaintext_patterns.py` is the scanner. |
| `25-*` | Empty filtered `mgmt0`/`storage0` capture scan results. |
| `26-*`, `qual-cl7-result.raw` | Guest continuity analysis and copied result disk with boot/ready/346 heartbeats. |
| `27-*`–`28-*` | Manual CH/tap/runtime/NFS test-artifact cleanup and final service state. |

Post-cleanup lab state: manual source/destination CH processes and
`qual-cl7-*` temp files removed, NFS test result disk removed, all
agents/stord/nwd active, `node2` CP active, `node1`/`node3` CP inactive as
intended, existing smoke VMs untouched, and node3 free space ~5.1 GiB.

### 6.6 Q1 gates after the 2026-12-30 lab run and the 2027-01-01 Q1 evidence

**2027-01-01 update:** the Q1/W1.3 campaign ran on tested baseline `1efaf7d0`
and its evidence merged in PR `#1428`
([evidence](../evidence/migration-tls-q1-qualification-1efaf7d0.md)):
exercised narrowed Core-managed shared-storage scope PASS, including
shared-storage migration with PCAP/plaintext scans, pre-send cancel,
destination pre-send failure/cleanup/retry, isolation and mismatched-CA
refusals, rotation/advertise ordering, orphan sweep, cleanup-pending/reaper
convergence, D-CL7 direct-CH TLS/wrong-CA/boundary/seccomp/guest continuity,
exact-candidate host security regression, and fresh advisory snapshot. `#1396`
closed 2027-01-01 (`#1426`); `#1427` fixed clean-install CP-role firmware
provisioning found by the QFB campaign. Q1 remains **NOT QUALIFIED**: G1
approver dispositions for unexecuted/residual items, G2 independent high-risk
review plus security/data-protection approver acceptance, G3 maintainer
approval, advisory-discharge plan §5 exit criteria disposition, and D1 are
pending; see the
[D1 decision request](2027-01-01-1246-d1-approval-decision-request.md). No
additional full-stack rerun is the default next action; request a bounded rerun
only if review rejects the evidence or requires a post-`#1427` candidate.

Historical 2026-12-30 gate list (preserved): W1.1/W1.2 were fixed by merged
`#1380` and `#1395`–`#1398` product fixes were merged in `#1404`/`#1405`/
`#1406` with `#1412`/`#1415` follow-ups on baseline `f4ada4ae`; `#1395`/
`#1397`/`#1398` were then closed, while `#1396` was then open pending fresh
fixed-baseline live rerun/qualification evidence (`#1411`/`#1414` partial/
failed, not qualification). The rerun then still required was the full
CP → agent → stord/nwd Core-managed shared-storage path on a fixed baseline
with actual stord/CP lease handling, cutover, cancellation, and cleanup (now
recorded in `#1428` for the exercised narrowed scope). Under the approved
2026-12-31 [issue #1399 disposition](2026-12-31-1399-core-local-precopy-limitation-and-q1-scope.md),
Core-managed `local_precopy` is out of current scope and `local_precopy`
`tcp:` TLS remains separately unqualified/blocked per ADR-056 §11 with no
encrypted-migration claim; shared-storage evidence does not substitute and is
not a prerequisite. `#1246` remains open/unqualified until all gates pass.
Full L1 exit criteria, G1 approver dispositions, archive/provenance
dispositions, independent high-risk/security review, advisory-discharge exit
criteria, and G3 maintainer approval remain open; no pin move, capability
advertisement/enablement, `#1262` adoption, issue closure, or release-status
change follows from the Q1 evidence.

## 7. Explicit non-claims

- This plan approves and qualifies no claim by itself. It makes no
  production, proto, migration, token, enablement, release, or issue-closure
  change.
- `#1246` remains unqualified beyond the recorded r4 leg/harness and
  adapter/runtime tiers and the exercised narrowed Core-managed shared-storage
  scope recorded by the merged 2027-01-01 Q1 evidence (`#1428`); pinned v53.0
  remains exposed to the recorded advisories; no pin move or `#1262` adoption
  is claimed. G1 approver dispositions, G2 review/security acceptance,
  advisory-discharge plan §5 exit criteria disposition, G3 maintainer approval,
  and D1 remain pending. The 2026-12-30 live lab run recorded in §6 is
  historical partial supporting evidence; it does not satisfy full L1 exits or
  replace merged evidence/review/approval.
- The approved 2026-12-31 [issue #1399 limitation/scope disposition](2026-12-31-1399-core-local-precopy-limitation-and-q1-scope.md)
  (approved by `senolcolak`, [decision comment](https://github.com/o3kio/chv/issues/1399#issuecomment-8266932078),
  with authoritative ADR-056 §11 / cluster spec §14 item 6 / contract
  §3.5/§11 item 6 amendments recorded in the 2026-12-31 docs PR) places
  Core-managed pause-first `local_precopy` out of current Core-managed
  qualification scope and narrows Q1/W1.3 to Core-managed shared-storage
  memory; it does not by itself qualify shared-storage memory, weaken
  authority/default/config fences, or close `#1246` or `#1262`. `local_precopy`
  `tcp:` TLS remains explicitly separate unqualified/blocked per amended
  ADR-056 §11, is not satisfied by shared-storage evidence, and carries no
  encrypted-migration claim; under the accepted limitation it is not a
  prerequisite for shared-storage qualification, `#1246` closure, or a
  conditional pin decision, while `#1246` closure still requires its other
  shared-storage/D-CL7/security/advisory/provenance/independent-review/approval
  gates. `unix:` legacy behavior is unchanged (satisfied by existing
  automated/legacy regression evidence, not a Core-managed full-stack leg;
  end-to-end `unix:` CLI/BFF proof remains blocked by open follow-up #1416 for
  the `receiver_url` carrier gap and is out of current scope/follow-up).
- `#1350` and `#1348`/`#1345` are code-supported/unqualified until their live
  lab/security evidence and decisions pass; multi-host support remains
  unqualified; joined-node console remains disabled pending per-node trust.
- `#974`, `#1256`, `#1204`, `#1203`, `#1208`, `#1213`, `#1253`, `#480`,
  `#869`, `#870`, `#871` remain at their recorded implementation/evidence
  tiers with their explicit gaps; no token or support table is changed here.
- Deferred/design-only issues (`#186`, `#865`, `#866`, `#872`, `#873`,
  `#1024`, `#1028`, `#1051`, `#1255`, `#1257`, `#1261`) and tracking/gated
  issues (`#875`, `#1050`, `#1112`, `#1193`, `#1244`, `#1262`) retain their
  recorded dispositions; no qualification claim is made from this planning
  document.
