# Wave 11 open-issue analysis and next-phase execution plan (2026-12-29)

**Status:** bounded analysis, triage, and execution plan. Planning and
documentation only; this document changes no production code, proto/generated
Rust, migration, capability advertisement/enablement, qualification claim,
issue closure, or release status. Any implementation described below starts
only in a separately reviewed branch/PR with the required evidence and
high-risk disclosure.

**Baseline:** `origin/main@04b2275e` (merge of PR `#1365`, v53.0
advisory-discharge plan), which includes Wave 10 PRs `#1349` and `#1354`–`#1365`.
Committed migration heads on this baseline are Core
`0020_iso_media_boot_order_operations.sql`
(`crates/cellhv-core-store/migrations`), CP `0116_vm_iso_media_boot_order.sql`
(`cmd/chv-controlplane/migrations`), monitoring `0002_checks.sql`
(`cmd/chv-controlplane/monitoring-migrations`), and nwd-core
`0003_add_peer_vteps_column.sql` (`crates/chv-nwd-core/migrations`). Next free
committed slots are Core `0021` and CP `0117`.

**In-flight worktree note (not a Wave 10 outcome):** `/root/c1350`
(branch `feat/1350-node-enrollment`) contains a large uncommitted worktree for
`#1350` (78 changed/untracked entries spanning CP migration `0117`, proto,
store/service/API, `chvctl node join-token`, `cmd/chv-node-join`, installer,
config, WebUI Add-host components, docs, packaging, and tests), with an
untracked plan at
`docs/plans/2026-12-29-webui-node-enrollment-plan.md`. It is not committed,
reviewed, merged, or qualified. If it lands, CP `0117` is taken and the next
free CP slot becomes `0118`. Wave 11 migration sequencing accounts for this.

