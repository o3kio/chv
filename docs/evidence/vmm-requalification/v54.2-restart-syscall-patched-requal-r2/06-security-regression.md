# D6-(b) Leg 06 — Security-regression and advisory re-check: Cloud Hypervisor v53.0 → patched v54.2 candidate (r2)

> Campaign: [#448](https://github.com/kubedoio/chv/issues/448) (D6, option (b)) · [Campaign index](README.md)
> Date: 2026-12-29 (clean runtime run 19:50:53–19:51:11 UTC; wrapper finished 19:51:16 UTC)
> Candidate: patched v54.2 `cloud-hypervisor` sha256 `987a2323621bdde5c13db1e53a5f69796d862eb0d44530713aca890e91af7f02`; host pin remains v53.0 `448af3d4...`

## Verdict

**COMPLETED rc=0 on the clean third attempt** (first two harness-only
attempts preserved). Both the fresh advisory/upstream-provenance snapshot and
the raw-CH runtime security regression executed against the patched v54.2
candidate. Observed runtime results are recorded below. **No advisory closure,
CVE-fix qualification, pin move, L1c/TLS qualification, or #1246 closure is
claimed**, and the host pin remains exposed to two high-severity advisories
in the fresh snapshot. The campaign is still not a full pass because M4.2
Leg B failed on the packaged-config defect.

## 1. Clean runtime execution and harness attempts

- **Attempt 1** (`archive/06-security-artifacts/attempt1-harness-api-read-bug/`):
  `api_request` waited for EOF on Cloud Hypervisor's keep-alive micro-http
  connection, timed out, and misclassified `api_ok`; fixed to parse HTTP
  `Content-Length`. Preserved log/meta/host guards and `NOTE.txt`.
- **Attempt 2** (`archive/06-security-artifacts/attempt2-premature-shutdown/`):
  the 0.3 s settle read the candidate log before the async warning flushed,
  making the candidate A/B log appear empty; fixed to wait up to 8 s for the
  `Request failed` marker (script before fix preserved as
  `security_qual.py.before-attempt3`, sha256 `a11bccac...`; results.json
  preserved sha256 `dc4a2d2e...`; diff to the final script archived at
  `archive/06-security-artifacts/security_qual.attempt2-to-final.diff`).
- **Attempt 3 (clean, completed, `leg_rc=0`)**:
  `archive/06-security-artifacts/out/results.json` sha256
  `4645a1788f51ade6354b736ff2bf6f43d4a6fa13310cea809354dd58a1c71ece`;
  archived script `archive/06-security-artifacts/security_qual.py` sha256
  `a7797e24b3d58c62b6f6240ece388ba864404f8557661563b0777934bca5bc93`
  matches the live `/tmp/opencode/qual-1246-l1b-r2/security/security_qual.py`.
  Run command (private mount+net+pid namespace, loopback up; candidate by
  path, host pin read-only by path for A/B):

  ```bash
  unshare --mount --propagation private --net --pid --fork --mount-proc \
    bash -c 'ip link set lo up; exec python3 /tmp/opencode/qual-1246-l1b-r2/security/security_qual.py'
  ```

  Meta: started 19:50:53Z, finished 19:51:11Z, `leg_rc=0`,
  `candidate_processes_remaining=0`; candidate/`ch-remote` digests matched;
  host pin `448af3d4...` before/after; worktree status 0.

## 2. Runtime security regression results

All four tests used the patched candidate by path with default production
flags only; the forbidden `--seccomp false/log/errno` flags were never used.

### 2.1 CVE-2026-149223 crafted-header-mapping A/B

Crafted writable QCOW2 with `backing_files=on` (header-mapping image) run
against candidate and host pin v53.0:

| Target | `api_ok` | `final_rc` | CH log | Image sha256 before → after |
|---|---|---|---|---|
| Candidate v54.2 | `True` | `0` | 32 `Request failed` lines, including sector 0 I/O error (`Request { request_type: In, sector: 0, ... }`), 11,308 B | `88c47434...` → `887b4493...` |
| Host pin v53.0 | `True` | `0` | empty (0 lines) | `88c47434...` unchanged |

The candidate stop-marker `Request failed` was seen (`settle_s_elapsed=1.002`
against requested 8 s); the v53.0 pin had no marker and settled the full
`8.017 s`. Candidate image hash changed after the rejected I/O; the v53.0
image was unchanged. This is an observed runtime behavioral difference under
the crafted QCOW2 probe, not an advisory-discharge claim.

### 2.2 CVE-2026-27211 backing-default-off check

Candidate VM boot with a QCOW2 backing/file-abuse input and default
`backing_files=off` (flag not enabled): `api_ok=False`, `early_rc=1`,
`final_rc=1`; fail-closed error chain includes
`UnsupportedFeature ... Some(MaxNestingDepthExceeded)`; canary file sha256
unchanged `93f58785...` → `93f58785...`; `canary_in_fds=False`.

### 2.3 Raw-CH boot posture

Candidate raw disk boot (`raw_ch_posture`): `api_ok=True`, `final_rc=0`;
7 threads (`cloud-hyperviso`, `vmm`, `http-server`, `vmm_signal_hand`,
`serial-manager`, `vcpu0`, `kvm-nx-lpage-re`); all threads `Seccomp=2`,
`NoNewPrivs=1`, filters 1 on `cloud-hyperviso`/`vmm`/`http-server` and
filters 2 on `vmm_signal_hand`/`serial-manager`/`vcpu0`/`kvm-nx-lpage-re`;
no TCP listeners for the PID; 94 fds total (5 socket fds, 78 anon fds);
serial socket mode `0700` uid/gid `0`. By contrast the host-pin process
snapshot recorded during the crafted-QCOW2 A/B showed `NoNewPrivs=0`,
`Seccomp=0`, `Seccomp_filters=0` with default flags (reported as observed).

### 2.4 Live disk-image locking

While the candidate VM was running, the disk lock probe reported
`locked_by_vmm=True errno=11 Resource temporarily unavailable`; after clean
exit it reported `locked_by_vmm=False result=acquired`; `qemu-img info`
returned `rc=0`; no candidate processes remained. This re-checks the runtime
locking behavior observed in the clean run (`disk_locking_live`).

## 3. Advisory snapshot and upstream provenance (5 entries)

Fresh upstream GitHub advisory API snapshot captured during the campaign and
archived verbatim as `archive/upstream-advisories.json` (sha256
`d451e7fd0332f0857aa9d386f24399a8540fc130a70166192fe471cfa76e9d4c`):

| GHSA / CVE | Severity | Published | Vulnerable range | Patched versions | Summary / status vs pins |
|---|---|---|---|---|---|
| `GHSA-v7p5-939x-236r` / `CVE-2026-149223` | High | 2026-12-15 | `<= v54.1` | `v55.0, v54.2` | Host File Exfiltration via Guest-Triggered QCOW2 Metadata Corruption (writable QCOW2 with `backing_files=on`). **Affects current v53.0 pin** (v53.0 ≤ v54.1). Candidate v54.2 is listed patched and rejected the crafted probe with I/O errors, but no closure/advisory-discharge claim is made. |
| `GHSA-3r3x-6hgg-2m38` | High | 2026-11-11 | `<= v54.0` | `v53.1, v54.1` | Use-after-free in virtio-pmem during VM shutdown. **Affects current v53.0 pin** (v53.0 ≤ v54.0). Candidate v54.2 lies outside the recorded vulnerable range; no closure claim. |
| `GHSA-f47p-p25q-83rh` / `CVE-2026-45782` | High | 2026-05-14 | `v21.0 - v51.1` | `v52.0, v51.2` | Use-after-free in virtio-block Async I/O Completion. Not in v53.0/v54.2 vulnerable range per snapshot. |
| `GHSA-jmr4-g2hv-mjj6` / `CVE-2026-27211` | High | 2026-02-20 | `v34.0 - v50.0` | `v51.0, v50.1` | Host File Exfiltration via QCOW Backing File Abuse. Not in v53.0/v54.2 vulnerable range per snapshot; backing-default-off probe failed closed. |
| `GHSA-g6mw-f26h-4jgp` / `CVE-2023-30612` | Medium | 2023-04-19 | `v30.0, v31.0` | `v30.1, v31.1` | Historical advisory; not in v53.0/v54.2 vulnerable range per snapshot. |

Candidate provenance supporting the snapshot check: upstream tag `v54.2` →
tag object `a14051db9368165034cda90b0d45db3b83894b73` → commit
`0fc542a644199d4fb9427ec3506208f8c4ba0670` (`build: Release v54.2`,
2026-12-15T22:19:44Z, tag unsigned); source tarball sha256
`8d2c3621352ab4effa05ea60244366cbef48ee3ab90bc61f7ea2149ebd393899`.
API captures archived as `archive/v54.2-tag-api.json`,
`archive/v54.2-tag-commit-api.json`, and
`archive/v54.1-v54.2-compare.json` (sha256 `42395be4...`, 6 commits including
`5b8ecd4eeb30 block: qcow: reject cluster mappings onto the image header`;
fix commit JSON sha256 `b901fbd3...` and patch sha256 `c061c6f2...`).

## 4. Exposure and truthful implication (no discharge claim)

The host pin remains v53.0 (`448af3d4...`) and is exposed to two high-severity
advisories in the fresh snapshot (`GHSA-v7p5-939x-236r`/CVE-2026-149223 and
`GHSA-3r3x-6hgg-2m38`). Candidate v54.2 lies outside both listed vulnerable
ranges and the runtime probes completed with the observed results above, but
this campaign **did not achieve a full six-leg pass** (M4.2 Leg B packaged
`[tls].client_ca_path` defect). Therefore:

- the pin is **not** moved;
- no advisory closure or discharge is claimed;
- no production-default TLS / L1c qualification is claimed;
- L1c must not proceed until a candidate passes all six legs, after which the
  production-default TLS and security qualification and advisory-discharge
  plan can be recorded.

## 5. Pin-safety, host cleanliness, and non-claims

Host pin `/usr/local/bin/cloud-hypervisor` remained v53.0
`448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc`
before/after; host guard before/after differed only in `captured_utc`; no
candidate processes remained and worktree status was 0. Final host guard at
`2026-12-29T20:02:58Z` (`archive/final-host-guard.txt`, sha256
`59edbadd...`) confirmed host services/lab VMs intact, no qualification
residue, host pin unchanged, and `/var/lib/chv/nwd` still absent (external
baseline condition disclosed in README). No production code/pins/default
TLS/tokens were changed; no `CHV_ALLOW_INSECURE` or `--seccomp false/log/errno`
was used.

**Explicit non-claims:** no advisory closure, no CVE-fix qualification, no
L1c qualification, no #1246 closure, no pin move, no claim that the full
six-leg campaign passed.

## Artifacts

`archive/06-security-artifacts/out/results.json` (sha256 `4645a178...`),
`archive/06-security-artifacts/security_qual.py` (sha256 `a7797e24...`),
preserved attempts 1/2 under `archive/06-security-artifacts/attempt1-*` and
`attempt2-*`, `archive/upstream-advisories.json` (sha256 `d451e7fd...`),
`archive/v54.2-tag-api.json`, `archive/v54.2-tag-commit-api.json`,
`archive/v54.1-v54.2-compare.json`, `archive/v54.2-fix-commit-*.json`/`.patch`,
`logs/06-security.log`, `logs/06-security-meta.txt`, host guards, and the
campaign checksum manifest `archive/SHA256SUMS`.
