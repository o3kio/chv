# Wave 9 maintainer decisions (2026-12-29)

**Status:** recorded maintainer decisions for the 30 open issues analyzed in the
[Wave 9 open-issue analysis and next-phase plan](2026-12-29-wave9-open-issue-analysis-and-next-phase-plan.md).
This document records rulings and sequencing choices only. It does not
implement, qualify, enable or advertise capability tokens, move the Cloud
Hypervisor pin, apply a database migration, reserve a migration slot, close an
issue, or change release status or `docs/release/status.yaml`.

**Baseline:** `main@c819c42a`. The Wave 9 analysis baseline was `a34553a4`;
follow-up PRs `#1334` (hermetic O3 fault/race seams), `#1335` (bounded E14
implementation plan), `#1336` (slice-3 CPU allocation design gate), `#1337`
(immediate BFF winner projection fix), `#1338` (Wave 9 plan review follow-up),
and `#1339` (L0 `Cargo.lock` tungstenite/thiserror repair) are merged on the
recording baseline. The pre-existing source plans and issue bodies retain their
historical wording; where a plan still says a ruling is outstanding, this
decision record is the governing disposition.

**Release truth remains unchanged:** stable `v0.3.0`, candidate
`v0.4.0-rc.23`, Stage C window opened 2026-12-18 (earliest close 2027-01-08),
`qualified: false`.

**Issue status:** all 30 issues remain under their evidence/implementation
gates unless a disposition below explicitly authorizes closure. In particular,
the decision to close the `#1260` umbrella records the per-row dispositions;
it does not make any device backend supported. `#1193`, `#1244`, `#1050`, and
`#1262` remain tracking/epic issues open until their recorded exit conditions
are met.

## 1. Summary of recorded decisions

