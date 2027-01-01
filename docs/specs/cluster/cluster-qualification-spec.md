# Cluster Qualification Spec (cluster-1.0)

**Status:** Proposed — 2026-12-08
**Owner:** Qualification harness (`scripts/integration/qual/`, new multi-node lanes) with release engineering
**Authority:** [ADR-029](../adr/029-multi-host-dispatch.md) (no multi-host claim from containers), [ADR-012](../adr/012-disk-migration-precopy.md)/[live-migration spec](../component/live-migration-spec.md) (migration claims), [ADR-051](../adr/051-active-passive-control-plane-replication.md) (control-plane replication/promotion gates); new ADR-030–036 evidence requirements (ADR-034/E12 superseded by ADR-051); program brief §9–§10

**Program:** [`docs/plans/2026-12-08-chv-cluster-program-brief.md`](../../plans/2026-12-08-chv-cluster-program-brief.md) §9 (definition of done) and §10 (development protocol).
**Evidence root:** `docs/evidence/cluster-1.0/`.
**Contract:** proposed [`chv-cluster-compatibility-matrix-v1`](../contracts/chv-cluster-compatibility-matrix-v1.md) for supported combinations.

## 1. Purpose

Define how cluster-1.0 capabilities are proven: the lanes, the scenario matrix,
soak duration, pass/fail thresholds, evidence format, data-integrity checks, the
no-flake policy, the security review checklist, and the rules for updating the
support matrix. A capability is not done when code merges; it is done when the
evidence here exists and is reviewed (brief §9).

## 2. Scope

- 3-node and 5-node qualification lanes.
- Nested-KVM CI lanes vs bare-metal evidence lanes.
- The scenario matrix (lifecycle, migration, failure injection, storage
  disconnect, network partition, CP restart, upgrade, backup/restore,
  active-passive control-plane replication/fenced promotion, scale 40–100 VMs).
- Soak duration, thresholds, and forbidden outcomes.
- Evidence artifacts, naming, and review.
- Data-integrity checks, the no-flake policy, and the security checklist.
- Support-matrix update rules.

## 3. Non-goals

- Proving Windows guest support, AD/SSO/MFA, Ceph/iSCSI, VXLAN overlay,
  automatic control-plane HA/failover, active-active SQLite, or multi-site DR.
  These are adjacent tracks (brief §5) and MUST NOT appear as cluster-1.0
  claims. Active-passive control-plane replication with manual fenced
  promotion is in scope (ADR-051/E14).
- Replacing the existing single-host campaign; those remain the single-host
  evidence.
- Performance benchmarking as a product claim. Numbers are baselines, not
  guarantees.
- Arm64, RPM end-to-end, or bare-metal hardware certification.
- Chaos testing in production.

## 4. Terminology

| Term | Meaning |
|---|---|
| Lane | A fixed topology + harness + scenario set that produces evidence. |
| Nested-KVM lane | Hosts are VMs with `/dev/kvm` exposed; used for CI. |
| Bare-metal lane | Hosts are physical machines. Superseded by the 2026-12-22 maintainer qualification ruling: a passing nested-KVM lane on the current host is accepted as equivalent evidence and no separate bare-metal lane is required for the claim. |
| Scenario | One scripted test with a pass/fail assertion. |
| Forbidden outcome | A result that fails the run even if the script exits 0 (data loss, split-VM, double write). |
| Evidence bundle | Logs, metrics, commands, versions, and verdicts for a run. |
| No-flake | A failing scenario is a failure; reruns need a documented root cause and fix. |
| Support matrix | `docs/release/*-support-matrix.md` plus the compatibility contract. |

## 5. Tier vocabulary and claim ladder

Use the repository's existing labels, not new ones: `[CI-VERIFIED]`,
`[CONTAINER-VERIFIED]`, `[KVM-VERIFIED]`, `[MULTI-HOST-VERIFIED]`,
`[FIELD-QUALIFIED]` (`docs/DEPLOYMENT-ARCHITECTURE.md` §1.2). Cluster claims are
capped by the weakest lane that produced the evidence:

> **Maintainer qualification ruling (2026-12-22).** The project's truth is the
> nested-virtualization test substrate on the current host. When a test runs on
> the current host under nested virtualization without problems, hardware /
> bare-metal behavior is assumed equivalent. Every bare-metal requirement in
> this document (including the `BM` lanes below) is waived and satisfied by the
> corresponding nested-KVM lane on the current host. Evidence still records the
> actual environment truthfully (nested KVM), and this ruling does not waive
> unrun scenarios or implementation gaps.

