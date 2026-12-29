# Wave 9 open-issue analysis and next-phase execution plan (2026-12-29)

**Status:** bounded analysis, triage, and execution plan. Planning/documentation
only; no production code, proto/generated Rust, migration, capability
advertisement/enablement, qualification claim, issue closure, or release status
is changed by this document.

**Baseline:** `origin/main@a34553a4` (`Merge pull request #1332 from
o3kio/evidence/1213-iso-media-boot-order-requal-wave8d`). Current migration
heads across all four pinned migration families are Core
`0020_iso_media_boot_order_operations.sql`
(`crates/cellhv-core-store/migrations`), CP
`0116_vm_iso_media_boot_order.sql` (`cmd/chv-controlplane/migrations`),
monitoring `0002_checks.sql`
(`cmd/chv-controlplane/monitoring-migrations`), and nwd-core
`0003_add_peer_vteps_column.sql` (`crates/chv-nwd-core/migrations`, following
`0002_add_vni_column.sql`); next free Core/CP slots are Core `0021` and CP
`0117`.

**Predecessors and authoritative inputs:** Wave 8 is merged and recorded in
[`2026-12-27-wave8-open-issue-analysis-and-next-phase-plan.md`](2026-12-27-wave8-open-issue-analysis-and-next-phase-plan.md);
the merged `#1050` readiness note is
[`2026-12-28-1050-p7-lab-qualification-readiness.md`](2026-12-28-1050-p7-lab-qualification-readiness.md).
This plan also builds on the merged
[B4.1 planning note](2026-12-27-1204-b4-1-create-time-reservations-planning-note.md),
[#1208 image-upload design](2026-12-24-1208-image-upload-design.md),
[#1213 ISO/boot-order plan](2026-12-24-1213-iso-cdrom-boot-order-plan.md),
[ADR-052](../specs/adr/052-live-vm-cpu-memory-hotplug-reservations.md),
[ADR-055](../specs/adr/055-vm-performance-profiles.md), and
[ADR-056](../specs/adr/056-migration-memory-stream-tls.md).

Release truth is unchanged: stable `v0.3.0`, candidate `v0.4.0-rc.23`,
Stage C window opened 2026-12-18 (earliest close 2027-01-08), `qualified:
false`. See [`docs/release/status.yaml`](../release/status.yaml).

## 1. Wave 8 outcomes that shape Wave 9

Wave 8 merged the planning PR `#1312`, implementation/evidence/fix PRs
`#1314`, `#1315`, `#1316`–`#1327`, and requalification/fix PRs
`#1328`–`#1332`. It closed no open issue and left the release status
unchanged. Its actual outcomes are:

| Wave 8 lane | Issue | Merged outcome |
|---|---|---|
| L1 | `#1253` | PRs `#1314`, `#1317`, `#1319` — Wave 8 `#1314` requalification was **NOT QUALIFIED** on `d9e2f1cf` (restore generation-accounting mismatch and dispatch-error swallowing); `#1317` fixed the E/V generation-accounting mismatch, which prevented the Wave 8 pre-journal rejection/swallowing from recurring in Wave 8b (its commit explicitly excludes the separate CP pre-journal RPC-refusal observation-loop follow-up for dispatch races); Wave 8b `#1319` **PASSED** single-node full-stack direct-kernel snapshot/restore on candidate `1aa037fc`: snapshot creation, exact artifact/boot identity preservation, ten typed restore refusals, successful restore marker/spawn/paused state, and supervised resume with same CH PID/boot identity/heartbeat continuity. That Wave 8b build succeeded only after a disclosed temporary `Cargo.lock` normalization because `cargo build --release --locked` failed on the stale lock (restored byte-exact before the live run; see build/lockfile gap below). Cross-host migration remains **blocked/unqualified** (`#1246` + no second node); second direct-kernel image family and post-hardening legs remain gaps. |
| L2 | `#1203` | PRs `#1316`, `#1320`, `#1324` — fixed online attach/resize projection, offline attachment identity/`image_type`, deterministic pre-execution terminal refusal vs ambiguity, create-time observed-power projection, and NodeCache restart/capacity invariants. |
| L3 | `#1256` | PR `#1321` — made Core-managed `StartVm` task status and BFF projection fail-closed/truthful for failed or ambiguous starts. |
| L4 | `#1203` | PRs `#1316`, `#1318`, `#1320`, `#1323`, `#1324`, `#1329` — `#1316` fixed full-stack resize defects; Wave 8 `#1318` requalification **FAILED** at a resize defect (`RESIZE_VM_STATE_UNOBSERVED`); `#1320` fixed create-time observed-power projection; Wave 8b `#1323` passed pre-restart online attach+resize but **FAILED** live at agent-restart NodeCache inspection (malformed NodeCache/lost cached disk size); `#1324` fixed restart/capacity invariants; Wave 8c `#1329` **PASSED** the full-stack online attach+resize matrix, stord/CH/guest growth, wrong-attachment terminal refusal, stale/duplicate refusals, and agent/CP/stord restart inspection. Remaining fault/race and broader guest/storage coverage was **not exercised live**; no O4/token enablement. |
| L5 | `#1256` | PRs `#1326`, `#1327`, `#1331` — Wave 8 `#1326` bounded 2 MiB hugepage legs passed except a live restore capacity-refusal defect and the immediate BFF winner projection stale-tick gap; `#1327` fixed terminal pre-execution restore refusal; Wave 8b `#1331` passed bounded 2 MiB hugepage, snapshot/restore, refusal, occupancy capacity, restart, and resume legs. Still open: 1 GiB pool blocked by host boot-time order-18 memory fragmentation, immediate BFF winner projection stale-tick gap, cross-node migration, guest F 128 MiB panic limitation, slices 3–4 unimplemented. |
| L6 | `#1246` | PR `#1315` — v54.2 production-default requalification **FAILED 3/3** with destination `SIGSYS` on syscall 219 (`restart_syscall`) on `migrate-receive` during freeze/resume rotation. v55.0 has the same omission; checked upstream `main` source also omits it from both migration rule sets. No pin move; pinned v53.0 remains affected by both reviewed advisories. |
| L7 | `#1213` | PRs `#1325`, `#1330`, `#1328`, `#1332` — `#1325` merged stopped-VM ISO media and boot-order implementation; Wave 8c `#1328` requalification **FAILED** live on the cross-resource operation-generation `STALE_GENERATION` defect; `#1330` fixed the media operation-generation defect; Wave 8d `#1332` requalification **PASSED** (1280 PASS / 0 FAIL / 0 ERROR / 1 WARN). Remaining gaps: firmware boot-order behavioral proof, non-root DAC-unreadable media proof, create-time parity/cloud-init follow-ups, UI/browser qualification, and default-false/unadvertised tokens. |
| L8 | `#1208` | PR `#1322` — streamed image upload through BFF -> CP -> agent -> stord, checksum/size/qcow2 validation, node-locality/placement enforcement, quota/reservation accounting, durable upload/delete recovery with owner/generation fencing, reference-protected safe reclaim, UI upload tab, and targeted tests merged. **No live full-stack/preflight qualification evidence exists yet.** |
| L9 | `#1204`, `#974` | No rulings recorded; no implementation. `#1204` B4.1 and `#974` remain decision-blocked. |
| Optional | `#1050`, `#1051` | PR `#1311` merged the `#1050` P7-5/P7-6/P7-7 lab-readiness note authored as Wave 7 Lane L7 before the Wave 8 plan PR (no retirement claim; not a new Wave 8 result). PR `#1310` began `#1051` by extracting inline tests from `agent_server.rs`. |

Other merged changes in Wave 8: PR `#1313` added ADR-057 / component spec /
v1 contract for a graphical console proxy (design-only; no implementation
issue is open yet), and dependency/toolchain fixes landed for rustls crypto
providers and tungstenite 0.30.

**Build/lockfile gap still present at baseline `a34553a4`:** the committed
`Cargo.lock` is stale: `tungstenite 0.30.0` depends on `thiserror 2.0.21`
while only `thiserror 1.0.69` and `thiserror 2.0.27` are locked (the lockfile
edge appears to have come from the dependabot merges `#1307`/`#1308`).
Consequently `cargo build --release --locked` fails on a clean worktree. The
Wave 8b `#1253` pass on `1aa037fc` (`#1319`) and the Wave 8b `#1256` pass on
`69ba96be` (`#1331`) were built only after a disclosed temporary one-line
lockfile normalization (`thiserror 2.0.21` -> `2.0.27`), with `Cargo.lock`
restored byte-exact before the live runs. Since §4 normally forbids lockfile
edits and §16 expects standard builds, Wave 9 schedules a dedicated bounded
fix lane (L0) before qualification builds; until L0 merges, standard
`--locked` qualification builds will fail.

**In-flight at baseline (not merged; do not present as Wave 8 outcomes):**
PR `#1334` (branch `test/1203-o3-fault-race-seams`) already adds hermetic O3
fault/lifecycle-race seam coverage and appends an automated-only addendum to
`docs/evidence/online-disk-resize-1203.md`; live qualification gaps remain.
PR `#1335` (branch `docs/1112-e14-implementation-plan`) already writes the
bounded E14 implementation plan. Coordinate ownership and review/scheduling
gates in L6/L9 below.

**Issue-body freshness note:** several issue bodies still describe pre-Wave-8
state (notably `#1203`, `#1208`, `#1213`, `#1256`, `#1246`, `#1051`, and the
tracking bodies `#1193`/`#1244`). Wave 9 implementation/evidence PRs should
update their own issue body/comment truthfully after merging; this planning
document does not edit GitHub issue state.

## 2. Open-issue inventory (30 issues at baseline)

Open issues were re-checked against GitHub and merged history on 2026-12-29.
All 30 issues are accounted for:

| Issue | Disposition | Current state and Wave 9 action |
|---|---|---|
| `#186` | Backlog decision-blocked | VMware assessment/offline import; adopt/defer, naming, live inventory, and fixture rulings outstanding. Not a Wave 9 lane. |
| `#480` | Lab backlog | Full-stack multi-node nested-virt scenario. Not a Wave 9 lane; depends on multi-node lab and migration/storage/network lanes. |
| `#865` | Epic deferred | E03 VLAN-aware networking explicitly deferred pending 3/5-node uplink lab. Not a Wave 9 lane. |
| `#866` | Epic qualification-gated | E04 snapshot/clone; running-VM nested-KVM lane, cross-node and concurrency evidence still missing. Not a Wave 9 lane (separate from `#1253`). |
| `#869` | Epic qualification-gated | E07 NFS class; runtime portable-identity/lease/cross-host lanes remain. Not a Wave 9 lane; prerequisite for `#870`/`#871`. |
| `#870` | Epic qualification-gated | E08 offline volume migration; implementation merged, runtime 3-node/5-node/fault lanes remain. Not a Wave 9 lane. |
| `#871` | Epic qualification-gated | E09 live migration; depends on `#869`/`#870`, `#1246`/L1, and P7-5/P7-6 lab evidence. Not a direct Wave 9 lane; L1 is only a prerequisite gate, not sufficient to unblock `#871`. |
| `#872` | Epic design/spec | E10 rolling upgrade/evacuation; depends on `#871` and upgrade state-machine implementation. Not a Wave 9 lane. |
| `#873` | Epic design-first | E11 backup/restore v1; implementation not fenced yet. Not a Wave 9 lane. |
| `#875` | Epic field qualification | E13 hardening/scale/chaos/field qualification; terminal program, not a Wave 9 lane. |
| `#974` | **Decision-blocked** | Never-materialised boot-volume reclamation; needs Option A/B and narrow boot-kind `DeleteVolume` authority ruling. Wave 9 L8 records/requests ruling; conditional implementation only after it (its plan §3.1 expects one additive CP migration once ruled). |
| `#1024` | Deferred post-stable | YAML parser migration to `serde-saphyr` 3.x; requires post-`v0.4.0`. Not a Wave 9 lane. |
| `#1028` | Deferred post-stable | Dedicated `chv-stord` user; post-`v0.4.0` packaging/privilege work. Not a Wave 9 lane. |
| `#1050` | Tracking epic/no-go | Legacy authority retirement; rows `1, 3, 4, 5, 6, 8, 9, 10, 15, 16` open. Readiness note merged; rows 5/6 blocked on `#1246` + isolated two-node lab, row 16 on `#1203` O3/O4. No Wave 9 retirement claim. |
| `#1051` | Refactor backlog (partially started) | PR `#1310` extracted `agent_server.rs` inline tests. Remaining oversized-module extraction/splitting (`orchestrator.rs`, `process.rs`, `reconcile.rs`, `cellhv-core-store/src/lib.rs`, `cmd/chv-agent/src/main.rs`) is optional P2 work; keep out of shared high-risk files while active lanes touch them. |
| `#1112` | Epic design/spec | E14 active-passive CP replication/recovery; design/spec/contract merged, not implemented. In-flight PR `#1335` (branch `docs/1112-e14-implementation-plan`, not merged at baseline) already writes the bounded E14 implementation plan. Wave 9 L9 reviews/schedules after `#1335`; conditional prerequisite work item 1 (config/gate, cluster identity/epoch, `cp_instance_id`, agent trust, adopt command) only after plan acceptance and capacity, with no replication transport yet. |
| `#1193` | Tracking epic | Day-2 tracker; stays open while `#1203`, `#1204`, `#1208`, `#1213` remain. Not a separate lane. |
| `#1203` | **P1 remaining O3 + O4 decision** | Wave 8c clean matrix passed after failed Wave 8/8b requalification runs fixed by `#1320`/`#1324`; in-flight PR `#1334` adds hermetic O3 fault/lifecycle-race seam coverage and an automated-only evidence addendum (not merged). Remaining live gaps: lost-reply/ambiguous outcome, storage-grown/device-pending partial same-operation retry, true concurrent race injection, broader guest/filesystem/storage matrix. Wave 9 L6. Online tokens remain default-off/unqualified. |
| `#1204` | **Decision-blocked; conditional implementation** | ADR-052 + plan + B4.1 planning note merged; B4.1 §6 rulings unresolved. Wave 9 L7 requests/records rulings; conditional B4.1 implementation only after merge-blocking rulings, then B4.2–B4.4. |
| `#1208` | **P0 live qualification; implementation merged** | PR `#1322` merged implementation/tests/UI; no live full-stack evidence. Wave 9 L2 runs bounded full-stack upload/delete/refusal/restart evidence and updates issue truth. |
| `#1213` | **P1 final qualification + enablement review** | Implementation and Wave 8d requalification passed; firmware boot-order behavior, non-root DAC refusal, UI/browser qualification, and token enablement/closure review remain. Wave 9 L3. |
| `#1244` | Tracking epic | Stays open while CH-capability children remain; not a separate lane. |
| `#1246` | **P0 VMM/security blocker** | v54.2/v55.0/upstream `main` fail or omit `SYS_restart_syscall` migration rule; pinned v53.0 has two reviewed advisories. Wave 9 L1 resolves candidate/seccomp gap, runs six-leg requalification, conditionally moves pin and qualifies production-default TLS. |
| `#1253` | **P1 residual qualification** | Single-node direct-kernel snapshot/restore passed in Wave 8b on `1aa037fc` after the failed Wave 8 run's E/V generation-accounting mismatch was fixed by `#1317`. Remaining: second image family, post-hardening full-stack/userspace/networking/firmware/full-agent-restart legs, crash-consistency limits, and the separate CP pre-journal RPC-refusal observation-loop follow-up for dispatch races (not folded into `#1317`); cross-host migration blocked on L1. Wave 9 L5. |
| `#1255` | Design-first backlog | VFIO PCI passthrough ADR unstarted. Not a Wave 9 lane. |
| `#1256` | **P1 defect fix + slice-3 design gate** | 2 MiB hugepage/snapshot/restore requal passed; immediate BFF winner stale-tick gap and slices 3–4 remain. Wave 9 L4 fixes the projection gap and writes the slice-3 (CPU pinning/dedicated allocation) design gate; 1 GiB/cross-node stay explicit lab/dependency gaps. |
| `#1257` | Design-first backlog | virtio-fs host shares ADR unstarted. Not a Wave 9 lane. |
| `#1260` | Decision-blocked backlog | Advanced CH device backends need per-row adopt/defer/won't-do decisions. Not a Wave 9 lane. |
| `#1261` | Design-first backlog | AMD SEV-SNP/IGVM ADR unstarted. Not a Wave 9 lane. |
| `#1262` | Tracking backlog | Post-v53 feature tracking for next VMM re-pin; evaluate with L1 candidate selection but no independent code lane. |

## 3. Wave 9 priorities, sequencing, and lane map

Wave 9 has three thrusts:

1. **Unblock the VMM pin and migration security lane** (`#1246`) because it
   gates `#1253` cross-host, `#1256` cross-node, `#871`, and `#1050` rows
   5/6.
2. **Finish the live qualification/closure loop for the three Wave 8
   implementation lanes** (`#1208`, `#1213`, `#1203`) and the residual
   `#1253`/`#1256` gaps.
3. **Start the next bounded implementation/design work** where unblocked:
   the L0 build prerequisite, `#1256` parallel-start projection defect fix +
   slice-3 design gate, and conditional `#1204` B4.1 implementation only
   after rulings.

| Lane | Priority | Issue(s) | Suggested branch / worktree | Primary scope | Migration |
|---|---|---|---|---|---|
| L0 | P0 build prerequisite | build/qualification prerequisite (`#1246`, `#1253`, `#1256`, `#1203`, `#1208`, `#1213` evidence builds) | `fix/cargo-lock-tungstenite-thiserror` | Repair the stale `Cargo.lock` dependency edge (`tungstenite 0.30.0` -> `thiserror 2.0.27`) so a clean `cargo build --release --locked` succeeds; no other dependency/version change | None |
| L1 | P0 | `#1246`, `#1262` | `fix/1246-ch-seccomp-candidate` then `evidence/1246-vmm-requal` then conditional `fix/1246-pin-tls` | Resolve `SYS_restart_syscall` migration-rule gap in a documented candidate; full six-leg requalification; conditional atomic pin move + production-default TLS qualification | None |
| L2 | P0 | `#1208` | `evidence/1208-image-upload-qual` | Bounded full-stack streamed upload/delete/reclaim qualification; update plan/issue truth; split defects if found | None |
| L3 | P1 | `#1213` | `evidence/1213-firmware-boot-order-qual` | Bootable-ISO firmware boot-order behavioral proof, non-root DAC refusal, UI/browser smoke; token enablement/closure review | None |
| L4 | P1 | `#1256` | `fix/1256-immediate-winner-projection` then `docs/1256-slice3-design` | Fix immediate BFF winner stale-tick projection gap with tests; write slice-3 CPU pinning/dedicated allocation design/implementation plan | None now; reserve slot only if slice-3 design proves necessary |
| L5 | P1 | `#1253` | `evidence/1253-second-family-hardening` | Second direct-kernel image family and post-hardening full-stack/firmware/agent-restart legs; cross-host explicitly deferred to L1 | None |
| L6 | P1 | `#1203` | `evidence/1203-remaining-o3-qual` then conditional `fix/1203-fault-seams` | Coordinate with in-flight `#1334`; exercise remaining ambiguous/partial-retry/race/broader guest-storage matrix with safe test seams; O4/token enablement decision after evidence | None |
| L7 | Decision + conditional P1 | `#1204` | `docs/1204-b4-1-rulings` then conditional `feat/1204-b4-1-reservations` | Record B4.1 §6 rulings; if unblocked, write bounded B4.1 implementation plan and implement reservations (JSON/events-first) | None expected; next free slot only if proven |
| L8 | Decision + conditional P2 | `#974` | `docs/974-reclaim-ruling` then conditional implementation | Record Option A/B + narrow boot-kind `DeleteVolume` authority ruling; conditional implementation after ruling; `#974` plan §3.1 expects one additive CP migration | CP then-next free slot (currently `0117`, if not reserved earlier) after ruling; one additive migration expected |
| L9 | Optional P2 | `#1112` | Review/land in-flight PR `#1335` (`docs/1112-e14-implementation-plan`) then conditional `feat/1112-work-item-1` | Review/align with in-flight bounded E14 plan; conditional prerequisite config/identity/epoch/trust work item 1 only after plan acceptance/merge; no replication transport | Reserve only if `#1335` plan proves necessary |
| Optional | P2 | `#1051` | `refactor/1051-<module>-tests` | Continue bounded inline-test extraction/module split on non-conflicting modules | None |

**Suggested order and dependencies:**

1. **L0 Cargo.lock build repair lands first** in a dedicated reviewed PR so
   `cargo build --release --locked` succeeds on a clean worktree. L1/L1b/L1c
   and L2/L3/L5/L6 live qualification builds must use standard locked builds
   after L0 merges; temporary lockfile normalization is not a Wave 9
   qualification workaround.
2. **L1 candidate work starts first** in parallel with lab-only L2/L3/L5
   evidence lanes. L1's pin move and TLS qualification are conditional on
   candidate source fix + successful six-leg campaign; if no qualifying
   candidate exists, stop with the pin unchanged and advisory exposure visible.
3. **L2 and L3** are independent lab lanes; they can run in parallel but
   must not share the same isolated lab/deployment root concurrently without
   explicit coordination. This exclusive Linux `/dev/kvm` lab/deployment-root
   coordination applies to **all live lab legs** (L1b/L1c campaign/TLS
   qualification, L2, L3, L5, and L6 live qualification), not only L2/L3. L2
   must update the `#1208` design plan with its implementation/evidence
   outcome; L3 feeds a token-enablement/closure decision but does not
   self-approve advertisement.
4. **L4a (#1256 immediate winner projection)** is a small code fix touching
   BFF/telemetry/projection read paths; land it before any L4b slice-3 work.
   **L4b slice-3 design gate** is docs/design only; slice-3 implementation
   requires the accepted design and any migration slot reservation recorded
   before coding.
5. **L5** can run in parallel with L2/L3; its cross-host migration item is
   explicitly blocked on L1 and must record that gap rather than attempt a
   seccomp/plaintext bypass.
6. **L6** coordinates with in-flight PR `#1334`: do not duplicate its hermetic
   O3 fault/race seam work or append a conflicting section to
   `docs/evidence/online-disk-resize-1203.md`. Verify/use `#1334` once merged,
   then exercise the remaining live O3 gaps. If additional deterministic fault
   injection requires a test-only seam or a production code change, split a
   disclosed implementation slice with tests and fail-closed semantics; do not
   patch binaries or add production bypass flags. O4/token enablement remains
   a separate maintainer decision after evidence, not part of the evidence PR.
7. **L7/L8** are decision checkpoints first. No code starts before the named
   rulings are recorded. If rulings are recorded during Wave 9, open a
   separate reviewed implementation branch/plan; do not stack B4.1 on
   unrelated shared runtime changes without a reviewed rebase.
8. **L9/#1112** is gated on review/merge of in-flight PR `#1335`, which
   already writes the bounded E14 implementation plan; do not write a
   duplicate plan or start prerequisite code while `#1335` is open. Both
   L9/#1112 and **#1051** are optional capacity-permitting lanes; do not start
   them while they would overlap shared high-risk files owned by L1–L6.

## 4. Shared rules

- Every branch starts from current `origin/main@a34553a4` (or a reviewed
  rebase onto then-current main). Do not stack unrelated lanes. One owner per
  shared file/hunk; coordinate `orchestrator.rs`, `agent_server.rs`,
  `projection.rs`, BFF routes/errors, runtime `process.rs`/`restore_marker.rs`,
  `cellhv-core-store`, and in-flight PR files (`#1334`
  `docs/evidence/online-disk-resize-1203.md`/test seams and `#1335`
  `docs/plans/2026-12-29-1112-e14-active-passive-implementation-plan.md`)
  explicitly.
- Do not edit `CHANGELOG.md`, `Cargo.lock`, `ui/package-lock.json`, historical
  migrations, or pinned historical migration hashes. Exception: the dedicated
  reviewed L0 build-prerequisite branch may repair only the stale
  `tungstenite 0.30.0` -> `thiserror 2.0.27` dependency edge in `Cargo.lock`
  after verifying `cargo build --release --locked`; no other lane may touch
  `Cargo.lock`. Never hand-edit `gen/rust/`; regenerate via a workspace build
  and commit only affected output. Proto changes require `buf` checks where
  available.
- **Evidence lanes (L2, L3, L5, L6 evidence portion, L1 campaign)** are
  docs/evidence-only for production behavior. They build with standard
  release commands (`cargo build --release --locked` after L0) and coordinate
  exclusive use of the isolated Linux `/dev/kvm` lab/deployment root. If a
  live run exposes a product defect, stop, record the failure, and either fix
  it in a separately disclosed implementation slice with regression tests or
  leave the gap explicit. Never change production behavior merely to make
  evidence pass. Passing unit or integration tests alone is never
  qualification.
- **Seccomp/migration rule:** `--seccomp false`, `--seccomp log`, and
  `--seccomp errno` are diagnostic/weakened modes and are never qualification,
  never a production default, and never part of a fix that weakens isolation.
  The production launch shape continues to use Cloud Hypervisor default
  seccomp. A patched/custom CH binary candidate, if used, must have exact
  source/patch/build provenance, reproducible artifact digest, independent
  review, and full six-leg requalification; never silently substitute a binary.
- **Truthful evidence rule:** keep issues open and state exact gaps when
  acceptance criteria are not met. Do not claim qualification from diagnostic
  build flags, host-side workarounds, restarts, mocks, bounded subsets, or
  automated tests alone. Distinguish "code-supported" from "qualified".
- **Authority/fail-closed rule:** preserve Core single-writer authority, typed
  refusals, fail-closed behavior, and existing legacy fences. Do not add legacy
  fallbacks or capabilities. Do not weaken BFF observed-power gates, stord
  attachment identity checks, operation ambiguity handling, or capability-token
  refusal semantics to make a defect disappear.
- **Capability rule:** Wave 9 does not enable or advertise capability tokens.
  `online-volume-resize`, `online-volume-attach`, `online-nic-attach`,
  `live-update-vcpus`, `live-update-memory`, `iso-media-attach`,
  `boot-order-ordering`, and migration capability tokens remain default-off or
  unadvertised as currently governed. `hugepage-accounting` remains a
  fail-closed compatibility gate only. Any enablement decision is a separate
  maintainer-gated step with linked evidence.
- **High-risk disclosure:** L1 (VMM pin/security advisory closure, mTLS,
  migration data path), L2 (streaming upload data path, quota/budget,
  delete/reclaim), L3 (host-file exposure via media roots), L4 (`#1256`
  placement/projection), L6 (storage data path, attachment/session identity,
  lifecycle authority), conditional L7/L8 (live compute reservations, volume
  deletion/data protection), and L9 (replication trust/epoch) require the
  `CONTRIBUTING.md` high-risk disclosure and linked verification evidence.
- PRs use `Refs #<issue>` only (never closing keywords), include exact scope,
  tests/evidence, and explicit non-claims. Commit messages are signed. Run an
  independent read-only review loop, fix all findings, and re-review until
  `NO FINDINGS`.

## 5. Migration reservations and sequencing

Current heads confirmed at baseline across all four pinned migration families:
Core `0020_iso_media_boot_order_operations.sql`
(`crates/cellhv-core-store/migrations`), CP
`0116_vm_iso_media_boot_order.sql` (`cmd/chv-controlplane/migrations`),
monitoring `0002_checks.sql`
(`cmd/chv-controlplane/monitoring-migrations`), and nwd-core
`0003_add_peer_vteps_column.sql` (`crates/chv-nwd-core/migrations`). Next free
Core/CP slots: Core `0021`, CP `0117` (monitoring/nwd-core next free `0003` /
`0004` if ever needed). No Wave 9 lane currently reserves a slot.

| Lane | Issue(s) | Core migration | CP migration | Reservation status |
|---|---|---|---|---|
| L0, L1, L2, L3, L4a, L5, L6 | build prerequisite and `#1246`, `#1208`, `#1213`, `#1256`, `#1253`, `#1203` | none expected | none expected | No slot; do not create/edit migration files |
| L4b | `#1256` slice-3 design gate | design decides | CP `0117` only if design proves durable carrier necessary | Not reserved; design gate |
| L7 | `#1204` B4.1 | none expected | then-next free slot after L4b/L8 reservations only if proven necessary | Not reserved; decision-blocked |
| L8 | `#974` | none | one additive CP migration expected by `#974` plan §3.1 if ruling approved; then-next free CP slot (currently `0117` if not reserved earlier) | Not reserved; decision-blocked |
| L9 | `#1112` | `#1335` plan decides | `#1335` plan decides | Not reserved; plan review gate |

- **L0, L1, L2, L3, L4a, L5, L6:** no migration expected; do not create or edit
  migration files. If a fix proves a schema change unavoidable, stop and return
  for an explicit slot reservation rather than taking a number silently.
- **L4b (#1256 slice-3 design gate):** design must first determine whether host
  CPU allocation/placement needs durable typed carriers in CP desired state
  and/or Core JSON only. If a CP migration is proven necessary, reserve the
  then-next free CP slot (currently `0117`) before opening the implementation
  PR and update this table and the phase-D migration table; do not take a slot
  now.
- **L7 (#1204 B4.1):** JSON/events-first; no migration expected. If a later
  approved B4.1 implementation proves a durable column necessary, use the
  then-next free slot after L4b/L8 reservations and update this table and the
  phase-D migration table. Do not implement ahead of rulings.
- **L8 (#974):** the existing reclamation plan §3.1 expects one additive CP
  migration for a nullable immutable create-transaction boot-volume ownership
  marker if the ruling is approved (avoiding a migration is recorded as unsafe
  with the current schema). No slot is reserved now; once ruled, use the
  then-next free CP slot (currently `0117` if no earlier lane reserves it), pin
  the new immutable migration, and update this table and the phase-D migration
  table.
- **L9 (#1112):** no slot reserved now. In-flight PR `#1335`'s bounded
  implementation plan must establish whether cluster identity/epoch/trust work
  needs a Core or CP migration; reserve only after the plan is reviewed and
  accepted.
- **No lane may edit a historical migration or a pinned historical hash
  entry.** Any new migration must be additive, immutable once merged, pinned in
  `tests/fixtures/immutable-migrations.sha256` where applicable, registered in
  the Core store migration list where applicable, and pass migration
  immutability/repository tests.

## 6. Lane L1 — `#1246` VMM candidate unblock, six-leg requalification, and production-default TLS qualification (P0)

### Existing state and blocker

Wave 8 L6 (`PR #1315`) proved v54.2 fails production-default freeze/resume
rotation 3/3 with `SIGSYS` syscall 219 (`restart_syscall`) on
`migrate-receive`. v55.0 and the checked upstream `main` source have the same
omission from `migration_thread_rules()` and
`migration_tcp_worker_thread_rules()`. Pinned v53.0 is affected by
`GHSA-3r3x-6hgg-2m38` (`<= v54.0`) and `GHSA-v7p5-939x-236r` /
`CVE-2026-149223` (`<= v54.1`). See
[`migration-tls-seccomp-v542-requalification-1246.md`](../evidence/migration-tls-seccomp-v542-requalification-1246.md).

### L1a — candidate resolution (implementation/provenance slice)

- Re-check upstream releases/branches/PRs at execution time for a release that
  includes both `SYS_open`/`SYS_stat` and `SYS_restart_syscall` in both
  migration rule sets. If a suitable published release exists, select it with
  exact artifact digest/version and begin L1b.
- If no published release closes the gap, propose the narrow source-level
  seccomp-rule fix (add `SYS_restart_syscall` to both migration rule sets only;
  no broadening of seccomp policy beyond the syscall actually observed), and
  produce a reproducible candidate build with pinned source tag/commit, patch
  file, build instructions/toolchain, artifact checksum, and independent
  review. Coordinate upstream if possible; do not present a custom build as a
  qualified release until the full campaign passes.
- Reproduce the destination freeze/resume rotation scenario repeatedly with
  production-default seccomp and wait for `migrate-receive` threads to exist
  before freezing; require repeated clean runs before proceeding. Record any
  residual missing syscall honestly.
- If neither an upstream release nor a reviewed reproducible candidate can be
  produced, stop with pinned v53.0 unchanged and advisory exposure visible.

### L1b — full `#448` D6-(b) six-leg requalification campaign (evidence-only)

- After L0 lands, build the selected candidate with standard
  `cargo build --release --locked` on a clean worktree (no temporary lockfile
  normalization) and record the exact source/artifact digests.
- Execute all six legs for the selected candidate in an exclusive isolated
  Linux `/dev/kvm` lab under `docs/evidence/vmm-requalification/<version>/`
  (coordinated with every other live lab leg per §3):
  anchor `kvm-smoke`, serial-console re-check, M4.3 full-stack lifecycle, M4.6
  scoped migration, M4.2/M4.4/M4.5 smokes, security regression, plus
  advisory/CVE re-check. Follow the v53.0 campaign README pattern.
- Record exact binary digests, host/kernel, commands/logs/markers, and explicit
  non-claims. If any leg fails, do not move the pin; record and select another
  candidate or keep v53.0.

### L1c — conditional atomic pin move and production-default TLS qualification

Only after all six legs pass:

- Atomically update all class-(i) pin/checksum/reference locations per `#448`
  D6-(b): `Dockerfile` ARGs, installers, preflight/smoke scripts, package and
  release checksum inputs, deployment/operations reference docs, qualification
  tuples, and tests binding v53.0 semantics. Preserve frozen historical
  evidence; add a new resolution line and close the §9 CVE disclosure only when
  the qualified tuple closes the exposure. Update ADR-056 §12 assumption 7
  truthfully.
- Keep the default-seccomp launch guard test proving production args do not
  use weakened seccomp modes and that the candidate source includes the
  migration TLS file-access and restart syscall rules.
- Re-run production-default live TLS migration qualification for
  `shared_storage_memory` and pause-first `local_precopy` `tcp:` paths: TLS
  records/no plaintext canary packet capture, mismatched-CA refusal with source
  Running/resumable, rotation/prune during transfer, freeze/resume timing,
  cleanup/orphan sweep, unchanged `unix:`, and live CP-orchestrated
  preflight/journal/rotation/CSR ordering plus remaining ADR-056 refusal-matrix
  items where lab supports them.
- No migration; high-risk disclosure mandatory. `--seccomp false/log/errno`
  remains forbidden. `#1246` stays open until criteria pass; no capability or
  migration-qualification claim beyond recorded evidence.

## 7. Lane L2 — `#1208` full-stack streamed image upload qualification (P0)

### Existing state and gap

PR `#1322` merged the implementation, proto additions, BFF multipart route,
stord streaming/checksum/qcow2 validation, quota/reservation accounting,
durable upload/delete recovery/claim fencing, reference-protected delete,
UI upload tab, and targeted tests. No live full-stack/preflight evidence was
run; `#1208` remains open and unqualified. The design plan records the
remaining gap at [2026-12-24-1208-image-upload-design.md](2026-12-24-1208-image-upload-design.md)
§8.

### Scope (evidence-only unless a defect is found)

- Run a bounded isolated full-stack `chvctl`/BFF -> CP -> agent -> stord lane
  with production-default binaries and real KVM/node enrollment. Prove:
  - authenticated multipart streamed qcow2 upload succeeds, writes only under
    `<stord runtime_dir>/images/<image_id>.qcow2`, persists metadata
    (`source_url`, size, SHA-256 digest, node, backend), and creates a
    bootable/readable image artifact;
  - exact expected-size + optional SHA-256 validation, qcow2 magic/exact-size
    refusal, oversize/zero/unknown-size refusal, mismatch temp cleanup, and no
    partial/committed artifact remains on failure/cancel;
  - cancellation, idle/progress timeout, client disconnect, and post-publish/
    metadata-commit crash-window recovery clean up or retain truthfully, with
    reservation/budget accounting converged;
  - local-backend requirement refusal for non-local backends, target node
    required/persisted/selected, old-node `UNIMPLEMENTED` -> typed
    `FEATURE_UNAVAILABLE`/501 if reproducible, and D2 VM/template creation
    placement-mismatch refusal;
  - per-request cap, configured global image-storage budget, node disk headroom,
    and in-flight reservation accounting;
  - JSON `POST /v1/images/import` and `chvctl` remote/admin registration remain
    compatible and labelled advanced/admin registration, while the UI default
    path is real streamed upload;
  - reference-protected delete refusal (VM/template reference, including
    deleting/deleted race), successful unreferenced delete/reclaim, idempotent
    delete/replay, durable operation/claim recovery across BFF/stord restart,
    truthful terminal status, and no silent disk leak.
- Update the `#1208` design plan with a dated implementation/evidence outcome
  section, exact commit/artifacts/hashes/non-claims, and update the issue body
  to reflect implementation + evidence truthfully. Keep `#1208` open until
  evidence is merged and maintainers review closure; close only if acceptance
  criteria are genuinely satisfied.
- If the live run exposes a product defect, stop and split a disclosed
  implementation fix with regression tests; do not patch binaries/source in
  the evidence branch. No migration, no capability token claim.

## 8. Lane L3 — `#1213` firmware boot-order proof, non-root DAC, and enablement review (P1)

### Existing state and gap

Wave 8d requalification passed (1280 PASS / 0 FAIL) except explicit gaps:
firmware boot-order behavioral proof not claimed (marker ISO was not bootable),
root-run environment could not prove DAC-unreadable refusal, UI/browser
qualification not claimed, and `iso-media-attach` / `boot-order-ordering`
tokens remain default-false/unadvertised.

### Scope

1. **Firmware boot-order behavioral proof (evidence-only):**
   - Use the pinned v53.0 + supported firmware stack and a genuinely bootable
     ISO (small bootable payload with a distinct guest-visible marker) plus an
     OS disk image. Attach ISO media, set media-first boot order, boot from
     stopped, and prove the guest booted the ISO payload (serial/console
     marker) rather than falling through to the OS disk. Clear or reverse order
     and prove the firmware follows the changed hint or record explicitly if
     the pinned firmware does not predictably honor ordering.
   - Record exact ISO bytes/digest, firmware hash, CH binary, boot logs/serial,
     guest markers, and per-leg outcomes. If firmware does not honor ordering
     predictably, keep `boot-order-ordering` unadvertised and treat the edit as
     unsupported/no-op rather than shipping a false claim.
2. **Non-root DAC refusal:** run the unreadable-media (mode `000` / wrong
   ownership) negative fixture with the real non-root service user (or
   document exact environment blocker if impossible), proving fail-closed
   `ISO_MEDIA_INVALID` without relying on root bypass.
3. **UI/browser smoke:** run the capability-gated media/boot-order controls in
   the real UI flow (or bounded Playwright/browser smoke) with truthful naming
   and disabled/refusal behavior when tokens are absent; no ATAPI/CD-ROM/eject
   or cloud-init-edit claim.
4. **Enablement/closure review:** produce a concise evidence addendum and an
   explicit maintainer decision checkpoint for whether to advertise
   `iso-media-attach` and/or `boot-order-ordering`, and whether `#1213` can
   close with the deferred create-time parity/cloud-init items recorded. Do not
   enable tokens or close the issue inside the evidence branch.

## 9. Lane L4 — `#1256` immediate winner projection fix and slice-3 design gate (P1)

### L4a — immediate BFF parallel-start winner projection defect (implementation)

**Observed gap (Wave 8b L5):** CP/Core admission truth and refused-VM
fail-closed behavior passed, but the immediate BFF projection for the parallel
start winner showed stale observed `Stopped` until the next telemetry tick
while CH was Running and the Core task succeeded. This is conservative (not a
false-Running claim), but it leaves the winner projection stale for operators
and tests.

- Reproduce with the existing parallel-start capacity scenario/tests and fix
  the BFF/agent projection/read path so a successful terminal `StartVm` does
  not require waiting for an unrelated telemetry tick to show truthful Running,
  without fabricating states when the VMM/observation is genuinely unknown.
- Preserve fail-closed/unknown semantics for ambiguous/lost-reply/failed
  starts; do not weaken `#1253`/`#1321` observed-power rules. Add regression
  tests at agent/CP/BFF boundaries covering immediate winner Running, refused
  VM non-Running, and unknown/stale observation handling.
- No migration expected; high-risk disclosure (lifecycle/power projection).
  Re-run/record the bounded parallel-start live leg only if a product change
  requires requalification; no broad `#1256` closure claim.

### L4b — slice-3 design gate: host CPU affinity/pinning and `dedicated` profile (design-only)

ADR-055 §4–§5 already records normative future rules; slice 3 needs a bounded
design/implementation plan before code:

- Host CPU topology/SMT sibling inventory from the agent, including offline/
  isolated CPU handling and failure semantics when topology evidence is
  unavailable.
- Explicit `cpus.affinity[]` validation (CPU ids, count, SMT/hyperthread
  policy, interaction with `topology`, `core_scheduling`, `max_vcpus`/B4
  reservations, aarch64/x86_64 limits) and durable per-node exclusive CPU
  allocation ownership across create/update/stop/start/respawn/delete.
- Scheduler/placement admission and conflict/capacity refusal before
  journaling/VMM mutation; no silent fallback to `standard`.
- Named `dedicated` profile resolution only once its full semantics (exclusive
  allocation, matching topology, `core_scheduling=Vm`, SMT-sibling isolation)
  are implemented; otherwise keep typed unsupported refusal.
- CP desired-state/migration carrier decision: whether existing JSON carriers
  suffice or a CP migration slot is needed; migration destination preflight
  re-pin and typed mismatch refusal; snapshot/restore normalization and
  mismatch behavior.
- Capability gate policy (default-off/unadvertised until qualification) and
  nested-KVM/host-thread qualification plan (`taskset`/`lscpu`/proc evidence),
  plus explicit non-claims for NUMA/zones (slice 4) and live hotplug.
- Note remaining slice-2 gaps in evidence: 1 GiB hugepage pool requires
  boot-time order-18 reservation (host runtime fragmentation blocked it);
  cross-node migration remains blocked on L1; guest F 128 MiB panic is a guest
  limitation. Do not claim full slice-2 qualification.

Deliverable is a design/implementation plan document, no slice-3 code until
the design is accepted and any migration slot is explicitly reserved.

## 10. Lane L5 — `#1253` residual direct-kernel qualification (P1)

### Existing state and gap

Wave 8b `#1319` proved single-node direct-kernel snapshot/restore and
supervised resume on candidate `1aa037fc` after the failed Wave 8 `#1314` run
on `d9e2f1cf` had its E/V generation-accounting mismatch fixed by `#1317`
(which explicitly left the separate CP pre-journal RPC-refusal observation-loop
follow-up for dispatch races outside its scope). That Wave 8b build required a disclosed
temporary `Cargo.lock` normalization because `cargo build --release --locked`
failed on the stale lock (see §1/§5); L0 must repair that before Wave 9
standard builds. Remaining gaps from the issue and evidence: second
direct-kernel image family, post-hardening full-stack cloud-init/userspace/
networking/firmware legs, firmware full-agent restart, un-synced crash
consistency limits, and cross-host migration (blocked on L1 + second node/
artifact distribution).

### Scope (evidence-only)

- Add a second direct-kernel image family qualification (distro/kernel/initramfs
  extraction + `prepare-boot` + direct-kernel boot), proving supported
  extraction/resolution or recording a typed `BOOT_IMAGE_UNSUPPORTED` refusal
  if the family is not supportable; no claim from validation alone.
- Re-run bounded post-hardening full-stack lifecycle legs on then-current main
  after L0: `chvctl -> BFF -> CP -> agent -> nwd`, direct-kernel create/start/reboot/
  stop/start, cloud-init/userspace marker, basic network connectivity, firmware
  regression, and full `chv-agent` process restart with VMM survival and
  byte-verified persisted config/boot-identity/boot-set/payload/cmdline/
  platform identity.
- Explicitly record cross-host migration as blocked/unqualified pending L1 and
  a second node/artifact-distribution lane; do not use seccomp/plaintext
  bypasses. Record un-synced crash-consistency as a remaining non-claim.
- Update `docs/evidence/adr-022-direct-kernel-1253.md` (dated addendum or
  linked evidence file) and the issue body truthfully. `#1253` stays open until
  all remaining acceptance gaps (including migration) are genuinely proven.

## 11. Lane L6 — `#1203` remaining O3 fault/race qualification and O4 decision (P1)

### Existing state and gap

Wave 8c clean full-stack matrix passed. Remaining unexercised live items:
lost-reply/ambiguous outcome, storage-grown/device-pending partial
same-operation retry, true concurrent lifecycle race injection, and broader
guest/filesystem/storage combinations. In-flight PR `#1334` (branch
`test/1203-o3-fault-race-seams`, not merged at baseline) already adds hermetic
O3 fault and lifecycle-race seam coverage (lost-reply ambiguity, typed
generation refusal, partial same-operation retry, concurrent lifecycle
serialization) and appends an automated-only evidence addendum to
`docs/evidence/online-disk-resize-1203.md`. Do not duplicate that seam work or
create a conflicting appendix; review/use it once merged. Automated seam
coverage is not live qualification, so the live gaps below remain valid.
Production-default online tokens remain disabled/unadvertised; O4/token
enablement is not claimed.

### Scope

1. **Test seam assessment (implementation only if required):**
   - Review in-flight `#1334`. If merged, verify and use its hermetic seams;
     if still open, coordinate/rebase rather than duplicating the tests or
     concurrently editing its evidence appendix. Determine whether remaining
     ambiguity/partial-retry/race cases can be exercised with those/existing
     integration seams/mocks without production behavior changes. If not,
     split a separately disclosed, test-only deterministic fault-injection
     seam (e.g., trait/test hook compiled only for tests or a bounded internal
     test harness) with regression tests; never add a production bypass flag
     or weaken fail-closed behavior.
   - Preserve `#1203` invariants: deterministic pre-execution refusals
     terminalize with typed error; ambiguous/lost-reply stays non-terminal/
     observed/`InspectRequired`; partial storage-grown/device-pending retry is
     same-operation idempotent; stale generation 409 and no backing/guest
     mutation on refusal.
2. **Bounded live qualification (evidence-only):**
   - Exercise lost-reply/ambiguous outcome, storage-grown/device-pending
     partial retry, concurrent lifecycle race edges, and at least one broader
     guest/filesystem/storage combination the lab supports (e.g., additional
     filesystem/guest image if available), recording exact commands, state,
     artifacts, and non-claims for anything not injectable.
   - Record an explicit O4/online-token enablement recommendation and remaining
     gaps in `docs/evidence/online-disk-resize-1203.md` only after coordinating
     with `#1334`: rebase on its merged addendum and append a distinct dated
     live-qualification section, or use a separate linked evidence file if
     concurrent ownership would conflict. Keep tokens default-off/unadvertised
     and `#1203` open until maintainers decide O4 after evidence. No migration.

## 12. Lane L7 — `#1204` B4.1 decision checkpoint and conditional implementation (blocked)

The B4.1 planning note remains accurate. Merge-blocking rulings still open:

- row 1 / B4 plan §9 item 1 — canonical zero-headroom handling, exact JSON
  casing, and whether `virtio-mem` is parse-only or rejected at create until
  qualification;
- row 2 / item 2 — old-agent fencing without a public token;
- row 6 / item 6 — migration/snapshot preserve-versus-refuse scope.

Items 3/4 apply before B4.2/B4.4, item 5 before enablement/admission policy,
item 7 only if a migration is proven necessary. Wave 9 records/requests these
rulings in the issue/plan. Only after all merge-blocking rulings are recorded:

- write a bounded B4.1 implementation plan (JSON/events-first, no migration
  expected, no token enablement, no live hotplug claim);
- implement create-time reservation validation/persistence/payload/old-agent
  fence/preservation across stop-start/snapshot-restore/migration;
- keep `live-update-vcpus`/`live-update-memory` absent and host capabilities
  false; do not expand `#1050` row 7 or start B4.2/B4.3/B4.4 without their
  separate slices/qualification.

## 13. Lane L8 — `#974` decision checkpoint and conditional reclamation (blocked)

Still blocked on the plan §1.3 product/data-protection ruling:

1. Option A (recommended: retain a standard terminal `DeleteVolume` tombstone
   row) vs Option B (hard-delete);
2. confirmation of narrow boot-kind `DeleteVolume` qualification for
   Core-managed nodes and legacy/absent-authority behavior with high-risk
   disclosure.

Wave 9 records/requests the ruling. No code before it. If ruled, implement the
bounded plan with safe non-materialisation proof, `DeleteVolume` lifecycle for
any partially materialised artifact, #792 materialised-volume retention
unchanged, the one additive CP migration expected by `#974` plan §3.1 for a
nullable immutable create-transaction boot-volume ownership marker (reserved
per §5 and pinned immutable; avoiding a migration is recorded there as unsafe
with the current schema), and regression/lab evidence. No blind row/artifact
delete.

## 14. Lane L9 — optional `#1112` E14 plan review and prerequisite work item 1 (P2)

In-flight PR `#1335` (branch `docs/1112-e14-implementation-plan`, not merged at
baseline) already writes the bounded E14 implementation plan derived from the
merged E14 design/spec/contract, including work item 1:
`[control_plane_replication]` config/gate default off, `cluster_identity`,
`cluster_epoch`/`cp_instance_id`, agent trust enforcement, and
`chv-controlplane adopt --new-instance` prerequisite. Do not write a duplicate
plan.

If capacity permits after L1–L6 and `#1335` is reviewed/accepted and merged:

- Review/align the `#1335` plan's Core/CP migration slot findings and reserve
  per §5 before any code.
- Start only the bounded prerequisite work item 1 branch if separately
  scheduled after `#1335` acceptance.
- Do not implement replication transport, S3 upload, promotion, or WebUI sync
  claims in this wave unless the plan is reviewed and separately scheduled.
  No HA/DR/replication capability claim.

## 15. Deferred / not Wave 9 lanes

- Design-first/backlog: `#186` (VMware), `#865` (E03), `#866` (E04),
  `#869` (E07), `#870` (E08), `#871` (E09), `#872` (E10), `#873` (E11),
  `#875` (E13), `#480`, `#1255` (VFIO), `#1257` (virtio-fs), `#1260`
  (advanced device backends), `#1261` (SEV-SNP), `#1262` (post-v53 tracking).
- Post-stable: `#1024` (YAML parser), `#1028` (dedicated stord user).
- Tracking epics `#1193`, `#1244`, `#1050` stay open; no issue closure or
  retirement claim follows from Wave 9 planning. `#1050` remains OPEN/NO-GO;
  rows `1, 3, 4, 5, 6, 8, 9, 10, 15, 16` remain open, with rows 5/6 depending
  on L1 + P7-5/P7-6/P7-7 lab evidence and row 16 on `#1203` O3/O4.
- `#1051` is optional only on modules not owned by active lanes; no behavior
  or qualification claim.

## 16. Validation and completion gates

- **Implementation lanes (L0/L1a/L4a/L6 seam/L7 conditional/L8 conditional/L9
  conditional):** targeted `cargo check`/tests and `cargo clippy -p <packages>
  --all-targets -- -D warnings` first, then required repository gates before
  declaration: `cargo nextest run --workspace --no-fail-fast`,
  `cargo test --workspace --doc`, workspace clippy/build, `cargo fmt --all`,
  and relevant docs checks. L0 must verify `cargo build --release --locked`
  succeeds on a clean worktree and commit only the minimal lockfile repair.
  UI changes require `cd ui && npm run build`; proto changes require
  regeneration and `buf` checks where available; new migrations require
  immutability/pinning tests. High-risk disclosure and independent read-only
  review to `NO FINDINGS` are mandatory. Signed commits; `Refs #<issue>` only.
- **Evidence lanes (L1b/L1c conditional, L2, L3, L5, L6 live portion):**
  release-profile isolated nested-KVM harness archived outside the repo under
  `/tmp/opencode/qual-*` per convention; use exclusive Linux `/dev/kvm`
  lab/deployment-root coordination across all live lab legs; ignored temporary
  test files removed before commit; exact commit, host/kernel, artifact/binary
  hashes, commands, durations, markers, logs, DB/artifact hashes, and
  pass/fail outcomes recorded. Build with standard `cargo build --release
  --locked` after L0; temporary lockfile normalization is not a Wave 9
  qualification build. No host-side workarounds, agent restarts, or diagnostic
  build flags may be presented as qualification. Run
  `scripts/check-docs-links.py`/`make docs-check`; independent read-only review
  to `NO FINDINGS`; signed commits with `Refs #<issue>` and no closing keyword.
  If a live run exposes a product defect, stop and split a disclosed fix.
- **Docs/design/decision lanes (L4b, L7/L8 rulings, L9 plan review):**
  documentation/link checks and independent review; no code or migration until
  the corresponding plan/ruling is accepted. In-flight `#1334`/`#1335` work is
  not merged at baseline; coordinate and do not claim or duplicate it.
- **Global completion truth:** do not close `#1246`, `#1253`, `#1203`,
  `#1256`, `#1204`, `#1208`, `#1213`, or `#974` until their acceptance
  criteria and governing evidence/rulings are met. Do not enable tokens, change
  `docs/release/status.yaml`, tag releases, or claim a qualification/release
  status from this planning document or partial lane output.

## 17. Explicit non-claims

- This document is planning and analysis only. It changes no product code,
  proto/generated Rust, migration, capability advertisement/enablement, issue
  state, release branch/tag, or support/qualification status. It does not edit
  `Cargo.lock`; the stale lockfile gap and scheduled L0 repair are recorded,
  not fixed here. In-flight PRs `#1334`/`#1335` are not claimed merged, and
  `#1334`'s hermetic seam coverage is not live qualification.
- It records Wave 8 outcomes accurately but makes no new qualification claim:
  `#1208` has no live evidence yet; `#1213` still lacks firmware boot-order
  behavioral proof, non-root DAC proof, and token enablement; `#1203` still
  lacks the remaining fault/race/broader guest-storage live matrix and O4
  enablement; `#1256` still lacks full qualification, 1 GiB allocation,
  immediate winner projection truth, slices 3–4, and cross-node migration.
- It makes no `#1246` pin move, v54.2/v55.0 qualification, advisory closure, or
  production-default encrypted-migration claim. Pinned v53.0 remains in place
  with its reviewed advisory exposure visible until L1 completes.
- It makes no direct-kernel cross-host migration, second image-family, or
  crash-consistency qualification claim for `#1253`.
- It makes no B4.1/live CPU-memory implementation, old-agent fence, migration,
  or enablement claim for `#1204`; rulings remain outstanding.
- It makes no `#974` reclamation ruling or implementation claim.
- It makes no `#1050` legacy-authority retirement claim, no E14 replication/HA
  claim, and no claim that any legacy-only path has been removed.
- Release truth remains stable `v0.3.0`, candidate `v0.4.0-rc.23`, Stage C
  window open (earliest close 2027-01-08), `qualified: false`.