| Issue | Recorded disposition |
|---|---|
| `#1204` | B4.1 §6 rulings recorded: strict zero-headroom/method rejection, canonical lowercase JSON with PascalCase CH payload, reject `virtio-mem` at create until qualified; internal default-off old-agent support-report fence; `ResizeVmRequest` CAS field `optional uint64 expected_generation = 7`; retryable operation with durable per-dimension progress; charge reserved maxima in admission; snapshot/restore preserve with strict validation, cross-host migration fail-closed refusal; JSON/events-first with no migration slot now. |
| `#974` | Option A standard terminal `DeleteVolume` tombstone; narrow boot-kind `DeleteVolume` authority only on Core-managed nodes with a durable immutable create-transaction marker + never-materialised proof; legacy/absent authority unchanged/typed refusal; #792 retention unchanged; one additive CP migration approved at implementation time (no concrete slot reserved now). |
| `#1246` | Timeboxed reproducible candidate path: check upstream first for a release containing both seccomp migration-rule fixes, otherwise build a narrow reproducible patched candidate; record exact source/patch/build/digest provenance and independent review for either candidate; run full six-leg requalification and production-default TLS qualification before any pin move. Never weaken seccomp. If no candidate passes, stay on v53.0 with visible advisory exposure and a written advisory-discharge plan. |
| `#1213` | Split enablement: keep both tokens default-off/unadvertised until each capability's evidence passes; `iso-media-attach` after non-root DAC + UI/browser evidence; `boot-order-ordering` only after firmware behavioral proof (otherwise keep unadvertised and treat edit as unsupported/no-op). Close only after evidence and separate create-time/cloud-init follow-ups. |
| `#1203` | Stage per capability: finish remaining O3 live fault/race/partial-retry/broader guest-storage evidence; consider `online-volume-resize` first after evidence; keep `online-volume-attach` and `online-nic-attach` default-off until their own evidence; UI/CLI controls only per qualified capability and separate enablement decision; non-local classes and online detach out of scope; `#1334` is hermetic only, not live qualification. |
| `#1208` | Run bounded live full-stack upload/delete/refusal/reclaim/restart evidence; close only when acceptance passes; split defects into disclosed fix slices. |
| `#1253` | Run second direct-kernel image family and post-hardening single-node legs; cross-host remains blocked on `#1246` + second node; if no second family can be provided, record the limitation explicitly rather than closing silently. |
| `#1256` | Accept slice-3 design gate; approve CP additive carrier migration at implementation time (no Core migration; no concrete slot reserved now; coordinate with `#974`); schedule slice 3 only with dedicated capacity that does not displace P0/P1 qualification; defer slice 4; keep 1 GiB/cross-node gaps explicit and token default-off until qualification/enablement. |
| `#1262` | Fold post-v53 feature evaluation into the `#1246` candidate/re-pin decision and record adopt/defer/won't-do per row in the Cloud Hypervisor reference; no independent code lane. |
| `#1112` | Accept the merged bounded E14 plan; hold implementation until E09 M4 + E11 key-separation gates pass; do not schedule work item 1 now; no migration slot, replication transport, S3, promotion, or HA/DR claim. |
| `#1050` | Remain OPEN/NO-GO; record row dispositions in §4.2 and keep legacy compatibility until the named backend/lab/evidence gates close; no removal date or legacy handler deletion now. |
| `#186` | Defer adoption after the v0.4.0/next-gen baseline; defer naming too; require real vSphere fixture access before adopting; if adopted later, first milestone is offline inventory/export-manifest only (no live vCenter inventory). |
| `#1260` | Record per-row adopt/defer/won't-do dispositions in §5.1; generic vhost-user is won't-do as a generic surface; all other rows deferred pending named operator need/lab; close the umbrella once the disposition record lands; no implementation issue opens unless a row is adopted. |
| `#1255` | Defer ADR/implementation unless a named operator need and IOMMU/device lab exist; if prioritized later, require ownership/allowlist, IOMMU-group, migration/snapshot refusal, and pinning coverage. |
| `#1257` | Defer; no named operator need; external `virtiofsd` lifecycle/sandboxing/packaging remains unplanned. |
| `#1261` | Defer until AMD SNP hardware/firmware lab and attestation product decision exist; no ADR work authorized now. |
| `#480` | Prioritize a repeatable 3/5-node nested-virt lab as enabling infrastructure; keep open until the full scenario matrix has linked evidence. |
| `#865` | Keep E03 explicitly deferred; no partial VLAN code; revisit after 3/5-node uplinks exist. |
| `#866` | Keep E04 open; schedule running-VM nested-KVM, cross-node, and concurrency evidence after the lab/`#1246`; no new implementation push now. |
| `#869` | Prioritize E07 NFS qualification as a prerequisite for `#870`/`#871` once the lab is available; no new code unless evidence exposes defects. |
| `#870` | Keep E08 open; run 3/5-node/fault lanes after E07/lab readiness; no new implementation push now. |
| `#871` | Wait for `#869`/`#870`, `#1246`, and P7-5/P7-6 lab evidence; then run the qualification matrix and token-enablement review. |
| `#872` | Wait for qualified E09; do not start E10 implementation now. |
| `#873` | Keep the E11 route fence; schedule a bounded implementation plan only after E04/E07/E09 prerequisites; do not un-fence. |
| `#875` | Declare an explicit tiered qualification scope and exclusions (including deferred E03/E11/E14 and E10 while unqualified) and align the dependency list/support matrix; no qualification claim. |
| `#1024` | Keep post-stable; execute as its own PR after stable; choose strict `serde-saphyr` 3.x numeric rejection with explicit YAML-contract documentation/tests rather than the old float fallback. |
| `#1028` | Keep Option B through v0.4.0 stable; execute Option A only post-stable with a named hardware validator, permission migration, rollback path, and smoke tests. |
| `#1051` | Opportunistic bounded extraction only on non-conflicting files; continue inline-test extraction and split `cellhv-core-store`/agent wiring first; avoid active high-risk files owned by qualification lanes. |
| `#1193` | Keep tracking epic open until its children are closed or dispositioned; no separate lane. |
| `#1244` | Keep tracking epic open while CH capability children remain; no separate lane. |

## 2. Hard-blocker rulings

### 2.1 `#1204` — B4.1 §6 rulings

Authority: [ADR-052](../specs/adr/052-live-vm-cpu-memory-hotplug-reservations.md),
the [B4 implementation plan](2026-12-24-1204-b4-live-compute-implementation-plan.md),
the [B4.1 planning note](2026-12-27-1204-b4-1-create-time-reservations-planning-note.md),
and the [Cloud Hypervisor reference](../specs/ops/cloud-hypervisor-reference.md).
The B4.1 slice remains planning only until a bounded implementation plan/branch
is separately reviewed. These rulings do not implement or enable live hotplug.

