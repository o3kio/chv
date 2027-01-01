---
title: "E13 — Hardening, scale, chaos, and field qualification"
labels:
  - p2
  - pre-production
program: cluster-1.0
wave: 8
depends_on:
  - E00
  - E01
  - E02
  - E03  # deferred; explicit exclusion from the current qualification claim
  - E04
  - E05
  - E06
  - E07
  - E08
  - E09
  - E10  # waits for qualified E09; explicit exclusion until then
  - E11  # route fence retained; explicit exclusion from the current claim
  - E14  # held behind E09 M4 + E11 gates; explicit exclusion
---

## 1. Summary

Run the program's qualification gate: 3- and 5-host scale runs, 40–100 VMs,
soak, failure injection, security review, support-matrix sign-off, and the
evidence pack that every capability claim depends on.

## 2. Goal

Produce a reviewed evidence pack that either qualifies the cluster features at
a stated tier or records the exact failures that block the claim; no feature
is described as production-capable without it.

### Recorded qualification scope and exclusions (2026-12-29; aligned 2026-12-30)

The [Wave 9 maintainer decision record](../../2026-12-29-wave9-maintainer-decisions.md)
§4.3 (`#875`) requires an explicit tiered qualification scope now, aligned
with the existing tier vocabulary in
[`cluster-qualification-spec.md`](../../../specs/cluster/cluster-qualification-spec.md)
§5 (`[CI-VERIFIED]`, `[CONTAINER-VERIFIED]`, `[KVM-VERIFIED]`,
`[MULTI-HOST-VERIFIED]`, `[FIELD-QUALIFIED]`; cluster claim tiers are capped
by the weakest lane that produced the evidence). This epic records the tier
actually reached in the evidence pack and support matrix and never claims the
tier intended. This scope record creates no field-qualification claim, changes
no release status or support matrix, and enables no capability token.

**Status (2026-12-30):** E13 is **not started** as a terminal qualification
gate; no E13 evidence pack (`docs/evidence/cluster-1.0/E13-qualification.md`)
exists.

#### Current implementation/evidence tiers vs unqualified claims