| Claim | Minimum evidence |
|---|---|
| Multi-host dispatch | 3-node nested-KVM lane (current-host nested virtualization accepted; bare-metal run waived) |
| Shared-storage live migration | 3- and 5-node nested-KVM lanes (bare-metal runs waived by the 2026-12-22 ruling) |
| VLAN access-mode networking | 3-node nested-KVM lane on the current host (real-switch/bare-metal requirement waived by the 2026-12-22 ruling) |
| CP replication/recovery | `cluster-2-ci` two-host active-passive lane (real CP + passive peer) + `cluster-1-ci` single-host local-only + RustFS S3 lane; bare-metal requirement waived by the 2026-12-22 ruling. Superseded VM HA-lite (ADR-034/E12) has no cluster-1.0 claim. |
| Rolling upgrade | 3- and 5-node nested-KVM lanes on the current host (bare-metal run waived by the 2026-12-22 ruling) |
| Tenant backup/restore (proposed E11/ADR-036) | 3-node nested-KVM lane + 10 restore drills; bare-metal requirement waived by the 2026-12-22 ruling; gated on E11 implementation, distinct from CP replication |

Containers MUST NOT be used to claim multi-host behavior (ADR-029
"Qualification gates": no claim from multiple processes on one kernel).

### 5.1 Current tier truth and E13 scope (2026-12-30)

This scope record creates no qualification claim and promotes no tier. Merged
code, automated tests, lab/partial evidence, and reviewed qualification
evidence are distinct: only a completed, reviewed evidence pack plus its
approved scope and support-matrix/status update can create a claim. See the
[E13 epic](../../plans/epics/cluster-1.0/E13-hardening-and-qualification.md)
§2/§5 for the recorded scope and exclusions.

- **Current qualified profile:** single-host remains the only qualified
  deployment profile (`[QUALIFIED — KVM-VERIFIED]` lineage); stable `v0.3.0`;
  candidate `v0.4.0-rc.23` is published and unqualified (Stage C open, day 1
  recorded). No new E13 field qualification exists.
- **Multi-host:** `[CODE-SUPPORTED, UNQUALIFIED]`. Existing nested-KVM lab and
  partial records include E01 (3/5-node transport), E04 (partial 3-node
  snapshot/clone), E07 (two-/three-host NFS), E09 (two-node legacy NFS
  shared-storage live-migration lab), the E12 nested-lab infrastructure record,
  and dated lab smokes; E02/E05/E06/E08 are local/unit/contract only. None of
  these is `[MULTI-HOST-VERIFIED]`, field-qualified, or a supported profile.
  The prior [E09 lab record](../../evidence/cluster-1.0/E09-live-migration.md)
  is a legacy-authority two-node lane, not the repeatable 3/5-node matrix or a
  Core-managed live-migration qualification.
- **E13 terminal gate:** not started as a qualification gate; no
  `docs/evidence/cluster-1.0/E13-qualification.md` evidence pack exists and no
  `[FIELD-QUALIFIED]` claim is made.
- **`#1246` (VMM migration TLS / pin):** pinned Cloud Hypervisor remains v53.0
  with two high-severity advisories visible (`GHSA-3r3x-6hgg-2m38`;
  `GHSA-v7p5-939x-236r` / `CVE-2026-149223`). The fixed-baseline r4 six-leg
  campaign passed at leg/harness tier and root/non-root adapter/runtime TLS
  tier only. The 2026-12-30 lab evidence is historical partial lab evidence
  only, recorded in the claim-approval-and-qualification/lab plan merged via
  [PR #1374](https://github.com/o3kio/chv/pull/1374) (branch
  `evidence/1246-live-lab-20261230`, commit `4ce01b58`; merged to `main` as
  `2a24e669`): an unmanaged direct-CH D-CL7 cross-host TLS migration passed
  (47,136 parsed TLS records, zero plaintext/canary hits, guest continuity/346
  heartbeats), wrong-CA and live CP `MIGRATION_NETWORK_UNISOLATED` refusals
  were captured, and restart-triggered rotation/advertise-inventory ordering
  was observed; a full-stack Core-managed shared-storage attempt failed
  pre-send on two baseline `93c7afe9` defects (fixed later by `#1380`).
  On 2027-01-01, PR `#1428` merged the
  [Q1/W1.3 evidence](../../evidence/migration-tls-q1-qualification-1efaf7d0.md)
  on tested baseline `1efaf7d0`: the exercised narrowed Core-managed
  shared-storage scope passed (including shared-storage migration, cancel,
  failure/cleanup/retry, refusals, rotation/advertise ordering, orphan
  sweep/reaper convergence, D-CL7, exact-candidate host security regression,
  and fresh advisory snapshot), `#1396` closed 2027-01-01, and `#1427` fixed
  clean-install CP-role firmware provisioning. W1.3/Q1 remains **NOT
  QUALIFIED** pending G1 approver dispositions for unexecuted/residual items,
  G2 independent high-risk review plus security/data-protection approver
  acceptance, advisory-discharge plan §5 exit criteria disposition, G3
  maintainer approval, and D1. No pin move, advisory closure, full
  qualification, or `#1262` adoption is claimed.
