# Issue #1050 — P7-5 / P7-6 / P7-7 Lab-Qualification Readiness Note (Wave 7 Lane L7)

**Date:** 2026-12-28  
**Baseline:** `origin/main@50fd56eb` (`50fd56eb47a7069f5b2b261319c66e8485988c9d`)  
**Status:** Bounded readiness note (docs only). No production code, proto, schema, migration, capability token, or release status is changed by this document.  
**Lane:** Wave 7 Lane L7 (`#1050` optional qualification-readiness increment), per [`2026-12-27-wave7-open-issue-blocker-fixes-and-qualification-plan.md`](2026-12-27-wave7-open-issue-blocker-fixes-and-qualification-plan.md) (§2 and §13).

**Related authoritative documents:**
- [`2026-12-27-wave7-open-issue-blocker-fixes-and-qualification-plan.md`](2026-12-27-wave7-open-issue-blocker-fixes-and-qualification-plan.md) (Wave 7 plan, §2 `#1050` triage and §13 Lane L7)
- [`2026-12-22-p7-5-p7-6-implementation-handover.md`](2026-12-22-p7-5-p7-6-implementation-handover.md) (P7-5/P7-6 handover and merged P7-4 baseline)
- [`2026-12-24-day2-phase-d-migration-rehome-plan.md`](2026-12-24-day2-phase-d-migration-rehome-plan.md) (Phase D migration/re-home reconciliation)
- [`2026-12-21-phase-7-completion-and-first-lab-run.md`](2026-12-21-phase-7-completion-and-first-lab-run.md) (Phase 7 completion authority)
- [`migration-tls-seccomp-fix-feasibility-1246.md`](../evidence/migration-tls-seccomp-fix-feasibility-1246.md) (Wave 7 L1a `#1301` STOP verdict)
- [`vmm-requalification/v53.0/README.md`](../evidence/vmm-requalification/v53.0/README.md) (`#448` D6-(b) six-leg VMM requalification campaign pattern)
- [`056-migration-memory-stream-tls.md`](../specs/adr/056-migration-memory-stream-tls.md) (ADR-056 §12 assumption 7)
- [`core-managed-live-migration-design.md`](../specs/cluster/core-managed-live-migration-design.md) and [`chv-live-migration-v1.md`](../specs/contracts/chv-live-migration-v1.md)

---

## 1. Current `#1050` Open-Row Status

`#1050` (legacy authority retirement tracking epic) remains **OPEN / NO-GO**.

The following `#1050` rows remain **open** at baseline `50fd56eb` and their open status is explicitly preserved by this note:

- **Open rows:** `1, 3, 4, 5, 6, 8, 9, 10, 15, 16`

Specific gating on rows 5 and 6:
- **Row 5 and Row 6** both require P7-5, P7-6, and P7-7 live lab qualification **and** the `#1246` production-default seccomp/TLS migration fix before any qualification or retirement claim can be made.
- **Row 6** additionally requires:
  1. explicit operator enablement and runbook disposition, and
  2. the remaining legacy-authority removal-gate decision.

No row of `#1050` is closed, narrowed, or re-classified by this readiness note.

---

## 2. P7-5 / P7-6 / P7-7 Readiness and Blocker Matrix

