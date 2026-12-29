# D6-(b) Leg 06 — Security-regression and advisory re-check: Cloud Hypervisor v43.0/v53.0 → v54.2 candidate

> Campaign: [#448](https://github.com/kubedoio/chv/issues/448) (D6, option (b)) · [Campaign index](README.md)
> Date: 2026-12-29 (advisory snapshot during campaign; runtime leg stopped)
> Candidate: patched v54.2 `cloud-hypervisor` `987a2323...`; host pin remains v53.0 `448af3d4...`

## Verdict

**Records tier only — runtime security regression NOT RUN; no closure claim.**
A fresh upstream advisory snapshot was captured during the campaign
(`/tmp/opencode/qual-1246-l1b/archive/upstream-advisories.json`, sha256
`d451e7fd0332f0857aa9d386f24399a8540fc130a70166192fe471cfa76e9d4c`). The
campaign stopped at M4.4 before the runtime security-regression leg could
execute, so no raw-CH CVE runtime proof, disk-image locking check, or
no-new-regressions sweep was performed for the v54.2 candidate. **No advisory
closure is claimed, and the pin remains v53.0 with visible open advisories.**

## 1. Advisory snapshot (5 entries)

All entries were retrieved from the upstream GitHub advisory API on
2026-12-29 and archived verbatim as JSON (5 entries):

| GHSA / CVE | Severity | Published | Vulnerable range | Patched versions | Summary / status vs pins |
|---|---|---|---|---|---|
| `GHSA-v7p5-939x-236r` / `CVE-2026-149223` | High | 2026-12-15 | `<= v54.1` | `v55.0, v54.2` | Host File Exfiltration via Guest-Triggered QCOW2 Metadata Corruption. **Affects current v53.0 pin** (v53.0 ≤ v54.1). Candidate v54.2 is listed patched, but no closure/advisory-discharge claim is made because L1b/L1c did not pass. |
| `GHSA-3r3x-6hgg-2m38` | High | 2026-11-11 | `<= v54.0` | `v53.1, v54.1` | Use-after-free in virtio-pmem during VM shutdown. **Affects current v53.0 pin** (v53.0 ≤ v54.0). Candidate v54.2 lies outside the recorded vulnerable range and patched branch includes v54.1; no closure claim. |
| `GHSA-f47p-p25q-83rh` / `CVE-2026-45782` | High | 2026-05-14 | `v21.0 - v51.1` | `v52.0, v51.2` | Use-after-free in virtio-block Async I/O Completion. Not in v53.0/v54.2 vulnerable range per snapshot. |
| `GHSA-jmr4-g2hv-mjj6` / `CVE-2026-27211` | High | 2026-02-20 | `v34.0 - v50.0` | `v51.0, v50.1` | Host File Exfiltration via QCOW Backing File Abuse. Not in v53.0/v54.2 vulnerable range per snapshot. |
| `GHSA-g6mw-f26h-4jgp` / `CVE-2023-30612` | Medium | 2023-04-19 | `v30.0, v31.0` | `v30.1, v31.1` | Historical advisory; not in v53.0/v54.2 vulnerable range per snapshot. |

Candidate provenance supporting the snapshot check: upstream tag `v54.2` →
tag object `a14051db9368165034cda90b0d45db3b83894b73` → commit
`0fc542a644199d4fb9427ec3506208f8c4ba0670` (`build: Release v54.2`,
2026-12-15T22:19:44Z, tag unsigned); source tarball sha256
`8d2c3621352ab4effa05ea60244366cbef48ee3ab90bc61f7ea2149ebd393899`;
API captures archived at `archive/v54.2-tag-api.json` and
`archive/v54.2-tag-commit-api.json`.

## 2. Exposure and fallback implication (truthful, no discharge claim)

The current v53.0 pin remains exposed to two high-severity advisories in the
fresh snapshot (`GHSA-v7p5-939x-236r`/CVE-2026-149223 and
`GHSA-3r3x-6hgg-2m38`). The v54.2 patched candidate lies outside both
advisories' listed vulnerable ranges, but this campaign **failed** before
completing all six legs (M4.4 product defect; M4.2 Leg B boot failure; M4.5 and
runtime security regression not run). Therefore:

- the pin is **not** moved;
- no security-regression pass is claimed for v54.2;
- no advisory closure or discharge is claimed;
- L1c must not proceed until a candidate passes all six legs, after which the
  production-default TLS and security qualification and the advisory-discharge
  plan can be recorded.

## 3. Not executed (STOP)

The following v53.0-campaign security items were **not run** for this
candidate because the campaign stopped at the M4.4 genuine product defect:

- raw-CH runtime A/B for CVE-2026-27211 / GHSA-jmr4-g2hv-mjj6;
- CVE-2026-45782 records/runtime cross-check (beyond the fresh snapshot);
- disk-image locking runtime improvement re-check;
- no-new-regressions runtime sweep (raw-CH + CHV stack);
- behavioral-delta re-check.

No result is fabricated or inferred for these items.

## 4. Pin-safety, host cleanliness, and non-claims

Host pin `/usr/local/bin/cloud-hypervisor` remained v53.0
`448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc`
before/after all campaign activity; final host guard at 17:18:08Z confirmed
host services active, lab VMs alive, `/var/lib/chv/nwd` present, no
qualification residue, and no host pin change. No production code/pins/default
TLS/tokens were changed; no `CHV_ALLOW_INSECURE` or `--seccomp false/log/errno`
was used.

**Explicit non-claims:** no advisory closure, no CVE-fix qualification, no L1c
qualification, no #1246 closure, no pin move, no runtime security regression
result for v54.2.

## Artifacts

`archive/upstream-advisories.json` (sha256 `d451e7fd...`),
`archive/v54.2-tag-api.json`, `archive/v54.2-tag-commit-api.json`,
`archive/host-before.txt`, `archive/final-host-guard.txt`, and the campaign
checksum manifest `archive/SHA256SUMS`.
