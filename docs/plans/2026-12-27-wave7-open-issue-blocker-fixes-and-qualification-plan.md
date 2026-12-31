# Wave 7 open-issue blocker fixes and qualification execution plan (2026-12-27)

**Status:** bounded execution plan and triage record. Planning only; no
production code, capability advertisement/enablement, release status, or
migration is changed by this document.
**Baseline:** `origin/main@ed1205327ad6683d157ae39f886f2ec476786b3c` (`Merge pull
request #1298 from o3kio/evidence/1253-snapshot-migration`). Current migration
heads are Core `0019_inject_nmi_operation.sql` and CP
`0114_vm_hugepages.sql`; next free slots are Core `0020` and CP `0115`.

**Predecessor plans and evidence:** Wave 6 is fully merged (PRs `#1291`–`#1298`)
and is recorded in
[`2026-12-27-wave6-open-issue-qualification-and-hugepages-plan.md`](2026-12-27-wave6-open-issue-qualification-and-hugepages-plan.md).
Wave 6's qualification runs surfaced blocking product defects in `#1246` and
`#1253`; its `#1256` slice-2 implementation and `#1203` adapter qualification
landed with explicit non-live/non-full-stack gaps. Wave 7 is therefore
primarily a defect-fix wave plus bounded qualification and planning lanes; it
does not reopen merged decisions or enable any capability token.

## 1. Wave 6 outcomes that shape Wave 7

Wave 6 merged without closing any issue. Its actual outcomes are:

| Wave 6 lane | Issue | Merged outcome |
|---|---|---|
| L1 | `#1203` | PR `#1293` — bounded adapter-level nested-KVM online disk-resize evidence; direct `ProcessCloudHypervisorAdapter::resize_disk` path only, simulated backing growth, one guest; no full stack/stord/CP/BFF, no fault injection. `#1203` remains open. |
| L2 | `#1246` | PR `#1295` — live nested-KVM mTLS qualification evidence; **blocked** by default CH v53.0 seccomp killing `migration-worker` on `SIGSYS` syscall 2 (`open`) while loading TLS material. Diagnostic `--seccomp false` runs are not qualification. `#1246` remains open. |
| L3a | `#1253` | PR `#1296` — full-stack direct-kernel create/boot and persisted-identity evidence; snapshot/restore still unproven. |
| L3b | `#1253` | PR `#1298` — full-stack direct-kernel snapshot/restore attempt; **blocked** by snapshot destination-leaf defect, stale `vm_snapshots.status=creating` rows, and restore BFF power gate refusing `VM observed power state is unknown (core-managed)`. Cross-host migration not attempted (single node + `#1246` blocker). `#1253` remains open. |
| L4a/L4b | `#1256` slice 2 | PRs `#1294`/`#1297` — slice-2 design gate and implementation (explicit `memory_hugepage_size_bytes`, host hugepage inventory, durable reservations, CP migration `0114_vm_hugepages.sql`, token `hugepage-accounting` advertised only for fail-closed compatibility gating). Automated/non-live coverage only; no live hugepage qualification. `#1256` remains open. |
| L5 | `#974`, `#1208`, `#1213` | No implementation; maintainer decisions remain outstanding. |

Release truth is unchanged: stable `v0.3.0`, candidate `v0.4.0-rc.23`;
`docs/release/status.yaml` was last updated 2026-12-18 and this plan makes no
release/stage/support claim.

## 2. Open-issue inventory (30 issues at baseline)

Open issues were re-checked against GitHub and the merged history on
2026-12-27. No issue was closed by Wave 6. The full 30-issue triage is:

| Issue | Disposition | Current state and Wave 7 action |
|---|---|---|
| `#186` | Design-first backlog | VMware assessment/import contract. Not a Wave 7 lane. |
| `#480` | Lab backlog | Full-stack nested-virtualization multi-node scenario; not an isolated fix. |
| `#865` | Epic/design-first | E03 VLAN-aware cluster networking; needs design/slicing. |
| `#866` | Epic/design-first | E04 snapshot/clone in core-managed mode; large cross-layer capability. |
| `#869` | Epic/design-first | E07 NFS storage class with single-writer lease; storage/lease design. |
| `#870` | Epic/design-first | E08 offline volume migration local to NFS; depends on storage/migration design. |
| `#871` | Epic | E09 live migration v1; `#1246` is only its mTLS sub-lane. |
| `#872` | Epic | E10 rolling upgrade/host evacuation. |
| `#873` | Epic/design-first | E11 backup and restore v1. |
| `#875` | Epic/field qualification | E13 hardening, scale, chaos, field qualification. |
| `#974` | Decision-blocked (L6) | Never-materialised boot-volume leak; needs Option A/B ruling + narrow boot-kind `DeleteVolume` authority approval. No implementation before ruling. |
| `#1024` | Deferred post-stable | YAML parser migration to `serde-saphyr` 3.x is explicitly post-`v0.4.0`. |
| `#1028` | Deferred post-stable | Dedicated `chv-stord` user is post-`v0.4.0` packaging/privilege work. |
| `#1050` | Tracking epic (L7 optional) | Legacy authority retirement; rows 1, 3, 4, 5, 6, 8, 9, 10, 15, and 16 remain open. Rows 5/6 need P7-5/P7-6/P7-7 lab qualification and the `#1246` fix; row 6 additionally needs operator enablement/runbook disposition and the remaining removal-gate decision before any claim. No retirement claim. |
| `#1051` | Refactor backlog (L7 optional) | Split oversized production modules; large mechanical cross-cutting refactor, not a quick win. |
| `#1112` | Epic/design-first | E14 active-passive control-plane replication/recovery. |
| `#1193` | Tracking epic | Day-2 VM operations and ergonomics; stays open while children remain. |
| `#1203` | Qualification-gated (L4) | Offline resize merged; online resize merged behind default-false gate. Wave 6 adapter-level evidence is partial only. Wave 7: full-stack online disk-resize qualification/fault coverage; no token enablement. |
| `#1204` | Design merged, unimplemented (L5) | ADR-052 + B4 plan merged; Wave 7 lane is a bounded B4.1 first-slice planning note/decision checkpoint, not implementation. High-risk. |
| `#1208` | Decision-blocked (L6) | Streamed BFF-to-stord image upload; decisions D1–D8 must be recorded before coding. |
| `#1213` | Decision-blocked (L6) | Stopped-VM ISO media and boot-order editing; seven maintainer decisions block implementation. |
| `#1244` | Tracking epic | Cloud Hypervisor v53 capability parity; stays open while children remain. |
| `#1246` | **P0 defect + qualification-gated (L1)** | Wave 6 live qualification found default CH v53.0 seccomp kills `migration-worker` (`SIGSYS`, syscall 2 `open`) before TLS handshake. Wave 7: production-safe fix (VMM pin upgrade/requalification or upstream fix preserving seccomp), regression coverage, and live production-default re-qualification. |
| `#1253` | **P0/P1 defects + qualification-gated (L2/L2b)** | Wave 6 full-stack snapshot/restore blocked by: snapshot destination leaf absent while CH v53 requires an existing directory; `vm_snapshots` rows left `status=creating` after terminal task failure; restore BFF gate refuses with unknown observed power after a clean stop. Wave 7: fix all three with regression tests, then re-run full-stack snapshot/restore; cross-host migration additionally depends on L1 and a second node. |
| `#1255` | Design-first backlog | VFIO PCI passthrough needs IOMMU/security/device-assignment design. |
| `#1256` | Partially implemented, live qualification pending (L3) | Slices 1–2 merged (`#1284`, `#1294`, `#1297`); `hugepage-accounting` token advertised for fail-closed compatibility gating only. Wave 7: slice-2 live nested-KVM hugepage qualification per design amendment, or explicit gap record; slices 3–4 remain out of scope. |
| `#1257` | Design-first backlog | virtio-fs host shares need threat model/daemon lifecycle/confinement design. |
| `#1260` | Backlog | Advanced CH device backends need product/design prioritization. |
| `#1261` | ADR backlog | Confidential VMs with SEV-SNP/IGVM need architecture/attestation design. |
| `#1262` | Tracking backlog | Post-v53 Cloud Hypervisor features for next VMM re-qualification. |