**Predecessors and authoritative inputs:**
the local Wave 10 analysis draft
(`docs/plans/2026-12-29-wave10-open-issue-analysis-and-next-phase-plan.md`,
untracked/not merged; this document supersedes it as the current analysis),
[Wave 9 maintainer decisions](2026-12-29-wave9-maintainer-decisions.md),
[Wave 10 1246 advisory-discharge plan](2026-12-29-1246-v53-advisory-discharge-plan.md),
[#1348 console/boot-log transport safety analysis](2026-12-29-1348-console-transport-safety-analysis.md),
[Wave 10 B4.1 implementation plan](2026-12-29-wave10-1204-b4-1-implementation-plan.md),
[Wave 10 #1256 slice-3b implementation plan](2026-12-29-wave10-1256-slice3b-cpu-allocation-implementation-plan.md),
[Wave 10 #974 implementation plan](2026-12-29-wave10-974-never-materialised-reclaim-implementation-plan.md),
the `#1246` evidence under
[`v54.2-restart-syscall-patched-requal-r2`](../evidence/vmm-requalification/v54.2-restart-syscall-patched-requal-r2/README.md),
and the `#1350` plan in the in-flight worktree.

Release truth is unchanged: stable `v0.3.0`, candidate `v0.4.0-rc.23`,
Stage C window opened 2026-12-18 (earliest close 2027-01-08), `qualified:
false`. See [`docs/release/status.yaml`](../release/status.yaml).

## 1. Wave 10 outcomes that shape Wave 11

Wave 10 merged PRs `#1349` and `#1354`–`#1365`. It closed the administrative
umbrella `#1260`, left the remaining open issues open, and made the following
bounded progress:

| Wave 10 lane | Issue(s) | Merged outcome |
|---|---|---|
| L1 | `#1246`, `#1262` | PR `#1354` recorded the first patched-v54.2 six-leg campaign **STOP**: M4.4 failed on a genuine `chv-nwd` multiqueue TAP detach defect, and M4.2 Leg B had a packaged-config startup blocker. PR `#1355` fixed multiqueue TAP detach/rollback (unit, fake-ip, isolated-netns tests). PR `#1363` recorded a fresh six-leg campaign r2 on baseline `59c4cd75`: anchor/serial/Lifecycle/Migration/Network/Storage legs passed with disclosed residuals, but **NOT QUALIFIED** because M4.2 Leg B failed 49 PASS / 1 FAIL on a real packaged-config defect: `docs/examples/controlplane.toml` omitted `[tls].client_ca_path` and production-default CP failed closed at startup. PR `#1362` fixed that config and added packaging assertions. PR `#1365` added the written v53.0 advisory-discharge fallback plan (pinned v53.0 stays, both high-severity advisories remain visible, bounded mitigations and exit criteria recorded). No pin move, TLS qualification, advisory closure, or `#1262` row adoption occurred. |
| L2 | `#1345` | PR `#1356` fixed the CSP bootstrap defect: CP snapshots inline `<script>` hashes from `index.html` at startup and emits hash-bearing `script-src` on HTML shell/fallback/304 responses without `'unsafe-inline'`; removed the screenshot proxy CSP strip; added response-body parser tests. PR `#1361` made nginx examples proxy-only, removed hard-coded CSP overrides, documented binary `[http_tls]` as the supported nginx-free path for basic WebUI/API (nginx scoped to `/ws/` console proxy), and added Playwright browser login/CSP smoke wired into package smoke/CI. Remaining open criterion: a supported nginx-free **serial-console** path or explicit maintainer acceptance of the documented direct-mode limitation. `#1345` stays open. |
| L3 | `#1348` | PR `#1360` merged the docs-only console/boot-log transport safety analysis honoring the maintainer "no new node ports" constraint: keep `console_bind = "127.0.0.1:8444"`, do not expose `:8444`, and bridge remote console/boot-log over the existing control-plane→agent mTLS gRPC listener (`:9443`/UDS) through a BFF relay, with an ADR-029 amendment and ticket-hardening prerequisite. PR `#1349` improved remote boot-log retrieval: BFF fetches the owning agent's console-log endpoint with short-lived single-use read-only `chv:console-log` tickets, unique per-mint `jti`, domain/audience separation, 5-second leeway, endpoint-resolution fallback normalization, strict `vm_id` response validation, and typed fail-closed errors; docs keep loopback default and state direct-console/TLS limitations. The controller-side relay and ADR amendment are **not** implemented; `#1348` stays open. |
| L4 | `#1350` | No merged PR. The in-flight `/root/c1350` worktree contains uncommitted partial-to-substantial implementation (invitation/join-bundle and shared join-token/CSR pieces, UI Add-host components, docs, migration `0117`); it is not merged/reviewed/qualified and must be treated as unfinished Wave 11 work. |
| L5–L7, L9, L12 | `#1208`, `#1213`, `#1203`, `#1253`, `#480`/`#869`/`#870`/`#871` | No Wave 10 merges; these evidence/closure/enablement loops remain open. |
| L8 | `#1204` | PR `#1357` merged the bounded B4.1 implementation plan; PR `#1364` implemented B4.1 create-time CPU/memory reservations (canonical model/validation/bounds/immutability, Core admission/store/API, internal default-off agent support fence, fail-closed migration/pending-resize refusal, CH payload/rewrite/respawn, snapshot/restore, reserved-maxima placement charging, additive internal `NodeInventory.compute_reservation_support = 22`, focused tests). Explicit non-claims: no Core/CP migration or durable CP reservation carrier, no B4.2 live `/vm.resize` execution, no new operation kind, no capability token/HostCapabilities flag, no UI/CLI/CP reservation editing, no `ResizeVmRequest` change, no `virtio-mem`, no live KVM qualification. Reservation-bearing CP/BFF specs remain failed closed. `#1204` remains open for separately gated B4.2+ work. |
| L10 | `#974` | PR `#1359` merged the bounded implementation plan for Option A tombstone + narrow Core-managed boot-kind `DeleteVolume` reclamation with one additive CP migration approved in principle at implementation time (no slot reserved). No implementation started; `#974` stays open. |
| L11 | `#1256` | PR `#1358` merged the bounded slice-3b CPU allocation host-inventory/CP-carrier implementation plan (slice-3 design was accepted earlier). No slice-3 implementation started; slice-2 gaps remain explicit; `cpu-allocation` remains default-off/unadvertised. **Important conflict to resolve in Wave 11:** the plan's additive `NodeInventory.cpu_topology_inventory = 22` is now occupied by `#1364`'s `compute_reservation_support = 22`; slice 3b must renumber to the then-next free additive field after re-reading the proto. |
| Admin | `#1260` | Closed after the recorded per-row dispositions; no backend became supported. `#1051`, `#1050` row 15, `#875` scope docs were not changed. |

Wave 10 therefore advanced the VMM/security blocker to "fresh campaign on the
fixed baseline still required", fixed the CSP/nginx/packaged-config defects it
surfaced, and implemented B4.1 with no live compute/enablement claim. It did
**not** finish node enrollment, the controller console relay, the `#1246`
qualification/pin decision, or the remaining evidence/closure loops.

## 2. Open-issue inventory (32 issues at baseline)

Open issues were re-checked against GitHub on 2026-12-29. All 32 are accounted
for:

| Issue | Disposition | Current state and Wave 11 action |
|---|---|---|
| `#186` | Backlog — deferred | VMware assessment/offline import; remains deferred until real vSphere fixtures and offline inventory/export manifests exist. Not a Wave 11 lane. |
| `#480` | Lab enablement — prioritized | Full-stack multi-node nested-virt scenario; prior evidence is partial lab smoke only. Wave 11 L11: establish repeatable 3/5-node nested-virt topology/harness and declared scenario matrix; keep open until linked evidence. |
| `#865` | Epic deferred | E03 VLAN-aware networking; wait for 3/5-node uplink lab; no partial VLAN code. Not a Wave 11 lane. |
| `#866` | Epic qualification-gated | E04 snapshot/clone; running-VM nested-KVM, cross-node, and concurrency evidence need lab + `#1246`; no implementation push. Not a Wave 11 lane. |
| `#869` | Epic qualification-gated | E07 NFS class; prioritize qualification after L11 lab exists (nonzero fsid, different mount paths, lease race, cross-host, write_unfenced); no new code unless evidence exposes defects. Wave 11 L11 conditional after `#480`. |
| `#870` | Epic qualification-gated | E08 offline volume migration; run after E07/lab; no new implementation push. Wave 11 conditional after E07 and `#1246`. |
| `#871` | Epic qualification-gated | E09 live migration; wait for E07/E08, `#1246` fixed-baseline qualification/pin/TLS, P7-5/P7-6 lab evidence, then qualification matrix + separate token-enablement review. Wave 11 conditional after prerequisites; L1 is the prerequisite gate. |
| `#872` | Epic design/spec | E10 rolling upgrade/evacuation; wait for qualified E09; no implementation now. Not a Wave 11 lane. |
| `#873` | Epic design-first | E11 backup/restore v1; keep route fence; bounded implementation plan only after E04/E07/E09. Not a Wave 11 lane. |
| `#875` | Epic field qualification | E13 hardening/scale/chaos/field qualification; optional docs/scope PR declaring tiered qualification scope/exclusions and aligning dependency narrative; no field qualification claim. |
| `#974` | Decision recorded; implementation plan merged | Wave 10 plan merged (`#1359`); no code yet. Wave 11 L9: implement narrow Option A tombstone + Core-managed boot-kind `DeleteVolume` with immutable create-transaction marker and one additive CP migration (take then-next free CP slot after `#1350`, coordinate with `#1256`); preserve #792 detach/retain, #1015/#1036 retention, lease vetoes, legacy typed refusal; high-risk data-protection disclosure + regression/lab evidence. |
| `#1024` | Deferred post-stable | YAML parser `serde-saphyr` 3.x; own PR after stable with strict numeric rejection and YAML-contract docs/tests. Not a Wave 11 lane. |
| `#1028` | Deferred post-stable | Dedicated `chv-stord` user; keep Option B through v0.4.0 stable; Option A only post-stable with validator/permission migration/rollback/smoke tests. Not a Wave 11 lane. |
| `#1050` | Tracking epic/no-go | Remains OPEN/NO-GO; legacy compatibility stays until row gates close. Wave 11: no legacy deletion; optional row-15 deprecation guidance/rollback wording (no removal date); row 16 only after `#1203` scoped O4 enablement; rows 5/6 wait on `#1246` + lab. |
| `#1051` | Refactor backlog | Opportunistic bounded extraction on non-conflicting modules only, avoiding active lane files (`scripts/install.sh`, node-enrollment modules, console router/agent console, BFF handlers, runtime files). No behavior/qualification claim. |
| `#1112` | Epic plan accepted; implementation gated | E14 plan merged (`#1335`) and accepted; held behind E09 M4 + E11 key-separation gates; only explicit item-1-only waiver could allow progress with gate default-off and no slot/transport/S3/promotion/HA/DR claim. Not a Wave 11 implementation lane. |
| `#1193` | Tracking epic | Day-2 tracker stays open until children are closed/dispositioned. Not a separate lane. |
| `#1203` | P1 staged O4 enablement + hardening | Wave 9 evidence left `online-volume-resize` (local raw `data`, growth-only, attached running VM) as scoped candidate; attach/NIC remain default-off/unqualified. Wave 11 L6: separate maintenance decision for scoped resize enablement (durable attachment-identity/token work, capability policy, UI/CLI controls) if approved; address CP partial `RetryPending` message observation; run remaining restart/crash/online-attach failure scenarios; update `#1050` row 16 only for qualified scope. `#1203` stays open until evidence + enablement decision pass. |
| `#1204` | P1 B4.1 merged; B4.2+ pending | Wave 10 B4.1 implementation merged (`#1364`) with no schema/migration/CP carrier, no live execution, no token. Wave 11 L8: verify B4.1 integration/qualification gaps (no CP carrier means reservation-bearing CP/BFF specs stay refused), write separately reviewed bounded B4.2 implementation plan (live `/vm.resize` execution, durable operation progress, `expected_generation = 7` CAS, old-agent support gate, pending-resize migration refusal) and implement only if separately approved; no B4.3 qualification/B4.4 enablement, no token/UI/CLI expansion without gates. Keep explicit non-claims. |
| `#1208` | P1 closure gaps after strong live requal | Wave 9 requalification 176/176 PASS after `#1341`; remaining gaps: exclusive `/dev/kvm` live boot + matching-node template/VM create, live `chv-stord` restart, non-local delete end-to-end, real crash/race fault injection rather than seeded rows, UI/browser upload. Wave 11 L4: bounded closure/requalification evidence; update design/issue; close only on maintainer acceptance of remaining gaps or completed matrix. No production change unless a defect is found. |
| `#1213` | P1 split enablement/closure | Wave 9 non-root DAC PASS and UI smoke PASS via loopback screenshot proxy; firmware ordering unproven because ISO fixture failed GPT/MBR validation and all booted Ubuntu `Boot0007`; tokens default-off. Wave 11 L5: valid independently bootable ISO fixture + firmware boot-manager enumeration/ordering proof (guest boot from ISO vs OS disk); if firmware honors ordering, separate `boot-order-ordering` enablement decision, else keep unsupported/no-op; after CSP fix run direct-CP/installed-edge UI qualification; evaluate `iso-media-attach` enablement separately; open create-time parity/cloud-init follow-up issues; then closure review. |
| `#1244` | Tracking epic | Stays open while CH capability children remain. Not a separate lane. |
| `#1246` | P0 VMM/security blocker | Wave 10 completed a fresh six-leg campaign r2 (`#1363`) that is NOT QUALIFIED on the pre-fix baseline due the M4.2 Leg B packaged-config defect; product fix `#1362` merged; advisory-discharge plan `#1365` merged; pinned v53.0 stays with visible advisories; `#1262` rows remain defer. Wave 11 L1: rerun full `#448` D6-(b) six-leg campaign on the fixed clean baseline (including `#1362` and `#1355`), advisory/CVE re-check, then conditional atomic pin move + production-default TLS qualification per ADR-056; record `#1262` adopt/defer/won't-do rows at the deliberate re-pin decision; if any gate fails keep v53.0 + advisory-discharge plan. Never weaken seccomp or restore plaintext fallback. |
| `#1253` | P1 residual qualification | Wave 9 L5 addendum proved full-stack direct-kernel lifecycle, guest network policy connectivity, firmware regression, and full agent restart; Debian direct-kernel is a typed refusal, not a second family; cross-host blocked on `#1246` + second node/artifact distribution. Wave 11 L7: attempt a second genuine direct-kernel image family or obtain explicit maintainer limitation record; record firmware full-agent-restart/crash-consistency limits; cross-host artifact/migration only after `#1246` + lab; keep open until gaps proven or dispositioned. Evidence-only unless a product defect is found. |
| `#1255` | Design-first backlog — deferred | VFIO PCI passthrough; defer unless named operator need + IOMMU/device lab; no ADR/implementation now. Not a Wave 11 lane. |
| `#1256` | P2 slice-2 gaps + slice-3b plan merged | Slice 3 design accepted; slice 3b plan merged (`#1358`); no slice-3 implementation; slice 4 deferred; 1 GiB/cross-node/slice-2 gaps explicit. Wave 11 L10 conditional (dedicated capacity not displacing P0/P1): implement slice 3b only per plan, renumber additive proto field from stale `22` because `#1364` used `22` for `compute_reservation_support`, take then-next free CP migration after `#1350`/coordinate with `#974`, keep `cpu-allocation` default-off/unadvertised. No stages 3c–3f in the same lane. |
| `#1257` | Design-first backlog — deferred | virtio-fs shares; defer; no named need; external virtiofsd lifecycle/sandboxing/packaging unplanned. Not a Wave 11 lane. |
| `#1261` | Design-first backlog — deferred | AMD SEV-SNP/IGVM; defer until AMD SNP hardware/firmware lab + attestation product decision; no ADR work now. Not a Wave 11 lane. |
| `#1262` | Tracking backlog | Fold per-row post-v53 evaluation into the `#1246` deliberate re-pin decision and record adopt/defer/won't-do in `docs/specs/ops/cloud-hypervisor-reference.md`; no independent code lane. Wave 11 subtask of L1; stays open for tracking role. |
| `#1345` | P1 release/UI/edge bug | CSP bootstrap fixed (`#1356`), nginx scope/docs/browser smoke fixed (`#1361`). Remaining acceptance criterion: supported nginx-free serial-console path via the `#1348` relay (or explicit maintainer acceptance of documented direct-mode limitation). Wave 11 L3: implement relay and close once accepted; do not claim nginx-free console before it lands. |
| `#1348` | P1 release/day2 bug | Safety analysis `#1360` recommends loopback `console_bind` and no new node port; controller-side BFF relay over existing agent mTLS/UDS is not implemented; `#1349` only improved remote boot-log direct fetch/ticket hardening (jti, single-use read-only token) and docs limitations. Wave 11 L3: implement ADR-029 amendment + ticket hardening + agent AttachConsole/ReadBootLog RPC + BFF bridge + installer/nginx/docs + audit/metrics/qualification; keep `:8444` loopback, no new port, legacy direct mode opt-in/deprecated. |
| `#1350` | P1 design + in-flight implementation | In-flight `/root/c1350` worktree contains uncommitted partial/substantial implementation and untracked plan, CP migration `0117`; no PR/merge/review/qualification. Wave 11 L2: rebase/verify in-flight work onto current baseline, finish ADR/contracts/certificate classes/legacy policy, CLI join-token/one-liner token-only CSR, installer/helper/packaging, WebUI Add-host/pending invitations, tests/security/zero-interruption evidence, nested-KVM 2-node lab; Phase 4 per-node console trust/WebUI CSR migration/legacy retirement remains explicit follow-up (coordinate with L3). |

## 3. Wave 11 thrusts, priorities, sequencing, and lane map

Wave 11 has four thrusts:

1. **Finish the VMM/migration blocker** (`#1246`): fresh six-leg campaign on
   the fixed baseline → advisory/CVE re-check → conditional pin move and
   production-default TLS qualification; record `#1262` rows. This unblocks
   cross-host migration (`#1253`, `#1256`, `#871`, `#1050` rows 5/6).
2. **Complete node enrollment and console transport** (`#1350`, `#1348`,
   `#1345`): land the in-flight online Add-host/CLI join work with
   zero-interruption/no-new-port/no-shared-secret invariants, and implement the
   controller-side mTLS console/boot-log relay so nginx-free serial console
   works without exposing `:8444`.
3. **Close the remaining Wave 9 evidence loops** (`#1208`, `#1213`, `#1203`,
   `#1253`) with bounded evidence/requalification and explicit enablement
   decisions, without weakening fail-closed or capability rules.
4. **Execute the already-planned bounded implementations where capacity and
   migration slots permit** (`#974`, `#1256` slice 3b, `#1204` B4.2 plan,
   `#480` lab + `#869` E07 qualification), keeping E14 and design-first/
   post-stable items deferred.

| Lane | Priority | Issue(s) | Suggested branch / worktree | Primary scope | Migration |
|---|---|---|---|---|---|
| L1 | P0 | `#1246`, `#1262` | `evidence/1246-fixed-baseline-six-leg` then conditional `fix/1246-pin-tls` | Fresh full `#448` D6-(b) six-leg campaign on clean fixed baseline including `#1362` packaged-config and `#1355` nwd fixes; advisory/CVE re-check; conditional atomic pin move + production-default TLS qualification per ADR-056 (shared-storage memory + pause-first local precopy `tcp:`; no plaintext; mismatch refusal; rotation/prune; cleanup/orphan sweep; `unix:` unchanged; CP preflight/journal/rotation/CSR ordering); record `#1262` per-row dispositions; if any gate fails keep v53.0 + advisory-discharge plan | None |
| L2 | P1 | `#1350` | Rebase `/root/c1350` `feat/1350-node-enrollment` onto current baseline; split reviewable PRs if needed | Complete invitation/join-bundle store/service/API/CLI/helper/installer/WebUI/one-liner token-only CSR work; ADR/certificate classes/legacy policy; no `jwt.secret`/no `/etc/chv/jwt_secret` auto-materialization; fresh-host-only/no-new-port/zero-interruption tests; packaging/tarball/deb/rpm smoke; nested-KVM 2-node lab; Phase 4 per-node console trust/WebUI CSR migration/legacy retirement as explicit follow-up | CP `0117` already in worktree; verify/pin immutable migration and rebase; no Core |
| L3 | P1 | `#1348`, `#1345` | `docs/1348-adr-029-amendment` then `fix/1348-console-ticket-hardening`, `feat/1348-agent-console-rpc`, `feat/1348-bff-console-relay` (coordinated slices) | ADR-029 §2/§6.1 amendment; remove fleet-wide shared console signing gap (node binding, per-node/asymmetric or CP-only signing key, expiry-aware fail-closed replay set replacing blind LRU); additive `AttachConsole`/`ReadBootLog` RPCs on existing mTLS/UDS; shared agent console core; BFF WebSocket bridge + boot-log via `NodeClientPool`, default-off gate, old-node typed refusal; installer/nginx/docs remove automatic `:8444` map reliance; audit/metrics/qualification; keep `console_bind` loopback and no new port | None (additive proto; generated Rust only by build) |
| L4 | P1 | `#1208` | `evidence/1208-closure-gaps` | Bounded closure-gap requalification: exclusive `/dev/kvm` live boot and matching-node template/VM create, live `chv-stord` restart, non-local delete end-to-end, real crash/race fault injection where lab permits, UI/browser upload; update design plan/issue; maintainer closure decision | None |
| L5 | P1 | `#1213` | `evidence/1213-valid-iso-firmware-order` then separate enablement review | Valid independently bootable ISO fixture proving guest boot from ISO vs OS disk and firmware order discrimination (or explicit unsupported/no-op conclusion); firmware boot-manager enumeration; after L2/L3 run direct-CP/installed-edge UI qualification; evaluate `iso-media-attach` vs `boot-order-ordering` separately; open create-time parity/cloud-init follow-up issues; no token enablement inside evidence branch | None |
| L6 | P1 | `#1203`, `#1050` row 16 | `docs/1203-o4-enablement-review` then conditional `feat/1203-online-volume-resize-enablement` | Separate maintenance decision for scoped local raw `data` growth-only `online-volume-resize` (durable attachment-identity/token work, capability policy, UI/CLI controls per qualified scope); fix/document CP partial `RetryPending` message observation; run remaining restart/crash/online-attach failure scenarios; keep attach/NIC default-off; update `#1050` row 16 only for qualified scope | None |
| L7 | P1/P2 | `#1253` | `evidence/1253-second-family-or-disposition` (cross-host leg after L1/L11) | Second genuine direct-kernel image family or explicit maintainer limitation record; record firmware full-agent-restart/crash-consistency limits; cross-host artifact/migration only after `#1246` + lab; keep issue open until gaps proven/dispositioned | None |
| L8 | P1/P2 | `#1204` | `docs/1204-b4-2-implementation-plan` then conditional implementation | Verify B4.1 integration/lab gaps (no CP carrier means reservation-bearing CP/BFF specs stay refused); write separately reviewed bounded B4.2 implementation plan (live `/vm.resize` execution, durable operation progress/events, `ResizeVmRequest.expected_generation = 7` CAS, old-agent gate, pending-resize migration refusal, B4.2 diagnostics/rollback); implement only if separately approved; no B4.3 qualification/B4.4 enablement, tokens, or B4.3/4 live hotplug | None expected; stop/reserve then-next free slot only if implementation proves a durable column necessary |
| L9 | P2 conditional | `#974` | `feat/974-never-materialised-reclaim` (per merged plan) | Implement narrow Option A tombstone + Core-managed-only boot-kind `DeleteVolume` with durable immutable create-transaction marker and proven non-materialization evidence; preserve #792/#1015/#1036/lease rules; legacy unchanged/typed refusal; high-risk data-protection disclosure + regression/lab evidence | One additive CP migration approved in principle; take then-next free CP slot after `#1350` (likely `0118`) coordinated with `#1256`; update/pin immutable migration; no Core |
| L10 | P2 conditional | `#1256` | `feat/1256-slice3-cpu-allocation` (per merged 3b plan) | Slice 3b only with dedicated capacity not displacing P0/P1: strict host CPU topology/SMT/offline/isolated probe, additive internal proto field at then-next free number (not stale `22`, now `compute_reservation_support`), one additive CP carrier migration creating `vm_cpu_placement`/`node_cpu_inventory`/`node_cpu_topology`, CP inventory repository freshness/withdrawal, migration pinning/upgrade tests, token defined but unadvertised; no create/update acceptance or stage 3c–3f; slice 4 deferred; keep 1 GiB/cross-node/slice-2 gaps explicit | One additive CP migration approved in principle; take then-next free CP slot after `#1350` and coordinate/order with `#974`; no Core |
| L11 | P2 lab-enabling | `#480`, then `#869`/`#870`/`#871` conditional | `lab/480-repeatable-nested-virt-lab` then `evidence/869-e07-nfs-qual` | Build repeatable 3/5-node nested-virt topology/harness and declared scenario matrix; run E07 NFS qualification (nonzero `fsid`, different mount paths, lease race, cross-host, `write_unfenced`) once lab exists; E08/E09 lanes only after prerequisites + `#1246` + P7 evidence; coordinate with E13 `#875` scope/exclusions | None |
| Optional | P2 | `#1051`, `#1050` row 15, `#875` scope, `#1262` | Small independent docs/refactor PRs | Opportunistic non-conflicting refactor; ship legacy deprecation/migration guidance and rollback-matrix wording without removal date; declare E13 tiered qualification exclusions; no qualification claim | None |

**2026-12-31 scope note (approved and effective 2026-12-31):** the
[approved issue #1399 Core `local_precopy` limitation and Q1/W1.3 scope
disposition](2026-12-31-1399-core-local-precopy-limitation-and-q1-scope.md)
(approved by maintainer `senolcolak`,
[decision comment](https://github.com/o3kio/chv/issues/1399#issuecomment-8266932078))
narrows L1/shared-storage qualification to Core-managed shared-storage memory,
with `local_precopy` `tcp:` tracked separately as unqualified/blocked with no
encrypted-migration claim and not a shared-storage prerequisite; the
authoritative ADR-056 §11 / cluster spec §14 item 6 / contract §3.5/§11 item 6
amendments are recorded in the 2026-12-31 docs PR. `#1246` closure no longer
requires the separate `local_precopy` evidence under this accepted limitation
but remains open/unqualified until its other gates pass; open follow-up #1416
tracks the `receiver_url` CLI/BFF carrier. The L1 row above is preserved as
historical/current-acceptance text as of its date; this note does not rewrite
historical evidence.

**Suggested order and dependencies:**

1. **L1 starts first** with a fresh six-leg campaign on the fixed baseline
   while L2/L3 implementation proceeds in parallel. Do not run L1b six-leg or
   any other live lab lane concurrently without exclusive `/dev/kvm`/
   deployment-root coordination across all live legs (L1, L4, L5, L6 live, L7,
   L11, L2 lab).
2. **L2 (`#1350`) is the main in-flight implementation.** Rebase the dirty
   `/root/c1350` worktree onto current `origin/main` before review; preserve
   CP `0117` ownership and do not mix unrelated L3 changes into it. Split the
   delta into reviewable PRs (store/service/API/cert classes; CLI/helper/
   installer/one-liner; WebUI; docs/contracts; tests/lab) if too large. No
   completion claim from partial code; UI, docs/contracts, packaging,
   security/zero-interruption tests, and nested-KVM 2-node evidence are
   required acceptance items.
3. **L3 (`#1348`/`#1345`)** can start with the ADR amendment and Slice 1
   ticket hardening while L2 proceeds, but the BFF relay gate depends on
   hardened tickets and agent RPC support. Coordinate per-node console trust
   with L2 Phase 4; do not advertise console on joined nodes until that trust
   exists. L3's BFF route must remain default-off until prerequisites land and
   must never fall back to `:8444`.
4. **L4/L5/L6/L7 are evidence-gated closure/enablement lanes** that can run in
   parallel only with exclusive lab coordination. L5 depends on L2/L3 (or
   direct-CP) for installed-edge UI qualification; L6's enablement decision is
   a separate maintainer step after evidence/hardening and enables no attach/
   NIC tokens automatically; L7 cross-host only after L1 + L11.
5. **L8 B4.2 plan** can be written without lab; implementation only after
   separate approval and plan review. **L9/L10** start only after their merged
   plans are rechecked against current baseline/proto/migration heads and after
   a documented CP migration order with `#1350` (`0117`); do not stack them on
   unrelated runtime changes. L10 must not displace P0/P1 lanes.
6. **L11 lab establishment** is enabling infrastructure for `#869`/`#870`/
   `#871` and L7 cross-host; start the repeatable topology/harness as soon as
   lab capacity exists, and run E07 qualification before E08/E09. L1's
   six-leg campaign uses its own isolated boundary; coordinate scheduling.
7. **Optional/admin** `#1051`, `#1050` row 15, `#875` scope, and `#1262` rows
   are small independent PRs; `#1260` is already closed. `#1051` must avoid
   files owned by active lanes (notably `scripts/install.sh`, node-enrollment
   modules, `router.rs`, console/agent RPC files, BFF handlers, runtime files).

## 4. Shared rules

- Every branch starts from current `origin/main` at the recording baseline
  (`04b2275e`) or a reviewed rebase onto then-current `main`. The current
  local branch (`fix/remote-node-console-boot-logs`) has diverged from
  `origin/main` (46 behind / 6 ahead at `7e7c62df`, with equivalent changes
  merged via PR `#1349`) and must not be used as a baseline for new work
  without rebasing.
- High-risk changes (data-loss paths, isolation/sandboxing, mTLS/authz,
  lifecycle authority, migrations, privilege grants, console/auth transport,
  core admission/migration boundaries) require explicit PR disclosure and
  linked verification evidence per `CONTRIBUTING.md`.
- **Migration discipline:** never edit historical migrations or
  `tests/fixtures/immutable-migrations.sha256` entries; new migrations are
  additive, pinned, and reflected in migration/phase-D tables. Current heads
  are Core `0020`/CP `0116`; `#1350` claims CP `0117`. No document reserves a
  concrete later slot; L9/L10 re-read the head and take the then-next free
  slots in documented PR order.
- **Capability rule:** Wave 11 does not enable or advertise capability tokens
  by default (`online-volume-resize`, `online-volume-attach`,
  `online-nic-attach`, `boot-order-ordering`, `iso-media-attach`,
  `cpu-allocation`, B4 live tokens, etc.) without separate reviewed enablement
  evidence/decision. Existing default-off gates remain.
- **Claim rule:** no qualification/support claim from unit tests, partial
  harness runs, or uncommitted worktree code. Evidence must record exact
  commit, host/kernel, artifact/binary hashes, commands, durations, markers,
  logs, DB/artifact hashes, and pass/fail outcomes; preserve failed attempts.
- **Console/exposure rule:** keep `console_bind = "127.0.0.1:8444"` and do not
  expose `:8444` or add new node ports; remote console/boot-log must ride the
  existing agent mTLS gRPC `:9443`/UDS path through the BFF. Do not regress the
  existing audience separation, ticket subprotocol-only handling, or fail-closed
  replay behavior.
- **Node enrollment invariants:** adding/enrolling a host is an online runtime
  action: no CP/agent/stord/nwd/nginx stop, restart, reload, reconfigure,
  config/cert rewrite, migration, offline SQLite access, or direct SQLite
  write; fresh-host-only refusal before any teardown; no `jwt.secret` in join
  bundle/config or hidden auto-materialization; never expose/mint node private
  keys to CP in token-only CSR mode; intended-node binding, revocation, TTL,
  max-uses, atomic single-winner enrollment, serial retirement, and no orphan
  usable credentials.

## 5. Lane details

### L1 — `#1246`/`#1262` fixed-baseline six-leg campaign and conditional pin/TLS

- First action: rerun the full `#448` D6-(b) six-leg campaign on a clean
  `origin/main` including `#1362` (packaged `client_ca_path`) and `#1355`
  (multiqueue TAP detach). Previous r2 evidence is not qualification and its
  failed M4.2 Leg B must be re-run cleanly; preserve prior failed records.
- Include fresh advisory/CVE snapshot and required runtime security-regression
  evidence; do not claim closure without evidence. Record `#1262` per-row
  `adopt`/`defer`/`won't-do` dispositions in the Cloud Hypervisor reference.
- Exit criteria (per `#1365`): complete provenance/reproducibility/review,
  all six legs passing, advisory/CVE re-check, and production-default TLS
  qualification per ADR-056 on the same candidate. Only then move all class-(i)
  pin references atomically in one reviewed change and update docs/checksums.
- Production-default TLS qualification must cover shared-storage memory and
  pause-first local precopy `tcp:`: TLS records and no plaintext canary in
  packet capture, mismatched-CA refusal with source `Running`/resumable, CP
  preflight before journaling/`migration_intent`, CP-orchestrated rotation/
  CSR/advertise ordering, cleanup/orphan sweep, `unix:` unchanged, and
  non-root/permission checks. No seccomp weakening, no `--seccomp false`
  qualification, no plaintext fallback.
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
- If any gate fails: STOP, keep pinned v53.0 and the advisory-discharge plan
  in force, record failure, no partial closure.

### L2 — `#1350` node enrollment completion

- Treat `/root/c1350` as an in-flight implementation source, not merged truth.
  Rebase onto `04b2275e` (or current `main`), inspect the 78-entry diff,
  verify completeness against the plan's phases and acceptance matrix, and
  split into reviewable PRs if needed. Do not lose the untracked plan or
  migration.
- Required areas (per the in-flight plan and issue): ADR/contract/spec updates
  (invitation lifecycle, shared join-token lifecycle, token-only CSR `JoinNode`,
  certificate-class markers/legacy policy, canonical serial retirement,
  join-bundle strict schema/trust, no-shared-secret config, zero-interruption
  invariants, quorum/membership staging); store/CP invitation + shared token
  repositories with uniform intended-node/revoked/expiry/max-uses checks,
  atomic consume/retire/audit, active/tombstone guards, unified serial
  allocation; admin BFF routes with CSRF/role/no-store/read-shaped audit/
  redaction/runtime capability gating; compiled `chv-node-join` strict bundle
  validation and token mode; installer `--role=node --join-bundle` and
  `--join-token-env/file/stdin` fresh-host-only preflight, no teardown before
  validation, no `jwt_secret`, console-disabled config; `chvctl node join-token
  create/list/revoke` one-time token/one-liner/CA fingerprint output;
  WebUI Add-host wizard/pending invitations/secret lifecycle/download/copy/
  polling/cancel/reissue; packaging/tarball/deb/rpm manifests + smoke tests.
- Required evidence: secret scan of logs/audit/DB/bundle/config/errors/URLs/
  browser storage; negative refusal matrix (expired/wrong-node/cancelled/
  revoked/max-uses/concurrent/active/tombstone/legacy/CSR mismatch/wrong CA/
  malformed bundle/secret field/existing CHV host); failed commit consumes no
  use/issues no orphan cert; token revoke/expiry leaves enrolled nodes
  unaffected; token rejected on steady-state RPCs; zero-interruption
  PIDs/NRestarts/probes/in-flight workload/console continuity; nested-KVM
  2-node fresh-host join using release packages/tarball for WebUI bundle and
  CLI one-liner paths; upgrade from pre-0117 DB/old rows under planned CP
  restart (separate from add-host).
- Explicit follow-up (Phase 4 of plan): per-node console trust/audience-scoped
  tokens, WebUI migration to token-only CSR, legacy bootstrap retirement,
  no shared `jwt.secret` dependency for joined nodes; coordinate with L3 and
  do not claim console enabled until that lands.

### L3 — `#1348`/`#1345` controller-side console/boot-log relay

- Slice 0: ADR-029 §2 listener-exposure table and §6.1 amendment (or new ADR)
  recording no new port, loopback default, BFF-terminated WebSocket + agent
  mTLS gRPC/UDS stream boundary, hardened ticket requirements, legacy direct
  mode as explicit opt-in/deprecated; update contracts/ops docs.
- Slice 1 (prerequisite): console ticket hardening — add node binding and
  move off fleet-wide shared `console_jwt` HS256 to per-node/asymmetric or
  CP-only signing key with node verification; replace blind 2048-entry LRU
  replay tracking with expiry-aware fail-closed consumed-ticket set keyed by
  `jti` retained until `exp`; tests for expiry/audience/subject/cross-node/
  replay-under-pressure/key-rotation/failure. Note `#1349` already added unique
  `jti`, audience separation (`chv:console` vs `chv:console-log`), single-use
  log tokens and 5s leeway; preserve those and close the remaining gaps.
- Slice 2: additive proto `AttachConsole` bidirectional stream and
  `ReadBootLog` unary bounded read on existing `AgentServer` gRPC/UDS;
  extract shared transport-neutral console session validation/PTY/broadcast/
  resize/idle/rate/replay logic; validate hardened ticket claims, VM/PTY state,
  no path input, bounded log tail/caps/truncation, drain on shutdown; UDS +
  mTLS parity tests.
- Slice 3: BFF transport trait + CP `NodeClientPool` implementation wired in
  bootstrap without dependency cycles; same-origin BFF WebSocket route
  `/ws/vms/:node_id/:vm_id/console` gated default-off until prerequisites,
  ownership/node-id resolution from `live_vms`, per-VM/user/node caps, typed
  `CONSOLE_ROUTE_UNAVAILABLE`/auth errors, no fallback to `:8444`; boot-log via
  agent read RPC (single-host UDS and multi-host mTLS) preserving response
  shape and owner checks.
- Slice 4: installer/nginx/examples/managed site proxy `/ws/vms/...` to BFF at
  `127.0.0.1:8080`; stop requiring per-node `:8444` `$ws_backend` entries;
  preserve `/internal/` denial and WebSocket headers/timeouts; keep
  `console_bind` loopback; legacy map/direct mode documented/deprecated.
- Slice 5: audit for issue/attach/close/boot-log read; content-free metrics;
  qualification single-host UDS + multi-host mTLS (cross-node ticket rejection,
  replay, revocation/credential rotation, old-agent typed refusal, VM stop/delete
  drain, reconnect/backpressure, no-`:8444` firewall evidence). Close `#1348`
  and remaining `#1345` criterion only after accepted evidence/decision; no
  qualification claim beyond evidence.

### L4–L7 — evidence/closure/enablement lanes

- **L4 `#1208`:** run closure-gap requalification; no production changes unless
  a defect is found (then separate disclosed fix with regression tests).
  Maintain explicit non-claims for any untested matrix row; closure only on
  maintainer acceptance or completed matrix.
- **L5 `#1213`:** create a valid independently bootable ISO fixture (GPT/MBR
  valid; verify guest boot from ISO differs from OS disk) and prove firmware
  boot-manager ordering or record unsupported/no-op; run direct-CP/installed-
  edge browser qualification after CSP/nginx fixes; keep both tokens default-
  off unless separate enablement decision for qualified scope; open
  create-time parity/cloud-init follow-up issues rather than widening silently.
- **L6 `#1203`:** evidence/hardening first; produce separate enablement
  decision for only the qualified local-raw growth-only resize scope; do not
  enable attach/NIC; fix or document CP partial `RetryPending` message; update
  `#1050` row 16 only for qualified scope.
- **L7 `#1253`:** evidence-only unless defect; second direct-kernel family or
  explicit limitation record; cross-host only after L1 + L11; no seccomp/
  plaintext bypass; keep gaps explicit.

### L8 — `#1204` B4.1 follow-up and B4.2 plan

- B4.1 merged with no durable CP carrier; reservation-bearing CP/BFF specs
  remain fail-closed and `HostCapabilities` live flags remain false. Verify
  B4.1 integration/lab expectations and record any gaps; do not add tokens.
- Write bounded B4.2 implementation plan from ADR-052/recorded rulings:
  live compute `UpdateVm` authority operation, durable per-dimension progress
  events (`cpu`/`memory`, send/verified/partial/ambiguous, no secrets/host
  paths), same-desired inspection/retry semantics, `/vm.resize` execution
  only behind gates, additive `ResizeVmRequest.expected_generation = 7` CAS,
  old-agent support fence, pending-resize/migration fail-closed behavior,
  B4.2/B4.3/B4.4 boundaries and rollback. Implementation only after separate
  approval; no B4.3 qualification or B4.4 enablement in Wave 11 without gates.

### L9 — `#974` implementation (conditional on CP slot/capacity)

- Implement exactly per merged `#1359` plan: Option A terminal `DeleteVolume`
  tombstone (`desired_status='Deleting'`, succeeded operation, excluded from
  `live_volumes`; no hard delete/cascade/lease/authority rewrite), narrow
  boot-kind delete authority only on Core-managed nodes with durable immutable
  create-transaction marker and proven failed-create/non-materialization
  evidence through journaled `DeleteVolume`; preserve #792 detach-and-retain,
  #1015/#1036 retention, lease vetoes; legacy/absent authority unchanged or
  typed refusal; no heuristic sweep/blind artifact delete.
- Take then-next free CP slot after `#1350` lands (`0117`), coordinate and
  record order with `#1256`; update/pin immutable migration/migration table;
  high-risk data-protection disclosure, regression/idempotency/rollback/lab
  evidence. No Core migration.

### L10 — `#1256` slice 3b implementation (conditional on capacity/CP slot)

- Implement per merged `#1358` plan and accepted slice-3 design: strict host
  CPU topology/SMT/offline/isolated probe and parsers; additive internal proto
  field at then-next free number after re-reading `proto/controlplane/control-plane-node.proto`
  (**do not reuse field 22**, now `compute_reservation_support` from `#1364`);
  one additive CP migration creating `vm_cpu_placement`, `node_cpu_inventory`,
  `node_cpu_topology` with pinned schema/checks; CP inventory repository
  replace/withdraw/freshness/tombstone cleanup; migration immutability/pinning/
  additive-upgrade tests; contract/spec updates for implemented carrier only;
  `cpu-allocation` token constant defined but unadvertised.
- Out of scope: create/update acceptance, CH payload, durable Core ownership/
  admission, CP/BFF placement, `dedicated` resolution, capability enablement,
  slice 3c–3f, slice 4 NUMA/zones. Keep 1 GiB/cross-node/slice-2 gaps
  explicit. Take then-next free CP slot after `#1350`, coordinate/order with
  `#974`; no Core migration unless separately reserved.

### L11 — `#480`/`#869` repeatable lab and E07 qualification

- Establish repeatable 3-node and 5-node nested-KVM lab topology/harness
  (documented provisioning, package/service enrollment, isolated networking/
  storage, host-guard/cleanup checks) and convert scenario list into a
  declared matrix with pass/fail assertions/run ids under
  `docs/evidence/cluster-1.0/`; align with E13 `#875` scope/exclusions.
- Run E07 NFS qualification (`#869`) once lab exists: nonzero `fsid` and
  different absolute mount paths per node, same-export lifecycle, simultaneous
  attach race with exactly one winner, lease expiry not transferring authority,
  CP grant then takeover, standby only under `handoff_prepared`/revoked on
  failed cutover, NFS disconnect degraded health/typed error, active-I/O
  expiry pause/stop + `write_unfenced`, cross-host attach/real-VMM behavior.
  Update evidence table; close only when acceptance criteria evidenced.
- E08/E09 (`#870`/`#871`) only after E07/lab + `#1246` + P7 evidence + separate
  token-enablement review. Keep E03/E04/E10/E11/E14 deferred/fenced.

## 6. Optional lanes and administrative follow-ups

- `#1051`: opportunistic bounded refactor/inline-test extraction only on files
  not owned by active lanes; no behavior/qualification claim.
- `#1050` row 15: optional docs PR shipping deprecation/migration guidance in
  release notes and updating compatibility/rollback matrix wording without a
  removal date; no legacy handler deletion.
- `#875` E13: optional docs/scope PR declaring explicit tiered qualification
  scope/exclusions and aligning dependency/support narrative; record tier
  reached only in evidence pack.
- `#1262`: stays open for tracking; per-row dispositions recorded as part of L1
  at the deliberate re-pin decision; no independent code lane.
- `#1260` is closed; no further administrative action required.

## 7. Validation and completion gates

- **Implementation lanes (L2, L3, L8 conditional, L9, L10, L1 pin/TLS fix,
  any defect fix):** targeted `cargo check`/tests and
  `cargo clippy -p <packages> --all-targets -- -D warnings` first, then
  required repository gates before declaration: `cargo nextest run --workspace
  --no-fail-fast`, `cargo test --workspace --doc`, workspace clippy/build,
  `cargo fmt --all -- --check`, relevant docs checks. UI changes require
  `cd ui && npm run build` and targeted UI tests/check; proto changes require
  regeneration and `buf` checks where available; new migrations require
  immutability/pinning/repository tests. High-risk disclosure and independent
  read-only review to `NO FINDINGS` are mandatory where required. Signed
  commits; `Refs #<issue>` only.
- **Evidence lanes (L1 campaign/TLS, L4, L5, L6 live, L7, L11, L2 lab):**
  release-profile isolated nested-KVM harness archived outside repo under
  `/tmp/opencode/qual-*` per convention; exclusive Linux `/dev/kvm`/
  deployment-root coordination across all live legs; remove ignored temporary
  test files before commit; record exact commit, host/kernel, artifact/binary
  hashes, commands, durations, markers, logs, DB/artifact hashes, and pass/fail
  outcomes. Build with standard `cargo build --release --workspace --locked`;
  no host-side workarounds, agent restarts, or diagnostic build flags
  presented as qualification. Run `python3 -B scripts/check-docs-links.py`/
  `make docs-check`; independent read-only review to `NO FINDINGS`; signed
  commits with `Refs #<issue>` and no closing keyword unless explicitly
  accepted. If a live run exposes a product defect, stop and split a disclosed
  fix.
- **Docs/design/decision lanes:** docs/link checks and independent review; no
  code or migration follows from a plan/decision document alone. Implementation
  still requires separate reviewed slices/plans and evidence.
- **Global completion truth:** do not close `#1246`, `#1253`, `#1203`,
  `#1256`, `#1204`, `#1208`, `#1213`, `#974`, `#1350`, `#1345`, or `#1348`
  until their acceptance criteria and governing evidence/rulings/decisions are
  met. Do not enable capability tokens, change `docs/release/status.yaml`, tag
  releases, or claim qualification/release status from this planning document
  or partial lane output. In-flight `#1350` work is not complete/qualified until
  all phases, tests, docs, and lab evidence are reviewed and merged.

## 8. Explicit non-claims

- This document is planning and analysis only. It changes no product code,
  proto/generated Rust, migration, capability advertisement/enablement, issue
  state, release branch/tag, or support/qualification status. It does not edit
  `Cargo.lock` or historical/pinned migrations.
- It records Wave 10 outcomes accurately but makes no new qualification claim:
  `#1246` has a fixed packaged-config baseline (`#1362`) and a still-not-
  qualified fresh six-leg r2 record (`#1363`); no six-leg pass, pin move,
  advisory closure, or production-default TLS qualification is claimed.
  `#1204` B4.1 is implemented but has no CP/BFF carrier, no live `/vm.resize`
  execution, no token, and no live KVM qualification.
- It makes no `#1350` completion claim: `/root/c1350` is an uncommitted,
  unmerged partial/substantial worktree with no reviewed/merged UI, docs,
  packaging, security/zero-interruption, or 2-node lab evidence.
- It makes no `#1348`/`#1345` relay completion claim: analysis, boot-log ticket
  hardening, CSP fix, nginx scope docs, and browser smoke are merged, but the
  controller-side console/boot-log relay and nginx-free serial console path are
  not implemented.
- It makes no `#1208`, `#1213`, `#1203`, `#1253`, `#974`, `#1256`, `#480`, or
  `#869` completion/qualification/enablement claim; all remain open with their
  explicit gaps. `#1256` slice 3b/slice 4 remain unimplemented/deferred.
- It makes no `#1112` replication/HA/DR claim; no `#1050` legacy retirement
  claim; deferred `#186`, `#865`, `#866`, `#1024`, `#1028`, `#1255`, `#1257`,
  `#1261`, and post-stable items remain deferred/design-first.
- Release truth remains stable `v0.3.0`, candidate `v0.4.0-rc.23`, Stage C
  window open (earliest close 2027-01-08), `qualified: false`.