- **Explicit E13 exclusions:** E12 HA-lite is superseded by ADR-051/E14
  (historical only; do not qualify or advertise); E03 (`#865`) is deferred
  pending the 3/5-node uplink lab; E11 (`#873`) is hard-fenced; E10 (`#872`)
  waits for qualified E09; E14 (`#1112`) is gated behind E09 M4 and E11
  key-separation gates. These are explicit exclusions, not silent blockers.
- **Required dependency epics:** `#866` (E04), `#869` (E07), `#870` (E08),
  `#871` (E09), `#872` (E10), `#873` (E11), `#1112` (E14), and `#1246`; `#865`
  (E03) is explicitly deferred. E13 cannot pass while a required epic remains
  unqualified unless its capability is explicitly excluded from the claim.
- **Migration heads:** Core `0020_iso_media_boot_order_operations.sql` and CP
  `0120_volume_attachment_identity.sql`; next free slots are Core `0021` and CP
  `0121`. No E13 migration is expected or reserved by this scope.

## 6. Lanes

### 6.1 CI lanes (nested KVM)

- `cluster-3-ci`: three VMs, each with `/dev/kvm`, separate kernels, on the
  shared qualification host.
- `cluster-5-ci`: five such VMs when capacity allows; otherwise a scheduled
  nightly lane with a documented host requirement.
- `cluster-1-ci`: one VM host running the CP and its node agent with no second
  enrolled node; single-host `local_only` lane.
- `cluster-2-ci`: two VMs with separate kernels, one active CP host and one
  passive peer host (both with node agents); records whether the CP is
  co-located on a node host or on a separate management host/VM, plus the
  RustFS/S3-compatible TLS endpoint for S3 scenarios.
- Purpose: regression on every merge to `main` for scenarios that fit; fast
  feedback.
- Limitation: shared CPU/memory/disk makes timing noisy; CI asserts correctness
  and gross thresholds, not p99 blackout.

### 6.2 Evidence lanes (nested-KVM on the current host; bare-metal waived)

- **2026-12-22 maintainer ruling:** the current host's nested-KVM environment is
  the authoritative qualification/evidence substrate. If a scenario passes
  there without problems, the equivalent physical-hardware/bare-metal outcome
  is assumed; separate bare-metal lanes (`cluster-*-bm`) are waived and not
  required for release claims or issue closure.
- The existing `cluster-3-ci` / `cluster-5-ci` / `cluster-1-ci` / `cluster-2-ci`
  nested-KVM lanes on the current host carry the evidence for the release
  claim, blackout, CP replication/fenced promotion, VLAN behavior, soak, and
  support-matrix numbers.
- Physical-host lanes remain optional and may still be run where available;
  when they are not run, the nested-KVM ruling above governs.
- The actual environment (nested KVM on the current host), kernel, CHV/Cloud
  Hypervisor versions, and storage/network setup are always recorded truthfully;
  "bare metal" is still never claimed for a VM.

### 6.3 Reference topology

```text
             ┌──────────────┐          ┌──────────────────┐
  mgmt net ──┤ CP host (1)  │◄─ mTLS ──►│ passive peer host│
             └──────┬───────┘          │ (artifact store) │
                    │                  └──────────────────┘
        ┌───────────┼───────────┐
     node-1      node-2      node-3   … node-5
        └───────────┴───────────┘
              storage net ── NAS (NFS export)
              tenant net  ── switch access ports (VLANs)
              S3 (optional) ── RustFS / TLS endpoint
```