## 3. Wave 7 selection, sequencing, and lane map

Wave 7 fixes the two production blockers surfaced by merged qualification
evidence first, then advances the nearest live qualification gates and bounded
planning/decision checkpoints. It does not enable capabilities or tokens.

| Lane | Issue(s) | Branch / worktree | Primary scope | Migration |
|---|---|---|---|---|
| L1a | `#1246` | `fix/1246-migration-tls-seccomp` / `/tmp/opencode/chv-1246-seccomp` | Production-safe fix for CH default-seccomp TLS migration blocker via deliberate VMM pin upgrade/requalification or upstream fix preserving isolation; regression coverage; ADR-056 §12 assumption update | None |
| L1b | `#1246` | `evidence/1246-production-default-requal` / `/tmp/opencode/chv-1246-requal` | Live production-default re-qualification of mTLS `tcp:` migration after L1a; closes remaining ADR-056 gaps or records them honestly | None |
| L2 | `#1253` | `fix/1253-snapshot-lifecycle-and-observed-power` / `/tmp/opencode/chv-1253-fixes` | Three defect slices: (a) safe snapshot destination leaf + CH error surfacing; (b) truthful `vm_snapshots` terminal lifecycle reconciliation; (c) truthful explicit observed `Stopped` after proven clean stop without weakening fail-closed ambiguity | CP `0115_vm_snapshot_lifecycle.sql` only if additive rows are confirmed; no Core migration |
| L2b | `#1253` | `evidence/1253-snapshot-restore-requal` / `/tmp/opencode/chv-1253-snap-requal` | Full-stack direct-kernel snapshot/restore re-run after L2 (and cross-host migration after L1/second node if available); no qualification until passing | None |
| L3 | `#1256` | `evidence/1256-hugepages-live-qual` / `/tmp/opencode/chv-1256-qual` | Slice-2 live nested-KVM hugepage qualification per design amendment; explicit non-claims/decisions if lab unavailable | None |
| L4 | `#1203` | `evidence/1203-online-resize-fullstack` / `/tmp/opencode/chv-1203-fullstack` | Full-stack online disk-resize qualification and fault/lifecycle coverage beyond Wave 6 adapter-only evidence; evidence PR only, with any needed test-only follow-up split separately; no token enablement | None |
| L5 | `#1204` | `docs/1204-b4-1-reservation-planning` / `/tmp/opencode/chv-1204-b4-1-plan` | Bounded B4.1 create-time reservation first-slice planning note and maintainer rulings; docs only, no implementation | None now; future implementation would reserve next free slot after L2 |
| L6 | `#974`, `#1208`, `#1213` | No implementation branch | Maintainer decision checkpoints; decisions recorded, then separate bounded plans | None now |
| L7 | `#1051`, `#1050` (optional) | Start only after L1/L2 land | Optional backlog increment: one narrowly scoped module split and/or `#1050` P7-5/P7-6/P7-7 lab-qualification readiness note gated on `#1246`; no retirement claim | None |

**Suggested order and dependencies:**

1. **L1a and L2** are the highest-value P0/P1 lanes and touch mostly disjoint
   areas. L2 is independent of CH pin changes and can run in parallel; if both
   touch `process.rs`, coordinate ownership or land L2a/L2b before rebasing.
2. **L1b** starts only after L1a is merged and the new/qualified binary is
   staged in the lab. It must use the production-default launch shape.
3. **L2b** starts after L2 is merged (full-stack snapshot/restore), and its
   cross-host migration leg starts only after L1b and a second node are
   available; otherwise record the gap and keep `#1253` open.
4. **L3 and L4** are independent lab/evidence lanes and can run in parallel
   when lab capacity exists; both are evidence-only unless a live defect
   requires a separately disclosed fix slice with regression tests.
5. **L5 and L6** are docs/decision lanes and can proceed in parallel without
   lab capacity. Outputs that unblock code trigger a new bounded plan in a
   later wave rather than entering Wave 7 implementation.
