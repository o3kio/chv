# CHV Cluster 1.0 Program Plan — 3–5 Hosts with Live Migration

**Status:** Proposed — for maintainer approval
**Date:** 2026-12-08
**Program:** `cluster-1.0`
**Owner:** Architecture / Platform
**Audience:** maintainers, engineering leads, LLM implementation agents, reviewers

**Related:**
- Canonical decision annex: [`2026-12-08-cluster-canonical-decisions.md`](2026-12-08-cluster-canonical-decisions.md) (D-CL1…D-CL13; wins over any conflicting cluster doc)
- Program brief: [`2026-12-08-chv-cluster-program-brief.md`](2026-12-08-chv-cluster-program-brief.md) (authoritative decisions)
- Ratified multi-host/Volvisor plan: [`2026-11-02-multihost-and-volvisor-transition.md`](2026-11-02-multihost-and-volvisor-transition.md)
- Assessment: [`../analysis/2026-12-08-smb-vmware-exit-chv-assessment.md`](../analysis/2026-12-08-smb-vmware-exit-chv-assessment.md)
- ADRs: [`../specs/adr/029-multi-host-dispatch.md`](../specs/adr/029-multi-host-dispatch.md), 030–036 (proposed)
- Specs: [`../specs/cluster/`](../specs/cluster/) (proposed)
- Contracts: [`../specs/contracts/`](../specs/contracts/) (proposed)
- Epics: [`epics/cluster-1.0/`](epics/cluster-1.0/) (proposed)

---

## 1. Executive summary

CHV today is a credible **single-host** Cloud Hypervisor control plane. The
SMB assessment found that a 3–5 host VMware replacement fails on
multi-host dispatch, live migration, shared storage, VLANs, control-plane
availability, and backup/restore. This program closes the **cluster-critical
subset** in an order that delivers working capability early and sequences
active-passive control-plane replication (ADR-051/E14) after live migration
and backup are proven. The former HA-lite host-fencing/VM-restart direction is
superseded.

The program does **not** re-invent the platform. Three load-bearing pieces
already exist and are reused:

1. **Cloud Hypervisor send/receive migration** is implemented
   (`crates/chv-agent-runtime-ch/src/process.rs:5312`, `:5379`) and driven by
   the existing migration orchestrator.
2. **The local file backend** already manages qcow2/raw volumes on a
   directory (`crates/chv-stord-backends/src/local.rs`), so an NFS-backed
   shared class is a validation/lease layer, not a new data path.
3. **ADR-029 and the ratified P1/P2 work packages** already define
   multi-host transport, identity, endpoint discovery, console routing,
   and packaging. This program executes them; it does not redesign them.

**Program outcome:** a supported 3–5 host cluster for **Linux-first**
workloads with shared-storage live migration, VLAN access networking,
rolling upgrades, backup/restore, and active-passive control-plane replication
with manual fenced recovery — each gated on evidence, not on merged PRs.

**Explicit non-outcome:** this program does not make CHV a complete VMware
replacement. Windows production support, AD/SSO/MFA, Ceph/iSCSI-first
storage, overlay networking, and automatic control-plane failover remain
adjacent tracks (§11); active-passive replication is in scope per ADR-051.

---

## 2. Problem statement

The baseline SMB profile from the assessment is 3–5 hosts, ~40–100 VMs,
mixed workloads, existing VLAN-segmented LAN, NFS/SAN, and a 4-hour RTO.
Against that profile CHV currently fails because:

| Blocker | Current reality | Program response |
|---|---|---|
| Multi-host | CP→agent is a Unix socket; agent has no TCP listener; ADR-029 unimplemented | Execute ADR-029 P1/P2 (E01/E02) |
| Live migration | Pause-first stop-the-world; live path gated by #656 | Shared-storage memory migration (E09) |
| Shared storage | Local file/LVM only; NFS a non-goal; iSCSI/Ceph unqualified | Interim qualified `nfs` class (E07) + offline copy (E08) |
| VLAN | No VLAN tagging at any layer (#517) | Access-mode VLAN per network (E03) |
| Snapshots/clones | Rejected in core-managed mode | Core-managed snapshot/clone (E04) |
| Backup/restore | Hard-fenced `501 NOT_IMPLEMENTED` | Pause-snapshot-export-restore (E11) |
| Control-plane availability | None; ADR-011 single active CP, cold-standby docs only | Active-passive SQLite replication + verified bundles + manual fenced promotion (E14, ADR-051); HA-lite/E12 superseded |
| Rolling upgrade | Forward-only, single-host downtime | Drain via live migration (E10) |
| Placement | "Newest enrolled node" | Capacity-aware placement (E05) |
| Observability | Per-component metrics; no cluster truth | Cluster/migration/storage/network metrics (E06) |

---

## 3. Goals and success criteria

### 3.1 Program goals

| # | Goal | Success criterion |
|---|---|---|
| G1 | 3–5 host cluster | 3-node and 5-node fleets installed from packages, enrolled, inventoried, placed, and operated |
| G2 | Live migration | 100 consecutive shared-storage migrations per fleet size; blackout p99 ≤ 5 s (target ≤ 1 s); zero data-integrity failures |
| G3 | Shared storage | Raw `nfs` volumes usable by every host; single-writer lease enforced; no double-write in failure injection |
| G4 | VLAN networking | VMs join access-mode VLANs without external bridge hacks; migration preserves MAC/IP/VLAN |
| G5 | Snapshots/clones | Core-managed snapshot, restore, delete, clone work and are visible in API/CLI/UI |
| G6 | Rolling upgrade | A host can be drained, upgraded, rebooted, and rejoined with VMs live-migrating away and back |
| G7 | Backup/restore | Scheduled backups, 30-day retention, 10 successful restore drills, checksums verified |
| G8 | CP replication/recovery | Active-passive SQLite peer durably acks committed position by default; verified bundles + optional S3; manual fenced promotion within RTO; truthful UI; no split brain |
| G9 | Evidence | Every gate has a published evidence file under `docs/evidence/cluster-1.0/` |
| G10 | Honesty | No support-matrix or README claim exceeds the evidence tier |

### 3.2 Non-goals

- Windows production qualification, virtio-win tooling, graphical console.
- AD/LDAP/OIDC/SAML/MFA.
- Ceph/iSCSI-first storage; Volvisor production flip.
- VXLAN/overlay tenant networking; trunked VM NICs.
- Automatic control-plane failover, leader election, consensus/active-active replicated database (active-passive manual-fenced replication is in scope per ADR-051).
- Superseded HA-lite host fencing/automatic VM restart (E12).
- Local-storage live migration (#394 block migration).
- Multi-site DR, Kubernetes/CNI, GPU/PCI passthrough, ARM, nested virt claims.

These are tracked as adjacent tracks (§11), not silently included.

---

## 4. Program principles

1. **Execute ratified decisions; do not re-litigate them.** ADR-029 owns
   transport. ADR-028 owns the storage end-state. ADR-011 owns the
   single-active-writer posture as amended by ADR-051. New ADRs must state
   extends/amends/supersedes.
2. **Easiest defensible path first.** Shared storage + memory migration
   avoids the #394 block-dirty-tracking problem. VLAN access mode avoids
   trunk filtering. NFS reuses the existing file backend.
3. **Evidence over claims.** A capability is not done until the 3-node and
   5-node lanes and the failure campaign pass, with artifacts.
4. **Fail closed.** Every new feature is behind a default-off flag and
   refuses unsafe configurations at startup or preflight.
5. **One epic per PR series.** Small vertical slices, tests included, no
   drive-by refactors.
6. **No hidden scope.** Adjacent tracks stay visible and blocked.
7. **No silent deviation.** The interim NFS class is an explicit amendment
   with a sunset clause, not an accident.
8. **Truthful observability.** No `Active` without evidence, no `Healthy`
   without a probe, no `Completed` without verification.

---

## 5. Architecture at a glance

```
                       ┌─────────────────────────────────────┐
                       │         chv-controlplane            │
                       │  cluster membership / placement     │
                       │  migration orchestration / backup   │
                       │  SQLite (single writer)             │
                       └───────┬─────────────────┬───────────┘
                               │                 │
                    Unix (single-host)     mTLS TCP 9443 (cluster)
                               │                 │
              ┌────────────────▼─────────────────▼────────────────┐
              │                     chv-agent                     │
              │  gRPC (Unix | TCP+mTLS)   console   inventory     │
              │  Core runtime ── Cloud Hypervisor ── VMs          │
              └───────┬───────────────────────┬───────────────────┘
                      │                       │
              ┌───────▼────────┐      ┌───────▼────────┐
              │   chv-stord    │      │    chv-nwd     │
              │ local / lvm    │      │ bridge / tap   │
              │ nfs (interim)  │      │ VLAN access    │
              └───────┬────────┘      │ nftables/DHCP  │
                      │               └────────────────┘
              ┌───────▼─────────────────────────────────┐
              │  Shared NFS export (same path all hosts)│
              │  raw disks for migratable VMs           │
              └─────────────────────────────────────────┘

              Memory migration: Cloud Hypervisor send/receive
              over isolated migration network (plaintext TCP)
```

**Key invariants:**

- One active control plane; nodes autonomous during CP outage.
- `storage_owner` stays `legacy-stord | volvisor`; no third owner.
- Migratable VM: raw disk on `nfs`, `memory.shared=true`, homogeneous CPU,
  bridged/access-VLAN network, identical destination path.
- Non-migratable VM: pause-first fallback, unchanged.
- Every mutation carries an operation id and a generation fence.

---

## 6. Workstreams and epics

| Epic | Title | Wave | Depends on | Primary artifacts |
|---|---|---|---|---|
| E00 | Foundations, flags, harness, packaging split | 0 | — | config schema, 3/5-node harness, metrics baseline |
| E01 | Multi-host transport (ADR-029 P1) | 1 | E00 | `node_endpoint`, TCP+mTLS listener, split identities |
| E02 | Node lifecycle and operability (P2) | 2 | E01 | install roles, console routing, placement, drain |
| E03 | VLAN access networking | 3 | E00 | `vlan_id`, nwd realization, preflight |
| E04 | Snapshot/clone in core-managed | 3 | E00 | Core executor, BFF, CLI/UI, snapshot lifecycle |
| E05 | Cluster inventory and placement | 3 | E00 | capacity model, scheduler v1, anti-affinity |
| E06 | Cluster observability | 3 | E00 | cluster/migration/storage/network metrics, alerts |
| E07 | NFS shared storage class | 4 | E00 | mount validation, raw volumes, lease, health |
| E08 | Volume migration local→NFS | 4 | E07 | offline copy tool, checksums, rollback |
| E09 | Live migration v1 | 5 | E01,E02,E03,E05,E07 | shared-storage mode, preflight, GARP, SLO |
| E10 | Rolling upgrade | 5 | E09 | drain/upgrade/rejoin, N-1 compat |
| E11 | Backup/restore (tenant) | 6 | E04,E07 | pause-snapshot-export, restore validation |
| E14 | Active-passive control-plane replication/recovery | 7 | E01,E02,E06,E09,E11 | verified bundles, stream/durable peer ack, optional S3, fenced promotion, sync UI |
| E12 | HA-lite (superseded) | — | — | historical only; replaced by E14/ADR-051 |
| E13 | Qualification | 8 | all active epics including E14 | 3/5-node evidence, chaos, performance, support matrix |

Epic bodies with acceptance criteria and validation ladders live in
[`epics/cluster-1.0/`](epics/cluster-1.0/).

E14 lists E09 for sequencing (M4 live migration completes first) and E11 for
sequencing plus key-separation/contract coordination (M6 backup completes
first; E14 does not call the E11 tenant-backup engine or reuse its
tables/routes).

---

## 7. Dependency graph and critical path

```
E00 ──┬── E01 ── E02 ───────────────┐
      │                             │
      ├── E03 ──────────────────────┤
      ├── E05 ──────────────────────┤
      ├── E07 ── E08 ───────────────┤
      │        │                    │
      │        └──────┬─────────────┘
      │               ▼
      │             E09 ── E10
      │               │
      ├── E04 ────────┼── E11 ──┐
      │               │         │
      └── E06 ────────┴─────┐   │
                            ▼   ▼
                            E14 ── E13
```

E13 depends on all active epics including E14; the diagram shows only E14's
incoming sequencing edges.

**Critical path:** E00 → E01 → E02 → E09 → E10 → E13.

E03, E05, E07, E04, and E06 can run in parallel with E01/E02. E07 (NFS) is
the long-lead storage dependency for E09, so it should start in Wave 0
alongside the harness.

**Why this order:**

- Multi-host transport is unavoidable for anything cluster-wide.
- NFS is independent of transport and must be ready before live migration.
- VLAN is independent and small; doing it early removes a migration blocker.
- Snapshots are independent and unlock backup.
- Control-plane replication is last because it needs transport, identity,
  backup separation, and migration/upgrade stability; attempting it earlier
  risks split brain and data loss. The superseded HA-lite/E12 direction is not
  implemented.

---

## 8. Milestones and gates

A milestone is complete only when its gate evidence is published. Merged
code is not a milestone.

### M0 — Program foundations (end of Wave 0)

- Feature flags and config schema merged, default off.
- 3-node and 5-node KVM harness reproducible in CI.
- Packaging split decided and scaffolded.
- Metrics baseline defined.
- **Gate:** harness boots 3 and 5 nodes from packages; flags fail closed.

### M1 — Remote management (end of E01/E02, ADR-029 Gate P1/P2)

- Node B enrolls over mTLS, reports inventory, appears with
  `agent_grpc_address`.
- CP dispatches lifecycle to B and never uses a local socket for B.
- Negative tests: node A cert cannot authenticate to node B; CN mismatch
  rejected; plaintext rejected; revoked serial rejected.
- Three-node fleet installed from packages, consoled, drained, removed.
- **Gate:** ADR-029 Gate P1 + P2 evidence.

### M2 — Easy wins (end of Wave 3)

- VLAN access networks work end to end.
- Core-managed snapshots/clones work via API/CLI/UI.
- Placement primitives and cluster inventory exist.
- Cluster observability dashboards and alerts exist.
- **Gate:** per-epic acceptance evidence; no regression in single-host.

### M3 — Shared storage (end of E07/E08)

- `nfs` class validates mounts, stores raw volumes, enforces a single-writer
  lease, reports capacity/health.
- Offline local→NFS copy works with checksums and rollback.
- **Gate:** two hosts mount the same export; lease contention and crash
  recovery tested; qcow2 refusal tested.

### M4 — Live migration (end of E09)

- Shared-storage memory migration works at 3 and 5 hosts.
- Preflight refuses every unsupported combination with a typed error.
- Blackout p99 ≤ 5 s; zero data-integrity failures over 100 migrations.
- Pre-cutover rollback tested; post-cutover ambiguity handled by the reaper.
- **Gate:** live-migration evidence report + SLO measurement.

### M5 — Rolling upgrade (end of E10)

- Drain via live migration; upgrade; reboot; rejoin; uncordon.
- N-1 CP/agent compatibility verified in both directions.
- Failed upgrade blocks rollout; rollback procedure tested.
- **Gate:** rolling-upgrade evidence on 3 and 5 hosts.

### M6 — Backup/restore (end of E11)

- Scheduled pause-snapshot-export; 30-day retention; checksums.
- 10 restore drills boot and pass application health checks.
- Restore never overwrites in place.
- **Gate:** backup/restore evidence + measured RPO/RTO.

### M7 — Control-plane replication and recovery (end of E14)

- Active-passive SQLite replication: verified snapshot bundles (DB + key +
  certs + identity) plus checkpoint-safe commit-ordered stream with durable
  peer acknowledgement by default when a second host exists.
- Optional S3 upload of verified encrypted bundles (RustFS reference),
  separate `required` switch, and truthful WebUI sync states.
- Manual fenced promotion with epoch increment/new instance/trust update and
  split-brain refusal; measured RPO/RTO.
- **Gate:** E14/ADR-051 qualification evidence; no automatic-failover claim.

### M8 — Qualification (end of E13)

- 3-node and 5-node soak at 40–100 VMs.
- Chaos matrix: node kill, network partition, storage disconnect, CP
  restart, migration cancel, upgrade interruption.
- Performance envelope published; support matrix updated; release notes.
- **Gate:** qualification report + maintainer sign-off.

---

## 9. Timeline (indicative, LLM-assisted)

The estimates below assume parallel LLM implementation agents with human
review, not a traditional staffing model. They are planning ranges, not
commitments.

| Wave | Scope | Duration | Parallelism |
|---|---|---|---|
| 0 | Foundations, harness, flags | 1–2 weeks | 1–2 agents |
| 1 | E01 transport (ADR-029 P1) | 5–7 weeks | 2 agents |
| 2 | E02 node lifecycle (P2) | 4–5 weeks | 2 agents |
| 3 | E03/E04/E05/E06 | 2–4 weeks | 4 agents |
| 4 | E07/E08 NFS | 4–6 weeks | 2 agents |
| 5 | E09/E10 migration + upgrade | 6–10 weeks | 2–3 agents |
| 6 | E11 backup | 6–10 weeks | 2 agents |
| 7 | E14 CP replication | 8–12 weeks | 2 agents |
| 8 | E13 qualification | 4–6 weeks + soak | 2 agents |

**Critical-path duration:** roughly 30–40 working weeks with parallelism,
dominated by E01/E02, E09, and E14. The program should not promise a date
until M1 passes; transport estimates are the least reliable.

**Sequencing rule:** do not start E14 (control-plane replication) before M4
(live migration, end of E09) and M6 (backup, end of E11) pass. A failed
replication/promotion implementation can cause data loss or split brain; it
must not be rushed.

---

## 10. Governance and quality

### 10.1 Decision governance

- The program brief is authoritative for cross-document decisions.
- ADRs 030–036 and ADR-051 are `Proposed` until maintainer approval; ADR-034/E12 are
  superseded by ADR-051/E14.
- Any change to a fixed decision requires an ADR amendment, not an epic
  comment.
- Adjacent tracks require their own ADR/spec; they cannot be folded into
  an epic.

### 10.2 Review model

| Artifact | Reviewer | Gate |
|---|---|---|
| ADR | Architecture reviewer + maintainer | Approval before spec/contract |
| Spec | Component owner + architecture reviewer | Approval before epic |
| Contract | Consumer owner + security reviewer | Approval before implementation |
| Code | Separate implementation/review agent | No self-review |
| High-risk change | Security + maintainer | PR disclosure + evidence |
| Qualification | Independent reviewer | Evidence report sign-off |

### 10.3 High-risk change classes

The following require the disclosure and evidence mandated by
`CONTRIBUTING.md`:

- Data-loss paths: volume delete, snapshot/restore, migration cutover,
  backup export/restore.
- Isolation/sandboxing: network namespaces, VLAN uplink, NFS mount access.
- mTLS/authz: new listener, split identities, console tokens,
  control-plane promotion trust-update material (fencing credentials were
  superseded with E12).
- Lifecycle authority: placement, drain, control-plane promotion/replication,
  CP partition behavior.
- Migrations: SQLite schema changes, volume ownership, N-1 compatibility.
- Privilege grants: NFS mount, raw block access, backup/recovery key access.

### 10.4 Evidence standard

Every gate publishes `docs/evidence/cluster-1.0/<milestone>.md` with:

- exact commit SHA, package versions, host count, hardware/VM profile;
- commands run and their exit status;
- pass/fail per scenario, with logs/artifacts linked;
- known deviations and their disposition;
- reviewer name/session and date.

No "known flake". A flaky test is a failure until classified and fixed or
explicitly refused.

---

## 11. Adjacent tracks (visible, blocked, not in this program)

| Track | Why it blocks SMB go-live | Entry point | Owner |
|---|---|---|---|
| Windows qualification | ~30% Windows estate; no virtio-win/guest tools/graphical console | After M4 | Separate ADR/spec |
| AD/LDAP/OIDC + MFA | Identity and privileged access | Parallel to E14 | Separate ADR/spec |
| Ceph/iSCSI storage | Sites without NFS; block semantics | After M3 | Reuse storage provider interface |
| VXLAN/overlay | Cross-subnet/multi-site L2 | After M4 | ADR-021 / fabric plan |
| Automatic control-plane failover | Management SPOF | Explicitly rejected by ADR-051 | Active-passive manual-fenced replication is E14 |
| Local-storage migration | Sites without shared storage | Only if NFS impossible | #394 |
| VMware import/V2V | Migration tooling | After M4 | Separate tooling spec |
| Terraform/Ansible/SNMP | Ecosystem | After M8 | Separate integration work |

The program tracker must show these as blocked/adjacent. They are not
"stretch goals" and must not be merged into cluster epics.

---

## 12. Risk register

| # | Risk | Likelihood | Impact | Mitigation |
|---|---|---|---|---|
| R1 | ADR-029 P1 takes longer than estimated (PKI, SAN, rotation, packaging) | High | High | Start first; timebox; publish Gate P1 evidence before E09; do not parallelize E09 on an unproven transport |
| R2 | NFS semantics differ across NAS vendors (locking, fsid, UID, cache) | High | High | Qualify at least two NAS implementations; publish mount matrix; fail closed on validation |
| R3 | qcow2/shared-disk corruption if raw-only rule is bypassed | Medium | Critical | Typed refusal; preflight; schema constraint; negative tests; audit |
| R4 | Live migration blackout exceeds SLO under load | Medium | High | Measure at 3/5 hosts under CPU/mem/network/disk load; pin CPU baseline; tune CH; document fallback |
| R5 | CPU incompatibility causes failed or corrupt migration | Medium | Critical | Homogeneous baseline v1; preflight feature check; refuse rather than guess |
| R6 | Migration network is plaintext and reachable | Medium | High | Mandatory exclusive migration segment or WireGuard/IPsec; preflight refuses `MIGRATION_NETWORK_UNISOLATED`; no toggle; firewall guidance |
| R7 | Passive replica/restored DB creates split brain or stale writer | Medium | Critical | Passive never serves/writes; recorded stop/fence confirmation; epoch increment/new instance/signed trust update; agent fail-closed tests |
| R8 | Backup restore is untested or corrupt | High | Critical | Restore validation is part of done; checksums; 10 drills; never overwrite in place |
| R9 | VLAN access mode is mistaken for trunking | Medium | Medium | Explicit refusal + docs; no `trunk` field in v1; UI copy |
| R10 | Multiple DHCP servers on one L2 | Medium | High | Refuse CHV DHCP for cluster networks; preflight check; docs |
| R11 | Interim NFS class becomes permanent and blocks Volvisor | Medium | Medium | Sunset clause in ADR-031; ownership label; P7 migration plan |
| R12 | CP remains a management SPOF between failure and manual promotion | High | Medium | ADR-051 active-passive replication, verified bundles, peer/S3, truthful sync status, timed promotion drill; no automatic failover claim |
| R13 | Single-host regression from cluster changes | Medium | High | Keep Unix default; feature flags; regression suite; no behavior change when flags off |
| R14 | LLM agents invent APIs or skip contracts | Medium | High | Contract-first rule; review agent; CI schema checks; no capability claims |
| R15 | Qualification is skipped under schedule pressure | Medium | Critical | Gates are binary; no support-matrix update without evidence; maintainer sign-off |

---

## 13. LLM development operating model

### 13.1 Session protocol

1. Read the epic, its ADR, spec, and contract before writing code.
2. Confirm the affected packages and files; do not rediscover the repo.
3. Implement one vertical slice with tests.
4. Run the validation ladder:
   `cargo check -p <pkg>` → `cargo test -p <pkg>` →
   `cargo clippy -p <pkg> --all-targets -- -D warnings`.
5. Run the relevant 3-node scenario when the slice touches cluster behavior.
6. Write/update the evidence file.
7. Hand off to a separate review agent/session.
8. Only then open/merge the PR.

### 13.2 Prompt contract for implementation agents

Every implementation prompt must include:

- the epic file path and the exact acceptance criteria in scope;
- the ADR/spec/contract paths;
- the affected crates/files;
- the validation commands;
- the evidence file to update;
- the explicit "do not" list (no proto hand-editing, no capability claims,
  no scope widening, no self-review).

### 13.3 Review agent contract

The review agent must:

- verify the change against the contract, not against the implementation;
- check error codes, idempotency, generation fences, and rollback;
- check for data-loss, double-write, and privilege-escalation paths;
- run or inspect the validation evidence;
- refuse a capability claim without a gate;
- produce a written verdict with blocking/non-blocking findings.

### 13.4 Anti-patterns to reject

- "It works on my host" without a 3-node run.
- A green unit test presented as a qualified capability.
- A new proto field hand-edited in `gen/rust/`.
- A migration that resumes the source after cutover "just in case".
- Claiming automatic host/VM failover or split-brain safety without the
  ADR-051 fence/epoch/trust requirements.
- qcow2 on the shared class "because it is thinner".
- Multiple dnsmasq instances on one L2.
- A support-matrix update before the qualification gate.

---

## 14. Issue creation plan

GitHub epics are created **only after** the ADRs, specs, and contracts pass
independent review. Creation order:

1. E00 (foundations) — no dependencies.
2. E01 (transport) — depends on E00.
3. E07 (NFS) — independent, long lead.
4. E03, E04, E05, E06 — independent, parallel.
5. E02 — depends on E01.
6. E08 — depends on E07.
7. E09 — depends on E01/E02/E03/E05/E07.
8. E10 — depends on E09.
9. E11 — depends on E04/E07.
10. E14 (active-passive control-plane replication) — depends on E01/E02/E06/E09/E11 (E09/M4 and E11/M6 sequencing; E11 is key-separation/contract coordination, not runtime execution); supersedes E12.
11. E12 (HA-lite) — historical/superseded; do not open as active work.
12. E13 — depends on all active epics including E14.

Labels:

- `p1`, `pre-production` for E00, E01, E02, E07, E09.
- `p2`, `pre-production` for E03, E04, E05, E06, E08, E10, E11, E14, E13.
- Add `data-protection` to E04, E11, E14; `security` to E01, E14;
  `observability` to E06, E14; `release` to E10, E13.

Each issue body must include the dependency list, acceptance criteria,
validation ladder, evidence requirement, and the "no capability claim" rule.

---

## 15. Definition of program done

The program is done when:

1. M0–M8 gates have published evidence and maintainer sign-off.
2. A 3-node and a 5-node fleet run the qualification scenario at 40–100 VMs.
3. Live migration meets the blackout SLO with zero integrity failures.
4. Active-passive control-plane replication passes the ADR-051/E14 gates
   (durable peer ack, verified bundles, optional/required S3, manual fenced
   promotion, truthful sync states, no split brain).
5. Backup/restore passes 10 drills with measured RPO/RTO.
6. Rolling upgrade passes on both fleet sizes with N-1 compatibility.
7. The support matrix, README, and release notes claim exactly what the
   evidence proves — no more.
8. Adjacent tracks are explicitly listed as remaining blockers for the
   baseline SMB, with owners and entry points.

---

## 16. First 30 days

| Week | Action | Output |
|---|---|---|
| 1 | Review ADRs 030–036, specs, contracts; resolve open questions | Approved design baseline |
| 1 | Approve epic bodies; create E00/E01/E07 issues | Trackable backlog |
| 2 | E00: flags, harness, packaging split, metrics baseline | Harness boots 3/5 nodes |
| 2–3 | E01: `NodeEndpoint`, resolver, TCP+mTLS, split identities | Two-host dispatch demo |
| 3 | E07: mount validation, `nfs` class, raw volume lifecycle | Two hosts share an export |
| 4 | E03/E05: VLAN + placement primitives | VMs on VLANs; deterministic placement |
| 4 | Gate P1 dry run; fix negative-test failures | Gate P1 evidence draft |

The first 30 days deliberately produce **two independent proofs**: remote
dispatch works across hosts, and shared storage works across hosts. Live
migration is not attempted until both are true.

---

## 17. Approval

| Role | Name | Decision | Date |
|---|---|---|---|
| Architecture lead | | ☐ Approve ☐ Reject ☐ Revise | |
| Platform maintainer | | ☐ Approve ☐ Reject ☐ Revise | |
| Security reviewer | | ☐ Approve ☐ Reject ☐ Revise | |
| Release manager | | ☐ Approve ☐ Reject ☐ Revise | |

Approval of this plan approves the **sequence and gates**, not the
individual ADRs. Each ADR, spec, and contract is approved separately.
