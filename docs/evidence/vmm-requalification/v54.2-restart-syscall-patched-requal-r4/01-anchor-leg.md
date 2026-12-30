# D6-(b) Leg 01 — Anchor: kvm-smoke matrix on patched Cloud Hypervisor v54.2 (r4)

> Campaign: [#448](https://github.com/kubedoio/chv/issues/448) (D6, option (b)) · [Campaign index](README.md)
> Date: 2026-12-30 (08:38:50–08:39:35 UTC)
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

- Campaign recording baseline: `abefae39e7e1409d8e030d26c5b902dffbb054a5`
  (clean evidence worktree, branch `evidence/1246-fixed-baseline-six-leg-r4`).
- Qualification baseline: `a806cf8b085022e7529bc6cf26ab5ebf81b99ec8` (tree
  `694ad8fa...`), the clean fixed baseline for all r4 legs.
- Candidate staged at `/tmp/opencode/qual-1246-wave11-r4/build/candidate/` and
  re-verified in this campaign root:
  - upstream tarball `/tmp/opencode/ch-v54.2.tar.gz` sha256
    `8d2c3621352ab4effa05ea60244366cbef48ee3ab90bc61f7ea2149ebd393899`;
  - restart-syscall patch `v54.2-restart-syscall.patch` sha256
    `f5e387e967073fa35222d6b258b4c81752139e9339a48097524ada8f1aa18a6e`;
  - patched `vmm/src/seccomp_filters.rs` sha256 `04919778...` (pristine
    `bc1e6b6d...`); candidate `Cargo.lock` sha256 `1b97f2c3...`;
  - `cloud-hypervisor` `cloud-hypervisor v54.2.0` sha256
    `987a2323621bdde5c13db1e53a5f69796d862eb0d44530713aca890e91af7f02`;
  - `ch-remote` `ch-remote v54.2.0` sha256
    `474a08058bd1e2d41d5b15b6e96f4cda532c7dd0513e8246cb1a566007af8f64`.
- Stack binaries staged in the namespace report
  `0.4.0 (commit a806cf8b, build 2026-12-30, channel stable)`: `chv-controlplane`
  `0b33bae0...`, `chv-agent` `86cbf04f...`, `chv-stord` `323b1e89...`,
  `chv-nwd` `a6b11189...`, `chvctl` `6fc0d0a1...`, `CANDIDATE_SHA` `2e72296c...`.
  Firmware sha256 `dc2fc8f0...`; guest image
  `noble-server-cloudimg-amd64.img` sha256 `b1c9e511...`; direct image
  `ubuntu-noble-direct.raw` sha256 `6e558391...`.

## 2. Execution model and pin-safety proof

Invoked inside a private mount+net+pid namespace
(`unshare --mount --propagation private --net --pid --fork --mount-proc`) via
`launch.sh`:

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

Host guard before/after normalized diff was zero (only `captured_utc`
differs); meta records `namespace_processes_remaining=0`,
`isolated_mounts_referenced=0`, worktree status 0.

## 3. Harness result

The kvm-smoke log (`/tmp/opencode/qual-1246-wave11-r4/logs/01-anchor.log`,
sha256 `7cb155f520c428269866ebda0264112cf847abb69d067d5ea4603011cc805f00`)
records:

- host diagnostics: kernel `6.8.0-155-generic`, Ubuntu 24.04.5, `/dev/kvm`
  exists;
- candidate version gate: `[PASS] cloud-hypervisor v54.2 (system)`;
- staged stack binaries from `a806cf8b`: `chv-controlplane`, `chv-agent`,
  `chv-stord`, `chv-nwd` all report
  `0.4.0 (commit a806cf8b, build 2026-12-30, channel stable)`, `chvctl 0.4.0`;
- systemd unit validation for controlplane/agent/stord/nwd all PASS;
- generated dev environment with self-signed CA/certs and real mTLS;
- controlplane `:8080` (PID 263), stord metrics `127.0.0.1:9101` (PID 308),
  nwd metrics `127.0.0.1:9102` (PID 309), agent metrics `127.0.0.1:9100` and
  agent gRPC socket (PID 310) started and health-verified;
- 21 `[PASS]` lines, `[INFO] Test Summary` / `[RESULT] PASSED`; cleanup
  complete, `kvm-smoke rc=0`.

Log warnings are expected harness/first-boot observations (missing credential
encryption key/signing secret warnings in the generated dev config, agent
enrollment identity placeholder, disabled fabric provider, unavailable
firmware path for v1 boot dispatch); none caused a failure, and no VM
lifecycle was exercised.

## 4. Structural scope limits

kvm-smoke executes the candidate as the configured CH binary for version/health
checks only; it creates no VM, boots no guest, and exercises no serial-console
or live-migration path. Those behaviors are covered separately by legs 02–07.
This leg makes no guest-facing, migration, security, or campaign-pass claim.

## 5. Artifacts

Preserved under `/tmp/opencode/qual-1246-wave11-r4/`:

- `logs/01-anchor.log` (sha256 `7cb155f5...`),
  `logs/01-anchor-meta.txt` (sha256 `2b61a36f...`);
- `archive/01-anchor-artifacts/` (log, meta, host guards);
- `archive/01-anchor-host-before.txt` (`129db641...`),
  `archive/01-anchor-host-after.txt` (`b093d88a...`);
- note: r4 archive has no top-level `archive/SHA256SUMS` or
  `archive/candidate-provenance/`; candidate provenance hashes are recorded
  in this README and in the per-leg meta files.