6. **L7** is optional backlog and must not delay L1/L2; do not start a
   cross-cutting refactor while L1/L2 are open.

## 4. Shared rules

- Every branch starts from current `origin/main` at `ed120532` (or a reviewed
  rebase onto the then-current main). Do not stack unrelated lanes. One owner
  per shared file/hunk.
- Do not edit `CHANGELOG.md`, `Cargo.lock`, `ui/package-lock.json`, historical
  migration files, or pinned historical migration hashes.
- Evidence lanes (L1b, L2b, L3, L4) are docs/evidence-only for production
  behavior. If a live run exposes a product defect, record the failure and
  either fix it in a clearly disclosed follow-up slice with regression tests or
  stop; never change production behavior merely to make evidence pass. For L4,
  if fault/lifecycle edges cannot be fault-injected live and existing automated
  coverage is insufficient, record the gap in the evidence PR and handle added
  tests in a separately disclosed test-only follow-up slice (no production
  behavior change); do not mix test-only code into the evidence PR. Passing
  unit tests alone are never qualification.
- **Seccomp/migration rule:** `--seccomp false`, `--seccomp log`, and
  `--seccomp errno` are diagnostic/weakened modes and are never qualification,
  never a production launch default, and never part of a fix that weakens
  isolation. The production launch shape continues to use Cloud Hypervisor's
  default seccomp policy.
- **Authority/fail-closed rule:** preserve single-writer/Core authority, typed
  refusals, fail-closed behavior, and existing legacy fences. Do not add legacy
  fallbacks or capabilities. In particular, do not weaken the BFF restore
  power gate to accept desired-state `Stopped` without a real observation; fix
  the trustworthiness of the observation instead.
- Never hand-edit `gen/rust/`; regenerate via a workspace build and commit only
  affected generated output. Use `tracing`, not `println!`, in library crates;
  use `chv-errors` structured errors and avoid panics in service code.
- No UI/CLI/capability-token enablement is in Wave 7. Evidence may support a
  later ADR-053 O4 or `#1256` enablement review, but advertising tokens or
  changing gates is a separate gated step. `online-volume-resize`,
  `online-volume-attach`, `online-nic-attach`, `live-update-vcpus`,
  `live-update-memory`, and migration capability tokens stay default-off or
  unadvertised as currently governed. The `hugepage-accounting` token remains
  for fail-closed compatibility gating only and is not a qualification claim.
- PRs use `Refs #<issue>` only (never closing keywords), include exact scope,
  tests/evidence, non-claims, and high-risk disclosure where applicable. Commit
  messages are signed. Run an independent read-only review loop, fix all
  findings, and re-review until `NO FINDINGS`.
- Truthfulness: keep an issue open and state the gap explicitly when an
  acceptance criterion is not met.

## 5. Migration reservations

Current heads confirmed at baseline: Core `0019_inject_nmi_operation.sql` and
CP `0114_vm_hugepages.sql`. Next free slots: Core `0020`, CP `0115`.

- **L1a/L1b (`#1246`):** no migration expected. Do not create or edit migration
  files.
- **L2 (`#1253`):** reserve CP `0115_vm_snapshot_lifecycle.sql` only if L2's
  snapshot-row terminal linkage proves it needs additive columns (for example
  `task_id`/operation linkage and optional terminal error metadata on
  `vm_snapshots`). It must be additive, must not modify historical `0016`,
  must be pinned in `tests/fixtures/immutable-migrations.sha256`, and must pass
  migration immutability tests. If a Core migration is proven unavoidable, stop
  and return for an explicit Core `0020` reservation rather than taking it
  silently. If no migration is needed, CP `0115` remains free.
- **L2b, L3, L4:** no migration expected; do not create or edit migration files.
- **L5 (`#1204` B4.1 planning):** no slot is taken in Wave 7 (docs only). If a
  future B4.1 implementation is approved and requires a durable carrier, it
  must use the then-next free slot after L2's outcome (CP `0116` if `0115` is
  used, otherwise `0115`; Core `0020` only if proven necessary and explicitly
  reserved), consistent with the existing B4 plan's JSON/events-first rule.
- **L6 (`#974`, `#1208`, `#1213`):** no slot is reserved now. Approved
  implementations allocate the next free slots after L2/L5 reservations and
  update this reservation table before use.
- **L7 (`#1051`, `#1050`):** no migration without a separate explicit slot
  reservation.
- No lane may edit a historical migration or a pinned historical hash entry.

## 6. Lane L1 — `#1246` production seccomp/TLS migration defect (P0)

### Existing state and root cause