| Ruling | Recorded decision |
|---|---|
| 1 — Zero-headroom, JSON casing, `virtio-mem` | **Strict reject.** Reject an explicit zero-headroom reservation and an explicit method with no reservation/headroom. Canonical JSON uses lowercase method values (`acpi`, `virtio-mem`) while the Cloud Hypervisor payload uses PascalCase (`Acpi`, `VirtioMem`); omitted method with nonzero headroom canonicalizes to explicit `acpi`; omitted method is invalid on an unreserved VM. Recognize `virtio-mem` but reject it at create with a typed unsupported error until a separate qualification lane; do not silently store it or treat it as `acpi`. |
| 2 — Old-agent fence without a public token | **Internal default-off support-report fence.** The agent reports internal reservation support; Core/CP must prove target support before journaling. Do not add a public capability token or advertise reservation/live support in B4.1. Refuse non-default reservation create/update before journaling when support is absent/unproven. |
| 3 — `ResizeVmRequest` CAS field | **Additive `optional uint64 expected_generation = 7` on `ResizeVmRequest`.** Field 6 is already `desired_balloon_bytes`; do not reuse it. The field is mandatory for live resize in B4.2/B4.4 and is enforced when present for stopped compatibility; no proto change is made in B4.1 itself. The B4 plan's earlier illustrative `expected_resource_version = 6` is superseded by this ruling. |
| 4 — Partial deterministic failure operation state | **Retryable existing operation with durable per-dimension progress.** The same operation tracks CPU and memory progress; retry converges only the remaining dimension. A same-desired no-op `UpdateVm` must not be reported as converged while observed state differs; require inspection/retry and preserve idempotence. |
| 5 — Host quota/admission accounting | **Charge reserved maxima by default.** Admission/placement accounts `max_vcpus` and `max_memory_bytes`; the reservation remains a ceiling, not a host-allocation guarantee. Any overcommit policy is a separate explicit decision after B4.2/B4.3 evidence, not part of B4.1. |
| 6 — Migration/snapshot scope | **Snapshot/restore preserve; migration fail-closed.** Snapshot/restore preserves reservation fields with strict normalization/equality refusal on mismatch. Cross-host migration of reservation-bearing or pending-resize VMs is refused before journaling until B4.3/B4.4 qualification proves destination capacity/method handling. Never silently strip or downgrade reservations. |
| 7 — Migration slot | **JSON/events-first; no slot now.** Use existing `definition_json`, `vm_spec_json`, runtime `vm-config.json`, and operation events. No Core or CP migration slot is reserved for B4.1. If implementation later proves a durable column necessary, stop, write a reviewed plan, reserve the then-next free slot, and pin the immutable migration. |

**Implementation triggers:** rulings 1, 2, and 6 unblock the merge-blocking
B4.1 questions; ruling 3/4 are required before B4.2/B4.4 live execution; ruling
5 is required before enablement/admission policy; ruling 7 applies only if
implementation evidence proves JSON/events insufficient. B4.1, B4.2, B4.3,
and B4.4 remain separate gated slices; no `live-update-vcpus` or
`live-update-memory` token is advertised and no live hotplug claim is made.

### 2.2 `#974` — Never-materialised boot-volume reclamation

Authority: the [never-materialised boot-volume reclamation plan](2026-12-24-974-never-materialised-boot-volume-reclamation-plan.md).

| Decision | Recorded disposition |
|---|---|
| Post-`DeleteVolume` row disposition | **Option A:** retain the standard terminal `DeleteVolume` tombstone (`desired_status='Deleting'`, succeeded operation; excluded from live volumes). Do not hard-delete the row and do not cascade lease/authority history. |
| Narrow boot-kind `DeleteVolume` authority | **Core-managed only.** Permit boot-kind `DeleteVolume` only on Core-managed nodes with the durable immutable create-transaction boot-volume ownership marker and proven never-materialised evidence, through the journaled `DeleteVolume` lifecycle. Preserve #792 detach-and-retain for materialised/successful VM boot volumes, #1015/#1036 retention, and lease vetoes. Legacy/absent-authority behavior remains unchanged or typed refusal until separately qualified; do not widen normal `DeleteVolume` to all boot volumes. |
| Migration and safety gates | Approve **one additive CP migration at implementation time** for the nullable immutable create-transaction marker (no Core migration; the plan documents why avoiding a migration is unsafe with the current schema). No concrete migration slot is reserved by this record: the implementation plan must take the then-next free CP slot, coordinate with `#1256` slice 3, update the migration table, and pin the immutable migration before use. High-risk data-protection disclosure and regression/lab evidence are required. |

