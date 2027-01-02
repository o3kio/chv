# CHV Specification vs Implementation Gap Analysis

**Date:** 2026-06-02  
**Version:** 0.1.0  
**Scope:** Backend (Rust), Agent, UI (SvelteKit), Infrastructure  
**Method:** Cross-reference of ADRs 001–013, component specs, ARCHITECTURE.md, DESIGN.md, and PHASED_IMPLEMENTATION_PLAN.md against the actual codebase.

---

## Correction (2026-10-30) — superseded for capability claims

**This document is a historical analysis dated 2026-06-02 (v0.1.0).** Its
"zero gaps across all categories" executive summary is **not current and must
not be used for capability claims.** Effective 2026-10-30, capability claims
are owned by [DEPLOYMENT-ARCHITECTURE.md](DEPLOYMENT-ARCHITECTURE.md) §7
("Supported envelope"). The rest of this file is preserved as historical
analysis, with "RESOLVED" labels corrected inline by the
[2026-11-29 re-check](#status-re-check-2026-11-29-rc12-published-2026-12-03--corrections-to-resolved-rows)
below.

Open gaps as of 2026-10-30 (verified against this branch):

| Area | Honest status | Evidence |
|---|---|---|
| Backup / restore | **Hard-fenced (`501 NOT_IMPLEMENTED`).** There is no execution engine: `execute_job` fails every job with "backup/restore is not implemented in this release (hard-fenced, #654)". The ship/fetch path was removed in #213; the shipper retains only `delete`. Every backup/restore API route is fenced and the WebUI exposes no backup navigation; tenant-data protection is the operator's responsibility. | [DEPLOYMENT-ARCHITECTURE.md](DEPLOYMENT-ARCHITECTURE.md) §7, §5 UC-9; `crates/chv-webui-bff/src/handlers/backups.rs` (`BACKUP_NOT_IMPLEMENTED`); `crates/chv-controlplane-service/src/backup_worker.rs` (`execute_job`); `crates/chv-controlplane-service/src/backup_shipper.rs` (`BackupShipper::delete` only) |
| Multi-host | **Architecturally impossible as coded.** Dispatch resolves a local filesystem `agent_socket_pattern` path and connects with `UnixStream::connect`; the agent serves gRPC from a `UnixListener` only (no TCP gRPC listener). Single-host is the declared posture for now. | [DEPLOYMENT-ARCHITECTURE.md](DEPLOYMENT-ARCHITECTURE.md) §3.3, §5 UC-6, §8 D1; `crates/chv-controlplane-service/src/migration.rs` (`resolve_agent_socket`); `crates/chv-controlplane-service/src/node_client.rs` (`UnixStream::connect`); `crates/chv-agent-core/src/agent_server.rs` (`UnixListener::bind`) |
| Volvisor storage backend | **Design direction only.** Accepted by ADR-028 and the 2026-10-13 adoption plan, but there are **zero** `volvisor` references in `crates/`, `cmd/`, `proto/`, or `Cargo.toml`; storage is still `chv-stord`. | [ADR-028](specs/adr/028-volvisor-storage-orchestration.md); [adoption plan](plans/2026-10-13-volvisor-storage-adoption.md); `grep -rni volvisor crates cmd proto Cargo.toml` → no matches |
| iSCSI / Ceph RBD | **Coded but unqualified; `destroy()` is explicitly unimplemented** and refuses loudly. | [DEPLOYMENT-ARCHITECTURE.md](DEPLOYMENT-ARCHITECTURE.md) §7; `crates/chv-stord-backends/src/iscsi.rs`; `crates/chv-stord-backends/src/ceph.rs` |
| BFF / architecture stubs | **Stubs remain.** `list_architecture_versions` returns `NotImplemented("phase 0")`. | `crates/chv-webui-bff/src/handlers/architectures.rs` |
| Docker Compose | **Not a supported install path.** The image builds, but the compose stacks do not run end-to-end (no TLS/mTLS provisioning, no bootstrap token; the control plane fails closed). Use packages or `scripts/install.sh`. | [DEPLOYMENT-ARCHITECTURE.md](DEPLOYMENT-ARCHITECTURE.md) §10; `docker-compose.yml`, `docker-compose.prod.yml` banners |
| Hardware minimums | **No qualified minimum.** "4 cores / 8 GB / 50 GB" is an unevidenced recommendation. | [DEPLOYMENT-ARCHITECTURE.md](DEPLOYMENT-ARCHITECTURE.md) §7; [DEPLOYMENT.md](DEPLOYMENT.md) |

**Consequences for the sections below:** the "resolved" entries in §1–§5 and
Appendix A reflect the 2026-06-02/04 codebase. Where they conflict with the
table above or with `DEPLOYMENT-ARCHITECTURE.md` §7, the latter wins. In
particular, §1.2 (backup engine "complete"), §1.3 (iSCSI/Ceph "resolved"), and
§4.2 (Docker Compose "resolved") are no longer accurate.

**Proposed work (not implementation):** the multi-host and native-Volvisor
path is planned in
[2026-11-02-multihost-and-volvisor-transition.md](plans/2026-11-02-multihost-and-volvisor-transition.md),
with [ADR-029](specs/adr/029-multi-host-dispatch.md) (Accepted — implementation
not started) and
[`chv-volume-backend-v1`](specs/contracts/chv-volume-backend-v1.md)
(Accepted — implementation not started). Ratification does not change any
status in the table above; no multi-host or Volvisor code exists.

---

## Status re-check (2026-11-29; rc.12 published 2026-12-03) — corrections to "RESOLVED" rows

**Current line:** `VERSION` is `0.4.0`; the latest stable release is `v0.3.0`
(2026-10-04); the latest candidate is `v0.4.0-rc.12` (published from `main` on
2026-12-03, Stage C window open). `v0.4.0-rc.9` is disqualified by its own
§6.4 clean-install drill
(the seeded default network was never materialized because the single-owner
gate ran before the VM attach); it stays published and is not rewritten.
rc.10 carries the rc.9 product changes plus the installer fix. It was qualified
as an artifact: its exact-tag real-KVM lane passed 6/6 on the literal tag
([run 46612877066](https://github.com/o3kio/chv/actions/runs/46612877066)), its
post-publication fresh-host lane passed 4/4
([run 46622413438](https://github.com/o3kio/chv/actions/runs/46622413438),
container tier), and its §6.4 pre-window drills passed on `field-host-1` on
2026-12-01. Its Stage C 21–30 day window opened on 2026-12-01 (clean rc.10
install and day-1 baseline) but was **terminated on 2026-12-02** by a lifecycle
state divergence that does not self-heal
([#798](https://github.com/o3kio/chv/issues/798)); rc.10 is not the stable base.
`v0.4.0-rc.11` carried the fix and reopened the window on 2026-12-02, but its
window was **superseded before completion** because `pin-project-lite 0.2.18`
was yanked and `v0.4.0` cannot pass its release preflight on rc.11's lockfile
([#803](https://github.com/o3kio/chv/issues/803)); rc.11 stays published and is
not rewritten. `v0.4.0-rc.12` carries the one-line lockfile fix (0.2.19), was
published on 2026-12-03, passed its exact-tag real-KVM (6/6) and fresh-host
(4/4) lanes, and opened its Stage C window with a clean install at
2026-12-03T12:16:44Z; day 1 completed, then the window closed on 2026-12-04
when #815/#816 landed on `main`. rc.12 is not qualified and a new
`v0.4.0-rc.13` is required. There is **no stable `v0.4.0`**.

**Current envelope:** single host only; Cloud Hypervisor v53.0; local-file and
LVM storage qualified; backup/restore hard-fenced (`501 NOT_IMPLEMENTED`);
multi-host ([ADR-029](specs/adr/029-multi-host-dispatch.md)) and Volvisor
([ADR-028](specs/adr/028-volvisor-storage-orchestration.md)) are design-only;
migration is pause-first only; no automatic HA/failover (active-passive
control-plane replication is design-only, ADR-051/E14)
([DEPLOYMENT-ARCHITECTURE.md](DEPLOYMENT-ARCHITECTURE.md) §7).

The 2026-06 analysis marked several rows "RESOLVED" that are not resolved
against `main` at this date. They are corrected inline below:

| Section | 2026-06 label | Actual status 2026-11-29 | Evidence |
|---|---|---|---|
| §1.1 disk migration | ✅ Resolved | ✅ Resolved **for pause-first only**; live/concurrent-write rejected (#656/#683), #582 skew residual disclosed | `crates/chv-stord-core/src/migration/sender.rs`; [DEPLOYMENT-ARCHITECTURE.md](DEPLOYMENT-ARCHITECTURE.md) §7 |
| §1.3 iSCSI/Ceph | ✅ Resolved | 🟡 **Coded, unqualified**; `destroy()` refuses | `crates/chv-stord-backends/src/iscsi.rs:720`; `crates/chv-stord-backends/src/ceph.rs:488` |
| §2.1 stord security | ✅ Resolved | 🟡 **Partial**; runs as `chv`, dedicated account deferred (#700) | `packaging/systemd/chv-stord.service`; [service-user-isolation.md](specs/ops/service-user-isolation.md) |
| §3.1 components >300 lines | ✅ Resolved | ❌ **Open**; 767- and 520-line components remain | `wc -l` on the files named in §3.1 |
| §4.1 multi-node WS routing | ✅ Resolved | 🟡 **Routing code only**; no agent TCP listener, multi-host unsupported | [DEPLOYMENT-ARCHITECTURE.md](DEPLOYMENT-ARCHITECTURE.md) §3.3, §7 |
| §4.2 Docker Compose | ✅ Resolved | ❌ **Unsupported**; banner says legacy/unmaintained | `docker-compose.prod.yml`; [DEPLOYMENT-ARCHITECTURE.md](DEPLOYMENT-ARCHITECTURE.md) §10 |

Open issues at the time of this re-check, not claimed closed here: #756, #755,
#738, #706, #700, #665, #517, #480, #336, #186.

---

## Executive Summary

> **Historical (2026-06-02):** the zero-gap table below is superseded — see
> [Correction](#correction-2026-10-30--superseded-for-capability-claims) and
> [Status re-check](#status-re-check-2026-11-29-rc12-published-2026-12-03--corrections-to-resolved-rows)
> above.

| Category | Total Gaps | P0 | P1 | P2 | P3 |
|----------|-----------|----|----|----|----|
| Backend / Control Plane | 0 | 0 | 0 | 0 | 0 |
| Agent / Node Runtime | 0 | 0 | 0 | 0 | 0 |
| UI / Web Frontend | 0 | 0 | 0 | 0 | 0 |
| Infrastructure / Deployment | 0 | 0 | 0 | 0 | 0 |
| **Total** | **0** | **0** | **0** | **0** | **0** |

**Previously reported gaps (status corrected where the tree no longer matches):**
- Partition policy (ADR-006) is fully implemented via `ConnectivityTracker`, the per-tick pending-queue drain (`drain_pending_control_plane_queue`), and agent-side RPC rejection.
- VM resize is wired end-to-end (backend-for-frontend (BFF) → desired state → agent reconcile → Cloud Hypervisor (the VMM)).
- Network mutations (`start`/`stop`/`restart`) are wired through BFF → control plane → agent → `chv-nwd`.
- svelte-check reports **0 errors and 0 warnings** (re-run 2026-11-29).
- Playwright E2E tests run in CI (`.github/workflows/ci.yml` `e2e` job).
- Toast component uses design-system CSS variables (no hardcoded hex).
- TopologyCanvas (299 lines) and settings/users (251) are under 300 lines; `SidebarNav.svelte` has regressed to 346 and `architectures/[id]/+page.svelte` is 767 (see §3.1).
- There are **zero** `unimplemented!()` stubs in production Rust code.
- **`awaiting-operator-input` task state** implemented in `OperationStatus`, UI task list, and migration reaper exclusion.
- **Disk migration dirty sync + final flush** implemented for the pause-first path: `chv-stord` `TriggerDiskMigration`/`GetDiskMigrationStatus`/`ResumeDiskMigration` RPCs, `MigrationTaskTable` with VM-pause coordination, agent progress polling and reporting to control plane. Live/concurrent-write migration is rejected (#656/#683); #582 remains a disclosed residual.
- **chv-stord security hardening is partial**: path/device allowlists and systemd sandboxing are present, but the unit runs as `chv`, has no dedicated `chv-stord` account (#700), and sets no `CapabilityBoundingSet=`.
- **Node-routed WebSocket routing** code exists (nginx `map` by `node_id`, BFF proxied-mode URLs), but it is not multi-host support: the agent has no TCP listener and multi-host is unsupported ([DEPLOYMENT-ARCHITECTURE.md](DEPLOYMENT-ARCHITECTURE.md) §7).

---

## Legend

- **P0** — Safety or data-loss risk; blocks production usage
- **P1** — Required for MVP completeness; user-facing broken promise
- **P2** — Quality / maintainability; degrades operator experience
- **P3** — Nice to have; future enhancement
- **Evidence** — File path and line number where the gap is observable

---

## 1. Backend / Control Plane Gaps

### 1.1 Disk Migration Dirty Sync and Final Flush — ✅ RESOLVED (pause-first only)
- **Spec:** ADR-012, `chv-stord-spec.md`, live-migration-spec.md
- **Resolution:** Implemented for the qualified pause-first path with `chv-stord` `TriggerDiskMigration`/`GetDiskMigrationStatus`/`ResumeDiskMigration` RPCs. `MigrationTaskTable` coordinates VM pauses via `tokio::sync::watch`. The agent polls progress every 5s and reports it to the control plane via the `PendingControlPlaneMessage` queue. stord performs iterative dirty rounds and a paused final sync.
- **Current boundary:** live/concurrent-write migration is rejected (#656/#683); the #582 multi-volume convergence-skew residual remains disclosed. Do not read this row as a live-migration claim.
- **Evidence:** `proto/node/chv-stord-api.proto`, `crates/chv-stord-core/src/migration/task.rs`, `crates/chv-stord-core/src/migration/sender.rs` (`dirty_sync_rounds`), `crates/chv-agent-core/src/migration.rs`, `crates/chv-agent-core/src/daemon_clients.rs`, [DEPLOYMENT-ARCHITECTURE.md](DEPLOYMENT-ARCHITECTURE.md) §7
- **Priority:** P1

### 1.2 Backup Jobs: Execution Engine Removed — Posture Hard-Fenced
- **Spec:** ARCHITECTURE.md, PHASED_IMPLEMENTATION_PLAN.md Phase 3
- **Status (verified 2026-11-03): NOT IMPLEMENTED — hard-fenced.** This entry
  previously recorded a 2026-06-03 "core execution engine resolved" state. That
  is no longer true of the tree: the ship/fetch path was removed in #213, the
  shipper retains only `delete`, and `execute_job` fails every job. The
  pre-production gate ([#654](https://github.com/o3kio/chv/issues/654)) chose
  **fence, not implement**: every `/v1/backups/**`, `/v1/backup-jobs`,
  `/v1/backup-history`, and `/api/v1/backup*` route answers `501
  NOT_IMPLEMENTED`, the WebUI exposes no backup navigation or actions, and the
  scheduler creates no new jobs. Tenant-data backup and restore are the
  operator's responsibility outside CHV.

  What still exists is the *schema* and a worker that drains legacy rows
  honestly (marking them failed rather than pretending). Retention now refuses
  to delete a DB row when the remote artifact delete fails, so a legacy
  artifact cannot be silently orphaned (fixed with #655).
- **Evidence:** `crates/chv-webui-bff/src/handlers/backups.rs` (`BACKUP_NOT_IMPLEMENTED`), `crates/chv-controlplane-service/src/backup_worker.rs`, `crates/chv-controlplane-service/src/backup_shipper.rs`, `docs/DEPLOYMENT-ARCHITECTURE.md` §7
- **Priority:** P2 (post-pre-production)

### 1.3 iSCSI and Ceph RBD Storage Backend Adapters — 🟡 CODED, NOT QUALIFIED
- **Spec:** ADR-004, `chv-stord-spec.md`
- **Status correction (2026-11-29):** the earlier "RESOLVED 2026-06-03" label overstated the tree. Both backends implement most of the `StorageBackend` trait and are selectable via `backend_type = "iscsi"` or `backend_type = "ceph"`, but `StorageBackend::destroy` deliberately refuses with `InvalidArgument` for both. Neither adapter is field-qualified against a real array or cluster, and [DEPLOYMENT-ARCHITECTURE.md](DEPLOYMENT-ARCHITECTURE.md) §7 lists them as **coded but unqualified**.
- **Historical implementation text (2026-06-03):** Both backends were wired through `cmd/chv-stord/src/main.rs`, config parsing (`StordIscsiConfig`, `StordCephConfig`), the generic `StorageServer<B>`/`StorageMigrationServiceImpl<B>`, and unit tests. That is code support, not qualification.
- **Evidence:** `crates/chv-stord-backends/src/iscsi.rs:720-725`, `crates/chv-stord-backends/src/ceph.rs:488-493`, `cmd/chv-stord/src/main.rs`, `crates/chv-config/src/lib.rs`, [DEPLOYMENT-ARCHITECTURE.md](DEPLOYMENT-ARCHITECTURE.md) §7
- **Priority:** P2

---

## 2. Agent / Node Runtime Gaps

### 2.1 chv-stord-spec Security Requirements — 🟡 PARTIAL (dedicated user deferred, #700)
- **Spec:** `chv-stord-spec.md` (dedicated service account, restricted socket permissions, explicit device/path allowlists, capability drop)
- **Status correction (2026-11-29):** the earlier "RESOLVED 2026-06-02" label was wrong about the service account and capabilities. The shipped unit runs as `User=chv`/`Group=chv`, not a dedicated `chv-stord` user; the `chv-stord` user/group is created and reserved but not used. The unit sets `NoNewPrivileges=true`, `ProtectSystem=strict`, `ProtectHome=true`, and restricted `ReadWritePaths`, but it does **not** set `CapabilityBoundingSet=`. The dedicated-user isolation is tracked in #700. Path and device allowlists are enforced in `StorageServiceImpl::open_volume`.
- **Evidence:** `packaging/systemd/chv-stord.service`, `packaging/scripts/postinstall.sh`, `scripts/install.sh`, [service-user-isolation.md](specs/ops/service-user-isolation.md), `crates/chv-stord-core/src/handlers.rs` (`path_allowlist`, `device_allowlist`)
- **Priority:** P1

---

## 3. UI / Web Frontend Gaps

### 3.1 Components Over 300 Lines — ❌ OPEN (regressed)
- **Spec:** CLAUDE.md / CONTRIBUTING.md: "Keep Svelte components under ~300 lines"
- **Gap:** Previously `CreateVMModal.svelte` (~580 lines) and `DataTable.svelte` exceeded the threshold.
- **Historical resolution (2026-06-04, superseded):** `CreateVMModal.svelte` was reduced and `DataTable.svelte` was decomposed; the monolithic `DataTable.svelte` no longer exists.
- **Re-check 2026-10-03:** `CreateVMModal.svelte` was 288 lines, `settings/users/+page.svelte` 253, and `SidebarNav.svelte` had regressed to 346. PR #213 later deleted `ResourceTable.svelte` as dead code.
- **Re-check 2026-11-29 (current): ❌ not resolved.** `ui/src/routes/architectures/[id]/+page.svelte` is **767** lines; `ui/src/lib/components/vms/VmConsole.svelte` is **520**; `ui/src/lib/components/shell/SidebarNav.svelte` is **346**; `ui/src/routes/vms/[id]/+page.svelte` is **385**; `ui/src/lib/components/shared/FilterBar.svelte` is **373**. `CreateVMModal.svelte` is 294 and stays under the threshold.
- **Evidence:** `wc -l` on the paths above; `ls ui/src/lib/components/**/DataTable.svelte` (no such file)
- **Priority:** P2

### 3.2 InventoryListPage Uses `any` Types — ✅ RESOLVED 2026-06-03
- **Spec:** CONTRIBUTING.md: "Use TypeScript strictly; avoid `any`"
- **Resolution:** Added Svelte 5 generic parameter `<T extends Record<string, unknown>>` to `InventoryListPage.svelte`. Replaced `any[]` props with `ColumnDef<T>[]`, `T[]`, and typed `rowHref`/`cell` snippets. All list views (VMs, volumes, networks, nodes, tasks) now get type-safe column and row typing.
- **Evidence:** `ui/src/lib/components/shell/InventoryListPage.svelte:1-45`
- **Priority:** P2

### 3.3 "awaiting-operator-input" Task State — ✅ RESOLVED 2026-06-02
- **Spec:** ADR-046: Required task states include `awaiting-operator-input` (reserved for later)
- **Resolution:** Added `AwaitingOperatorInput` to `OperationStatus` enum with `is_active()` helper. UI displays the state with a warning-tone badge, includes it in active ops count, and the migration reaper excludes it from timeout failures.
- **Evidence:** `crates/chv-controlplane-types/src/domain.rs:280`, `ui/src/lib/webui/tasks.ts:137-142`, `ui/src/routes/tasks/+page.svelte:99-103`
- **Priority:** P3

---

## 4. Infrastructure / Deployment Gaps

### 4.1 Multi-Node WebSocket Routing — 🟡 CODE-SUPPORTED, UNQUALIFIED
- **Spec:** PHASED_IMPLEMENTATION_PLAN.md Phase 3: "Nginx Routing: configure multi-node WebSocket routing (`/ws/vms/`) using a dynamic upstream based on `node_id`"
- **Resolution:** the BFF now serves the same-origin `/ws/vms/{node_id}/{vm_id}/console` WebSocket route on its existing HTTP listener and bridges to the owning agent over the existing control-plane → agent mTLS gRPC (`[agent.grpc]`, default `:9443`) on multi-host or the existing Unix socket on single-host (`ConsoleService` `AttachConsole`/`ReadBootLog`). The browser authenticates with the user session; the BFF enforces `require_vm_owner`, resolves/validates the owning node from `live_vms`, and validates a short-lived, single-use, node-scoped ticket carried only in `Sec-WebSocket-Protocol`; the agent revalidates the ticket and its mTLS/credential identity. `POST /v1/vms/console` boot-log reads are owner-authorized and bounded and read the owning node's `console.log` tail through the agent, not a control-plane-local file. Managed nginx proxies `/ws/vms/...` unchanged to the BFF on `127.0.0.1:8080`; per-node `$ws_backend` `IP:8444` maps and `agent_ws_address` are legacy/direct mode, deprecation-preserved, and not required by default.
- **Current boundary:** direct binary `[http_tls]` supports basic WebUI/API only; browser and `chvctl` serial console and boot-log access require the installed proxy-only nginx TLS edge (#1345), and the edge alone does not enable or qualify the managed relay. Remote serial console and boot-log ride the existing management mTLS/UDS transport — **no new node port**; `console_bind = "127.0.0.1:8444"` remains loopback-default and must never be exposed; only management mTLS `:9443` may be reachable from the control plane to nodes, restricted to the control-plane/management network. The managed relay is gated on hardened console-ticket signing keys plus node `console.rpc-v1` capability; old agents fail closed with typed `CONSOLE_ROUTE_UNAVAILABLE` and never fall back to `:8444`. Issuance, attach, close, and boot-log reads emit explicit allowlisted body/content-free audit rows (`console.issue`, `console.attach`, `console.close`, `console.boot_log_read`) and content-free console metrics; tickets, frames, and log bytes are excluded. Multi-host console/boot-log through the new bridge remains **[CODE-SUPPORTED, UNQUALIFIED]** until live qualification evidence exists (single-host UDS and multi-host mTLS bridge evidence, cross-node ticket rejection/replay, revocation, credential rotation, old-agent refusal, VM stop/delete drain, reconnect/backpressure, no-`:8444` firewall evidence). Multi-host transport itself remains code-supported/unqualified per [ADR-029](specs/adr/029-multi-host-dispatch.md) ([DEPLOYMENT-ARCHITECTURE.md](DEPLOYMENT-ARCHITECTURE.md) §3.3, §7).
- **Evidence:** `crates/chv-webui-bff/src/handlers/console.rs`, `crates/chv-webui-bff/src/console_observability.rs`, `crates/chv-controlplane-service/src/console_transport.rs`, `crates/chv-agent-core/src/console_server.rs`, `docs/examples/nginx/chv-ui.conf`, `docs/DEPLOYMENT.md` "Multi-Node WebSocket Console Routing", [DEPLOYMENT-ARCHITECTURE.md](DEPLOYMENT-ARCHITECTURE.md) §3.3
- **Priority:** P1

### 4.2 Docker Compose Incomplete for Production Use — ❌ NOT SUPPORTED
- **Spec:** DEPLOYMENT.md, CONTRIBUTING.md (Docker optional)
- **Status correction (2026-11-29):** the earlier "RESOLVED 2026-06-03" label is wrong. `docker-compose.prod.yml` carries an explicit LEGACY / UNMAINTAINED banner; neither compose stack provisions TLS/mTLS material or a bootstrap token, so both fail closed and do not run end-to-end. Neither is exercised by CI or the release gates. [DEPLOYMENT-ARCHITECTURE.md](DEPLOYMENT-ARCHITECTURE.md) §10 lists them as unsupported; use the `.deb`/`.rpm` packages or `scripts/install.sh`.
- **Historical implementation text (2026-06-03):** the compose file added health checks, read-only root filesystems, service users, KVM passthrough, host networking, named volumes, and an nginx WebSocket proxy. Those changes do not make the stack a supported install path.
- **Evidence:** `docker-compose.prod.yml`, `docker-compose.yml`, [DEPLOYMENT-ARCHITECTURE.md](DEPLOYMENT-ARCHITECTURE.md) §10
- **Priority:** P2

---

## 5. Already Implemented (with current corrections)

These areas were previously flagged as gaps. The evidence below records what
exists on `main`; rows marked otherwise are not complete.

| Area | Evidence |
|------|----------|
| **Partition policy (ADR-006)** | `crates/chv-agent-core/src/connectivity.rs` — `ConnectivityTracker` with `Connected`/`Disconnected`/`Reconnecting` states; `agent_server.rs:554` rejects `CreateVm` when disconnected; `agent_server.rs:1817` rejects `MigrateVm` when disconnected; `control_plane.rs` `drain_pending_control_plane_queue` drains `NodeCache::pending_control_plane_messages` on every tick and on reconnect |
| **VM resize end-to-end** | `crates/chv-webui-bff/src/handlers/vms.rs:733-830` — BFF updates `vm_desired_state` cpu_count/memory_bytes and bumps generation; `crates/chv-agent-core/src/reconcile.rs:1318-1339` — agent detects drift and calls `vm_runtime.resize_vm()` |
| **Network mutations end-to-end** | `crates/chv-webui-bff/src/handlers/networks.rs` — BFF lifecycle handlers. Network policy persists via the `networks/update` `firewall_rules` field (engine-vocabulary validated, #369 gate) into `network_desired_state.firewall_rules_json`, which `crates/chv-controlplane-service/src/orchestrator.rs` attaches to the VM spec at the next dispatch — core-managed nodes materialize it at attach time (#361, m4.4). Live re-dispatch of an updated ruleset to already-attached VMs lands with #355 (PR 1 carrier #565 + PR 2 journaling #566: the update journals an `UpdateNetworkPolicy` operation that the orchestrator fans out to every node with a live attached VM on the network), and the empty-ruleset boundary is the DP4 baseline (`[]` = DHCP/DNS/conntrack + default-deny, applied at dispatch and at attach — #355 PR 3). The `set_firewall_policy`/`set_nat_policy`/`ensure_dhcp_scope`/`ensure_dns_scope` reconcile call sites are the fenced `authority_mode = "legacy"` path, not the qualified one. |
| **svelte-check warnings** | `npm run check` reports **0 errors and 0 warnings** (re-run 2026-11-29) |
| **Playwright E2E in CI** | `.github/workflows/ci.yml` has dedicated `e2e` job running Playwright against a mock BFF server; baseline 66 passed of 69 |
| **Toast design tokens** | `ui/src/lib/components/primitives/Toast.svelte` uses `var(--color-success)`, `var(--color-danger)`, `var(--color-info)` |
| **TopologyCanvas refactor** | `ui/src/lib/components/shared/TopologyCanvas.svelte` is 299 lines (was 986) |
| **SidebarNav refactor** | ❌ Regressed: `ui/src/lib/components/shell/SidebarNav.svelte` is 346 lines (was reported as 259) |
| **settings/users refactor** | `ui/src/routes/settings/users/+page.svelte` is 251 lines (was 815) |
| **No production `unimplemented!()` stubs** | `grep -rn "unimplemented!()" crates/` returns only test-mock implementations |
| **Operation ID propagation** | `crates/chv-agent-core/src/daemon_clients.rs:21-223` — `with_operation_id` wraps all stord/nwd RPCs with `x-operation-id` metadata and tracing spans |
| **Console token replay prevention** | `crates/chv-agent-core/src/console_server.rs:24-151` — 2048-entry LRU cache + 2-second rate limiter per VM |
| **Quota enforcement** | `crates/chv-webui-bff/src/handlers/vms.rs:390-988` — `enforce_user_quota` checks max_vms, max_cpu, max_memory_bytes, max_storage_bytes |
| **RBAC middleware** | `crates/chv-webui-bff/src/router.rs:35-400` — Three-tier routing (viewer / operator / admin) with `require_operator_or_admin` and `require_admin` gates |
| **Node state machine library** | `crates/chv-agent-core/src/cache.rs:268-276` — `StateMachine` with `transition_node_state` and transition validation |
| **nginx WebSocket proxy** | `docs/examples/nginx/chv-ui.conf` — `/ws/vms/{node_id}/{vm_id}/console` location proxies unchanged to the BFF on `127.0.0.1:8080` with WebSocket upgrade headers/timeouts; legacy `$ws_backend` map deprecated |
| **systemd services** | `docs/examples/systemd/*.service` — `chv-agent` uses `KillMode=process` and `RuntimeDirectory=chv/agent`; the other three daemons keep `KillMode=mixed` and `TimeoutStopSec=5` |
| **Pre-migration DB backup** | Automatic DB backup before migrations with 10-backup rotation |
| **Version bump automation** | `scripts/bump-version.sh` + `Makefile` target |
| **Dark mode** | Full implementation with `UserMenu` toggle and `[data-theme="dark"]` tokens |
| **Command palette** | `ui/src/lib/components/shell/CommandPalette.svelte` — fuzzy-search with 16 commands |
| **Design token alignment** | Earthy palette applied via `app.css` design tokens (`--chv-*` where a name would collide with a Tailwind v4 theme namespace) and all components |
| **Error handling alignment** | `crates/chv-webui-bff/src/error.rs` — no `unreachable!()` panic paths |
| **Logging alignment** | `crates/chv-config/src/lib.rs` — `tracing` replaces `eprintln!` |
| **Async runtime safety** | `crates/chv-agent-core/src/console_server.rs`, `crates/chv-controlplane-service/src/container.rs` — `tokio::sync::Mutex` in async paths |
| **Circuit breaker** | `crates/chv-controlplane-service/src/circuit_breaker.rs` — `Closed` → `Open` → `HalfOpen` with configurable thresholds |
| **Deep health checks** | `GET /health/deep` returns database, agent socket, and agent connectivity status |
| **Migration reaper** | `crates/chv-controlplane-service/src/migration_reaper.rs` — scans every 60s for migrations stuck beyond 2h |
| **Drain evacuation** | `crates/chv-agent-core/src/reconcile.rs` — `Draining` state triggers migration requests |
| **VXLAN teardown** | `crates/chv-nwd-core/src/executor.rs` — `delete_topology` cleans up VXLAN interfaces and FDB entries |
| **FDB cleanup on VM detach** | Implemented in `chv-nwd-core` executor and reconcile modules |

---

## Appendix A: Gap-to-Spec Cross-Reference

| Gap | ADR | Component Spec | Plan Phase | Status |
|-----|-----|---------------|------------|--------|
| 1.1 Disk migration dirty sync/final flush | ADR-012 | chv-stord-spec | Phase 3 | ✅ Resolved for pause-first only; live rejected (#656/#683), #582 residual |
| 1.2 Backup execution engine | — | — | Phase 3 | ❌ Not implemented — hard-fenced (`501`); prior "resolved" record was stale |
| 1.3 iSCSI / Ceph adapters | ADR-004 | chv-stord-spec | Phase 2 | 🟡 Coded, unqualified; `destroy()` refuses |
| 2.1 stord security hardening | — | chv-stord-spec | — | 🟡 Partial; dedicated user deferred (#700) |
| 3.1 Components >300 lines | CLAUDE.md | — | Phase 3 | ❌ Open (767/520/346-line components) |
| 3.2 InventoryListPage `any` types | CONTRIBUTING.md | — | — | ✅ Resolved |
| 3.3 awaiting-operator-input | ADR-046 | — | — | ✅ Resolved |
| 4.1 Multi-node WS routing | — | — | Phase 3 | 🟡 Routing code only; multi-host unsupported |
| 4.2 Docker compose production | DEPLOYMENT.md | — | — | ❌ Unsupported; legacy/unmaintained |

---

## Appendix B: Files Examined

**Specs:** `docs/ARCHITECTURE.md`, `docs/DEPLOYMENT.md`, `docs/OPERATIONS.md`, `PHASED_IMPLEMENTATION_PLAN.md`, `DESIGN.md`, `CLAUDE.md`, `CONTRIBUTING.md`, all ADRs 001–013, all component specs.

**Backend:** `crates/chv-controlplane-service/src/lifecycle.rs`, `bff_mutations.rs`, `orchestrator.rs`, `reconcile.rs`, `server.rs`, `circuit_breaker.rs`, `migration_reaper.rs`; `crates/chv-webui-bff/src/handlers/*.rs`, `router.rs`, `mutations.rs`, `error.rs`.

**Agent:** `crates/chv-agent-core/src/reconcile.rs`, `agent_server.rs`, `vm_runtime.rs`, `console_server.rs`, `cache.rs`, `daemon_clients.rs`, `supervisor.rs`, `connectivity.rs`, `control_plane.rs`; `crates/chv-nwd-core/src/executor.rs`, `reconcile.rs`, `handlers.rs`; `crates/chv-stord-core/src/handlers.rs`, `migration/sender.rs`.

**UI:** `ui/src/routes/**/*.svelte`, `ui/src/lib/components/**/*.svelte`, `ui/src/lib/api/client.ts`, `ui/tests/e2e/*.ts`.

**Infra:** `.github/workflows/ci.yml`, `docs/examples/nginx/chv-ui.conf`, `docs/examples/systemd/*.service`, `Dockerfile`, `docker-compose.yml`, `scripts/*.sh`.