| Track | Scope | Current Readiness | Hard Blockers | Required Before Claim |
|---|---|---|---|---|
| **P7-5** | Core-managed CP shared-storage live-migration orchestration (explicit Core lane, durable migration markers/links, restart/cancel/reaper parity, no silent legacy fallback) | **Blocked for live lab qualification** | 1. `#1246` production-default seccomp/TLS blocker (pinned CH v53.0 `migration-worker` killed on `SIGSYS` syscall 2 `open`).<br>2. No isolated two-node Linux `/dev/kvm` qualification lab currently allocated. | `#1246` production-safe fix + `#448` D6-(b) six-leg VMM requalification + Wave 7 L1b production-default mTLS requalification + two-node P7-5 live lab evidence. |
| **P7-6** | Core-managed `drain_node` / maintenance re-home orchestration stacked on P7-5 | **Blocked for live lab qualification** | 1. Depends on P7-5 live qualification.<br>2. `#1246` production-default seccomp/TLS blocker.<br>3. Requires operator enablement/runbook disposition and remaining removal-gate decision for `#1050` row 6. | P7-5 live qualification + two-node P7-6 drain/re-home live evidence + operator enablement/runbook disposition + removal-gate decision. |
| **P7-7** | Bounded Phase-6/7 nested-lab run using the three-node nested lab (`192.168.122.11/12/13`), preserving host `rc.23` services, across the broader bounded lane set (E08 / E07 / E04 / row 10 / E09 / `#480`); a two-node Core-managed migration + drain/re-home run is only the minimal qualification subset for `#1050` rows 5/6, not a redefinition of P7-7 | **Blocked — cannot execute** | 1. `#1246` Wave 7 L1a (`#1301`) concluded **STOP — no VMM pin move**.<br>2. Moving the VMM pin to Cloud Hypervisor `v54.2` requires executing the full `#448` D6-(b) six-leg requalification campaign in an isolated Linux `/dev/kvm` lab.<br>3. Residual `SYS_restart_syscall` seccomp gap in CH `v54.2` migration rules requires repeated freeze/resume verification or upstream fix before pin selection.<br>4. Isolated Linux `/dev/kvm` lab capacity (three-node nested lab `192.168.122.11/12/13` preserving host `rc.23` services for full P7-7; at minimum two isolated nodes with shared NFS for the `#1050` row 5/6 migration/drain subset) is required. | Completed `#448` D6-(b) six-leg campaign for qualified CH release + atomic class-(i) pin update + L1b production-default mTLS qualification + clean P7-7 nested-lab run (and/or explicitly labeled two-node row 5/6 subset) with archived evidence. |

### `#1246` Wave 7 L1a (`#1301`) STOP Verdict Summary

Per [`migration-tls-seccomp-fix-feasibility-1246.md`](../evidence/migration-tls-seccomp-fix-feasibility-1246.md):
- **Verdict:** **STOP — no VMM pin move, no production qualification claim; `#1246` remains open.**
- Pinned Cloud Hypervisor `v53.0` cannot run production-default (`--seccomp true`) mTLS `tcp:` migration because `migration_thread_rules()` lacks x86_64 `SYS_open` / `SYS_stat`. Diagnostic `--seccomp false`, `--seccomp log`, and `--seccomp errno` are forbidden for qualification and production defaults.
- Cloud Hypervisor `v55.0` was rejected after failing 2/2 production-default runs with `SIGSYS` on x86_64 syscall 219 (`restart_syscall`).
- Cloud Hypervisor `v54.2` is the leading candidate (passed 3/3 limited adapter-level shared-storage TLS runs and 1/1 pause-first local run, and patches reviewed advisories `GHSA-3r3x-6hgg-2m38` and `GHSA-v7p5-939x-236r` / `CVE-2026-149223` affecting `v53.0`), **but is not qualified**. Adopting `v54.2` requires the full `#448` D6-(b) six-leg requalification campaign (01 anchor `kvm-smoke`, 02 serial-console e-series re-check, 03 M4.3 full-stack lifecycle, 04 M4.6 scoped migration, 05 M4.2/M4.4/M4.5 smokes, 06 security regression) in an isolated Linux `/dev/kvm` lab, plus verification of the residual `SYS_restart_syscall` rule gap.

---

## 3. Two-Node Linux `/dev/kvm` Lab Prerequisites (`#1050` Rows 5/6 Subset)

The minimal qualification subset for `#1050` rows 5/6 (P7-5/P7-6 Core-managed migration + drain/re-home) requires an **exclusive, isolated** two-node Linux `/dev/kvm` lab environment with no concurrent co-tenant VMs or shared `/var/lib/chv-qual` state. (The full Phase 7 P7-7 run separately requires the three-node nested lab `192.168.122.11/12/13`, preserving host `rc.23` services, per [`2026-12-21-phase-7-completion-and-first-lab-run.md`](2026-12-21-phase-7-completion-and-first-lab-run.md) §4.)