No blind row/artifact deletion, heuristic predicate, or automatic artifact sweep
is authorized. `#974` implementation remains a separate reviewed slice.

## 3. Evidence-gated qualification, enablement, and closure decisions

### 3.1 `#1246` — VMM pin, seccomp, and production-default TLS

Authority: [ADR-056](../specs/adr/056-migration-memory-stream-tls.md), the
[feasibility/requalification record](../evidence/migration-tls-seccomp-fix-feasibility-1246.md),
and the [v54.2 requalification record](../evidence/migration-tls-seccomp-v542-requalification-1246.md).

**Recorded decision:** pursue a timeboxed, reproducible candidate path while
checking upstream first.

1. If an upstream release contains both the `SYS_open`/`SYS_stat` fixes and
   `SYS_restart_syscall` in both migration seccomp rule sets, evaluate that
   release as the candidate, recording its exact source tag/commit and release
   artifact digest (plus build instructions if rebuilt) with independent
   review.
2. Otherwise authorize a reproducible narrow patched candidate (the leading
   candidate is v54.2 plus `SYS_restart_syscall` in both migration rule sets
   only), with exact source tag/commit, patch, build instructions, artifact
   digest, and independent review.
3. Run the full six-leg requalification and production-default TLS
   qualification against the candidate. Only after the candidate provenance
   and independent review are complete and all legs pass may the pin move
   atomically and production-default TLS be qualified.
4. Never use `--seccomp false`, `log`, or `errno` as qualification or a
   production default; never weaken isolation.
5. If no reviewed candidate passes, fall back to keeping pinned v53.0 with its
   two reviewed advisories visible and produce a written advisory-discharge
   plan. Do not claim advisory closure or migration qualification.

`#1262` post-v53 feature evaluation is folded into this candidate/re-pin
decision (no independent code lane). `#1246` stays open until qualification
criteria pass.

### 3.2 `#1213` — ISO media and boot-order enablement/closure

Authority: the [ISO media and boot-order plan](2026-12-24-1213-iso-cdrom-boot-order-plan.md)
and the 2026-12-27 decisions 1–7 recorded there.

**Recorded decision:** split enablement by capability and keep both tokens
default-off/unadvertised until each capability's evidence passes.

- `iso-media-attach` may be advertised only after non-root DAC-unreadable media
  refusal and real UI/browser qualification pass.
- `boot-order-ordering` may be advertised only after firmware boot-order
  behavioral proof passes. If pinned firmware does not predictably honor the
  changed hint, keep the token unadvertised and treat the edit as
  unsupported/no-op rather than shipping a false claim.
- Keep truthful naming (“ISO media (read-only disk)”; no ATAPI/CD-ROM/eject or
  cloud-init-edit claim).
- Close `#1213` only after the evidence is recorded, any unqualified
  sub-capability is explicitly held unadvertised/unsupported, and deferred
  create-time parity/cloud-init items are tracked in separate follow-up issues.
  This decision does not close `#1213` now.

### 3.3 `#1203` — Online volume resize/attach and NIC attach O4 enablement

Authority: [ADR-053](../specs/adr/053-online-volume-and-network-attachment.md)
and the Wave 9 L6 qualification scope. PR `#1334` adds hermetic fault/race
seams and automated evidence only; it is not live qualification.

**Recorded decision:** stage enablement per capability after evidence.

- Finish the remaining O3 live matrix: lost-reply/ambiguous outcome,
  storage-grown/device-pending partial same-operation retry, true concurrent
  lifecycle race injection, and the broader guest/filesystem/storage cases the
  lab supports.
- After that evidence passes, consider `online-volume-resize` first for the
  scoped local raw `data` growth-only online path. Guest filesystem growth
  remains operator-owned; non-local classes and online detach remain out of
  scope.
- Keep `online-volume-attach` and `online-nic-attach` default-off/unadvertised
  until their own live evidence passes; do not enable all three together.
- Any UI/CLI live controls follow only the capability-specific enablement
  decision, with linked evidence and truthful scope. Do not advertise a
  capability from automated seams alone.
- Update `#1050` row 16 only for the eventually qualified scope. `#1203` stays
  open until evidence and the separate enablement decision pass.

### 3.4 `#1208` — Streamed image upload closure evidence

Authority: the [image upload design and D1–D8](2026-12-24-1208-image-upload-design.md).
D1–D8 recorded 2026-12-27 remain in force.

