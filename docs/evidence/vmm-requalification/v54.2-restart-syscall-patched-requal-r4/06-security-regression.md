# D6-(b) Leg 06 — Security regression and advisory re-check on patched Cloud Hypervisor v54.2 (r4)

> Campaign: [#448](https://github.com/kubedoio/chv/issues/448) (D6, option (b)) · [Campaign index](README.md)
> Date: 2026-12-30 (09:10:27–09:10:50 UTC)
> Host: `dev`, kernel `6.8.0-155-generic`, Ubuntu 24.04.5, `/dev/kvm`
> Candidate: patched v54.2 `cloud-hypervisor` sha256 `987a2323621bdde5c13db1e53a5f69796d862eb0d44530713aca890e91af7f02`, `ch-remote` sha256 `474a08058bd1e2d41d5b15b6e96f4cda532c7dd0513e8246cb1a566007af8f64`
> Host pin under comparison: v53.0 `448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc`

## Verdict

**COMPLETED rc=0** on the first r4 attempt. The runtime security-regression
checks ran against the patched v54.2 candidate in a private mount+net+pid
namespace and passed; no host pin, host service, or lab VM was disturbed.
**No advisory closure, CVE-fix qualification, or #1246 closure is claimed**:
the fresh 2026-12-30 advisory snapshot still lists five advisories, including
two high-severity advisories affecting pinned v53.0, and the v54.2 candidate
lies outside their recorded vulnerable ranges only per the recorded snapshot.
The advisory-discharge plan remains in force.

## 1. Method and pin safety

- Private mount+net+pid namespace; candidate executed by path and the host
  pin read-only by path for A/B comparison. `host_pin_sha256` and
  `host_pin_sha256_after` in `results.json` are both `448af3d4...`; candidate
  in `results.json` is `987a2323...`.
- Runner wrapper `security-run.sh` sha256
  `51615e14...`; campaign script `security_qual.py` sha256
  `465fc2be6fac34c631015c3a0f1d2eadbe82725a2e2905b06df82548dc6884f9`
  (archive copy matches the live script). Log
  `logs/06-security.log` sha256 `348e3d7d...`; meta
  `logs/06-security-meta.txt` sha256 `9d89bd26...`; host guard before/after
  normalized diff zero. No failed security attempt was needed.
- The candidate was launched with production-default seccomp; no `--seccomp`
  weakening, `CHV_ALLOW_INSECURE`, token, or config change was used.

## 2. Runtime checks

Raw results JSON: `archive/06-security-artifacts/out/results.json` sha256
`fd9f7f9e...` (also `logs` copy/reference in `06-security-meta.txt`).

| Check | Result | Evidence |
|---|---|---|
| Crafted QCOW2 header mapping A/B (`CVE-2026-149223` / `GHSA-v7p5-939x-236r`) | **Candidate rejects crafted mapping; host v53.0 baseline remains unchanged** | Candidate: `api_ok=True final_rc=0`, log contains `Request failed` (virtio-block `I/O error`), settle elapsed `1.003 s`, image sha256 `88c47434...` → `887b4493...` (the crafted mapping requests failed with `I/O error` and the image digest changed). Host pin v53.0: empty log and unchanged image after settle `8.019 s`. This is a runtime A/B observation, not an advisory-closure claim. |
| Backing-files default-off (`GHSA-...`/`CVE-2026-27211` probe) | **FAIL-CLOSED** | `api_ok=False early_rc=1 final_rc=1`, `canary_in_fds=False`, canary sha unchanged `93f58785...`, startup error chain ends with `MaxNestingDepthExceeded` for `evil.qcow2` (no backing-file traversal). |
| Raw-disk launch posture (`raw_ch_posture`) | **PASS** | `api_ok=True final_rc=0`; raw disk launched with default seccomp (threads snapshot: `Seccomp=2`, filters 1–2, 7 threads at snapshot), no unexpected TCP listeners, serial socket present; disk lock held while running and released after exit. |
| Live disk-locking probe (`disk_locking_live`) | **PASS** | While VMM running: `locked_by_vmm=True errno=11` (`Resource temporarily unavailable`); after exit: `locked_by_vmm=False` and probe lock `acquired`; `qemu-img info` rc=0. |

## 3. Advisory and upstream provenance re-check

Fresh snapshot captured 2026-12-30 in `archive/upstream-advisories.json`
(sha256 `b77f51ab...`) still lists the same five entries. Two remain open
against pinned v53.0:

| Advisory | Class | Recorded vulnerable range | Patched | Pinned v53.0 status |
|---|---|---|---|---|
| `GHSA-3r3x-6hgg-2m38` | virtio-pmem use-after-free during VM shutdown | `<= v54.0` | `v53.1`, `v54.1` | **Affected** by recorded range |
| `GHSA-v7p5-939x-236r` / `CVE-2026-149223` | QCOW2 metadata host file exfiltration | `<= v54.1` | `v55.0`, `v54.2` | **Affected** by recorded range |

Older entries (`GHSA-f47p-p25q-83rh` / `CVE-2026-45782` and
`GHSA-jmr4-g2hv-mjj6` / `CVE-2026-27211`) are recorded as patched before
v53.0. The patched v54.2 candidate lies outside both vulnerable ranges in the
snapshot and the runtime checks above passed; no closure or release-artifact
claim is made, the candidate is a custom build, and the pin stays v53.0.

Archived upstream captures: `archive/v54.2-tag-api.json` (`a3f74f5e...`),
`archive/v54.2-tag-commit-api.json` (`413ff590...`),
`archive/v54.1-v54.2-compare.json` (`2358359c...`),
`archive/v54.2-fix-commit-5b8ecd4eeb30.json` (`ca32735c...`) and
`archive/v54.2-fix-commit-5b8ecd4eeb30.patch` (`c061c6f2...`).

## 4. Scope limits and non-claims

- The runtime checks cover the specific crafted-header, backing-default-off,
  raw-posture, and live-locking scenarios above under default seccomp; they
  are not a complete security audit and do not establish CVE-fix qualification.
- No advisory closure; pinned v53.0 remains exposed to the two high-severity
  advisories by recorded range.
- No pin move, no full L1 qualification, no full-stack TLS qualification, no
  #1246 closure, and no `#1262` feature adoption.
- The 2026-12-29 v53.0 advisory-discharge plan and exposure/mitigation analysis
  in [`2026-12-29-1246-v53-advisory-discharge-plan.md`](../../../plans/2026-12-29-1246-v53-advisory-discharge-plan.md)
  remain in force; see its updated status for the r4 candidate/re-pin decision.

## Artifacts

`archive/06-security-artifacts/` (log, meta, host guards, `out/results.json`,
`security_qual.py`); `logs/06-security.log` (`348e3d7d...`),
`logs/06-security-meta.txt` (`9d89bd26...`), `archive/upstream-advisories.json`
(`b77f51ab...`). The r4 archive has no top-level checksum manifest; individual
hashes are recorded here and in `06-security-meta.txt`.