1. **Two Linux x86_64 hosts/nodes with `/dev/kvm`** (or isolated nested-KVM nodes with dedicated resources, clean systemd state, and non-overlapping ports/interfaces) for the `#1050` rows 5/6 migration/drain subset.
2. **Qualified Cloud Hypervisor binary pinned and installed** via the completed `#448` D6-(b) six-leg campaign and atomic class-(i) pin update (production launch shape `--no-shutdown --api-socket <path>` with default `--seccomp true`).
3. **Shared NFS storage export** mounted identically on both nodes (raw images, `direct=true`, identical export/path/fsid) for Core-managed `SharedStorageMemory` live migration.
4. **Full CHV stack deployed on both nodes** (`chv-controlplane`, `chv-agent`, `chv-stord`, `chv-nwd`, `chv-webui-bff` / `chvctl`) built from the target commit, with mTLS certificates and reachable migration TCP port range (`49152–49200`).
5. **Clean qualification artifacts**: pristine guest base image, canary verification tooling, packet capture capability (for L1b mTLS verification), and isolated log/artifact archive directory outside the repo.

---

## 4. Non-Claims

This document explicitly makes **none** of the following claims:

- **No legacy-authority retirement claim.** `#1050` remains **OPEN / NO-GO**; rows `1, 3, 4, 5, 6, 8, 9, 10, 15, 16` remain open; no legacy code, authority mode, or fence is removed or weakened.
- **No capability token newly enabled or qualified.** `online-volume-resize`, `online-volume-attach`, `online-nic-attach`, `live-update-vcpus`, and `live-update-memory` remain default-off / unadvertised. `live-migration`, `live-migration.shared-storage`, and `live-migration.memory-stream-tls` are advertised by Core-managed/core-native agents but remain unqualified and unclaimed (and TLS migration remains blocked by `#1246`). `hugepage-accounting` is advertised only for fail-closed compatibility gating by slice-2 Core-managed/core-native agents.
- **No release, stage, or qualification status changed.** Per [`docs/release/status.yaml`](../release/status.yaml), stable remains `v0.3.0` and candidate remains `v0.4.0-rc.23`. No E09, HA, automatic failover, or support-matrix claim is made.
- **No VMM pin move or `#1246` resolution.** Cloud Hypervisor remains pinned at `v53.0`; `#1246` remains open.

---

## 5. Actionable Checklist When an Isolated Linux `/dev/kvm` Lab Is Available

Execute in order; stop and record gaps honestly if any gate fails:

1. **Pre-qualification VMM pin gate (`#1246` / `#448` D6-(b)):**
   - [ ] Provision exclusive Linux `/dev/kvm` qualification host (no co-tenant VMs or shared `/var/lib/chv-qual` state).
   - [ ] Reproduce destination freeze/resume rotation repeatedly on candidate CH `v54.2` (or newer upstream release with `SYS_restart_syscall` fixed) to evaluate the residual `restart_syscall` seccomp risk.
   - [ ] Execute all six `#448` D6-(b) requalification legs and archive under `docs/evidence/vmm-requalification/<version>/`.
   - [ ] Atomically update all class-(i) pin references (`Dockerfile`, installers, preflight/smoke scripts, checksums, [`cloud-hypervisor-reference.md`](../specs/ops/cloud-hypervisor-reference.md)).
2. **Wave 7 L1b production-default mTLS migration qualification (`#1246`):**
   - [ ] Run production-default (`--seccomp true`) mTLS `tcp:` shared-storage and pause-first migrations on the newly pinned CH binary.
   - [ ] Verify TLS 1.3 handshake, resident guest canary preservation, refusal matrix, rotation/prune, and cleanup/orphan sweep; record dated evidence addendum.
3. **Two-node `#1050` rows 5/6 live qualification subset (P7-5 / P7-6 migration + drain/re-home):**
   - [ ] Deploy full CHV stack across two isolated Linux `/dev/kvm` nodes with shared NFS storage.
   - [ ] Run P7-5 Core-managed live-migration scenarios (happy path, preflight refusal, cancel pre-send vs post-receiver-ready, CP restart recovery, placement/epoch fencing, legacy regression).
   - [ ] Run P7-6 Core-managed `drain_node` / maintenance re-home scenarios across the two nodes.
   - [ ] Archive commands, commit SHAs, binary hashes, logs, state transitions, and explicit non-claims in a dated `#1050` rows 5/6 subset evidence record (or a full P7-7 evidence record only if the full three-node nested-lab matrix `192.168.122.11/12/13` is executed).
4. **Row 6 governance gate (before any `#1050` row 5/6 status change):**
   - [ ] Record operator enablement and runbook disposition.
   - [ ] Record the remaining legacy-authority removal-gate decision.
   - [ ] Only after all prerequisites above pass with merged evidence, propose a separate reviewed update to `#1050` row 5/6 status.