**Recorded decision:** run the bounded isolated full-stack
`chvctl`/BFF -> CP -> agent -> stord upload/delete/refusal/reclaim/restart
evidence described in the Wave 9 plan and design plan. Close `#1208` only
when that evidence passes and satisfies the acceptance criteria; split any
discovered product defects into disclosed implementation fix slices rather
than patching evidence binaries. Do not close `#1208` from unit/integration
tests alone or before the live evidence is merged and reviewed.

### 3.5 `#1253` — Direct-kernel snapshot/restore residual qualification

**Recorded decision:** run the second direct-kernel image family and the
post-hardening single-node full-stack/userspace/networking/firmware/full-agent-
restart legs. Cross-host migration remains blocked on `#1246` and a second
node/distribution and is not attempted with a seccomp/plaintext bypass. If no
second image family can be provided, maintainers must explicitly record that
limitation and keep the unqualified scope visible rather than silently closing
`#1253`. Keep `#1253` open.

### 3.6 `#1256` — Slice 3 CPU allocation, migration, and slice 4

Authority: [ADR-055](../specs/adr/055-vm-performance-profiles.md) and the
[slice-3 design gate](2026-12-29-1256-slice3-cpu-allocation-design.md),
merged via `#1336`.

**Recorded decision:**

- **Accept the slice-3 design gate** as the reviewed baseline for CPU
  topology/SMT inventory, explicit affinity, exclusive CPU allocation, the
  `dedicated` profile gate, migration re-pin/mismatch refusal, restore
  normalization, and the default-off `cpu-allocation` token.
- **Approve the CP additive carrier migration in principle at implementation
  time** because existing CP JSON carriers do not suffice. No Core migration is
  approved; the design's Core JSON carrier suffices unless implementation
  evidence proves otherwise (then stop and request a separate Core
  reservation). No concrete CP slot is reserved by this record: slice 3b must
  take the then-next free CP slot, coordinate with `#974`'s CP migration
  requirement, update the migration table, and pin the immutable migration
  before use.
- **Schedule slice 3 only with dedicated capacity** that does not displace the
  P0/P1 qualification lanes (`#1246`, `#1208`, `#1213`, `#1203`, `#1253`).
  `#1337` already fixed the immediate BFF winner projection defect; this
  decision authorizes no implementation start by itself.
- **Defer slice 4 NUMA/zones** until slice 3 is qualified; `numa-aligned`
  remains refused/default-off.
- Keep the explicit gaps visible: 1 GiB hugepage allocation is blocked by host
  boot-time fragmentation, cross-node migration is blocked by `#1246` +
  multi-node lab, slice 2 remains unqualified, and `cpu-allocation` stays
  default-off/unadvertised until a later qualification/enablement decision.
  `#1256` stays open.

### 3.7 `#1262` — Post-v53 Cloud Hypervisor feature tracking

**Recorded decision:** fold per-row evaluation into the `#1246`
candidate/re-pin decision and record each row as adopt, defer, or won't-do in
[`docs/specs/ops/cloud-hypervisor-reference.md`](../specs/ops/cloud-hypervisor-reference.md).
No independent `#1262` code lane or feature implementation is authorized now.

## 4. Program and architecture decisions

### 4.1 `#1112` — E14 active-passive control-plane replication

Authority: [ADR-051](../specs/adr/051-active-passive-control-plane-replication.md),
the [E14 epic](epics/cluster-1.0/E14-control-plane-replication.md), and the
[bounded E14 implementation plan](2026-12-29-1112-e14-active-passive-implementation-plan.md),
merged via `#1335`.

**Recorded decision:** accept the bounded implementation plan and hold
implementation behind the E14 dependency gates.

- Do not schedule work item 1 now. The E09 shared-storage live migration gate
  (M4) and E11 key-separation/contract-boundary gate must clear before E14
  starts.
- If maintainers later choose earlier progress, the only permitted exception is
  an explicit waiver for work item 1's bounded
  config/identity/epoch/agent-trust/adopt prerequisite, with the gate still
  default-off, no migration slot reserved, no replication transport, snapshot
  bundle, S3 upload, promotion, WebUI sync, or HA/DR claim.
- No Core or CP migration is approved or reserved by this plan; later
  relational carrier work, if proven necessary, requires a reviewed plan and
  separate slot reservation. `#1112` stays open.

### 4.2 `#1050` — Legacy authority retirement row dispositions

