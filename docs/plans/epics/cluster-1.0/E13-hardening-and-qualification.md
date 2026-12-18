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
  - E03
  - E04
  - E05
  - E06
  - E07
  - E08
  - E09
  - E10
  - E11
  - E14
---

## 1. Summary

Run the program's qualification gate: 3- and 5-host scale runs, 40–100 VMs,
soak, failure injection, security review, support-matrix sign-off, and the
evidence pack that every capability claim depends on.

## 2. Goal

Produce a reviewed evidence pack that either qualifies the cluster features at
a stated tier or records the exact failures that block the claim; no feature
is described as production-capable without it.

## 3. Scope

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

- All active epics E00–E11 and E14 (E12 superseded). This is the terminal gate.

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

- Risk: nested KVM performance invalidates an SLO. Mitigation: bare metal for
  any claim above the nested tier; record the tier.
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
- `CONTRIBUTING.md` (high-risk change disclosure)
- `docs/release/PIPELINE.md` (release gate integration)

**No capability claim.** This epic exists to bound claims: the support matrix
states the tier reached, and anything not exercised here stays unclaimed.
