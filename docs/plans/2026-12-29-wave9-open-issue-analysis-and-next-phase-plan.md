# Wave 9 open-issue analysis and next-phase execution plan (2026-12-29)

**Status:** bounded analysis, triage, and execution plan. Planning/documentation
only; no production code, proto/generated Rust, migration, capability
advertisement/enablement, qualification claim, issue closure, or release status
is changed by this document.

**Decision record (2026-12-29):** maintainer rulings for the 30 issues in this
analysis are recorded in
[`2026-12-29-wave9-maintainer-decisions.md`](2026-12-29-wave9-maintainer-decisions.md).
Where this baseline analysis still says a ruling is outstanding or an issue is
decision-blocked, that decision record is the governing disposition; no
implementation, qualification, token enablement, issue closure, or migration
reservation is implied by the record. Follow-up merges after the analysis
baseline include `#1334`, `#1335`, `#1336`, `#1337`, `#1338`, and `#1339` (L0
`Cargo.lock` repair).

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
| L9 | `#1204`, `#974` | Rulings were outstanding at the Wave 8 baseline; no implementation. Maintainer decisions recorded 2026-12-29 in the [decision record](2026-12-29-wave9-maintainer-decisions.md): `#1204` B4.1 §6 rulings recorded; `#974` Option A tombstone and Core-managed-only narrow boot-kind reclaim with one additive CP migration at implementation time (no slot reserved). Implementation remains separately gated. |
| Optional | `#1050`, `#1051` | PR `#1311` merged the `#1050` P7-5/P7-6/P7-7 lab-readiness note authored as Wave 7 Lane L7 before the Wave 8 plan PR (no retirement claim; not a new Wave 8 result). PR `#1310` began `#1051` by extracting inline tests from `agent_server.rs`. |

Other merged changes in Wave 8: PR `#1313` added ADR-057 / component spec /
v1 contract for a graphical console proxy (design-only; no implementation
issue is open yet), and dependency/toolchain fixes landed for rustls crypto
providers and tungstenite 0.30.

**Build/lockfile gap at baseline `a34553a4` (repaired on the recording
baseline via `#1339`):** the committed `Cargo.lock` was stale:
`tungstenite 0.30.0` depended on `thiserror 2.0.21` while only `thiserror
1.0.69` and `thiserror 2.0.27` were locked (the lockfile edge appears to have
come from the dependabot merges `#1307`/`#1308`). Consequently
`cargo build --release --locked` failed on a clean worktree. The Wave 8b
`#1253` pass on `1aa037fc` (`#1319`) and the Wave 8b `#1256` pass on
`69ba96be` (`#1331`) were built only after a disclosed temporary one-line
lockfile normalization (`thiserror 2.0.21` -> `2.0.27`), with `Cargo.lock`
restored byte-exact before the live runs. Since §4 normally forbids lockfile
edits and §16 expects standard builds, Wave 9 scheduled a dedicated bounded
fix lane (L0). L0 merged after the analysis baseline via `#1339`, repairing
only the `tungstenite 0.30.0` -> `thiserror 2.0.27` lock edge; standard
`--locked` qualification builds are unblocked on the recording baseline.

