# CHV Phased Implementation Plan

> **Status: historical roadmap, not a capability claim.** This document records
> sprint-era intent. Delivered/partial statements can lag the code; the
> authoritative supported envelope is
> [`docs/DEPLOYMENT-ARCHITECTURE.md`](docs/DEPLOYMENT-ARCHITECTURE.md) §7 and
> the known boundaries are in §9. Stale entries that were verified against the
> code are corrected inline below.

## Current Status (2026-12-15)

**Actual phase:** early-to-MVP transitioning to stability (`AGENTS.md`). This
section is the current status; the sprint-era plan body below is historical and
is not a capability claim.

**Release line:** [`VERSION`](VERSION) is `0.4.0`. The latest stable release is
`v0.3.0` (2026-10-04). The latest published candidate is `v0.4.0-rc.19`
(published 2026-12-14), but it is **not qualified and is superseded as the
stable base** by the Phase 1 product merges. Its exact-tag real-KVM 6/6 lane
has not run; the fresh-host 4/4 lane passed locally at the tag, not in GitHub
Actions. Its Stage C window is invalidated. `v0.4.0-rc.20` has **not been cut**
and no qualification is claimed for it. **No stable `v0.4.0` has been
published.**

The rc.18 commit count is retained as a dated snapshot: at `c996d9af` on
2026-12-14 `main` was 188 commits past the rc.18 tag, and at `3ab3ff4e` after
#1027 merged it was 190. The delta is post-rc.18 Phase 0 product work
(#1001–#1017 correctness, E04–E07 fixes, installer hardening, and dependency
updates), so `check-rc-drift` fails from rc.18 and the rc.18 window is no
longer operable. The release status page
([`docs/release/current-status.md`](docs/release/current-status.md)) is the
single source of truth for the current candidate and evidence; the
[field-qualification plan](docs/plans/2026-11-05-v0.4.0-field-qualification.md)
records the rc.18 → rc.19 amendment.

The rc.9–rc.19 history below is retained as history and is not a current
candidate claim:

`v0.4.0-rc.10`'s Stage C field window was terminated on 2026-12-02 by a
lifecycle state divergence that does not self-heal
([#798](https://github.com/o3kio/chv/issues/798)). rc.11 carried the fix and
reopened the window, but `pin-project-lite 0.2.18` was yanked
([#803](https://github.com/o3kio/chv/issues/803)). rc.12 carried the one-line
`Cargo.lock` fix and passed its exact-tag real-KVM (6/6) and fresh-host (4/4)
lanes, but its window closed on 2026-12-04 when #815/#816 landed. rc.13
through rc.18 were superseded before completing their windows; rc.9 remains
disqualified by its own §6.4 clean-install drill (the seeded default network
was never materialized because the single-owner gate ran before the VM
attach). See the
[field-qualification plan](docs/plans/2026-11-05-v0.4.0-field-qualification.md)
for the rc.19 amendment.

**Shipped through rc.8:**

- Rust control plane, agent, `chv-stord`, and `chv-nwd`; the qualified install
  path is single-host `.deb` packages or `scripts/install.sh`. RPM is built but
  not exercised end-to-end, and Docker Compose is unsupported.
- VM lifecycle, mTLS node enrollment, RBAC, quotas, audit logging, and
  Prometheus metrics are present; the supported envelope is in
  [`docs/DEPLOYMENT-ARCHITECTURE.md`](docs/DEPLOYMENT-ARCHITECTURE.md) §7 and
  the known boundaries in §9.
- Cloud Hypervisor pinned to v53.0; local-file and LVM storage qualified;
  pause-first (stop-the-world) migration only; no HA.
- rc.8 specifically fixes the rc.7 B8/B9 blockers: nwd can bind the DHCP
  server port, and the bridge-only topology plus last-valid firewall/NAT policy
  are journaled and replayed across an nwd restart. DHCP reservations now
  persist across restart, and durable nwd state is removed by `--wipe` and
  package removal so a clean install cannot replay a previous deployment. No
  API, schema, or storage-format change
  ([rc.8 notes](docs/release/v0.4.0-rc.8-release-notes.md) §2.1).

**Not shipped:** qualified or supported multi-host operation (the mTLS TCP
transport is implemented and lab-exercised under E01, but that evidence makes
no `MULTI-HOST-VERIFIED` claim), backup/restore (hard-fenced,
`501 NOT_IMPLEMENTED`), Volvisor storage
([ADR-028](docs/specs/adr/028-volvisor-storage-orchestration.md) design-only),
HA, live/concurrent-write migration, and qualified iSCSI/Ceph storage (coded,
but `destroy()` refuses).

**Quality baseline (main @ `95e23f8b`):** nextest 3,303 passed / 26 skipped;
Vitest 451; Playwright 66 passed of 69; line coverage 78.97% against the CI
floor of 76%; 43 workspace packages. The package count was re-confirmed on
2026-12-15 with
`cargo metadata --no-deps --format-version 1 | jq '.packages | length'`:
33 packages under `crates/`, six under `cmd/`, and four generated API packages
under `gen/rust/`. The coverage floor and reproducible baseline are recorded in
[`docs/release/PIPELINE.md`](docs/release/PIPELINE.md).

**Remaining before stable `v0.4.0`:**

- Pass the stable-promotion gate in
  [`docs/plans/2026-11-05-v0.4.0-field-qualification.md`](docs/plans/2026-11-05-v0.4.0-field-qualification.md)
  §7: freeze the product, cut `v0.4.0-rc.20` from the frozen tree, pass the
  exact-tag real-KVM (6/6) lane and the exact-tag fresh-host (4/4) lane in
  GitHub Actions on the rc.20 ref, publish its support matrix, then complete a
  fresh 21–30 day field campaign opened by
  a clean rc.20 install, with zero blocker-class defects, an approved field
  report, a support decision, and completion of the second-custodian key
  recovery.
- Complete the operator drills tracked in #738.
- Keep the residual dispositions current: #336 is resolved in this release
  (the JWT-secret fallback was removed in rc.14); #706 is closed but its
  remaining direct-write audit crash window stays disclosed in
  [`audit-log.md`](docs/specs/component/audit-log.md) and
  [`DEPLOYMENT-ARCHITECTURE.md`](docs/DEPLOYMENT-ARCHITECTURE.md) §9; #700
  uses option B for `v0.4.0` (shipped `User=chv` + systemd sandbox) and is
  closed `not_planned`, with option A tracked post-stable in
  [#1028](https://github.com/o3kio/chv/issues/1028). None of these is a fix
  claim.
- Produce a stable-prep delta limited to `docs/` and `CHANGELOG.md`, a signed
  tag, and a support matrix no wider than the evidence.

The "Remaining Work" table at the end of this file is a sprint-era list. The
pre-stable blockers are the four items above.

Based on the comprehensive repository review and existing roadmap, the following is a detailed, phased implementation plan to bring the CHV platform to production readiness.

## Historical Status Summary (Sprint 15)

As of Sprint 15 (PRs 49-52), the platform had transitioned from early-MVP toward stability, but several production-readiness areas remained partial. This sprint-era summary is superseded by [Current Status (2026-12-15)](#current-status-2026-12-15).

**Delivered in recent sprints:**
- Compatibility matrix boot gate (version validation before upgrade)
- mTLS enforcement on storage migration (plaintext rejected)
- Backpressure handling in migration sender
- Drain evacuation path (node drain issues migration requests; full safety still depends on migration gaps below)
- Partition reconnect flush (pending messages flushed on reconnect)
- `chv-nwd` kernel VXLAN/FDB lifecycle work (policy eBPF remains enforcement scope only, not a VXLAN datapath)
- FDB cleanup on VM detach
- VXLAN teardown on topology delete
- MigrationReaper (auto-fails stalled migrations after a no-progress timeout; not a total-runtime cap)
- Circuit breaker on node communication
- Deep health checks (database, agent socket, agent connectivity)
- Hypervisor trait decoupling (`chv-hypervisor-api` crate, `HypervisorAdapter` interface, `chv-agent-core` isolated from Cloud Hypervisor runtime)
- Dev-install teardown & reinstall hardening (SQLite WAL file cleanup, mTLS cert reset on `--wipe`, daemon socket mode `0666`, systemd `StateDirectoryMode=0750`, `0750` directory validation in `cellhv-core-*` crates)

**Known partials that remain production-relevant:**
- Disk migration orchestration is implemented for the qualified pause-first
  path: control-plane phases, reaper, flow control, mTLS, and stord-side
  iterative dirty rounds plus a paused final sync exist
  (`crates/chv-stord-core/src/migration/sender.rs`). Live/concurrent-write
  migration is rejected (#656/#683); the #582 multi-volume convergence-skew
  residual remains disclosed.
- `chv-nwd` scope is kernel VXLAN plus explicit FDB management; eBPF is for policy/rate limiting only and is not the overlay datapath.
- `chv-stord` ships local file, local block/LVM, iSCSI, and Ceph RBD adapters (`crates/chv-stord-backends/src/{local,lvm,iscsi,ceph}.rs`) implementing the `StorageBackend` trait. iSCSI and Ceph adapters are integrated and unit-tested but have not yet been validated against production-grade external arrays/clusters; field hardening (multi-portal failover, RBD locking edge cases, performance tuning) is the remaining work.
- Backup/DR has SQLite pre-migration backup and schema/API surfaces, but still lacks the VM/volume backup execution engine, off-host shipping, restore validation, and operator-run DR automation.

---

## Phase 1: Stability, Bug Fixes & Agent Parity [COMPLETE]

**Goal**: Ensure the foundation is solid, fix failing tests, and replace mock agent implementations with real daemon calls.

### 1.1 UI & Frontend Fixes [COMPLETE]
*   ~~Fix `Ctrl+K` Command Palette Test~~
*   ~~Clean Up Unused CSS~~
*   ~~Fix A11y Warnings~~

### 1.2 Agent Daemon Integration (Testing Mocks & Coverage) [COMPLETE]
*   ~~`chv-stord` and `chv-nwd` Mock Completion~~
*   ~~Implement missing mock logic for storage RPCs~~
*   ~~Implement missing mock logic for network RPCs~~

---

## Phase 2: Feature Completion (Orchestration, Quotas, & Networking) [COMPLETE]

**Goal**: Fulfill the remaining core features outlined in the gap analysis.

### 2.1 Backend / BFF Completion [COMPLETE]
*   ~~Hypervisor Orchestrator Merge (`B5`)~~
*   ~~Quota Enforcement (`B3`)~~
*   ~~Agent API Token Auth (`B10`)~~
*   ~~Metadata Propagation (`A6`)~~

### 2.2 Storage & Network Daemons [PARTIAL]
*   ~~`chv-nwd` Linux Executor (`A8`)~~
*   ~~Storage Pool Provisioning (`B7`)~~
*   ~~Image Import Validation (`B8`)~~
*   **iSCSI and Ceph RBD backends**: coded and unit-tested but unqualified;
    `StorageBackend::destroy` deliberately refuses for both backends, so they
    are not production adapters. Qualification remains open.

---

## Phase 3: Production Readiness & Observability [IN PROGRESS]

**Goal**: Prepare the system for long-term maintainability, backup strategies, and scale.

### 3.1 UI Production Refactor (`U1`, `U6`, `U7`) [PARTIAL]
*   ~~**Component Reorganization**: Reorganized `ui/src/lib/components` into 10 feature-based folders (`vms/`, `nodes/`, `networks/`, `storage/`, `settings/`, `tasks/`, `events/`, `shell/`, `primitives/`, `shared/`) with barrel exports.~~
*   ~~**DataTable Refactoring**: Extracted `Selection`, `Sorting`, and `Visibility` into `shared/datatable/` sub-modules.~~
*   ~~**Overview Logic Extraction**: Extracted `dashboard.ts` helpers and `dashboard.svelte.ts` store; reduced `+page.svelte` from 635 → 292 lines.~~
*   ~~**Tailwind-first Migration**: Design system fully aligned with Tailwind config; `app.css` uses design tokens. Dark mode implemented with `[data-theme="dark"]` tokens.~~
*   **Remaining**: Some components still exceed 300 lines. Re-checked
    2026-12-15: `ui/src/routes/architectures/[id]/+page.svelte` is 767 lines,
    `ui/src/lib/components/vms/VmConsole.svelte` is 520,
    `ui/src/lib/components/shell/SidebarNav.svelte` is 346,
    `ui/src/routes/vms/[id]/+page.svelte` is 425, and
    `ui/src/lib/components/vms/CreateVMModal.svelte` is 334. Full
    Tailwind-first purge of legacy CSS selectors is also not complete.

### 3.2 Backups & Role-Based Access [PARTIAL]
*   **Backup/DR (`B2`)**: **Decision (2026-11-03): fenced, not implemented for
    the pre-production gate.** The backup/restore API and WebUI surface are
    hard-disabled (`501 NOT_IMPLEMENTED`); tenant-data protection is the
    operator's responsibility. Implementing the execution worker, off-host
    artifact shipping, restore validation, retention, and documented DR
    automation remains post-gate work. SQLite pre-migration backup exists, but
    it is not a full Backup/DR system.
*   ~~RBAC Middleware (`B6`)~~: Role-based access on BFF routes implemented.

### 3.3 CI/CD & Deployments (`I3`, `I4`, `I5`, `I6`) [COMPLETE]
*   ~~GitHub Actions~~: CI set up.
*   ~~DB Migration Backups~~: Pre-migration SQLite backup implemented.
*   ~~Nginx Routing~~: WebSocket routing configured.
*   ~~Versioning~~: Release versioning automated via `VERSION` file + Makefile.

### 3.4 Production Gaps (Sprints 11-15) [PARTIAL]
*   **Rolling upgrade orchestration**: **not delivered.** `UpgradeOrchestrator`
    and `SystemdNodeUpgrader` do not exist in the tree; the earlier "delivered"
    entry was stale.
*   ~~Compatibility matrix enforcement~~ (boot gate rejects incompatible versions)
*   ~~mTLS on storage migration~~ (plaintext connections rejected)
*   ~~Backpressure handling~~ (sender throttles based on receiver feedback)
*   **Disk migration dirty sync/final flush**: implemented for the
    pause-first/quiescent-source path (stord iterative dirty rounds and paused
    final sync); live/concurrent-write mode is rejected (#656/#683), with the
    #582 multi-volume skew residual disclosed.
*   **eBPF policy enforcement**: scoped to policy/rate limiting. Kernel VXLAN remains the overlay datapath.
*   ~~FDB cleanup on VM detach~~ (forwarding database entries cleaned)
*   ~~Drain evacuation~~ (Draining state triggers VM migration requests)
*   ~~Partition reconnect flush~~ (agent flushes pending messages on reconnect)
*   ~~VXLAN teardown~~ (delete_topology cleans up VXLAN interfaces)
*   ~~MigrationReaper~~ (background task times out stalled migrations)
*   ~~Circuit breaker~~ (protects against cascading failures in node communication)
*   ~~Deep health checks~~ (component-level: database, agent socket, agent connectivity)

---

## Success Criteria
1.  ~~All Playwright E2E tests pass reliably.~~
2.  ~~`svelte-check` reports 0 errors and 0 warnings.~~
3.  ~~All `unimplemented!()` stubs in the agent `reconcile.rs` are replaced with real daemon clients.~~
4.  ~~No `BffError::NotImplemented` returned from any frontend API call.~~
5.  CI pipeline is green; automated Backup/DR execution is **PARTIAL** and limited to SQLite pre-migration backup today.
6.  All production-gap items (P0, P1) resolved — **PARTIAL**. Dirty sync and
    final flush exist for pause-first migration; stable promotion is still
    gated on field qualification, not on that item.

## Remaining Work

This table is sprint-era. Current pre-stable blockers are listed under
[Current Status (2026-12-15)](#current-status-2026-12-15).

| Area | Item | Priority |
|------|------|----------|
| UI | Tailwind-first migration | P2 |
| UI | Command palette | P2 |
| Backend | Backup/DR job implementation | P2 |
| Backend | Pause-first migration convergence residual (#582) | P2 |
| Backend | Qualification of coded iSCSI/Ceph adapters (`destroy()` unimplemented) | P2 |
| UI | DataTable / Overview refactor | P3 |
