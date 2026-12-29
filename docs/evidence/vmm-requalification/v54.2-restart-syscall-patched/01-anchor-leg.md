# D6-(b) Leg 01 — Anchor: kvm-smoke matrix on patched Cloud Hypervisor v54.2

> Campaign: [#448](https://github.com/kubedoio/chv/issues/448) (D6, option (b)) · [Campaign index](README.md)
> Date: 2026-12-29 (15:55:54–15:56:37 UTC)
> Execution: isolated qualification run; docs/evidence only, no repo changes during the leg
> Host: `dev`, Ubuntu 24.04.5 LTS, 32 vCPU AMD EPYC, 62 GiB RAM, `/dev/kvm`, kernel `6.8.0-155-generic`

## Verdict

**PASS at harness tier** (`leg_rc=0`). The patched v54.2 candidate
(`cloud-hypervisor` sha256 `987a2323...`, `ch-remote` sha256 `474a0805...`) is
executable on this host/kernel, matches the rebuilt candidate digests, and
passes the kvm-smoke deployment/health matrix (`21 PASS / 0 WARN / 0 FAIL`,
`[RESULT] PASSED`). **No guest-facing claim** is made: kvm-smoke never boots a
VM (its lifecycle section is a TODO stub).

## 1. Provenance and candidate identity

- Source tarball `/tmp/opencode/ch-v54.2.tar.gz` sha256
  `8d2c3621352ab4effa05ea60244366cbef48ee3ab90bc61f7ea2149ebd393899`;
  patch `v54.2-restart-syscall.patch` sha256
  `f5e387e967073fa35222d6b258b4c81752139e9339a48097524ada8f1aa18a6e`;
  pristine `vmm/src/seccomp_filters.rs` `bc1e6b6d...` → patched `04919778...`.
- Candidate rebuilt with `cargo build --locked --all --release --features mshv
  --target x86_64-unknown-linux-musl` under `rustc/cargo 1.98.1`; exact
  provenance in `/tmp/opencode/qual-1246-l1b/build/candidate/build-provenance.txt`.
- Pre/post namespace identity checks:
  `/usr/bin/cloud-hypervisor` and `/usr/local/bin/cloud-hypervisor` sha256
  `987a2323621bdde5c13db1e53a5f69796d862eb0d44530713aca890e91af7f02`
  (`cloud-hypervisor v54.2.0`); `/usr/local/bin/ch-remote` sha256
  `474a08058bd1e2d41d5b15b6e96f4cda532c7dd0513e8246cb1a566007af8f64`
  (`ch-remote v54.2.0`).

## 2. Execution model and pin-safety proof

Invocation (inside private mount+net+pid namespace via `unshare --mount
--propagation private --net --pid --fork --mount-proc`):

```bash
CHV_CLOUD_HYPERVISOR_VERSION=v54.2 CHV_TEST_TIMEOUT=30 \
  bash scripts/integration/kvm-smoke.sh --binary-dir /var/lib/chv-qual/bin
```

Namespace-local bind mounts placed the rebuilt candidate over
`/usr/local/bin/cloud-hypervisor` and `/usr/local/bin/ch-remote`; `/run`,
`/var/lib/chv`, `/var/lib/chv-qual`, and the read-only images were isolated.
The bind mounts vanished with the namespace; the host pin was never written.

| Point | Host `/usr/local/bin/cloud-hypervisor` sha256 | Host `--version` |
|---|---|---|
| Host before leg | `448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc` | v53.0 |
| Inside namespace (pre/post) | `987a2323621bdde5c13db1e53a5f69796d862eb0d44530713aca890e91af7f02` | v54.2.0 |
| Host after leg | `448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc` | v53.0 |

Host guard before/after differed only in `captured_utc`; no isolated mounts or
processes remained; worktree status was clean.

## 3. Harness result

The kvm-smoke log (`/tmp/opencode/qual-1246-l1b/logs/01-anchor.log`) records:

- host diagnostics: kernel `6.8.0-155-generic`, Ubuntu 24.04.5, `/dev/kvm`
  exists;
- candidate version gate: `System cloud-hypervisor matches requested v54.2 —
  using it`, `[PASS] cloud-hypervisor v54.2 (system)`;
- staged CHV stack binaries from `ffc0af75`: `chvctl 0.4.0`,
  `chv-controlplane`/`chv-agent`/`chv-stord`/`chv-nwd`
  `0.4.0 (commit ffc0af75, build 2026-12-29, channel stable)`;
- systemd unit validation for controlplane/agent/stord/nwd all PASS;
- generated dev environment with self-signed CA/certs and real mTLS;
- controlplane `:8080`, stord metrics `127.0.0.1:9101`, nwd metrics
  `127.0.0.1:9102`, agent metrics `127.0.0.1:9100`, agent gRPC socket all
  started and health-verified;
- `[INFO] Test Summary` / `[RESULT] PASSED`; cleanup complete, `kvm-smoke rc=0`.

Warnings in the log are expected harness/first-boot observations (missing
credential encryption key/signing secret warnings in the generated dev config,
agent enrollment identity placeholder, disabled fabric provider, unavailable
firmware path for v1 boot dispatch); none caused a failure, and no VM lifecycle
was exercised.

## 4. Structural scope limits

kvm-smoke executes the candidate as the configured CH binary for version/health
checks only; it creates no VM, boots no guest, and exercises no serial-console
or live-migration path. Those behaviors are covered (or attempted) by legs
02–06. This leg makes no guest-facing, migration, or security claim.

## 5. Artifacts

Preserved under `/tmp/opencode/qual-1246-l1b/`:

- `logs/01-anchor.log`, `logs/01-anchor-meta.txt`;
- `archive/01-anchor-artifacts/01-anchor.log`,
  `01-anchor-meta.txt`, `01-anchor-host-before.txt`,
  `01-anchor-host-after.txt`.