**In-flight at baseline (not Wave 8 outcomes; both merged after the analysis
baseline via `#1334` and `#1335`, see the decision record):** PR `#1334`
(branch `test/1203-o3-fault-race-seams`) adds hermetic O3 fault/lifecycle-race
seam coverage and appends an automated-only addendum to
`docs/evidence/online-disk-resize-1203.md`; live qualification gaps remain.
PR `#1335` (branch `docs/1112-e14-implementation-plan`) writes the bounded E14
implementation plan. Coordinate ownership and review/scheduling gates in L6/L9
below.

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
| `#186` | Backlog — deferred (decision recorded) | VMware assessment/offline import; recorded 2026-12-29: defer adoption after v0.4.0/next-gen, defer naming, require real vSphere fixture access and offline inventory/export-manifest first if adopted; no live vCenter inventory. Not a Wave 9 lane. |
| `#480` | Lab backlog — prioritized enabling infrastructure | Full-stack multi-node nested-virt scenario. Recorded 2026-12-29: prioritize a repeatable 3/5-node nested-virt lab; keep open until the full scenario matrix has linked evidence. Not a Wave 9 lane. |
| `#865` | Epic deferred | E03 VLAN-aware networking explicitly deferred pending 3/5-node uplink lab; recorded 2026-12-29: no partial VLAN code, revisit only when that lab exists. Not a Wave 9 lane. |
| `#866` | Epic qualification-gated | E04 snapshot/clone; running-VM nested-KVM lane, cross-node and concurrency evidence still missing. Recorded 2026-12-29: keep open and schedule that evidence after the lab and `#1246`; no new implementation push now. Not a Wave 9 lane (separate from `#1253`). |
| `#869` | Epic qualification-gated | E07 NFS class; runtime portable-identity/lease/cross-host lanes remain. Recorded 2026-12-29: prioritize E07 qualification as a prerequisite for `#870`/`#871` once the lab is available; no new code unless evidence exposes defects. Not a Wave 9 lane. |
| `#870` | Epic qualification-gated | E08 offline volume migration; implementation merged, runtime 3-node/5-node/fault lanes remain. Recorded 2026-12-29: keep open and run those lanes after E07/lab readiness; no new implementation push now. Not a Wave 9 lane. |
| `#871` | Epic qualification-gated | E09 live migration; depends on `#869`/`#870`, `#1246`/L1, and P7-5/P7-6 lab evidence. Recorded 2026-12-29: wait for those prerequisites, then run the qualification matrix and separate token-enablement review. Not a direct Wave 9 lane; L1 is only a prerequisite gate. |
| `#872` | Epic design/spec | E10 rolling upgrade/evacuation; depends on qualified E09 and upgrade state-machine implementation. Recorded 2026-12-29: do not start implementation now. Not a Wave 9 lane. |
| `#873` | Epic design-first | E11 backup/restore v1; implementation not fenced yet. Recorded 2026-12-29: keep the route fence; schedule a bounded implementation plan only after E04/E07/E09 prerequisites; do not un-fence. Not a Wave 9 lane. |
| `#875` | Epic field qualification | E13 hardening/scale/chaos/field qualification; terminal program, not a Wave 9 lane. Recorded 2026-12-29: declare an explicit tiered qualification scope and exclusions (including deferred E03/E11/E14 and E10 while E09 is unqualified) and record the tier actually reached; no qualification claim. |
| `#974` | **Decision recorded; conditional implementation** | Never-materialised boot-volume reclamation; recorded 2026-12-29: Option A standard terminal `DeleteVolume` tombstone; narrow boot-kind `DeleteVolume` authority only on Core-managed nodes with durable create-transaction marker and never-materialised proof; legacy/absent authority unchanged/typed refusal; #792 retention unchanged; one additive CP migration approved at implementation time (no concrete slot reserved). Implementation remains a separate reviewed slice. |
| `#1024` | Deferred post-stable | YAML parser migration to `serde-saphyr` 3.x; requires post-`v0.4.0`. Recorded 2026-12-29: execute as its own PR after stable with strict `serde-saphyr` 3.x numeric rejection and explicit YAML-contract docs/tests rather than old float fallback. Not a Wave 9 lane. |
| `#1028` | Deferred post-stable | Dedicated `chv-stord` user; post-`v0.4.0` packaging/privilege work. Recorded 2026-12-29: keep Option B through v0.4.0 stable; execute Option A only post-stable with a named hardware validator, permission migration, rollback path, and smoke tests. Not a Wave 9 lane. |
| `#1050` | Tracking epic/no-go — row dispositions recorded | Legacy authority retirement remains OPEN/NO-GO; rows `1, 3, 4, 5, 6, 8, 9, 10, 15, 16` open with row dispositions recorded 2026-12-29. Keep legacy compatibility until named backend/lab/evidence gates close; rows 5/6 wait on `#1246` + isolated two-node lab, row 16 on `#1203` O3/O4; ship deprecation guidance; no removal date recorded now. No retirement claim. |
| `#1051` | Refactor backlog (partially started) | PR `#1310` extracted `agent_server.rs` inline tests. Recorded 2026-12-29: opportunistic bounded extraction only on files not owned by active qualification/high-risk lanes; continue inline-test extraction then split `cellhv-core-store`/agent wiring first. No behavior or qualification claim. |
| `#1112` | **Epic plan accepted; implementation gated** | E14 active-passive CP replication/recovery; design/spec/contract and bounded implementation plan (merged via `#1335`) accepted 2026-12-29. Hold implementation behind E09 shared-storage live-migration M4 and E11 key-separation gates; work item 1 not scheduled now (item-1-only waiver possible only as an explicit exception); no migration slot, transport, snapshot bundle, S3, promotion, WebUI sync, or HA/DR claim. |
| `#1193` | Tracking epic | Day-2 tracker; stays open until its children are closed or dispositioned. Not a separate lane. |
| `#1203` | **P1 remaining O3 + staged O4 enablement** | Wave 8c clean matrix passed after failed Wave 8/8b requalification runs fixed by `#1320`/`#1324` (`#1316` fixed initial full-stack resize defects); `#1334` merged hermetic O3 fault/lifecycle-race seam coverage and an automated-only evidence addendum (not live qualification). Recorded 2026-12-29: finish remaining live fault/race/partial-retry/broader guest-storage matrix; consider `online-volume-resize` first after evidence; keep `online-volume-attach`/`online-nic-attach` default-off until their own evidence; UI/CLI controls only per qualified capability; non-local/online detach out of scope. Wave 9 L6; `#1050` row 16 updated only for eventually qualified scope. |
| `#1204` | **Rulings recorded; conditional implementation** | ADR-052 + plan + B4.1 planning note merged; B4.1 §6 rulings recorded 2026-12-29 (strict zero-headroom/method rejection; canonical lowercase JSON/PascalCase CH payload; `virtio-mem` rejected at create until qualified; internal default-off old-agent support-report fence; `ResizeVmRequest` `optional uint64 expected_generation = 7`; retryable operation with durable per-dimension progress; charge reserved maxima; snapshot/restore preserve, cross-host migration fail-closed; JSON/events-first, no slot now). B4.1/B4.2–B4.4 remain separate reviewed slices. |
| `#1208` | **P0 live qualification; implementation merged** | PR `#1322` merged implementation/tests/UI; no live full-stack evidence. Recorded 2026-12-29: run bounded full-stack upload/delete/refusal/reclaim/restart evidence; close only when acceptance passes; split defects into disclosed fix slices. Wave 9 L2. |
| `#1213` | **P1 split enablement/closure gate** | Implementation and Wave 8d requalification passed. Recorded 2026-12-29: keep both tokens default-off/unadvertised; `iso-media-attach` only after non-root DAC + UI/browser evidence; `boot-order-ordering` only after firmware behavioral proof (else keep unadvertised and treat edit as unsupported/no-op); close only after evidence and separate create-time/cloud-init follow-ups. Wave 9 L3. |
| `#1244` | Tracking epic | Stays open while CH-capability children remain; not a separate lane. |
| `#1246` | **P0 VMM/security blocker** | v54.2/v55.0/upstream `main` fail or omit `SYS_restart_syscall` migration rule; pinned v53.0 has two reviewed advisories. Recorded 2026-12-29: timeboxed reproducible candidate path checking upstream first or narrow patched candidate with exact source/patch/build/digest/independent review; full six-leg requalification then conditional pin move and production-default TLS qualification; never weaken seccomp; fallback to v53.0 with visible advisory exposure and written advisory-discharge plan if no candidate passes. Wave 9 L1; `#1262` row evaluation folded into re-pin. |
| `#1253` | **P1 residual qualification** | Single-node direct-kernel snapshot/restore passed in Wave 8b on `1aa037fc` after the failed Wave 8 run's E/V generation-accounting mismatch was fixed by `#1317`. Remaining: second image family, post-hardening full-stack/userspace/networking/firmware/full-agent-restart legs, crash-consistency limits, and the separate CP pre-journal RPC-refusal observation-loop follow-up for dispatch races (not folded into `#1317`); cross-host migration blocked on L1. Recorded 2026-12-29: run second image family and post-hardening legs now; if none can be provided record the limitation explicitly; cross-host waits on `#1246` + second node. Wave 9 L5. |
| `#1255` | Design-first backlog — deferred | VFIO PCI passthrough ADR unstarted. Recorded 2026-12-29: defer ADR/implementation unless a named operator need and IOMMU/device lab exist; strongest candidate if prioritized later, requiring ownership/allowlist, IOMMU-group, migration/snapshot refusal, and pinning coverage. Not a Wave 9 lane. |
| `#1256` | **P1 slice-2 gaps + accepted slice-3 design** | 2 MiB hugepage/snapshot/restore requal passed; `#1337` fixed the immediate BFF winner projection stale-tick gap; slice-3 design accepted 2026-12-29. Recorded 2026-12-29: approve CP additive carrier migration in principle at implementation time (no Core migration, no slot reserved, coordinate with `#974`); schedule slice 3 only with dedicated capacity that does not displace P0/P1 qualification; defer slice 4 NUMA/zones; 1 GiB/cross-node gaps and default-off `cpu-allocation` token remain explicit. |
| `#1257` | Design-first backlog — deferred | virtio-fs host shares ADR unstarted. Recorded 2026-12-29: defer; no named operator need; external `virtiofsd` lifecycle/sandboxing/packaging remains unplanned. Not a Wave 9 lane. |
| `#1260` | Dispositions recorded; umbrella close | Advanced CH device backends: recorded 2026-12-29 per-row dispositions — vhost-user-blk/net, vDPA, vfio-user, virtio-pmem, vsock hot-add deferred pending named need/lab; generic vhost-user won't-do; close umbrella once disposition record lands; open design-first issue only if adopted. Not a Wave 9 lane. |
| `#1261` | Design-first backlog — deferred | AMD SEV-SNP/IGVM ADR unstarted. Recorded 2026-12-29: defer until AMD SNP hardware/firmware lab and attestation product decision exist; no ADR work now. Not a Wave 9 lane. |
| `#1262` | Tracking backlog | Post-v53 feature tracking for next VMM re-pin; recorded 2026-12-29: fold per-row evaluation into `#1246` candidate/re-pin decision, record adopt/defer/won't-do per row in the Cloud Hypervisor reference (no row adopted now), no independent code lane. |