Authority: [ADR-050](../specs/adr/050-retire-legacy-authority.md) and the
[legacy authority retirement inventory](../specs/ops/legacy-authority-retirement.md).

**Overall decision:** `#1050` remains **OPEN / NO-GO**. Keep
`AgentAuthorityMode` and all legacy compatibility paths until every open row is
closed or explicitly dispositioned with evidence; do not remove legacy handlers,
collapse the mode enum, set a removal date, or add new legacy features as part
of these dispositions.

| Row | Recorded row disposition |
|---|---|
| 1 — Standalone `CreateVolume` | Retain legacy compatibility for non-local classes until E07/E08 NFS/storage qualification; then decide per backend class whether to implement Core provision/probe or record explicit unsupported/removal. Do not delete legacy handlers now and do not claim all-class retirement. |
| 3 — Volume restore | Retain legacy compatibility for non-local/qcow2/attached cases until E07/storage qualification; explicitly document unsupported classes and do not blind-remove or widen qualification. |
| 4 — VM snapshot restore | Keep the narrow stopped-VM artifact qualification; explicitly record running-VM, changed-device, firmware, memory, and broader cases as unsupported for now. Keep the legacy handler until E04/E11 work covers or explicitly dispositions them. |
| 5 — Core-managed migration | Defer lab qualification until `#1246` and the isolated two-node lab exist; keep row open and record evidence only from qualified runs. |
| 6 — Drain/re-home | Defer lab qualification/operator enablement until the P7-5/P7-6/P7-7 lab evidence and `#1246` prerequisites exist; legacy drain/reconcile remains unchanged. |
| 8 — Network attach/detach/replace | Keep the stopped path and default-off/unadvertised online NIC attach; finish qualification/evidence, then retire or explicitly unsupported-document the remaining legacy handlers. No blind live detach/replace enablement. |
| 9 — Other legacy-only effectors | Retain existing Core replacements (pause/resume, migration cancel, and qualified paths); classify each remaining effector as a Core replacement or an intentional unsupported/removal disposition before legacy deletion. Do not add new legacy features. |
| 10 — Legacy copy replay lane | Keep the legacy copy replay lane, fence, capability, config, and metrics until the row 15 removal gate passes; then delete them together in one reviewed change. |
| 15 — Release/removal gate | Ship deprecation/migration guidance in released notes; update the compatibility/rollback matrix to drop the `legacy` rollback target; set a removal date only after all rows are closed/dispositioned and the ADR-050 exit evidence exists. No removal date is recorded now; the 2027-06-30 target remains a gate and may slip only by amendment. |
| 16 — Standalone volume resize | Defer O4 enablement until `#1203` O3/O4 evidence; keep non-local and online paths default-off/refused. Update the row only for the eventually qualified scope. |

Rows 2, 7, 11–14, and 17 retain their current recorded status/evidence until a
later reviewed change updates them.

### 4.3 Multi-node lab and cluster epics

These decisions set sequencing/scope; they do not implement or qualify the
epics.

| Issue | Recorded disposition |
|---|---|
| `#480` | Prioritize a repeatable 3/5-node nested-virt lab as enabling infrastructure for migration/storage/network and cluster evidence; keep the umbrella open until every scenario row has linked evidence. |
| `#865` — E03 VLAN | Keep explicitly deferred pending the 3/5-node uplink lab; no partial VLAN implementation; revisit only when that lab exists. |
| `#866` — E04 snapshot/clone | Keep open; schedule running-VM nested-KVM, cross-node, and concurrency evidence after the lab and `#1246`; no new implementation push now. |
| `#869` — E07 NFS class | Prioritize as a prerequisite for `#870`/`#871` once the lab is available; no new code unless qualification exposes defects. |
| `#870` — E08 offline migration | Keep open; run the 3/5-node/fault lanes after E07 and lab readiness; no new implementation push now. |
| `#871` — E09 live migration | Wait for `#869`/`#870`, `#1246`, and P7-5/P7-6 lab evidence; then run the qualification matrix and a separate token-enablement review. |
| `#872` — E10 rolling upgrade | Wait for qualified E09; no implementation start now. |
| `#873` — E11 backup/restore | Keep the route fence; schedule a bounded implementation plan only after E04/E07/E09 prerequisites; do not un-fence or claim backup/restore. |
| `#875` — E13 field qualification | Declare an explicit tiered qualification scope and exclusions now (including deferred E03, E11, E14, and E10 while E09 is unqualified), record the tier actually reached in the evidence pack/support matrix, and align the dependency narrative so deferred epics are explicit exclusions rather than silent blockers. No qualification is claimed. |