The CP MAY run on a node in the lab; the evidence lane SHOULD run it on a
separate management host to exercise CP independence (CP loss ≠ node loss).
The passive peer is an enrolled node agent with the artifact receiver; it does
not serve CP traffic. Both placements and the expected/observed peer node id
are recorded: when the CP is co-located on a node host, that host is excluded
and the lowest remaining eligible `node_id` (for example `node2`) is selected;
when the CP runs on a separate management host, every enrolled node is
eligible and the lowest `node_id` is selected deterministically. A single-host
local-only lane (`cluster-1-ci`/`cluster-1-bm`) is required for the
`local_only` gate.

## 7. Scenario matrix

Each scenario has an id, lane applicability, assertion, and evidence artifact.
`1`/`2`/`3`/`5` = `cluster-<n>-ci` and/or `cluster-<n>-bm` lanes; `CI+BM` =
nested-KVM lane (and optionally bare-metal); `BM` = nested-KVM lane on the
current host after the 2026-12-22 ruling waived the separate bare-metal lane.

| ID | Scenario | Lanes | Pass assertion |
|---|---|---|---|
| L1 | Enroll 3/5 nodes from packages; inventory; explicit placement | 3,5 CI+BM | every node reachable over mTLS; no CP on node-only hosts |
| L2 | Create/start/stop/reboot/delete 40–100 VMs (scale) | 3,5 BM | all reach Running; no orphaned VMM/tap/volume; API p99 within baseline |
| L3 | Console to a VM on each node; token audience scoped | 3,5 CI | console works only for `node:<id>`; wrong-node token refused |
| L4 | Drain a host with migratable VMs; uncordon | 3,5 CI+BM | drain completes; VMs elsewhere; blocked VMs reported |
| M1 | 100 consecutive shared-storage live migrations under load | 3,5 BM | zero data-integrity failures, zero lost VMs, blackout p99 ≤ 5 s (target ≤ 1 s) on the host timeline |
| M2 | Every typed preflight refusal (contract §5.1) | 3,5 CI | refused before journaling; VM untouched; no unregistered code |
| M3 | Pre-cutover failure (dest kill, link break, before `send_migration`) | 3,5 CI | rollback; source Running; no duplicate |
| M4 | Post-`send_migration` failure (dest activation fails, CP crash) | 3,5 CI | `NeedsAttention`; `reaper_resume_state=blocked`; source **never** resumed, including after CP restart |
| M5 | Migration network is not isolated | 3 CI | refused `MIGRATION_NETWORK_UNISOLATED` **unconditionally** (no toggle) |
| M6 | `pause_first=true` with `mode=shared_storage_memory`; absent `mode` | 3 CI | refused `MIGRATION_PAUSE_FIRST_UNSUPPORTED`; absent mode still runs legacy `local_precopy` |
| M7 | Unverified host clocks during migration | 3 CI | `blackout_unknown=true`; no fabricated or progress-derived value |
| F1 | Kill a node with running VMs (no automatic VM failover) | 3,5 BM | VMs down (no auto-restart); cluster `Degraded`; no corruption |
| F2 | CP process kill/restart during create and during migration | 3,5 CI | VMs keep running; operations reconcile; no duplicate side effects |
| F3 | CP host loss and manual fenced promotion from verified replica/snapshot | 3,5 BM + 2 BM | stop/fence old CP recorded; verified point selected; DB+key+certs+identity restore; epoch/new instance/signed trust update and acks; Recovering→Ready; RPO/RTO measured; VMs unaffected/unrecreated |
| F4 | Node reboot with running VMs (no HA) | 3 BM | documented behavior; no silent data claim |
| S1 | NFS server disconnect 60 s during VM I/O | 3 BM | I/O stalls/fails as documented; no silent success; export `Degraded` |
| S2 | NFS server disconnect during migration | 3 BM | pre-cutover rollback; no split-VM |
| S3 | ENOSPC on export | 3 CI | typed refusal; no partial volume presented as ready |
| S4 | Export fsid change / remount | 3 CI | `NFS_EXPORT_IDENTITY_MISMATCH`; no writes |
| S5 | Kill stord holder under active I/O; lease expiry and re-acquire | 3 CI | new epoch only via CP grant; holder pauses then stops; `write_unfenced` reported if neither; rename never treated as CAS |
| N1 | CP↔node partition 2 min | 3,5 CI+BM | VMs run; creates denied; heal converges |
| N2 | Node↔node partition (peer_view disagreement) | 3 BM | no false failover; alert |
| N3 | Duplicate VLAN / trunk request / CHV DHCP on cluster net | 3 CI | all refused with typed errors |
| N4 | MTU mismatch | 3 BM | attach and migration refused |
| U1 | Full rolling upgrade N-1 → target | 3,5 BM | zero VM loss; per-host timeline; N-1 matrix holds |
| U2 | Failed host upgrade blocks rollout | 3 CI | `Blocked`; no skip |
| U3 | CP upgrade with VMs running | 3,5 CI | management outage ≤ 5 min; VMs unaffected |
| U4 | Abort mid-rollout; mixed fleet smoke | 3 CI | documented mixed state; smoke passes |
| U5 | Pre-cluster fleet → cluster release via the live path | 3 CI | refused `BootstrapUpgradeRequired`; then succeeds through the documented stop-based bootstrap |
| B1 | **Proposed tenant backup (E11/ADR-036):** Backup → `Uploaded` → `Verified` → `RestoreValidated`, 10 drills | 3 BM | each restore boots and passes health; checksums match; RPO advances only on `Verified` |
| B2 | **Proposed tenant backup (E11/ADR-036):** Checksum corruption / partial artifact | 3 CI | `Invalid`; not offered for restore; RPO unchanged |
| B3 | **Proposed tenant backup (E11/ADR-036):** 30-day retention simulation | 3 CI | only the expired set deleted |
| B4 | **Proposed tenant backup (E11/ADR-036):** Large volume on a no-reflink export | 3 CI | refused `BACKUP_PAUSE_WINDOW_EXCEEDED` before pausing, or an explicitly longer window |
| B5 | **Proposed tenant backup (E11/ADR-036):** Plaintext NFS / non-TLS S3 target | 3 CI | refused `BACKUP_TRANSPORT_UNQUALIFIED`; no bypass |
| H1–H8 | **Historical VM HA-lite scenarios (ADR-034/E12, superseded by ADR-051)** | — | Not cluster-1.0 gates; do not run for an active claim. Historical assertions are retained in `E12-ha-lite.md` only. Membership quorum scenarios remain covered by N1/N2 and D-CL4 tests; a two-host active-passive CP pair is not subject to the historical 2-node VM HA-lite refusal. |
| R1 | Single-host local-only replication | 1 CI+BM | no eligible peer → `local_only`; local verified snapshots run; no S3 required |
| R2 | Automatic two-host peer selection and configured-peer outage | 2 CI+BM | expected peer node id selected deterministically without `peer_node_id` (`node2` when CP is co-located, lowest eligible `node_id` when CP is separate); configured peer disappears → `degraded`/`CP_REPLICATION_PEER_UNAVAILABLE`, no silent switch |
| R3 | Snapshot bundle integrity (DB + `/etc/chv/encryption.key` + CA/CP certs + cluster identity) | 2 CI+BM | `PRAGMA integrity_check` passes; missing key/wrong key/checksum mismatch rejected; newest verified copy retained and never overwritten |
| R4 | Continuous base + commit-ordered stream and durable ack | 2 CI+BM | committed writes replicate; ack survives peer agent restart; socket/sent/unverified bytes never count; torn/live file copy rejected |
| R5 | Crash/checkpoint/schema-migration boundaries and CP restart | 2 CI | kill active/peer pre-ack, post-ack, mid-checkpoint, during migration; resume from last verified `(generation, position)`; no silent gap; restart resets `in_sync` → `syncing` |
| R6 | Offline peer beyond retention / backpressure | 2 CI | backlog bounded; no silent WAL/segment skip; new verified generation required; reconnect converges and status truthful |
| R7 | Split-brain and stale-CP refusal | 2 CI | passive DB/copied DB without promotion/trust update is refused by agents; equal epoch with different instance id fails closed; returned old CP refused |
| R8 | Fenced restore/promotion from verified point | 2 BM | recorded stop/fence confirmation; matching recovery key; DB+key+certs+identity restored; epoch increment/new instance/trust update; `Recovering → Ready`; no VM recreation; measured RPO/RTO |
| R9 | S3 optional/required with RustFS | 2 CI+BM | TLS + `PutObject` succeeds; `required=false` S3 outage leaves peer/local healthy with separate S3 state; `required=true` fails backup run/alerts with unchanged format; plain HTTP refused |
| R10 | WebUI/status truthfulness | 2 CI+BM | all enabled states (`in_sync`, `syncing`, `degraded`, `local_only`, `restore_required`) plus `disabled` observable; `in_sync` only after fresh durable ack; S3-only failure does not degrade peer; browser never reads SQLite |
| R11 | Control-plane outage continuity | 2,3,5 CI+BM | running VMs/guest networking survive full CP outage; management mutations/migrations denied; no VM restarted; agents reconverge and flush after recovery |
| Q1 | 72 h soak with steady load | 5 BM | see §8 |
| Q2 | Clock skew 5 min on one node | 3 CI | excluded from failure/HA claims; placement uses CP time |