## 3. Wave 9 priorities, sequencing, and lane map

Wave 9 has three thrusts:

1. **Unblock the VMM pin and migration security lane** (`#1246`) because it
   gates `#1253` cross-host, `#1256` cross-node, `#871`, and `#1050` rows
   5/6.
2. **Finish the live qualification/closure loop for the three Wave 8
   implementation lanes** (`#1208`, `#1213`, `#1203`) and the residual
   `#1253`/`#1256` gaps.
3. **Start the next bounded implementation/design work** where unblocked:
   the `#1256` slice-3 design gate (accepted 2026-12-29; implementation only
   with dedicated capacity), and conditional `#1204` B4.1 implementation only
   after a separately reviewed bounded implementation plan (its §6 rulings are
   recorded 2026-12-29). The L0 build prerequisite landed via `#1339`.

| Lane | Priority | Issue(s) | Suggested branch / worktree | Primary scope | Migration |
|---|---|---|---|---|---|
| L0 | P0 build prerequisite (merged via `#1339`) | build/qualification prerequisite (`#1246`, `#1253`, `#1256`, `#1203`, `#1208`, `#1213` evidence builds) | `fix/cargo-lock-tungstenite-thiserror` (merged via `#1339`) | Repaired the stale `Cargo.lock` dependency edge (`tungstenite 0.30.0` -> `thiserror 2.0.27`) so a clean `cargo build --release --locked` succeeds; no other dependency/version change | None |
| L1 | P0 | `#1246`, `#1262` | `fix/1246-ch-seccomp-candidate` then `evidence/1246-vmm-requal` then conditional `fix/1246-pin-tls` | Timeboxed candidate path: check upstream first, else narrow reproducible patched candidate; either candidate requires exact source/artifact/digest provenance + independent review; full six-leg requalification; conditional atomic pin move + production-default TLS qualification; fallback v53.0 visible advisory + written discharge plan. Fold `#1262` row evaluation into re-pin | None |
| L2 | P0 | `#1208` | `evidence/1208-image-upload-qual` | Bounded full-stack streamed upload/delete/reclaim qualification; update plan/issue truth; close only on acceptance; split defects if found | None |
| L3 | P1 | `#1213` | `evidence/1213-firmware-boot-order-qual` | Split enablement: `iso-media-attach` only after non-root DAC + UI/browser evidence; `boot-order-ordering` only after firmware behavioral proof (else unsupported/no-op); evidence/closure review | None |
| L4 | P1 | `#1256` | `fix/1256-immediate-winner-projection` (merged via `#1337`) then `docs/1256-slice3-design` (merged via `#1336`; accepted 2026-12-29) then conditional slice-3 implementation | Slice 3 only with dedicated capacity not displacing P0/P1; CP additive carrier migration approved in principle at implementation time, no slot reserved, coordinate with `#974`; defer slice 4 NUMA/zones | No slot reserved now; CP then-next free slot at implementation time only if scheduled |
| L5 | P1 | `#1253` | `evidence/1253-second-family-hardening` | Second direct-kernel image family and post-hardening full-stack/firmware/agent-restart legs; record limitation if no second family; cross-host explicitly deferred to L1 + second node | None |
| L6 | P1 | `#1203` | `evidence/1203-remaining-o3-qual` then conditional `fix/1203-fault-seams` | Use merged `#1334` hermetic seams; exercise remaining live ambiguous/partial-retry/race/broader guest-storage matrix; after evidence consider `online-volume-resize` first; attach/NIC remain default-off until their own evidence; UI/CLI only per qualified capability | None |
| L7 | Conditional P1 | `#1204` | `docs/1204-b4-1-rulings` (recorded 2026-12-29) then conditional `feat/1204-b4-1-reservations` | Rulings recorded; implement only after a separately reviewed bounded B4.1 implementation plan (JSON/events-first, internal default-off support-report fence, no token/live claim) | None expected; JSON/events-first; slot only if implementation proves necessary |
| L8 | Conditional P2 | `#974` | `docs/974-reclaim-ruling` (recorded 2026-12-29) then conditional implementation | Rulings recorded: Option A tombstone, Core-managed-only narrow boot-kind `DeleteVolume` through the journaled lifecycle with durable immutable marker/proof; legacy unchanged/typed refusal; #792 retention; separate reviewed slice | One additive CP migration approved at implementation time, no Core, no concrete slot reserved; coordinate with `#1256` slice 3 |
| L9 | Optional P2 (gated) | `#1112` | `#1335` merged (`docs/1112-e14-implementation-plan`), plan accepted 2026-12-29; conditional `feat/1112-work-item-1` only after gates/waiver | Hold implementation behind E09 shared-storage live-migration M4 and E11 key-separation gates; work item 1 not scheduled now; no replication transport/S3/promotion/HA/DR claim | No migration approved or reserved; later carrier requires separate reviewed plan/slot |
| Optional | P2 | `#1051` | `refactor/1051-<module>-tests` | Opportunistic bounded inline-test extraction/module split on non-conflicting modules; avoid active high-risk files | None |

**Suggested order and dependencies:**

1. **L0 Cargo.lock build repair landed first** via `#1339` in a dedicated
   reviewed PR so `cargo build --release --locked` succeeds on a clean
   worktree. L1/L1b/L1c and L2/L3/L5/L6 live qualification builds must use
   standard locked builds on the recording baseline; temporary lockfile
   normalization is not a Wave 9 qualification workaround.