| Area | Current implementation/evidence tier | Claim status |
|---|---|---|
| Single-host release profile | Existing single-host `[QUALIFIED — KVM-VERIFIED]` lineage on nested KVM; stable `v0.3.0`; candidate `v0.4.0-rc.23` published with exact-tag lanes passed, Stage C open (day 1 recorded, not complete) | **Single-host remains the only qualified/supported deployment profile.** No new E13 qualification claim; rc.23 is unqualified. |
| Multi-host / cluster-1.0 | Code-supported; existing nested-KVM lab/partial records: E01 (3/5-node transport), E04 (partial 3-node snapshot/clone), E07 (two-/three-host NFS), E09 (two-node legacy NFS shared-storage live-migration lab), E12 nested-lab infrastructure, and dated lab smokes; E02/E05/E06/E08 are local/unit/contract only. No declared repeatable 3/5-node matrix, soak, chaos, security, or field pack. | **`[CODE-SUPPORTED, UNQUALIFIED]`.** No `[MULTI-HOST-VERIFIED]`, field, HA, scale, or production-capability claim. |
| E13 terminal gate | Not started; no evidence pack or independent sign-off | No `[FIELD-QUALIFIED]` or cluster-1.0 terminal qualification claim. |
| `#1246` VMM migration TLS / pin | Pinned Cloud Hypervisor remains **v53.0** with two high-severity advisories visible (`GHSA-3r3x-6hgg-2m38`; `GHSA-v7p5-939x-236r` / `CVE-2026-149223`). Fixed-baseline r4 six-leg campaign passed at leg/harness tier; production-default TLS passed at root/non-root adapter/runtime tier only. The 2026-12-30 lab run is **historical partial lab evidence only** ([PR #1374](https://github.com/o3kio/chv/pull/1374), merged to `main` as `2a24e669`): unmanaged direct-CH D-CL7 cross-host TLS migration PASS (47,136 parsed TLS records, zero plaintext/canary hits, guest continuity/346 heartbeats), wrong-CA and live CP `MIGRATION_NETWORK_UNISOLATED` refusals captured, and restart-triggered rotation/advertise-inventory ordering observed; the full-stack Core-managed shared-storage attempt failed pre-send on two baseline `93c7afe9` defects (fixed later by `#1380`). On 2027-01-01, PR `#1428` merged the [Q1/W1.3 evidence](../../../evidence/migration-tls-q1-qualification-1efaf7d0.md) on `1efaf7d0`: exercised narrowed Core-managed shared-storage scope PASS, `#1396` closed 2027-01-01, `#1427` fixed clean-install CP-role firmware provisioning. | **Not qualified at full L1.** W1.3/Q1 pending G1 approver dispositions, G2 review/security acceptance, advisory-discharge plan §5 exit criteria disposition, G3 maintainer approval, and D1; no pin move, advisory closure, or `#1262` row adoption; v53.0 advisory exposure remains visible. |

**2026-12-30 lab evidence traceability:** The historical partial lab
observations above and below are recorded in the
claim-approval-and-qualification/lab plan merged via
[PR #1374](https://github.com/o3kio/chv/pull/1374) (branch
`evidence/1246-live-lab-20261230`, commit `4ce01b58`; merged to `main` as
`2a24e669`). They are partial supporting evidence only, not qualification
evidence. **2027-01-01 update:** [PR #1428](https://github.com/o3kio/chv/pull/1428)
merged the [Q1/W1.3 evidence](../../../evidence/migration-tls-q1-qualification-1efaf7d0.md)
on tested baseline `1efaf7d0`: exercised narrowed Core-managed shared-storage
scope PASS, but **NOT QUALIFIED** pending G1/G2/G3/D1 and advisory-discharge
exit criteria; `#1396` closed 2027-01-01 and `#1427` fixed clean-install
CP-role firmware provisioning.

The existing [E09 live-migration lab record](../../../evidence/cluster-1.0/E09-live-migration.md)
is a two-node nested-KVM NFS shared-storage legacy-authority lane; it is not
the repeatable 3/5-node matrix or a Core-managed live-migration qualification.

#### Included scope (only when prerequisites/evidence exist)

- The implemented cluster baseline and the applicable scenarios in §3/§7/§9,
  with each claim capped at its evidenced tier (nested-KVM evidence on the
  current host per the 2026-12-22 ruling, recorded truthfully as nested KVM).
- E04, E07, E08, and E09 are included only when their own prerequisites and
  qualification evidence are complete; E09 live migration remains gated on
  `#869`/`#870`, `#1246`, and P7-5/P7-6 lab evidence.

#### Explicit exclusions

- **E12 HA-lite — superseded by ADR-051/E14.** Historical only; do not qualify
  or advertise HA-lite. No cluster-1.0 claim.
- **E03 VLAN-aware networking (`#865`) — explicitly deferred** pending the
  3/5-node uplink lab; no partial VLAN code.
- **E11 tenant backup/restore (`#873`) — hard-fenced** (`501
  NOT_IMPLEMENTED`); bounded implementation plan only after E04/E07/E09
  prerequisites.
- **E10 rolling upgrade/evacuation (`#872`) — waits for qualified E09**; no
  implementation or claim now.
- **E14 active-passive CP replication (`#1112`) — gated** behind E09
  shared-storage live-migration M4 and E11 key-separation gates; no
  implementation, replication transport, S3, promotion, HA, or DR claim.

These exclusions are not silent blockers; the evidence pack/support matrix
must list them explicitly alongside the tier actually reached. This recorded
scope decision closes no issue and makes no capability claim.

#### Required dependencies and migration heads

- Required dependency epics whose qualification or explicit exclusion gates
  E13: `#866` (E04), `#869` (E07), `#870` (E08), `#871` (E09), `#872` (E10),
  `#873` (E11), `#1112` (E14), and `#1246` (pinned v53.0 migration TLS
  blocker). `#865` (E03) is explicitly deferred/excluded.
- E13 cannot pass while a required epic remains unqualified unless its
  capability is explicitly excluded from the claim.
- Current committed migration heads: Core
  `0020_iso_media_boot_order_operations.sql`
  (`crates/cellhv-core-store/migrations`) and CP
  `0120_volume_attachment_identity.sql` (`cmd/chv-controlplane/migrations`).
  Next free slots are Core `0021` and CP `0121`. **No E13 migration is
  expected**, and no migration slot is reserved by this scope.

## 3. Scope

All scope items below are subject to the recorded tiered scope and exclusions
above; excluded capabilities are not active claim candidates.

- Scale: 3 and 5 hosts, 40–100 VMs, sustained load, live migrations, drains.
- Chaos: node kill, network partition, storage disconnect, CP restart,
  migration cancel/failure, active-I/O lease expiry, post-cutover CP crash,
  no-reflink backup, bootstrap upgrade, passive peer outage/backpressure,
  replication gap/checksum, fenced promotion/stale-CP refusal.
- Security: mTLS posture, lease/epoch integrity, credential redaction,
  override audit (no self-attestation), unconditional migration isolation,
  tenant isolation on VLANs, recovery-key/bundle secret handling.
- Performance: blackout percentiles, migration throughput, CP replication
  lag/ack age, promotion RTO, management RPO, backup RPO/RTO, restore time.
- Field qualification notes and the support matrix.

## 4. Non-goals

- New feature implementation; defects found here spawn their own epics.
- Cross-major upgrades, multi-site DR, overlay networking.
- Replacing existing release gates; this adds a cluster-specific gate.

## 5. Dependencies

- E13 is the terminal qualification gate for the implemented cluster baseline
  and the applicable active epics (E12 HA-lite is superseded by ADR-051/E14),
  but the recorded tiered scope above treats deferred/fenced/gated epics as
  explicit exclusions rather than silent blockers.
- **Required dependency epics (qualification or explicit exclusion gates
  E13):** `#866` E04, `#869` E07, `#870` E08, `#871` E09, `#872` E10, `#873`
  E11, `#1112` E14, and `#1246` (pinned Cloud Hypervisor v53.0 migration
  TLS/pin blocker). `#865` E03 is explicitly deferred and excluded.
- **Included when prerequisites/evidence exist:** E00, E01, E02, E04, E05,
  E06, E07, E08, and E09 only when its own prerequisites and qualification
  evidence are complete.
- **Explicit exclusions from the current qualification claim until separately
  qualified:** E12 HA-lite (superseded by E14; historical only), E03 (`#865`,
  deferred pending 3/5-node uplink lab), E10 (`#872`, waits for qualified
  E09), E11 (`#873`, route fence retained; plan only after E04/E07/E09), and
  E14 (`#1112`, held behind E09 M4 + E11 key-separation gates).
- **Current `#1246` truth:** pinned v53.0 advisory exposure remains visible; the
  r4 fixed-baseline six-leg campaign passed at leg/harness tier and
  root/non-root adapter/runtime TLS tier only; 2026-12-30 lab evidence is
  historical partial evidence recorded in the plan merged via
  [PR #1374](https://github.com/o3kio/chv/pull/1374) (`2a24e669`). On 2027-01-01,
  [PR #1428](https://github.com/o3kio/chv/pull/1428) merged the
  [Q1/W1.3 evidence](../../../evidence/migration-tls-q1-qualification-1efaf7d0.md)
  on `1efaf7d0` (exercised narrowed Core-managed shared-storage scope PASS;
  `#1396` closed 2027-01-01; `#1427` fixed clean-install CP-role firmware
  provisioning). W1.3/Q1 remains NOT QUALIFIED pending G1/G2/G3/D1 and
  advisory-discharge exit criteria; no full L1 qualification, pin move,
  advisory closure, or `#1262` adoption is claimed.
- Current committed migration heads (2027-01-01) are Core `0020` and CP
  `0120_volume_attachment_identity.sql`; next free slots are Core `0021` and CP
  `0121`. No E13 migration is expected or
  reserved. The support matrix and evidence pack must record these exclusions
  and the tier actually reached; E13 cannot pass while a required epic remains
  unqualified unless its capability is explicitly excluded from the claim.

## 6. Design

Qualification is a repeatable harness, not a manual demo: scenarios are
declared, run, and recorded with machine-checkable pass/fail. Evidence is
written under `docs/evidence/cluster-1.0/` with a run id, versions, topology,
and the raw artifacts needed to reproduce.

A failed scenario is a first-class result. The support matrix records the
tier actually reached, never the tier intended.

### Files and crates

- `Makefile` (`integration-kvm`, `integration-kvm-source`,
  `integration-kvm-packages`)
- `proposed: scripts/qualify-cluster.sh` (topology + scenario driver)
- `proposed: tests/cluster-qualification/**` (scenario definitions)
- `docs/specs/cluster/cluster-qualification-spec.md`
- `docs/evidence/cluster-1.0/INDEX.md` (from E00)
- `proposed: docs/evidence/cluster-1.0/E13-qualification.md`
- `proposed: docs/SUPPORT-MATRIX.md` (rendered from `compat.toml`)

## 7. Work breakdown

1. Define scenario matrix and pass/fail assertions per contract SLO.
2. Harness: provision 3/5 nested-KVM hosts, install packages, enroll.
3. Scale runs: 40–100 VMs, live migration loop, drain/upgrade, soak.
4. Chaos runs: kill/partition/disconnect/CP-restart/cancel, active-I/O lease
   expiry, post-cutover CP crash, no-reflink backup, bootstrap upgrade,
   passive-peer outage/retention pressure, replication gap/checksum, fenced
   promotion and stale-epoch refusal.
5. Gates that are specifically non-negotiable before any claim (D-CL1…D-CL13):
   - concurrent lease race has exactly one winner and rename is never treated
     as CAS;
   - a holder under active I/O that loses renewal pauses then stops; failure to
     do either reports `write_unfenced` and no grant follows;
   - `send_migration` success is cutover and the source never auto-resumes,
     including after a CP crash;
   - membership quorum (D-CL4) is not CP replication/promotion quorum; the
     passive CP peer is not a voter;
   - ADR-051 gates pass: local-only, deterministic peer selection, verified
     bundle integrity (DB + key + certs + identity), durable peer ack across
     restart, peer outage/retention fail-closed `restore_required`, split-brain/
     stale-CP refusal, fenced promotion epoch/trust and no VM recreation,
     RustFS optional/required S3, and truthful WebUI sync states;
   - migration isolation is enforced unconditionally; a combined
     storage/migration segment is refused;
   - backup `Uploaded` does not advance RPO; `Verified` does; the drill produces
     `RestoreValidated`;
   - blackout is measured on the host timeline or reported `blackout_unknown`,
     never synthesized from progress;
   - a pre-cluster fleet upgrade refuses the live path and succeeds through the
     stop-based bootstrap.
6. Security review checklist execution and remediation tracking.
7. Publish evidence pack + support matrix + release notes input.
8. Independent reviewer sign-off.

## 8. Error handling

No new product error codes. Harness failures use a qualification vocabulary:

| Code | Condition |
|---|---|
| `QUALIFY_ENV_INVALID` | Topology or package state does not match the scenario |
| `QUALIFY_ASSERTION_FAILED` | A measured SLO or invariant was violated |
| `QUALIFY_EVIDENCE_MISSING` | Required artifact was not captured |
| `QUALIFY_FLAKE_SUSPECTED` | Failure not reproducible within N retries |

A flake is not a pass. `QUALIFY_EVIDENCE_MISSING` blocks sign-off even when
the scenario "looked fine".

## 9. Tests and evidence

- Unit/integration for the harness itself (setup, assertions, artifact
  capture), run in CI on a small topology.
- 3-node lane: full scenario matrix, 40+ VMs, soak ≥ 24 h.
- 5-node lane: full scenario matrix, up to 100 VMs, two-failure chaos, rolling
  upgrade.
- Failure injection: every scenario in §3 with recorded outcome and recovery.
- Gate evidence: each D-CL gate in §7.5 has a named scenario, raw artifact, and
  pass/fail row; a missing artifact is `QUALIFY_EVIDENCE_MISSING` and blocks
  sign-off.
- Evidence (proposed): `docs/evidence/cluster-1.0/E13-qualification.md` indexing every
  run, plus per-scenario artifacts.

## 10. Risks and rollback

- Risk: nested KVM performance invalidates an SLO. Mitigation: record the
  actual nested-KVM environment truthfully and treat an SLO miss as a failed
  scenario; under the 2026-12-22 maintainer ruling, current-host nested-KVM
  evidence is hardware-equivalent and separate bare-metal lanes are waived.
- Risk: evidence is irreproducible. Mitigation: run id, versions, topology,
  and raw metrics retained.
- Risk: pressure to claim ahead of evidence. Mitigation: support matrix is the
  only allowed source; release notes link to it.
- Rollback: a failed gate does not roll back code; it blocks the claim and
  returns the defect to the owning epic.

## 11. References

- `docs/specs/cluster/cluster-qualification-spec.md`
- `docs/plans/2026-12-08-chv-cluster-program-brief.md` (§9 DoD)
- The cluster contracts under `docs/specs/contracts/` (including the seven core contracts and `chv-control-plane-replication-v1.md`)
- `docs/specs/contracts/chv-cluster-compatibility-matrix-v1.md` (§7)
- `docs/specs/contracts/chv-control-plane-replication-v1.md`
- `docs/plans/epics/cluster-1.0/E14-control-plane-replication.md`
- [Wave 9 maintainer decisions](../../2026-12-29-wave9-maintainer-decisions.md)
- [Wave 11 open-issue analysis plan](../../2026-12-29-wave11-open-issue-analysis-and-next-phase-plan.md)
- [v53.0 advisory-discharge plan](../../2026-12-29-1246-v53-advisory-discharge-plan.md)
- [fixed-baseline r4 evidence](../../../evidence/vmm-requalification/v54.2-restart-syscall-patched-requal-r4/README.md)
- [PR #1374](https://github.com/o3kio/chv/pull/1374) (branch `evidence/1246-live-lab-20261230`, commit `4ce01b58`; merged to `main` as `2a24e669`; 2026-12-30 lab plan/record)
- [E09 live-migration lab evidence](../../../evidence/cluster-1.0/E09-live-migration.md)
- `CONTRIBUTING.md` (high-risk change disclosure)
- `docs/release/PIPELINE.md` (release gate integration)

**No capability claim.** This epic exists to bound claims: the support matrix
states the tier reached, and anything not exercised here stays unclaimed.
