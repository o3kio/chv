# D6-(b) Leg 01 — Anchor: kvm-smoke matrix on patched Cloud Hypervisor v54.2 (r2)

> Campaign: [#448](https://github.com/kubedoio/chv/issues/448) (D6, option (b)) · [Campaign index](README.md)
> Date: 2026-12-29 (19:28:19–19:29:01 UTC)
> Execution: isolated qualification run; docs/evidence only, no repo changes during the leg
> Host: `dev`, Ubuntu 24.04.5 LTS, 32 vCPU AMD EPYC, 62 GiB RAM, `/dev/kvm`, kernel `6.8.0-155-generic`

## Verdict

**PASS at harness tier** (`leg_rc=0`). The patched v54.2 candidate
(`cloud-hypervisor` sha256 `987a2323...`, `ch-remote` sha256 `474a0805...`) is
executable on this host/kernel, matches the re-verified candidate digests, and
passes the kvm-smoke deployment/health matrix (`21 PASS / 0 WARN / 0 FAIL`,
`[RESULT] PASSED`). **No guest-facing claim** is made: kvm-smoke never boots a
VM (its lifecycle section is a TODO stub).

## 1. Provenance and candidate identity

- Campaign baseline: `59c4cd754003fd25b2c86e135587504847b32352` (clean evidence
  worktree, branch `evidence/1246-six-leg-requal-r2`).
- Candidate reused from the prior L1b staging and re-verified in this campaign
  root (2026-12-29T19:25:00Z): expected vs observed binary digests and versions
  matched:
  - upstream tarball `/tmp/opencode/ch-v54.2.tar.gz` sha256
    `8d2c3621352ab4effa05ea60244366cbef48ee3ab90bc61f7ea2149ebd393899`;
  - restart-syscall patch `v54.2-restart-syscall.patch` sha256
    `f5e387e967073fa35222d6b258b4c81752139e9339a48097524ada8f1aa18a6e`;
  - patched `vmm/src/seccomp_filters.rs` sha256 `04919778...`;
  - `cloud-hypervisor` `cloud-hypervisor v54.2.0` sha256
    `987a2323621bdde5c13db1e53a5f69796d862eb0d44530713aca890e91af7f02`;
  - `ch-remote` `ch-remote v54.2.0` sha256
    `474a08058bd1e2d41d5b15b6e96f4cda532c7dd0513e8246cb1a566007af8f64`.
  - Reuse verification record: `archive/candidate-provenance/reuse-verification.txt`
    (sha256 `6dd7c0087d11fafbed06bbb45ce88f98223e0eb3ec0791726156ef2dec14ff52`).
- Stack binaries staged in the namespace report
  `0.4.0 (commit 59c4cd75, build 2026-12-29, channel stable)`: `chv-controlplane`
  `c1f6f129...`, `chv-agent` `dab81505...`, `chv-stord` `71080a96...`,
  `chv-nwd` `89e30c03...`, `chvctl` `be5caa94...`, `CANDIDATE_SHA` `55a4659c...`.
  Firmware sha256 `dc2fc8f0...`; guest image
  `noble-server-cloudimg-amd64.img` sha256 `b1c9e511...`.

## 2. Execution model and pin-safety proof

Invoked inside a private mount+net+pid namespace
(`unshare --mount --propagation private --net --pid --fork --mount-proc`):

```bash
CHV_CLOUD_HYPERVISOR_VERSION=v54.2 CHV_TEST_TIMEOUT=30 \
  bash scripts/integration/kvm-smoke.sh --binary-dir /var/lib/chv-qual/bin
```

Namespace-local bind mounts placed the re-verified candidate over
`/usr/local/bin/cloud-hypervisor` and `/usr/local/bin/ch-remote`; `/run`,
`/var/lib/chv`, `/var/lib/chv-qual`, and the read-only images were isolated.
The candidate identity was checked before and after the kvm-smoke run inside
the namespace and matched:
`/usr/bin/cloud-hypervisor` and `/usr/local/bin/cloud-hypervisor`
`987a2323...` (`cloud-hypervisor v54.2.0`), `/usr/local/bin/ch-remote`
`474a0805...` (`ch-remote v54.2.0`).

| Point | Host `/usr/local/bin/cloud-hypervisor` sha256 | Host `--version` |
|---|---|---|
| Host before leg | `448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc` | v53.0 |
| Inside namespace (pre/post) | `987a2323621bdde5c13db1e53a5f69796d862eb0d44530713aca890e91af7f02` | v54.2.0 |
| Host after leg | `448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc` | v53.0 |

Host guard before/after differed only in `captured_utc`;
`namespace_processes_remaining=0`, `isolated_mounts_referenced=0`, worktree
status 0.

## 3. Harness result

The kvm-smoke log (`/tmp/opencode/qual-1246-l1b-r2/logs/01-anchor.log`, sha256
`f97795141777c6ace1da9099bc5247858f3573876ccb530553961cc2b2b191a1`) records:

- host diagnostics: kernel `6.8.0-155-generic`, Ubuntu 24.04.5, `/dev/kvm`
  exists;
- candidate version gate: `System cloud-hypervisor matches requested v54.2 —
  using it`, `[PASS] cloud-hypervisor v54.2 (system)`;
- staged stack binaries from `59c4cd75`: `chv-controlplane`, `chv-agent`,
  `chv-stord`, `chv-nwd` all report
  `0.4.0 (commit 59c4cd75, build 2026-12-29, channel stable)`, `chvctl 0.4.0`;
- systemd unit validation for controlplane/agent/stord/nwd all PASS;
- generated dev environment with self-signed CA/certs and real mTLS;
- controlplane `:8080` (PID 258), stord metrics `127.0.0.1:9101` (PID 303),
  nwd metrics `127.0.0.1:9102` (PID 304), agent metrics `127.0.0.1:9100` and
  agent gRPC socket (PID 305) started and health-verified;
- `[INFO] Test Summary` / `[RESULT] PASSED`; cleanup complete, `kvm-smoke rc=0`.

Log warnings are expected harness/first-boot observations (missing credential
encryption key/signing secret warnings in the generated dev config, agent
enrollment identity placeholder, disabled fabric provider, unavailable firmware
path for v1 boot dispatch); none caused a failure, and no VM lifecycle was
exercised.

## 4. Structural scope limits

kvm-smoke executes the candidate as the configured CH binary for version/health
checks only; it creates no VM, boots no guest, and exercises no serial-console
or live-migration path. Those behaviors are covered separately by legs 02–06.
This leg makes no guest-facing, migration, security, or campaign-pass claim.

## 5. Artifacts

Preserved under `/tmp/opencode/qual-1246-l1b-r2/`:

- `logs/01-anchor.log` (sha256 `f9779514...`),
  `logs/01-anchor-meta.txt` (sha256 `107b4fc2...`);
- `archive/01-anchor-artifacts/01-anchor.log`,
  `01-anchor-meta.txt`, `01-anchor-host-before.txt`,
  `01-anchor-host-after.txt`;
- `archive/01-anchor-host-before.txt`, `archive/01-anchor-host-after.txt`;
- `archive/candidate-provenance/reuse-verification.txt`;
- campaign checksum manifest `archive/SHA256SUMS`.