Scenario ids are stable; evidence files reference them. A scenario that cannot
run blocks the release; it is not skipped.

## 8. Soak and pass/fail thresholds

**Soak.** 72 h continuous at 5 nodes (Proposed); a 24 h smoke soak runs nightly.
Load: 40–100 VMs (target 100 for the 5-node lane), steady CPU/memory/disk I/O,
a migration every 30 min, a tenant backup every 6 h once E11 exists plus the proposed ADR-051 verified-snapshot cadence, one rolling host restart per 24 h,
one network partition per 24 h, one CP restart per 24 h. Assertions: no VM lost;
no data-integrity failure; no unbounded memory/fd growth in CP/agent/stord/nwd;
no orphaned VMM/tap/volume; blackout p99 within SLO; management API error rate
< 0.1 % excluding injected failures. Total unplanned daemon restarts = 0; a
daemon that restarts itself is a finding even if VMs survive.

| Dimension | Threshold |
|---|---|
| Data integrity | 0 failures across all scenarios (checksums, fsck, no double-write) |
| VM loss | 0 in non-destructive scenarios |
| Migration | 100/100 successful; blackout p99 ≤ 5 s, target ≤ 1 s |
| CP replication | 0 silent gaps/checksum failures; peer ack durable across restart; `in_sync` never stale; 0 split brain/stale-writer acceptance |
| Tenant backup (proposed E11/ADR-036) | 10/10 restores boot + health; 0 checksum mismatches |
| Upgrade | 0 VM loss; N-1 matrix holds; CP outage ≤ 5 min p95 |
| Partition | 0 false failovers; 0 duplicate operations after heal |
| Management RTO | ≤ 60 min (manual fenced promotion drill) |
| Management RPO | newest durably acked replication point in normal operation; ≤ 15 min fallback to newest verified snapshot; never zero |
| Flake | 0 unexplained failures (§9.2) |