## 5. Backlog, design-first, and device decisions

### 5.1 `#1260` — Advanced Cloud Hypervisor device backends

**Recorded decision:** record per-row dispositions and close the umbrella; no
umbrella implementation is authorized. Open a dedicated design-first issue only
if a named need later adopts a row.

| Backend | Disposition | Condition / note |
|---|---|---|
| vhost-user-blk | Defer | Revisit only for a named high-IOPS/SPDK operator need. |
| vhost-user-net | Defer | Revisit only for a named OVS/DPDK need and lab integration. |
| vDPA | Defer | Pending hardware/operator need. |
| vfio-user | Defer | Revisit only for a concrete device-process isolation need. |
| generic vhost-user | Won't-do | Do not ship a generic device surface; adopt only specific backends with named need. |
| virtio-pmem | Defer | Pending a DAX/pmem use case and memory-model work. |
| vsock hot-add | Defer | Create-time vsock exists; hot-add is low priority. |

### 5.2 `#186` — VMware assessment/import

**Recorded decision:** defer adoption after the v0.4.0/next-gen baseline;
`#186` is not a v0.4.0 release or cluster dependency. Defer naming as well;
naming remains unresolved until a separate decision. The first milestone must
be offline inventory/export-manifest import, not live vCenter inventory. Do
not adopt without real vSphere fixture-capture access; nested KVM cannot
validate VMware inventory or conversion.

### 5.3 Design-first device/security items

| Issue | Recorded disposition |
|---|---|
| `#1255` — VFIO PCI passthrough | Defer unless a named operator need and IOMMU/device lab exist. If prioritized later, it is the strongest of these three candidates because CH v53 supports create-time VFIO, but an ADR must cover ownership/allowlist, IOMMU groups, migration/snapshot refusal, and pinning. No ADR/implementation start now. |
| `#1257` — virtio-fs | Defer; no named operator need. External `virtiofsd` lifecycle, sandboxing, and packaging need a future design. |
| `#1261` — AMD SEV-SNP/IGVM | Defer until AMD SNP hardware/firmware lab and an attestation product decision exist; no ADR/implementation start now. |

### 5.4 Post-stable and refactor work

| Issue | Recorded disposition |
|---|---|
| `#1024` — YAML parser | Keep post-stable; execute as its own PR after stable `v0.4.0`. Choose strict `serde-saphyr` 3.x rejection for out-of-range numeric values with explicit YAML-contract documentation/tests, rather than preserving the old float fallback. |
| `#1028` — Dedicated `chv-stord` user | Keep Option B through v0.4.0 stable; execute Option A only post-stable with a named hardware validator, permission migration, rollback path, and package smoke tests. |
| `#1051` — Oversized modules | Opportunistic bounded extractions only on files not owned by active qualification/high-risk lanes; continue inline-test extraction, then split `cellhv-core-store` and `cmd/chv-agent` wiring first. No behavior change or qualification claim. |

### 5.5 Tracking epics

- `#1193` stays open until its Day-2 children are closed or dispositioned.
- `#1244` stays open while Cloud Hypervisor capability children remain.
- `#1050` stays OPEN/NO-GO as recorded in §4.2.
- `#1262` stays open for its tracking role; no independent code lane is
  authorized.

## 6. Non-claims and follow-up gates

- This record does not change release qualification: stable `v0.3.0`,
  candidate `v0.4.0-rc.23`, Stage C open (earliest close 2027-01-08),
  `qualified: false`.
- No capability token is enabled or advertised by this record; all token
  enablement remains a separate evidence-gated maintainer decision.
- No VMM pin move, advisory closure, or production-default migration TLS
  qualification is claimed for `#1246`.
- No `#1204`, `#974`, `#1256`, `#1112`, or `#1050` implementation, migration,
  or migration-slot reservation is created by this record. Each implementation
  plan must reserve/record its slot and pin any new immutable migration before
  use, if a migration is proven necessary.
- No issue closure or epic completion is claimed by this record; where a
  disposition says to close an umbrella (`#1260`), that closure follows this
  disposition record and opens no implementation work.
- Issue comments/body updates and PRs remain separate, truthful follow-ups
  requiring linked evidence and the repository's high-risk disclosure/review
  rules.