Wave 6 L2 evidence
([`migration-memory-stream-tls-qualification-1246.md`](../evidence/migration-memory-stream-tls-qualification-1246.md))
records that with pinned Cloud Hypervisor v53.0 launched exactly as production
does (`--no-shutdown --api-socket <path>`, default `--seccomp true`), the
source VMM was killed with `SIGSYS` (signal 31) on thread `migration-worker`,
x86_64 syscall 2 (`open`), while loading the per-migration TLS files. The
destination received `MigrationTlsHandshakeFailed` because the source died
before any ClientHello. ADR-056 §12 assumption 7
([`056-migration-memory-stream-tls.md`](../specs/adr/056-migration-memory-stream-tls.md),
"CH VMM seccomp filters allow reading the migration TLS files under the agent
runtime directory") is **false for the pinned v53.0 binary as launched by the
production adapter**.

Constraints verified during analysis:

- `ProcessCloudHypervisorAdapter` production launch passes only
  `--no-shutdown --api-socket <path>`; it does not disable seccomp.
- CH v53.0 CLI exposes only `--seccomp true|false|log|errno`; there is no
  custom seccomp-profile option and no runtime API to extend the filter.
- The pinned v53.0 binary cannot be patched in place; `--seccomp false`, `log`,
  or `errno` is diagnostic/weakened and forbidden for qualification.
- Upstream rule sets must be re-verified for the exact thread/syscall path:
  v53.0 `migration_thread_rules()` lacks `SYS_open`; an upstream v54.0 commit
  (`2b32d3432a86`) adds `SYS_open`/`SYS_stat` to `migration_thread_rules`, but
  `migration_tcp_worker_thread_rules()` still lacks `SYS_open` across
  v53–v55/main. Do not assume a version bump alone fixes the observed TLS path;
  prove which rule set governs the `migration-worker` TLS file open in the
  chosen release.

### Scope

**L1a — production-safe fix (separate implementation branch):**

- Choose and record one production-safe resolution:
  1. an upstream-fixed CH release containing the seccomp rule for the actual
     `migration-worker` TLS file access path, adopted through a deliberate VMM
     pin upgrade/re-qualification; or
  2. if no released upstream version fixes the path, an upstream/source patch
     carried as a qualified, digest-pinned release artifact with the same
     security review; or
  3. a product-level correction that preserves default seccomp and unrelated
     isolation (for example, an upstream-provided allowlisted mechanism or a
     documented VMM launch/seccomp policy fix) — never `--seccomp false`,
     `--seccomp log`, `--seccomp errno`, or removal of seccomp.
- If a pin move is chosen, follow the existing `#448` decision D6 option (b)
  re-qualification campaign pattern in
  [`docs/evidence/vmm-requalification/v53.0/`](../evidence/vmm-requalification/v53.0/README.md):
  new versioned evidence directory, six legs (anchor, serial re-check,
  M4.3 lifecycle, M4.6 migration, smokes, security regression), CVE/advisory
  re-check, and explicit update of all pinned artifacts/checksums/installer/
  preflight references:
  - `Dockerfile` hypervisor version/sha256 ARGs;
  - `scripts/install.sh`, `scripts/quick-install.sh`,
    `scripts/integration/qual/env-preflight.sh`,
    `scripts/integration/kvm-smoke.sh`,
    `tests/scripts/qual-harness-invariants.sh`, and any release/package
    checksum inputs referencing the pin;
  - [`docs/specs/ops/cloud-hypervisor-reference.md`](../specs/ops/cloud-hypervisor-reference.md)
    pin history, CLI/API notes, and versioned source-of-truth links;
  - any test fixtures or comments binding behavior to v53.0 semantics that
    actually change (do not rewrite historical evidence).
- Update ADR-056 §12 assumption 7 and related implementation/contract text to
  record the true pinned-binary behavior and the qualified fix; do not erase
  the historical falsification.
- Add automated regression coverage:
  - production launch args/default-seccomp guard test proving the adapter does
    not pass `--seccomp false`, `--seccomp log`, or `--seccomp errno`;
  - coverage that the chosen release/pin actually includes the required
    `migration-worker` TLS file-access allowlist (or equivalent policy), with a
    clear failure if the pinned version/launch shape regresses;
  - existing refusal/security tests remain green.
- Update pin/version validation tests and documentation checks atomically.
  Do not silently bump `Cargo.lock` or unrelated packages.

**L1b — production-default live re-qualification (evidence branch):**

- Re-run the live nested-KVM mTLS migration scenarios using the **production
  default** launch shape (no diagnostic wrapper) against the fixed/qualified
  binary:
  - shared-storage-style `tcp:` TLS migration and pause-first `local_precopy`
    `tcp:` migration (adapter-level if full stack unavailable; label honestly);
  - TLS 1.3 handshake/packet capture on migration port range `49152–49200`,
    resident guest canary preserved, no plaintext canary in captured payload;
  - mismatched-CA handshake failure with source `Running`/resumable and
    attributable diagnostics;
  - in-flight generation rotation/prune behavior, cleanup/orphan sweep, and
    unchanged `unix:` migration;
  - remaining ADR-056 §11 refusal-matrix and §12 items from the Wave 6
    evidence gap table (CP orchestration live if lab supports it, CH
    config-validation/extra-file behavior, wrong/missing IP SAN and
    wrong-EKU/chain handshake rejections, fault/late-connection TLS coverage,
    non-root VMM access, CSR/advertise-address rotation ordering, upgrade
    compatibility). Where a full-stack/CP item cannot be run, record the gap
    explicitly and keep `#1246` open.
- Update or add a dated addendum/linked evidence file; preserve the Wave 6
  evidence document as historical record. Record exact commits, binary hashes,
  commands, logs, captures, canary checks, state transitions, and non-claims.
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
    pass; open follow-up #1416 tracks the `receiver_url` CLI/BFF carrier. The
    L1b requirement above is preserved as historical/current-acceptance text as
    of its date; this note does not rewrite historical evidence.
- Re-run the automated test set from Wave 6 L2 and record results separately
  from live evidence.

### Deliverables and boundaries

- L1a: production fix + automated regression tests + pin/requalification
  documentation/evidence; disclosed as high-risk (mTLS/authz, migration data
  path, isolation/privilege, VMM pin security).
- L1b: live production-default evidence; `#1246` stays open until all
  remaining qualification gaps are closed; no encrypted-migration, D-CL7
  isolation, E09, or support-table claim is made on partial evidence.
- Do not enable or advertise a migration capability token; do not modify
  capability gates; do not change `#1050` row 5/6 status without evidence.

## 7. Lane L2 — `#1253` full-stack snapshot/restore blockers (P0/P1)

Wave 6 L3b evidence
([`adr-022-direct-kernel-1253-snapshot-migration.md`](../evidence/adr-022-direct-kernel-1253-snapshot-migration.md))
proved full-stack direct-kernel boot and persisted identity, then exposed three
blocking defects. L2 fixes them with regression tests; L2b re-qualifies live.

### 7.1 Defect A — snapshot destination leaf and CH error surfacing

**Root cause:** `resolve_new_snapshot_destination` in
`crates/chv-agent-runtime-ch/src/restore_marker.rs` creates the confined
`runtime/vms/<vm_id>/snapshots` root with no-follow checks, rejects an already
existing destination leaf, and returns the absent leaf path for the hypervisor
("the destination leaf is created by the hypervisor, not us"). Pinned CH v53.0
`PUT /api/v1/vm.snapshot` requires the destination directory to already exist:
missing leaf returns HTTP 500 `Destination is not a directory` and creates
nothing; a pre-created leaf returns HTTP 204 with `config.json`,
`memory-ranges`, `state.json`. The full-stack path therefore fails
deterministically on every snapshot create. `ProcessCloudHypervisorAdapter::
snapshot_vm_locked` sends `file://<path>` through the generic status helper,
which collapses non-2xx to `Internal { reason: "vm.snapshot returned unexpected
status 500" }` without surfacing the CH error body.

**Required fix scope:**

- Change snapshot destination preparation to safely create the confined leaf
  directory before the CH call, preserving all existing confinement guarantees:
  no-follow traversal, reject symlinks/non-directories, reject an existing
  unrelated leaf (or define a safe explicit reuse/refusal policy), and use
  atomic directory creation/ownership semantics (`mkdirat`/`openat`-style,
  no path re-resolution race) where possible. Keep the destination directly
  under the VM snapshot root and confined.
- Define truthful failure cleanup: if CH definitively fails and no snapshot
  artifacts were created, remove the empty pre-created leaf (no-follow); if
  partial artifacts exist or the outcome is ambiguous, preserve/record them
  fail-closed rather than deleting guest data or reporting success. Never
  follow a symlink or delete outside the confined root.
- Surface bounded, sanitized CH error bodies on snapshot failure (and any
  shared helper change used by it) so the typed/logged error is attributable
  without leaking secrets or unbounded output; keep existing classification
  (definite vs ambiguous) intact.
- Update the `restore_marker.rs`/`process.rs`/`core_runtime.rs` snapshot path
  and unit/integration tests:
  - missing leaf now created and passed to CH; pre-existing leaf behavior
    tested; symlink/non-directory/traversal escapes refused; concurrent create
    race fails safe;
  - CH success creates expected artifacts (unit-level fake/handler tests);
  - CH non-2xx returns attributable error and cleanup policy is asserted;
  - snapshot failure leaves guest state/runtime bookkeeping unchanged and does
    not strand a paused VM.
- Do not change historical snapshot artifact format or `restore_marker`
  validation semantics beyond destination preparation.

### 7.2 Defect B — stale `vm_snapshots.status=creating` rows

**Root cause:** BFF `create_snapshot` in
`crates/chv-webui-bff/src/handlers/snapshots.rs` inserts a `vm_snapshots` row
with `status='creating'` before dispatch, then returns `task_id` from the
accepted control-plane operation. The only reconciliation is for *dispatch*
failure (`reconcile_failed_snapshot_dispatch`): definite rejection deletes the
row; ambiguous dispatch marks it `failed`. There is no linkage to the accepted
operation/task and no reconciliation when the task later reaches terminal
`Succeeded` or `Failed`. In Wave 6 L3b all 11 `SnapshotVm` tasks ended
`Failed/INTERNAL` while all 11 rows stayed `status='creating'`, `size_bytes=0`.
The schema (`cmd/chv-controlplane/migrations/0016_snapshots.sql`) has no task/
error column and BFF list/restore paths do not converge terminal state.

**Required fix scope:**

- Establish durable linkage from a `vm_snapshots` row to the accepted
  operation/task so terminal state can be observed unambiguously even with
  concurrent snapshot attempts on the same VM (do not join only on
  `vm_id`/operation type, which is ambiguous). Prefer an additive CP migration
  `0115_vm_snapshot_lifecycle.sql` adding an operation/task id and optional
  terminal error metadata to `vm_snapshots`; reserve/record it per §5. If an
  existing carrier can prove an exact unique link without a migration, record
  that evidence before skipping the slot.
- Define and implement deterministic lifecycle reconciliation:
  - accepted dispatch stores the task/operation link atomically with the row;
  - on terminal operation success, transition the row to its truthful terminal
    state (existing consumers expect `ready`; record artifact metadata such as
    `size_bytes` only if measured/verified, never fabricate values);
  - on terminal operation failure, transition to `failed` (with bounded error
    code/classification if carried) and keep the row/path discoverable;
  - on restart/repeated reads/concurrent reconciliation, converge idempotently
    and never regress a terminal state or mark `ready` on unknown/non-terminal
    state;
  - preserve existing definite-rejection delete vs ambiguous-dispatch `failed`
    policy and legacy NULL-link rows without rewriting historical rows;
  - make BFF list/get/snapshot views truthful; make restore/delete behavior
    coherent with terminal status (for example refuse restore on
    `creating`/`failed` rows as fail-closed if required by existing contract);
  - define whether reconciliation runs at read time, via a bounded background
    pass, or via an operation-completion hook; at minimum ensure stale
    `creating` cannot persist silently after a terminal task is observable.
- Add tests:
  - migration `0115` additive/immutable/hash-pin tests if used;
  - accepted-then-succeeded (`ready`), accepted-then-failed (`failed`),
    non-terminal still `creating`, ambiguous/unknown never `ready`;
  - definite rejection deletes row; ambiguous dispatch keeps `failed`;
  - restart/crash between accept and terminal update converges;
  - concurrent/repeated reconciliation idempotence, concurrent snapshots on one
    VM link to the correct task, malformed/missing operation row fail closed;
  - existing snapshot route/unit tests updated.

### 7.3 Defect C — truthful observed power after proven clean stop

**Root cause:** After a clean `StopVm`, the runtime removes the VMM process
entry; `observed_vm_state_and_memory` returns `None` (no live `vm.info` probe),
so the agent telemetry loop clears Core observed state to `Unknown` and emits
an empty `observed_power_state`. Core-managed `health_status` is `"Unknown"`.
BFF restore gate refuses when `explicit_observed_power` is absent and
`health_status == Some("Unknown")` with HTTP 400 `VM observed power state is
unknown (core-managed)...`, even though the VM's desired/runtime status is
`Stopped`. The gate is intentionally fail-closed against desired-state
projection (a desired-Stopped fragment while the guest truly runs must never
pass), so the fix is producer-side truthfulness, not loosening the gate.

**Required fix scope:**

- Add a truthful runtime observation path that distinguishes:
  - live VMM answering `vm.info` (`Running`, `Paused`, etc.) — unchanged;
  - **proven clean stop / proven VMM absence** — no tracked live VMM and a
    complete no-follow liveness proof (same `/proc` + socket scan semantics as
    `stop_already_removed_vm`) confirms no live VMM owns the VM socket, with the
    VM in a clean stopped/created lifecycle state — report explicit `Stopped`
    (persisted to Core and emitted on the wire) so the restore gate sees a real
    observation;
  - ambiguous/unknown — unreadable scan, probe error, live untracked VMM,
    crashed/failed VMM, authority `Failed`/`Pending`, transient lifecycle, or
    any state where absence cannot be proven — keep `None`/`Unknown` and fail
    closed as today.
- Wire the observation through the agent telemetry loop (`cmd/chv-agent/
  src/main.rs`) and Core observed-state persistence, preserving existing
  fail-closed clearing for genuinely unknown observations. Do not special-case
  restore or accept desired `Stopped` in the BFF gate.
- Confirm/record whether `StopVm` itself writes the observation or whether the
  next telemetry tick does, and define bounded convergence for restore
  immediately after stop; if a race remains, verify the gate still fails
  closed rather than guessing.
- Add tests:
  - clean stop with proven absent VMM → Core observed `Stopped` and wire
    `Stopped`; BFF restore gate passes the power check for explicit `Stopped`
    and proceeds to dispatch/validation;
  - unreadable scan/probe failure/untracked live VMM/crashed VMM/authority
    state → stays `Unknown`/fail-closed; never fabricates `Stopped`;
  - Running/Paused observations unchanged; stale observed `Running` followed
    by clean stop transitions truthfully;
  - existing BFF fail-closed gate tests remain green (no weakening).

### Deliverables, boundaries, and validation for L2

- Implementation PR(s) may be one branch with three independently reviewable
  slices/commits (A, B, C) or ordered PRs; one owner per shared file/hunk.
- High-risk disclosure required: snapshot/restore is data-loss/lifecycle
  authority/isolation sensitive; observed-power changes affect restore
  admission and lifecycle truthfulness; CH error surfacing and directory
  creation touch filesystem confinement. Include targeted tests, clippy, fmt,
  migration immutability tests if `0115` is used, and docs check.
- `#1253` remains open and direct-kernel remains **CODE-SUPPORTED,
  UNQUALIFIED** until L2b full-stack live evidence passes. Cross-host migration
  additionally requires L1b and a second node. Snapshot/restore bug fixes do
  not themselves qualify the feature.

## 8. Lane L2b — `#1253` full-stack snapshot/restore re-qualification

After L2 merges, re-run the full-stack direct-kernel qualification that Wave 6
L3b attempted (bounded nested-KVM lab; `chvctl -> BFF -> CP -> agent -> nwd`,
pinned qualified CH, real KVM):

- Create a snapshot and verify task terminal `Succeeded`, row terminal `ready`,
  and exact artifacts (`config.json`, `memory-ranges`, `state.json`) under the
  confined snapshot path; verify persisted boot identity/config/sidecar/boot
  set manifest/kernel/initramfs/firmware/cmdline/platform identity preserved.
- Exercise the planned restore refusal matrix live (missing/corrupt/mismatched
  snapshot config/boot identity/payload/artifact set/object digest) and assert
  the expected typed Core `BOOT_*` refusal codes, no restore marker/staging/
  spawn, and persisted bundle unchanged. Previously mutations stopped at the
  BFF gate; after L2 they must reach Core validation. Restore refusal tests
  must mutate snapshot-local artifacts where applicable and prove non-vacuous
  assertions.
- Prove a successful restore/resume from a valid snapshot: restored-paused CH
  spawn, durable restore marker behavior, resumed guest with same boot identity
  and heartbeat continuity (not a cold respawn); verify marker cleared/consumed
  correctly.
- Record live full-stack restore behavior, not just adapter/automated tests.
- Cross-host migration leg: only after L1b resolves production-default TLS
  seccomp and a second node/artifact distribution exists; otherwise record the
  gap explicitly and keep `#1253` open. No plaintext fallback, no
  `--seccomp false`/`log`/`errno`.
- Do not expand scope to all distros/image families unless lab supports it;
  record additional guest coverage or gap. Preserve evidence at exact commit,
  artifacts, commands, logs, hashes, and explicit non-claims. High-risk
  disclosure applies (snapshot/restore data loss, lifecycle authority,
  isolation). Keep `#1253` open until all acceptance gaps are genuinely proven.

## 9. Lane L3 — `#1256` slice-2 live nested-KVM hugepage qualification

### Existing state and gap

Slice 2 implementation merged via `#1297` with the design gate
[`2026-12-27-1256-hugepages-slice2-design.md`](2026-12-27-1256-hugepages-slice2-design.md)
and non-claims evidence
[`performance-profile-slice2-1256.md`](../evidence/performance-profile-slice2-1256.md).
Automated tests cover model invariants, exact CH payload, inventory parsing,
durable reservations, CP migration `0114`, refusals, and restore/migration
normalization, but no live nested-KVM hugepage run was performed. The
`hugepage-accounting` capability token is advertised only for fail-closed
compatibility gating, not qualification. Slices 3–4 (NUMA, pinning/profile
mapping) remain out of scope.

### Scope

- Provision a lab host with 2 MiB and 1 GiB hugepage pools (or bounded subset
  if 1 GiB insufficient; record exact availability) and run nested-KVM
  Cloud Hypervisor qualification per the slice-2 design evidence matrix:
  exact payload/allocation for supported sizes, insufficient/unsupported pool
  typed refusals before journaling/VMM mutation, parallel-start reservation
  refusal, stop/start persistence and delete/cleanup release, snapshot/restore
  preservation and mismatch/occupancy refusal, cross-node migration
  preservation and destination inventory/capacity refusal, and the documented
  open question around hugepages-only (`memory_shared=false`) migration
  acceptance (record evidence, do not silently change contract).
- Include evidence for inventory freshness/withdrawal and reservation behavior
  after restart/reconciliation to the extent the lab can exercise it live;
  label automated-only coverage separately.
- Record any live defect found and follow the evidence-lane rule: do not change
  production to make the run pass; record and split a disclosed fix slice with
  regression tests if needed.
- Update `docs/evidence/performance-profile-slice2-1256.md` with a dated
  qualification addendum (or linked file) including exact commit, host/kernel,
  hugepage config, binary/artifact hashes, commands, markers, hashes, outcomes,
  and explicit non-claims. If the lab cannot provide required pools, record the
  explicit gap instead of a partial qualification claim.
- Do not claim slices 3/4, `dedicated`/`numa-aligned` profiles, NUMA/pinning,
  live memory hotplug/balloon interaction, same-node hugepage transfer/ownership
  behavior, release qualification, or support-table changes. Keep `#1256` open
  as appropriate. No migration.

### Maintainer decisions still visible for `#1256`

The design amendment §5 lists decisions that remain open for confirmation:
legacy boolean-only hugepages compatibility (`memory_hugepages=true` with
absent size), hugepages-only migration equivalence
(`memory_shared || memory_hugepages` vs requiring `shared=true` until live
evidence), and confirmation of the landed CP `0114` carrier/token semantics.
If maintainers need to rule before qualification conclusions, record rulings
in the issue/design record rather than changing code in this lane.

## 10. Lane L4 — `#1203` full-stack online disk-resize qualification and fault tests

### Existing state and gap

Wave 6 L1 evidence
([`online-disk-resize-1203.md`](../evidence/online-disk-resize-1203.md))
proved only the adapter-level direct path against CH v53.0 with a simulated
backing growth (`ftruncate`), one Ubuntu 24.04 guest, successful online
`/vm.resize-disk` with guest capacity refresh and ext4 growth, same-size repeat,
and wrong/empty disk-id `OutcomeUnknown`. It did not prove the full stack
(`chvctl -> BFF -> CP -> agent -> stord/nwd`), production `fault`/lost-reply
or storage-grown/device-pending paths, restart inspection, lifecycle races,
broader guest/filesystem matrix, or online disk/NIC attach. Online resize code
is behind a default-false CP/BFF gate; `online-volume-resize` is unadvertised.

### Scope

- Build a bounded full-stack nested-KVM harness around the existing ADR-053
  online resize path, keeping production defaults/tokens unchanged. Prove the
  production-default refusal path first: with the gate disabled/token absent,
  online resize is refused typed before journaling/side effects and never
  degrades to a stopped/offline path or enables a UI/CLI verb.
- Exercise the full stack for online resize where the default-off gate permits
  a qualification-only/internal test configuration:
  - CP/BFF admission validation, durable storage growth via stord with matching
    active session/attachment identity, Core durable step evidence, and
    runtime exact disk id/size call without stop/restart/pause/recreate;
  - live storage-grown/device-pending typed partial state
    (`RESIZE_STORAGE_GROWN_DEVICE_PENDING`), same-operation retry revalidating
    stord and retrying only the device step, repeated deterministic failure
    replay, and refusal of conflicting different-size operations;
  - lost-reply/timeout/ambiguous outcome retaining claim without rollback or
    blind resend (`InspectRequired`/outcome-unknown), and restart inspection of
    in-flight online resize;
  - lifecycle race interaction (start/stop/reboot/pause, migration/snapshot/
    stopped-path limits) and stord/nwd/agent restart behavior;
  - guest filesystem procedure and matrix: at minimum Ubuntu 24.04 ext4
    local-raw whole-disk as in Wave 6, plus another guest/filesystem family if
    the lab supports it; record exact `blockdev`/`resize2fs`/capacity/fs
    observations as truthful command outputs rather than universal procedure
    claims; record the already-observed non-zero rescan outputs and automatic
    refresh truthfully.
- If a full-stack live run requires enabling an internal gate in a
  qualification-only build/harness, label it clearly as test-enabled diagnostic
  evidence (not production-default enablement), and separately prove the
  production-default disabled/absent-token refusal live. Do not commit code
  that enables the gate/token or adds UI/CLI/online attach verbs.
- Do not require new production code in L4. For fault/lifecycle edges that
  cannot be fault-injected live, use existing automated coverage and label the
  automated-only coverage separately; if existing coverage is insufficient,
  split a separately disclosed test-only follow-up slice (tests only, no
  production behavior change) after the evidence PR rather than mixing it into
  Wave 7 L4 evidence. Passing unit tests alone is never qualification.
- Update evidence in `docs/evidence/online-disk-resize-1203.md` (dated addendum
  or linked file) with exact commit, artifacts, guest images, commands,
  markers, hashes, pass/fail outcomes, and explicit non-claims. Keep `#1203`
  open if any O3 acceptance item remains unproven.
- Do not expand to O2b online disk attach or O2c live NIC attach
  (`online-volume-attach` / `online-nic-attach` stay default-off/unqualified),
  do not enter ADR-053 O4 enablement, and do not claim guest-universal
  filesystem behavior. High-risk disclosure applies (storage/volume data path,
  lifecycle authority, privilege/stord session changes). No migration.

## 11. Lane L5 — `#1204` B4.1 create-time reservations first-slice planning note

### Existing state and gap

ADR-052
([`052-live-vm-cpu-memory-hotplug-reservations.md`](../specs/adr/052-live-vm-cpu-memory-hotplug-reservations.md))
and the B4 plan
[`2026-12-24-1204-b4-live-compute-implementation-plan.md`](2026-12-24-1204-b4-live-compute-implementation-plan.md)
are merged; implementation is not started. Live CPU/memory hotplug is
high-risk, multi-slice, and blocked by maintainer rulings; tokens/flags stay
false/unadvertised. The B4 plan's own §9 decisions must be ruled before B4.1
merges.

### Scope (docs/planning only)

- Produce a bounded B4.1 first-slice planning note that narrows the merged B4
  plan to the create-time reservation slice only (schema/validation/
  persistence/CH payload/preservation across stop/start/restart/snapshot/
  migration-config construction), explicitly identifying:
  - the exact canonical data model and absent-field byte-compatibility rules,
    strict validation bounds/coherence, and how older agents are fenced
    without adding a public capability token (including the mixed-version
    release-blocking risk);
  - whether any schema/migration is proven necessary or whether existing
    `vms.definition_json`/`vm_spec_json` JSON carriers + `events` suffice
    (JSON/events-first; no slot consumed now);
  - preservation/refusal behavior for reservation-bearing VMs across
    snapshot/restore/migration and stopped/next-boot compute updates, failing
    closed rather than stripping reservations;
  - the precise test matrix and evidence required before B4.2; and
  - the maintainer rulings from B4 plan §9 (explicit zero-headroom/casing/
    `virtio-mem` treatment, old-agent fencing, `ResizeVmRequest` CAS naming,
    partial failure operation state, quota/overcommit charging, migration/
    snapshot support scope, migration slot only if proven necessary).
- Update the B4 plan or add a linked planning note; no production code, proto,
  generated files, migrations, capability flags/tokens, or tests that enable
  live behavior. Record unresolved rulings honestly; do not invent decisions.
- Non-claims: no live compute implementation, no enablement/advertising, no
  guest-online/hotplug/migration/snapshot qualification, no host-RAM
  guarantee, no `#1050` row 7 expansion beyond stopped/next-boot, no row
  closure.

## 12. Lane L6 — maintainer decision checkpoints (`#974`, `#1208`, `#1213`)

No implementation starts for these issues until maintainers record explicit
rulings. A decision-record update in the issue/plan is sufficient for this
lane; approved decisions trigger a separate bounded implementation plan with
migration slots and high-risk disclosure.

- **`#974`:** choose Option A (standard `DeleteVolume` tombstone, recommended
  in
  [`2026-12-24-974-never-materialised-boot-volume-reclamation-plan.md`](2026-12-24-974-never-materialised-boot-volume-reclamation-plan.md))
  or Option B (hard delete), and approve the narrow boot-kind `DeleteVolume`
  authority for Core-managed and legacy nodes. Data-protection high-risk
  disclosure is mandatory. No code before the ruling.
- **`#1208`:** record D1–D8 decisions from
  [`2026-12-24-1208-image-upload-design.md`](2026-12-24-1208-image-upload-design.md):
  BFF-to-stord path, node-local semantics, storage location/backend
  restriction, checksum/size contract, quota/ownership/migration needs,
  legacy tab behavior, proto/tag coordination, and artifact delete/reclaim.
  Only D5 could require a CP migration; reserve the next free slot only if
  chosen.
- **`#1213`:** record the seven decisions in
  [`2026-12-24-1213-iso-cdrom-boot-order-plan.md`](2026-12-24-1213-iso-cdrom-boot-order-plan.md):
  media source/privilege policy, contract naming/read-only semantics,
  boot-order eligibility/direct-kernel behavior, capability-gate policy,
  create-time parity, cloud-init follow-up, and exact Core/CP migration slots.
- No migration slot is reserved now; no code, UI, or capability changes in
  Wave 7 for these issues.

## 13. Lane L7 — optional backlog increments

Only start after L1 and L2 land (or if a separate owner has idle capacity
without touching L1/L2 files). These are optional and must not block the
defect fixes:

- **`#1051` module split (optional):** one narrowly scoped, behavior-preserving
  mechanical extraction from a named oversized module (for example
  `process.rs` or `orchestrator.rs` only if it does not overlap L1/L2 files),
  with no semantic changes, full targeted tests, and a bounded diff. If no
  non-overlapping safe slice exists, defer to a later wave rather than starting
  a broad refactor.
- **`#1050` P7-5/P7-6/P7-7 qualification readiness (optional):** prepare/execute
  lab qualification only where prerequisites are met; rows 5/6 require
  P7-5/P7-6/P7-7 lab qualification and the `#1246` fix before any claim; row 6
  additionally requires operator enablement/runbook disposition and the
  remaining removal-gate decision. Preserve the open status of rows 1, 3, 4, 5,
  6, 8, 9, 10, 15, 16; online tokens stay default-off/unqualified; no
  legacy-authority removal claim. Any evidence is docs/evidence-only unless a
  separately disclosed defect fix is required.
- Design-first/non-lane backlog (`#186`, `#1255`, `#1257`, `#1261`),
  decision/backlog umbrellas (`#1260`, `#1262`), epics/tracking (`#480`,
  `#865`, `#866`, `#869`, `#870`, `#871`, `#872`, `#873`, `#875`, `#1112`,
  `#1193`, `#1244`), and post-stable items (`#1024`, `#1028`) are not Wave 7
  lanes.

## 14. Validation and completion gates

- **L1a implementation:** targeted checks for touched packages
  (`cargo check -p ...`, targeted tests), `cargo clippy -p ... --all-targets --
  -D warnings`, docs checks, pin/checksum installer/preflight tests, then the
  repository gates required before declaring complete (`cargo nextest run
  --workspace --no-fail-fast`, `cargo test --workspace --doc`, workspace
  clippy/build, `make docs-check`). Signed commits with `Refs #1246` (no closing
  keyword); independent review to `NO FINDINGS`.
- **L1b/L2b/L3/L4 evidence lanes:** release-profile nested-KVM harness archived
  outside the repo under `/tmp/opencode/qual-*` per convention; ignored
  temporary test files removed before commit; commands/markers/durations/hashes
  recorded; `make docs-check`/`scripts/check-docs-links.py`; independent
  read-only review to `NO FINDINGS`; signed commits with `Refs #<issue>` and no
  closing keyword.
- **L2 implementation:** targeted tests for `chv-agent-runtime-ch`,
  `chv-webui-bff`, `chv-agent`, and CP migration/repository tests if `0115` is
  used; migration immutability fixture update and lock checks; clippy/fmt;
  full workspace gates before completion. High-risk disclosure mandatory.
- **L5/L6:** documentation/link checks and independent review; no code or
  migration. Decisions recorded truthfully.
- **Global non-claims:** Wave 7 does not enable online resize/attach/NIC,
  live-compute, hugepage support, or migration tokens; does not change
  release/stable status; does not claim qualification without passing live
  evidence; does not close `#1050` rows without evidence; does not qualify
  unsupported profiles/slices; does not modify release branches/tags. Stable
  remains `v0.3.0`, candidate remains `v0.4.0-rc.23`, and no stage/release
  claim is made.