Any threshold miss fails the lane; a miss with a documented root cause and a
linked fix may be re-run, but the original failure stays in the evidence.

## 9. Data-integrity checks and no-flake policy

### 9.1 Data integrity

1. **Per-disk checksum** before/after every migration, backup, and restore
   (SHA-256 over the raw file; computed with the VM stopped or from a snapshot,
   never from a live file under write).
2. **Guest-level `fsck`** (or the guest's own integrity check) after every
   failure-injection scenario that could have produced a torn write.
3. **Double-write detection:** for every storage/migration/promotion drill,
   verify exactly one writer epoch on each NFS volume (`holder_node_id`
   history) and compare the volume digest against the last known-good backup
   where feasible.
4. **Split-VM detection:** at most one agent reports Running for a VM at any
   sampled instant; any sample with two is a failure.
5. **Operation idempotency:** after every CP/agent crash, no duplicate volume
   attachment, VM, or migration.
6. **Orphan scan:** after each scenario, no `cloud-hypervisor` process, tap,
   bridge, subinterface, snapshot, or lease without an owning record.

### 9.2 No-flake policy

- A failing scenario is a **failure**; it is not rerun to "see if it passes".
- A rerun is permitted only when the first failure has a root cause, a linked
  issue/PR, and is labeled `rerun-after-fix` with the original artifact kept.
- Retries inside a scenario are part of the scenario and must be declared; a
  scenario that only passes because of retries documents the count.
- Timing scenarios use distributions (p50/p95/p99) and a fixed threshold, not
  "best of N".
- Quarantine is not allowed for cluster-1.0 scenarios.
- The harness fails on **forbidden outcomes** even when the script exits 0
  (same convention as the existing qual harness): a leftover VMM or a data
  mismatch flips the verdict.

## 10. Evidence format

Root: `docs/evidence/cluster-1.0/<lane>/<YYYY-MM-DD>-<short-sha>/`.

```text
00-declaration.md    # claimed tiers, exclusions, host inventory
01-environment.md    # hardware, switch/NAS firmware, OS, kernel, CHV/CH versions,
                     #   host count, CP placement, artifact digests
02-commands.log      # exact commands, no edits (timestamps)
03-results.md        # scenario id → verdict → artifact path
04-metrics/          # Prometheus snapshots / histograms per SLO
05-logs/             # CP/agent/stord/nwd logs, rotated, per scenario
06-artifacts/        # manifests, checksums, fence transcripts, restore output
07-failures.md       # every failure, root cause, issue/PR, disposition
08-review.md         # independent reviewer sign-off
```

Rules: `00-declaration.md` states exactly what is and is not claimed — a missing
exclusion is a review failure. Versions and digests are recorded, not "latest".
Logs are raw; summaries live in `03-results.md`. Evidence is committed (or
linked with an immutable archive + checksum); a disappearing CI artifact is not
evidence. One bundle per lane per release candidate; reruns add a suffix and
never overwrite.

## 11. Metrics and SLOs to prove

| SLO | Source |
|---|---|
| Migration blackout p99 | agent events + guest probe ([live-migration spec](live-migration-cluster-spec.md) §12) |
| Migration success 100/100 | CP migrations table |
| CP replication lag/ack age, `in_sync` freshness | `chv_cp_replication_*` (D-CL12) |
| CP snapshot last verified/failures, S3 state | `chv_cp_snapshot_*`, `chv_cp_s3_*` |
| Management RTO ≤ 60 min | timed fenced promotion drill |
| Management RPO observed | acked `(generation, position)` / newest verified snapshot at failure |
| Tenant backup RPO observed ≤ interval (proposed E11/ADR-036) | backup runs table |
| Tenant restore RTO ≤ 30 min p95 (proposed E11/ADR-036) | restore runs |
| Inventory freshness p99 < 45 s | node metrics |
| API error rate < 0.1 % (excl. injected) | BFF/CP metrics |
| No double-write / split-VM | §9.1 checks |

SLOs are measured on the evidence lane (nested-KVM on the current host per the
2026-12-22 ruling); CI reports them as informational.

## 12. Security review checklist

Every release candidate gets a security review with these items evidenced, not
asserted:

1. **Listeners:** only the ADR-029 management listeners and the nginx edge are
   non-loopback; `deployment.topology` matches; no wildcard bind without
   `advertise_addr`; plaintext gRPC refused.
2. **Identity:** node/CP CA separation; `CN == node_id`; a revoked serial cannot
   reconnect; rotation evicts pooled clients; console token audience scoped.
3. **Secrets:** agent tokens, migration signing secret, encryption key, BMC
   credentials, S3 keys — file modes, no logs, no process args, rotation path.
4. **Storage:** NFS export exposure limited to the storage network; UID/root
   squash posture recorded; lease/epoch fencing proven (S5); no plaintext
   tenant or CP backup artifact unless explicitly allowed. CP snapshot bundles
   are client-side encrypted with a per-bundle DEK wrapped by a separate
   recovery key that never enters the bundle or S3.
5. **Network:** VLANs are access-mode only; the IPv4-only firewall limitation is
   documented; no CHV DHCP on a cluster L2; the migration network is isolated.
6. **Fencing/promotion:** historical BMC fencing is superseded (ADR-051);
   promotion requires recorded stop/network-power fence confirmation, epoch
   increment, new `cp_instance_id`, and signed trust update. Passive peer never
   serves or opens SQLite writable; `restore_required` fails closed. Recovery
   key custody is separate from `/etc/chv/encryption.key` and agent node
   credentials.
7. **Privilege:** service users (`chv`, `chv-stord`), systemd capabilities,
   `CAP_SYS_ADMIN` for nwd acknowledged; #700 same-UID residual documented.
8. **API authz:** admin-only routes (revoke, delete-backup) enforced in the
   handler, not just the UI; audit rows present. Proposed promotion/restore is
   the operator CLI `chv-controlplane adopt`, not an HTTP route, and must
   require recorded fence confirmation plus an audit row. Sync status is
   read-only for authenticated admin/viewer roles through the BFF; no direct
   SQLite access.
9. **Data paths:** restore cannot overwrite a source; delete requires an erasure
   policy; no path traversal in volume/snapshot/backup names.
10. **Supply chain:** release artifact digests verified; the package-signing gap
    disclosed if still open ([rolling-upgrade spec](rolling-upgrade-spec.md) §10).

## 13. High-risk disclosure

Per `CONTRIBUTING.md` and brief §10, these changes require PR disclosure and
linked verification evidence in the same PR:

- data-loss paths (snapshot, restore, destroy, lease force-release, NFS copy);
- isolation/sandboxing (VLAN realization, nft rules, network namespaces);
- mTLS/authz and identity (ADR-029 changes, token handling, BMC credentials);
- lifecycle authority (Core executor, CP replication/restore/promotion, CP placement);
- migrations (DB schema, forward-compat window);
- privilege grants (new capabilities, recovery-key access, root-squash exceptions).

A PR touching these without the disclosure is not mergeable, regardless of green
tests. The reviewer checks the disclosure against the evidence bundle.

## 14. Support matrix, review, and failed-lane rollback

### 14.1 Support matrix

1. Update only from a completed evidence bundle whose `00-declaration.md`
   matches the row being added.
2. A row names: capability, tier, host count, storage class, network mode,
   versions (CHV/CH/kernel/NAS/switch firmware), and exclusions.
3. No row may exceed the lane that produced it (§5). Under the 2026-12-22
   maintainer qualification ruling, a passing nested-KVM result on the current
   host is accepted as hardware-equivalent evidence; the recorded tier still
   names the nested-KVM environment truthfully.
4. Removing or narrowing a row requires a linked failure or a maintainer
   decision; rows are never silently deleted.
5. The compatibility matrix (N-1) is part of the support matrix for upgrades; a
   rollout outside it is unsupported and must be disclosed.
6. The matrix is updated in the same release PR as the evidence; a release with
   evidence but no matrix update is incomplete (brief §9 item 9).
7. Adjacent tracks (Windows, AD, Ceph/iSCSI, VXLAN, automatic CP HA/active-active) stay listed as **blocked/adjacent**, never as supported rows (brief §5). Active-passive CP replication uses the `R1`–`R11` scenarios defined in this spec (mapping to ADR-051 gates 1–11 plus its gate-12 evidence record) and its own row once evidenced.
8. Interim classes (the `nfs` class) are labeled **interim** with the sunset
   condition until the Volvisor flip.

### 14.2 Review and sign-off

The implementing agent is never the sole reviewer (brief §10). A review
agent/session with no write access checks scenario coverage against §7,
forbidden-outcome coverage, evidence completeness, disclosure, and matrix
consistency. Sign-off is recorded in `08-review.md` with reviewer identity,
date, and the exact commit/artifact digest reviewed.

### 14.3 Failed-lane rollback

If a lane fails late in a release, the release is not qualified and the support
matrix keeps the previous row. A fix requires a new candidate and a full re-run
of the affected lanes (not only the failed scenario) plus a regression subset of
the others. Evidence from the failed candidate is retained, never deleted or
overwritten.

## 15. Open questions

The earlier bare-metal availability question is **resolved** by the 2026-12-22
maintainer qualification ruling (§5/§6.2): current-host nested-KVM evidence is
accepted as hardware-equivalent and separate bare-metal lanes are waived, while
the actual nested-KVM environment is still recorded truthfully.

1. Is 72 h the right soak, or 7 days for the first cluster-1.0 release?
2. Can the 5-node lane run on the shared qualification host, or does it require
   a dedicated lab?
3. How many VMs per host define "scale" — 100 total (brief) or a per-host
   density number?
4. Should the harness own switch/NAS configuration, or is it operator
   pre-provisioned and only recorded?
5. Is a separate CP host mandatory for the evidence lane, or is CP-on-a-node
   acceptable for 3-node labs?
6. What is the evidence retention period for `docs/evidence/cluster-1.0/`?
7. Do we need a formal chaos framework, or are the scripted scenarios sufficient?