2. **L1 candidate work starts first** in parallel with lab-only L2/L3/L5
   evidence lanes. L1's path is timeboxed: check upstream first, otherwise a
   reproducible narrow patched candidate; either candidate requires exact
   source/patch/build/digest provenance and independent review. Pin move and
   TLS qualification require successful six-leg campaign.
   If no reviewed candidate passes, stay on pinned v53.0 with visible advisory
   exposure and a written advisory-discharge plan. Never weaken seccomp.
3. **L2 and L3** are independent lab lanes; they can run in parallel but
   must not share the same isolated lab/deployment root concurrently without
   explicit coordination. This exclusive Linux `/dev/kvm` lab/deployment-root
   coordination applies to **all live lab legs** (L1b/L1c campaign/TLS
   qualification, L2, L3, L5, and L6 live qualification), not only L2/L3. L2
   must update the `#1208` design plan with its implementation/evidence
   outcome and close only when acceptance passes; L3's recorded decision splits
   enablement per capability and requires evidence plus follow-up tracking
   before closure, without self-approving advertisement.
4. **L4a (#1256 immediate winner projection)** is merged via `#1337`.
   **L4b slice-3 design gate** is merged via `#1336` and accepted 2026-12-29;
   slice-3 implementation is scheduled only with dedicated capacity that does
   not displace P0/P1 qualification, requires the CP additive carrier migration
   reserved at implementation time on the then-next free CP slot coordinated
   with `#974` before coding, and slice 4 NUMA/zones is deferred.
5. **L5** can run in parallel with L2/L3; its cross-host migration item is
   explicitly blocked on L1 and must record that gap rather than attempt a
   seccomp/plaintext bypass. If no second image family can be provided, record
   that limitation explicitly.
6. **L6** uses merged `#1334` rather than duplicating its hermetic O3
   fault/race seam work or appending a conflicting section to
   `docs/evidence/online-disk-resize-1203.md`. Exercise the remaining live O3
   gaps. If additional deterministic fault injection requires a test-only seam
   or a production code change, split a disclosed implementation slice with
   tests and fail-closed semantics; do not patch binaries or add production
   bypass flags. Recorded enablement stages `online-volume-resize` first after
   evidence; `online-volume-attach`/`online-nic-attach` remain default-off
   until their own evidence; UI/CLI live controls follow only qualified
   capability and non-local/online detach remain out of scope.
7. **L7/L8 rulings are recorded (2026-12-29).** No implementation starts
   without a separate reviewed bounded implementation plan/branch; do not stack
   B4.1 or `#974` reclaim work on unrelated shared runtime changes without a
   reviewed rebase. Neither decision reserves a concrete migration slot.
8. **L9/#1112** has the bounded E14 plan merged (`#1335`) and accepted
   2026-12-29, but implementation is held behind E09 M4 and E11
   key-separation gates and work item 1 is not scheduled now; only an explicit
   item-1-only waiver could allow earlier progress with the gate default-off
   and no slot/transport/S3/promotion/HA/DR claim. Both L9/#1112 and **#1051**
   are optional capacity-permitting lanes; do not start them while they would
   overlap shared high-risk files owned by L1–L6.

## 4. Shared rules

- Every branch starts from current `origin/main` at the recording baseline
  (`c819c42a`, including `#1339`/L0) or a reviewed rebase onto then-current
  `main`. Do not stack unrelated lanes. One owner per
  shared file/hunk; coordinate `orchestrator.rs`, `agent_server.rs`,
  `projection.rs`, BFF routes/errors, runtime `process.rs`/`restore_marker.rs`,
  `cellhv-core-store`, and files touched by follow-up PRs (`#1334`
  `docs/evidence/online-disk-resize-1203.md`/test seams and `#1335`
  `docs/plans/2026-12-29-1112-e14-active-passive-implementation-plan.md`)
  explicitly.
- Do not edit `CHANGELOG.md`, `Cargo.lock`, `ui/package-lock.json`, historical
  migrations, or pinned historical migration hashes. Exception: the dedicated
  reviewed L0 build-prerequisite branch (`#1339`, now merged) repaired only
  the stale `tungstenite 0.30.0` -> `thiserror 2.0.27` dependency edge in
  `Cargo.lock` after verifying `cargo build --release --locked`; no other or
  later lane may touch `Cargo.lock`. Never hand-edit `gen/rust/`; regenerate
  via a workspace build and commit only affected output. Proto changes require
  `buf` checks where available.
- **Evidence lanes (L2, L3, L5, L6 evidence portion, L1 campaign)** are
  docs/evidence-only for production behavior. They build with standard
  release commands (`cargo build --release --locked`; L0 repaired the lock via
  `#1339`) and coordinate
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
| L0, L1, L2, L3, L4a, L5, L6 | build prerequisite and `#1246`, `#1208`, `#1213`, `#1256` slice-2/L4a, `#1253`, `#1203` | none expected | none expected | No slot; do not create/edit migration files |
| L4b | `#1256` slice-3 implementation (design accepted 2026-12-29) | **Actual outcome for slice 3b (2026-12-29):** none — no Core migration; durable Core CPU allocation remains on the future JSON carrier. | **Actual outcome for slice 3b (2026-12-29):** `0119_vm_cpu_allocation_carrier.sql` for additive carrier/inventory tables, pinned as `ab43a0cac7b69f0a93089295d9e957ae163bc080c062e18b08f061d4c6a6b886` in `tests/fixtures/immutable-migrations.sha256`; CP `0117`/`0118` remain unclaimed by this lane. | Slice 3b implemented carrier/inventory only; callers still schedule later stages separately, and the token stays defined but unadvertised. |
| L7 | `#1204` B4.1 | none expected (JSON/events-first) | then-next free slot only if implementation proves a durable column necessary | Not reserved; rulings recorded, implementation separately gated |
| L8 | `#974` | none | one additive CP migration approved at implementation time for nullable immutable create-transaction marker; no concrete slot reserved; coordinate with `#1256` slice 3 | Not reserved; take then-next free CP slot at implementation time |
| L9 | `#1112` | no migration approved/reserved | no migration approved/reserved; later relational carrier needs separate reviewed plan/slot | Not reserved; implementation held behind E09 M4 + E11 key-separation gates |

- **L0, L1, L2, L3, L4a, L5, L6:** no migration expected; do not create or edit
  migration files. If a fix proves a schema change unavoidable, stop and return
  for an explicit slot reservation rather than taking a number silently.
- **L4b (#1256 slice-3):** the design is accepted (2026-12-29) and identifies
  that existing CP JSON carriers do not suffice; one additive CP carrier
  migration is approved in principle at implementation time, with no Core
  migration and no concrete slot reserved. Slice 3 is scheduled only with
  dedicated capacity that does not displace P0/P1 qualification; slice 3b
  must then take the then-next free CP slot, coordinate with `#974`, update
  this table and the phase-D migration table, and pin the immutable migration
  before use. Slice 4 NUMA/zones is deferred.
- **L7 (#1204 B4.1):** JSON/events-first; no migration expected and no slot
  reserved. The B4.1 §6 rulings are recorded (2026-12-29) but implementation
  requires a separately reviewed bounded plan. If that implementation proves a
  durable column necessary, stop, write a reviewed plan, reserve the then-next
  free slot, update this table and the phase-D migration table, and pin the
  immutable migration.
- **L8 (#974):** the recorded decision (2026-12-29) approves one additive CP
  migration at implementation time for a nullable immutable
  create-transaction boot-volume ownership marker (avoiding a migration is
  recorded in the plan as unsafe with the current schema). No slot is reserved
  now and no Core migration is approved; the separate reviewed implementation
  must coordinate with `#1256` slice 3, use the then-next free CP slot, pin the
  new immutable migration, and update this table and the phase-D migration
  table.
- **L9 (#1112):** the bounded E14 plan (`#1335`) is accepted (2026-12-29) but
  implementation is held behind E09 shared-storage live-migration M4 and E11
  key-separation gates; work item 1 is not scheduled now. No Core or CP
  migration is approved or reserved; later relational carrier work, if proven
  necessary, requires a reviewed plan and separate slot reservation.
- **No lane may edit a historical migration or a pinned historical hash
  entry.** Any new migration must be additive, immutable once merged, pinned in
  `tests/fixtures/immutable-migrations.sha256` where applicable, registered in
  the Core store migration list where applicable, and pass migration
  immutability/repository tests.

## 6. Lane L1 — `#1246` VMM candidate unblock, six-leg requalification, and production-default TLS qualification (P0)

**Recorded decision (2026-12-29):** pursue a timeboxed, reproducible candidate
path while checking upstream first: prefer an upstream release containing both
the `SYS_open`/`SYS_stat` fixes and `SYS_restart_syscall` in both migration
seccomp rule sets, otherwise authorize a narrow reproducible patched candidate
(leading candidate v54.2 plus `SYS_restart_syscall` in both migration rule
sets only). Either candidate path requires exact source tag/commit, patch/build
details as applicable, artifact digest, and independent review before the pin
moves. Never weaken seccomp. If no reviewed candidate passes the six-leg
campaign and production-default TLS qualification, keep pinned v53.0 with its
visible advisory exposure and produce a written advisory-discharge plan. `#1262`
row evaluation is folded into the candidate/re-pin decision with no independent
code lane.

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
  exact source tag/commit, release artifact digest/version, and independent
  review before L1b.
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
  produced, stop with pinned v53.0 unchanged and advisory exposure visible, and
  write the advisory-discharge plan required by the recorded decision; do not
  claim advisory closure or migration qualification. If a candidate fails the
  full campaign, record the failure and fall back likewise.

### L1b — full `#448` D6-(b) six-leg requalification campaign (evidence-only)

- Build the selected candidate with standard
  `cargo build --release --locked` on a clean worktree (L0's `#1339` lockfile
  repair is on the recording baseline; no temporary lockfile normalization)
  and record the exact source/artifact digests.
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
  - **2026-12-31 scope note (approved and effective 2026-12-31):** the
    [approved issue #1399 disposition](2026-12-31-1399-core-local-precopy-limitation-and-q1-scope.md)
    (approved by maintainer `senolcolak`,
    [decision comment](https://github.com/o3kio/chv/issues/1399#issuecomment-8266932078))
    records Core-managed pause-first `local_precopy` as out of current
    Core-managed qualification scope and tracks `local_precopy` `tcp:` separately
    as unqualified/blocked with no encrypted-migration claim, not a shared-storage
    prerequisite; the authoritative ADR-056 §11 / cluster spec §14 item 6 /
    contract §3.5/§11 item 6 amendments are recorded in the 2026-12-31 docs PR.
    `#1246` closure no longer requires the separate `local_precopy` evidence under
    this accepted limitation but remains open/unqualified until its other gates
    pass; open follow-up #1416 tracks the `receiver_url` CLI/BFF carrier. This
    historical/current acceptance text above is preserved as of its date and does
    not rewrite historical evidence; `unix:` unchanged is satisfied by existing
    automated/legacy regression evidence, not a Core-managed full-stack leg.
- No migration; high-risk disclosure mandatory. `--seccomp false/log/errno`
  remains forbidden. `#1246` stays open until criteria pass; no capability or
  migration-qualification claim beyond recorded evidence.

## 7. Lane L2 — `#1208` full-stack streamed image upload qualification (P0)

**Recorded decision (2026-12-29):** run the bounded isolated full-stack
upload/delete/refusal/reclaim/restart evidence described below; close `#1208`
only when that evidence passes and satisfies acceptance criteria; split any
discovered product defects into disclosed implementation fix slices rather
than patching evidence binaries. Do not close from unit/integration tests
alone or before the live evidence is merged and reviewed.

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

**Recorded decision (2026-12-29):** split enablement per capability and keep
both tokens default-off/unadvertised until each capability's own evidence
passes: `iso-media-attach` only after non-root DAC-unreadable media refusal
plus real UI/browser qualification; `boot-order-ordering` only after firmware
boot-order behavioral proof (otherwise keep the token unadvertised and treat
the edit as unsupported/no-op). Close `#1213` only after the evidence is
recorded, any unqualified sub-capability is explicitly held
unadvertised/unsupported, and deferred create-time parity/cloud-init items are
tracked in separate follow-up issues. This decision does not close `#1213` now.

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
4. **Enablement/closure review:** produce a concise evidence addendum and
   evaluate the recorded split-enablement gates above per capability. Do not
   enable tokens or close `#1213` inside the evidence branch; close only after
   the evidence is recorded, any unqualified sub-capability is explicitly held
   unadvertised/unsupported, and separate create-time parity/cloud-init
   follow-up issues are tracked.

## 9. Lane L4 — `#1256` immediate winner projection fix and accepted slice-3 design gate (P1)

### L4a — immediate BFF parallel-start winner projection defect (implemented)

**Observed gap (Wave 8b L5):** CP/Core admission truth and refused-VM
fail-closed behavior passed, but the immediate BFF projection for the parallel
start winner showed stale observed `Stopped` until the next telemetry tick
while CH was Running and the Core task succeeded. This is conservative (not a
false-Running claim), but it leaves the winner projection stale for operators
and tests.

- The recording baseline includes the merged `#1337` projection fix. Preserve
  fail-closed/unknown semantics for ambiguous/lost-reply/failed starts and do
  not weaken `#1253`/`#1321` observed-power rules; regression tests cover
  immediate winner Running, refused VM non-Running, and unknown/stale
  observation handling.
- No migration expected; high-risk disclosure (lifecycle/power projection).
  Re-run/record the bounded parallel-start live leg only if a product change
  requires requalification; no broad `#1256` closure claim.

### L4b — slice-3 design gate: host CPU affinity/pinning and `dedicated` profile (design accepted 2026-12-29; implementation gated)

ADR-055 §4–§5 records normative future rules; the bounded slice-3 design gate
merged via `#1336` and was **accepted** by maintainer decision 2026-12-29. No
slice-3 code starts without dedicated capacity that does not displace P0/P1
qualification lanes. Its fixed scope:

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
- CP desired-state/migration carrier: existing CP JSON carriers do not suffice;
  one additive CP carrier migration is approved in principle at implementation
  time (no Core migration, no concrete slot reserved). Coordinate with `#974`;
  slice 3b takes the then-next free CP slot, updates the migration table, and
  pins the immutable migration before use. Include migration destination
  preflight re-pin and typed mismatch refusal; snapshot/restore normalization
  and mismatch behavior.
- Capability gate policy (default-off/unadvertised until a later
  qualification/enablement decision) and nested-KVM/host-thread qualification
  plan (`taskset`/`lscpu`/proc evidence), plus explicit deferral of slice 4
  NUMA/zones and live hotplug.
- Note remaining slice-2 gaps in evidence: 1 GiB hugepage pool requires
  boot-time order-18 reservation (host runtime fragmentation blocked it);
  cross-node migration remains blocked on L1; guest F 128 MiB panic is a guest
  limitation. Do not claim full slice-2 qualification.

Slice 3 is implemented in separate reviewed stages only when dedicated capacity
is available; slice 4 NUMA/zones is deferred until slice 3 is qualified, and
`#1256` stays open.

## 10. Lane L5 — `#1253` residual direct-kernel qualification (P1)

**Recorded decision (2026-12-29):** run the second direct-kernel image family
and the post-hardening single-node full-stack/userspace/networking/firmware/
full-agent-restart legs now. Cross-host migration remains blocked on `#1246`
and a second node/distribution and is not attempted with a seccomp/plaintext
bypass. If no second image family can be provided, maintainers must explicitly
record that limitation and keep the unqualified scope visible rather than
silently closing `#1253`. Keep `#1253` open.

### Existing state and gap

Wave 8b `#1319` proved single-node direct-kernel snapshot/restore and
supervised resume on candidate `1aa037fc` after the failed Wave 8 `#1314` run
on `d9e2f1cf` had its E/V generation-accounting mismatch fixed by `#1317`
(which explicitly left the separate CP pre-journal RPC-refusal observation-loop
follow-up for dispatch races outside its scope). That Wave 8b build required a disclosed
temporary `Cargo.lock` normalization because `cargo build --release --locked`
failed on the stale lock (see §1/§5); the L0 repair merged via `#1339` on the
recording baseline. Remaining gaps from the issue and evidence: second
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
  (after L0 `#1339`): `chvctl -> BFF -> CP -> agent -> nwd`, direct-kernel create/start/reboot/
  stop/start, cloud-init/userspace marker, basic network connectivity, firmware
  regression, and full `chv-agent` process restart with VMM survival and
  byte-verified persisted config/boot-identity/boot-set/payload/cmdline/
  platform identity.
- Explicitly record cross-host migration as blocked/unqualified pending L1 and
  a second node/artifact-distribution lane; do not use seccomp/plaintext
  bypasses. Record un-synced crash-consistency as a remaining non-claim.
- Update `docs/evidence/adr-022-direct-kernel-1253.md` (dated addendum or
  linked evidence file) and the issue body truthfully. If no second image
  family can be provided, record that limitation explicitly. `#1253` stays
  open until all remaining acceptance gaps (including migration) are genuinely
  proven or explicitly dispositioned.

## 11. Lane L6 — `#1203` remaining O3 fault/race qualification and staged O4 enablement (P1)

**Recorded decision (2026-12-29):** stage enablement per capability after
evidence. Finish the complete remaining O3 live fault/race/partial-retry and
broader guest-storage matrix first; then consider `online-volume-resize` first
for the scoped local raw `data` growth-only online path (guest filesystem
growth remains operator-owned; non-local classes and online detach remain out
of scope). Keep `online-volume-attach` and `online-nic-attach`
default-off/unadvertised until their own live evidence passes; do not enable
all three together. Any UI/CLI live controls follow only the
capability-specific enablement decision with linked evidence and truthful
scope; do not advertise a capability from automated seams alone. Update
`#1050` row 16 only for the eventually qualified scope; `#1203` stays open
until evidence and the separate enablement decision pass.

### Existing state and gap

Wave 8c clean full-stack matrix passed. Remaining unexercised live items:
lost-reply/ambiguous outcome, storage-grown/device-pending partial
same-operation retry, true concurrent lifecycle race injection, and broader
guest/filesystem/storage combinations. `#1334` merged hermetic O3 fault and
lifecycle-race seam coverage (lost-reply ambiguity, typed generation refusal,
partial same-operation retry, concurrent lifecycle serialization) and an
automated-only evidence addendum to `docs/evidence/online-disk-resize-1203.md`.
Automated seam coverage is not live qualification, so the live gaps below
remain valid. Production-default online tokens remain disabled/unadvertised;
O4/token enablement is not claimed.

### Scope

1. **Test seam assessment (implementation only if required):**
   - Verify and use the merged `#1334` hermetic seams rather than duplicating
     them or creating a conflicting evidence appendix. Determine whether
     remaining ambiguity/partial-retry/race cases can be exercised with
     those/existing integration seams/mocks without production behavior
     changes. If not, split a separately disclosed, test-only deterministic
     fault-injection seam (e.g., trait/test hook compiled only for tests or a
     bounded internal test harness) with regression tests; never add a
     production bypass flag or weaken fail-closed behavior.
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
   - Record capability-specific enablement evidence and remaining gaps in
     `docs/evidence/online-disk-resize-1203.md` as a distinct dated
     live-qualification section after the merged `#1334` addendum (or a
     separate linked evidence file if ownership would conflict). Keep tokens
     default-off/unadvertised and `#1203` open until the separate
     capability-specific enablement decision passes. No migration.

## 12. Lane L7 — `#1204` B4.1 recorded decisions and conditional implementation

The B4.1 planning note remains accurate. Maintainers recorded the §6 rulings
on 2026-12-29 in the
[decision record](2026-12-29-wave9-maintainer-decisions.md) §2.1:

- row 1 — strict reject explicit zero-headroom reservations and explicit
  method with no headroom; canonical lowercase JSON (`acpi`, `virtio-mem`) and
  PascalCase CH payload (`Acpi`, `VirtioMem`); omitted method with nonzero
  headroom canonicalizes to `acpi`; recognize but reject `virtio-mem` at
  create with a typed unsupported error until separately qualified;
- row 2 — internal default-off support-report fence with no public capability
  token; Core/CP prove target support before journaling;
- row 3 — additive `optional uint64 expected_generation = 7` on
  `ResizeVmRequest` (field 6 is already `desired_balloon_bytes`), mandatory for
  live B4.2/B4.4 and enforced when present for stopped compatibility; no proto
  change in B4.1; supersedes the earlier illustrative
  `expected_resource_version = 6`;
- row 4 — retryable existing operation with durable per-dimension progress;
  same-desired no-op `UpdateVm` must not report converged while observed state
  differs;
- row 5 — admission/placement charges reserved maxima by default; reservation
  remains a ceiling, not host-allocation guarantee; overcommit is a separate
  explicit decision after B4.2/B4.3 evidence;
- row 6 — snapshot/restore preserve reservations with strict
  normalization/equality refusal on mismatch; cross-host migration of
  reservation-bearing or pending-resize VMs fails closed before journaling
  until B4.3/B4.4 qualification;
- row 7 — JSON/events-first with no migration slot now; if implementation
  proves a durable column necessary, stop, write a reviewed plan, reserve the
  then-next free slot, and pin the immutable migration.

Rulings 1/2/6 unblock the merge-blocking B4.1 questions; 3/4 apply before
B4.2/B4.4 live execution; 5 before enablement/admission policy; 7 only if
implementation evidence proves JSON/events insufficient. Implementation still
requires a separately reviewed bounded B4.1 implementation plan:

- implement create-time reservation validation/persistence/payload/old-agent
  fence/preservation across stop-start/snapshot-restore/migration;
- keep `live-update-vcpus`/`live-update-memory` absent and host capabilities
  false; do not expand `#1050` row 7 or start B4.2/B4.3/B4.4 without their
  separate slices/qualification.

## 13. Lane L8 — `#974` recorded decisions and conditional reclamation

Maintainers recorded the plan §1.3 decision on 2026-12-29 in the
[decision record](2026-12-29-wave9-maintainer-decisions.md) §2.2:

1. **Option A:** retain the standard terminal `DeleteVolume` tombstone row
   (`desired_status='Deleting'`, succeeded operation; excluded from live
   volumes); no hard-delete and no cascade of lease/authority history.
2. **Narrow boot-kind `DeleteVolume` authority is Core-managed only:** permit
   it only on Core-managed nodes with the durable immutable create-transaction
   boot-volume ownership marker and proven never-materialised evidence through
   the journaled `DeleteVolume` lifecycle. Preserve #792 detach-and-retain for
   materialised/successful VM boot volumes, #1015/#1036 retention, and lease
   vetoes. Legacy/absent-authority behavior remains unchanged or typed refusal
   until separately qualified; do not widen normal `DeleteVolume` to all boot
   volumes.
3. **One additive CP migration is approved at implementation time** for the
   nullable immutable create-transaction marker (no Core migration; avoiding a
   migration is recorded as unsafe with the current schema). No concrete slot
   is reserved now; the separate reviewed implementation takes the then-next
   free CP slot, coordinates with `#1256` slice 3, updates the migration
   table, and pins the immutable migration before use.

Implementation slot outcome (Wave 10 L9, 2026-12-29): `#1350` claims CP `0117`;
this slice adds only CP `0118_volume_create_operation_identity.sql` for the
nullable immutable `volume_desired_state.create_operation_id` marker and its
immutability trigger, with no Core migration. The migration is pinned in
`tests/fixtures/immutable-migrations.sha256` and recorded in the Phase D
migration table.

Implementation remains a separate reviewed slice with safe
non-materialisation proof, `DeleteVolume` lifecycle for any partially
materialised artifact, high-risk data-protection disclosure, and
regression/lab evidence. No blind row/artifact delete or heuristic sweep is
authorized.

## 14. Lane L9 — `#1112` E14 accepted plan and gated work item 1 (P2)

The bounded E14 implementation plan merged via `#1335` (derived from the
merged E14 design/spec/contract) was accepted by maintainer decision
2026-12-29 in the
[decision record](2026-12-29-wave9-maintainer-decisions.md) §4.1. It covers
work item 1:
`[control_plane_replication]` config/gate default off, `cluster_identity`,
`cluster_epoch`/`cp_instance_id`, agent trust enforcement, and
`chv-controlplane adopt --new-instance` prerequisite.

Implementation is held behind the E14 dependency gates: the E09
shared-storage live-migration gate (M4) and the E11 key-separation/
contract-boundary gate must clear before E14 starts. Work item 1 is not
scheduled now; the only permitted earlier exception is an explicit
maintainer waiver for work item 1's bounded prerequisite, with the gate still
default-off, no migration slot reserved, and no replication transport,
snapshot bundle, S3 upload, promotion, WebUI sync, or HA/DR claim. No Core or
CP migration is approved or reserved by the plan; later relational carrier work,
if proven necessary, requires a reviewed plan and separate slot reservation.
`#1112` stays open and no HA/DR/replication capability claim is made.

## 15. Deferred / not Wave 9 lanes (recorded dispositions)

The 2026-12-29
[decision record](2026-12-29-wave9-maintainer-decisions.md) records
sequencing/scope dispositions for these issues; none is qualified or closed
except the `#1260` umbrella-close disposition once the disposition record
lands, and no implementation starts from this plan:

- `#186` (VMware): defer adoption after the v0.4.0/next-gen baseline; defer
  naming (naming remains unresolved until a separate decision); require real
  vSphere fixture access; offline inventory/export-manifest first if adopted,
  not live vCenter inventory.
- `#480`: prioritize a repeatable 3/5-node nested-virt lab as enabling
  infrastructure; keep open until the full scenario matrix has linked evidence.
- `#865` (E03 VLAN): keep explicitly deferred pending the 3/5-node uplink lab;
  no partial VLAN code.
- `#866` (E04): keep open; schedule running-VM nested-KVM, cross-node, and
  concurrency evidence after the lab and `#1246`; no new implementation push.
- `#869` (E07 NFS): prioritize qualification as a prerequisite for `#870`/`#871`
  once the lab is available; no new code unless evidence exposes defects.
- `#870` (E08): keep open; run 3/5-node/fault lanes after E07/lab readiness; no
  new implementation push.
- `#871` (E09): wait for `#869`/`#870`, `#1246`, and P7-5/P7-6 lab evidence,
  then run the qualification matrix and separate token-enablement review.
- `#872` (E10): wait for qualified E09; do not start implementation now.
- `#873` (E11): keep the route fence; bounded implementation plan only after
  E04/E07/E09 prerequisites; do not un-fence.
- `#875` (E13): declare an explicit tiered qualification scope and exclusions
  (including deferred E03/E11/E14 and E10 while E09 is unqualified), record
  the tier actually reached in the evidence pack/support matrix, and align the
  dependency narrative; no qualification claim.
- `#1255` (VFIO): defer unless named operator need and IOMMU/device lab exist;
  strongest of the three design-first candidates if later prioritized, with
  ownership/allowlist, IOMMU-group, migration/snapshot refusal, and pinning
  coverage.
- `#1257` (virtio-fs): defer; no named operator need; external `virtiofsd`
  lifecycle/sandboxing/packaging remains unplanned.
- `#1260` (advanced device backends): per-row dispositions recorded —
  vhost-user-blk/net, vDPA, vfio-user, virtio-pmem, vsock hot-add deferred
  pending named need/lab; generic vhost-user won't-do; close the umbrella once
  the disposition record lands; open a design-first issue only if a row is
  adopted.
- `#1261` (SEV-SNP): defer until AMD SNP hardware/firmware lab and attestation
  product decision exist; no ADR work now.
- `#1262` (post-v53 tracking): fold per-row evaluation into the `#1246`
  candidate/re-pin decision and record adopt/defer/won't-do per row in the
  Cloud Hypervisor reference; no independent code lane.
- Post-stable `#1024` (YAML parser: strict `serde-saphyr` 3.x numeric rejection
  with explicit YAML-contract docs/tests after stable, as its own PR) and
  `#1028` (keep Option B through v0.4.0 stable; Option A only post-stable with
  a named hardware validator, permission migration, rollback path, and smoke
  tests).
- Tracking epics `#1193`, `#1244`, `#1050` stay open; no issue closure or
  retirement claim follows from Wave 9 planning. `#1050` remains OPEN/NO-GO;
  rows `1, 3, 4, 5, 6, 8, 9, 10, 15, 16` remain open with row dispositions
  recorded in the decision record §4.2; keep legacy compatibility until the
  named backend/lab/evidence gates close, rows 5/6 wait on `#1246` + isolated
  two-node lab, row 16 on `#1203` O3/O4, ship deprecation guidance, and set no
  removal date now (2027-06-30 remains a gate and may slip only by amendment).
- `#1051` is opportunistic bounded extraction only on modules not owned by
  active lanes; continue inline-test extraction and split `cellhv-core-store`/
  agent wiring first; no behavior or qualification claim.

## 16. Validation and completion gates

- **Implementation lanes (L1a/L4a/L6 seam/L7 conditional/L8 conditional/L9
  conditional; L0 merged via `#1339`):** targeted `cargo check`/tests and
  `cargo clippy -p <packages> --all-targets -- -D warnings` first, then
  required repository gates before declaration: `cargo nextest run
  --workspace --no-fail-fast`, `cargo test --workspace --doc`, workspace
  clippy/build, `cargo fmt --all`, and relevant docs checks. The merged L0
  `#1339` verified `cargo build --release --locked` and committed only the
  minimal lockfile repair. UI changes require `cd ui && npm run build`; proto
  changes require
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
  --locked` on the recording baseline (`#1339` L0 repair); temporary lockfile
  normalization is not a Wave 9 qualification build. No host-side workarounds,
  agent restarts, or diagnostic
  build flags may be presented as qualification. Run
  `scripts/check-docs-links.py`/`make docs-check`; independent read-only review
  to `NO FINDINGS`; signed commits with `Refs #<issue>` and no closing keyword.
  If a live run exposes a product defect, stop and split a disclosed fix.
- **Docs/design/decision lanes (L4b, L7/L8 recorded decisions, L9 accepted
  plan):** documentation/link checks and independent review; no code or
  migration follows from a decision/design document alone. The decision record
  governs dispositions; implementation still requires separate reviewed
  slices/plans and evidence. Follow-up `#1334`/`#1335` merged after the
  baseline and are coordinated rather than duplicated.
- **Global completion truth:** do not close `#1246`, `#1253`, `#1203`,
  `#1256`, `#1204`, `#1208`, `#1213`, or `#974` until their acceptance
  criteria and governing evidence/rulings are met. Do not enable tokens, change
  `docs/release/status.yaml`, tag releases, or claim a qualification/release
  status from this planning document or partial lane output.

## 17. Explicit non-claims

- This document is planning and analysis only. It changes no product code,
  proto/generated Rust, migration, capability advertisement/enablement, issue
  state, release branch/tag, or support/qualification status. It does not edit
  `Cargo.lock`; the stale lockfile gap was repaired separately by `#1339`
  (L0) after the analysis baseline, not by this document. The baseline
  analysis preceded follow-up merges `#1334`–`#1339`; `#1334`'s hermetic seam
  coverage is not live qualification.
- It records Wave 8 outcomes accurately but makes no new qualification claim:
  `#1208` has no live evidence yet; `#1213` still lacks firmware boot-order
  behavioral proof, non-root DAC proof, UI/browser qualification, and token
  enablement; `#1203` still lacks the remaining live fault/race/broader
  guest-storage matrix and staged O4 enablement; `#1256` still lacks full
  slice-2 qualification, 1 GiB allocation, slices 3–4, and cross-node
  migration (the immediate winner projection defect was fixed by `#1337`).
- It makes no `#1246` pin move, v54.2/v55.0 qualification, advisory closure, or
  production-default encrypted-migration claim. Pinned v53.0 remains in place
  with its reviewed advisory exposure visible until L1 completes.
- It makes no direct-kernel cross-host migration, second image-family, or
  crash-consistency qualification claim for `#1253`.
- It makes no B4.1/live CPU-memory implementation, old-agent fence, migration,
  or enablement claim for `#1204`; the B4.1 §6 rulings are recorded separately
  in the
  [Wave 9 maintainer decision record](2026-12-29-wave9-maintainer-decisions.md),
  with implementation still gated.
- It makes no `#974` reclamation implementation claim; the Option A/narrow
  Core-managed disposition is recorded separately in the
  [Wave 9 maintainer decision record](2026-12-29-wave9-maintainer-decisions.md).
- It makes no `#1050` legacy-authority retirement claim, no E14 replication/HA
  claim, and no claim that any legacy-only path has been removed. The recorded
  `#1260` umbrella close and per-row defer/won't-do dispositions make no
  device backend supported; `#186`, `#1255`, `#1257`, `#1261`, and `#1262`
  remain deferred/tracking with no implementation authorized.
- Release truth remains stable `v0.3.0`, candidate `v0.4.0-rc.23`, Stage C
  window open (earliest close 2027-01-08), `qualified: false`.
