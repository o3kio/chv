# Exact-tag real-KVM full lane (m4.3–m4.8) — v0.4.0-rc.23

**Status:** `PASS` 6/6 — exact-tag run
[50303508733](https://github.com/o3kio/chv/actions/runs/50303508733)
completed with conclusion `success` on the published `v0.4.0-rc.23` ref
(`e057da25953f80c39783d9d1cd93594e56cc7300`). All six scenarios passed with
`rc=0`. This is CI nested-KVM evidence, not field or bare-metal evidence, and
it does not itself open or complete the Stage C window. A separate clean
install of the published tarball on the nested-KVM test host `dev` began at
`2026-12-18T15:00:19Z` (completion banner at `15:00:53Z`) and opened the
21–30 day window; the window is open, not complete
([day-1 record](clean-install-day1.md)).

## Candidate and release evidence

- **Candidate:** `v0.4.0-rc.23`.
- **Tag object:** `b53cf04bbd8827653c128b4f9ded24a4dd4ca71b`.
- **Tag commit:** `e057da25953f80c39783d9d1cd93594e56cc7300` — the commit the
  exact-tag lane measured, not a branch head.
- **Exact-tag run:** [50303508733](https://github.com/o3kio/chv/actions/runs/50303508733),
  `workflow_dispatch` `full` on ref `v0.4.0-rc.23`, on the isolated ephemeral
  runner `chv-kvm-qual-vm-20261218T131823Z`. It was created at
  `2026-12-18T13:18:46Z`; the `Weekly full qualification (m4.3–m4.8)` job ran
  from `2026-12-18T13:18:52Z` to `2026-12-18T14:14:53Z` and finished
  `success`. The nightly chaos job was skipped.
- **Blocked predecessors:** `v0.4.0-rc.20` and `v0.4.0-rc.21` are published but
  blocked and unqualified. `v0.4.0-rc.22` is published and non-qualifying after
  its exact-tag real-KVM lane failed overall (3/6 passed). Their tags were not
  moved and no evidence is transferred from those artifacts.

## Environment

The lane ran on the isolated ephemeral self-hosted `chv-kvm` runner VM:
Ubuntu 24.04.5 LTS, kernel `6.8.0-147-generic`, 12 vCPU, approximately 22 GiB
RAM, 107 GiB free disk at preflight, and `/dev/kvm` with nested KVM. It is a
dedicated nested-virtualization runner, **not bare metal or a field host**.
The fresh-host lane uses systemd-nspawn separately on the same isolated runner
VM and is recorded in
[fresh-host-qualification.md](fresh-host-qualification.md).

## Verified results

The table below is from the downloaded `results.tsv`, cross-checked against
`summary.md`, each scenario log, the uploaded artifacts, and the final GitHub
run conclusion.

| Scenario | Result | rc | Duration | Evidence |
|---|---|---:|---:|---|
| `m4.3-lifecycle` | **PASS** | 0 | 470 s | `m4.3-artifacts`, `logs/m4.3-lifecycle.log` |
| `m4.4-network` | **PASS** | 0 | 419 s | `m4.4-artifacts`, `logs/m4.4-network.log` |
| `m4.5-storage` | **PASS** | 0 | 926 s | `m4.5-artifacts`, `logs/m4.5-storage.log` |
| `m4.6-migration` | **PASS** | 0 | 165 s | `m4.6-artifacts`, `logs/m4.6-migration.log` |
| `m4.7-faults` | **PASS** | 0 | 439 s | `m4.7-artifacts`, `logs/m4.7-faults.log` |
| `m4.8-perf-soak` | **PASS** | 0 | 797 s | `m4.8-artifacts`, `logs/m4.8-perf-soak.log` |

Zero `FAIL` or `FORBIDDEN` lines appear in the six scenario logs.

### Environment preflight and candidate identity

`logs/env-preflight.log` ended `errors=0 warnings=0`. It confirmed
`/dev/kvm`, the required host tools, and Cloud Hypervisor v53.0 with SHA-256
`448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc`. It verified
the edk2 `ch-97eeb7b09` firmware (`CLOUDHV.fd`, 4194304 bytes, SHA-256
`dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624`) and the
noble guest seed image (580 MiB, SHA-256
`8b30889c4dd7210ebb9a875fb57ea0a678064afcbeea2c73fc921352dacf8757`).

The preflight built release binaries from
`e057da25953f80c39783d9d1cd93594e56cc7300` (finished in 1m27s), staged them,
and recorded every binary reporting commit `e057da25`: `chv-controlplane`,
`chv-agent`, `chv-stord`, and `chv-nwd` each reported `0.4.0` / build
`2026-12-18` / channel `stable`; `chvctl` reported `chvctl 0.4.0`.

### Harness gates exercised

All five post-restart `TenantReady` gates fired and passed:

```text
m4.4:      [PASS] node returned to TenantReady after nwd restart
m4.5 Leg C:[PASS] node returned to TenantReady after stord restart
m4.5 Leg G:[PASS] node returned to TenantReady after the LVM restart
m4.7 F3:   [PASS] F3 retry: node returned to TenantReady after stord respawn
m4.7 F4:   [PASS] F4 retry: node returned to TenantReady after nwd respawn
```

m4.5 completed with `local file (VM-integrated) + LVM (stord layer +
VM-integrated) qualified`, including Leg G loopback VG provision, boot/persist
checks, and residue assertions. m4.6 completed its two-stord mTLS migration
scenario with the positive leg plus 9 negative/failure legs fail-closed; the
previously failing N9 destination-recovery leg passed its #1057 assertions and
reached `COMPLETED` with a byte-identical post-recovery comparison. m4.7 F3/F4
retries created and cleaned up volumes through the respawned stord/nwd.

## Warnings (documented classes, not failures)

Warnings are warn-only in the harness; no assertion is skipped. Observed
classes:

| Scenario | Warning | Class |
|---|---|---|
| `m4.3` | `Leg D: guest cputime did not advance (29 → 29) — idle guest?` | workload-dependent liveness heuristic; the same CH process, VM identity, and 60 s API-outage assertions passed |
| `m4.3` | `BFF list still renders the VM after delete` | M2.5 deferred-scope retention (authority-side delete) |
| `m4.4` | `no ARP entry for 10.200.0.223` | informational neighbor-table check; host→guest policy connectivity passed |
| `m4.5` | volume row and backing retained after VM delete | M2.5 residual class |
| `m4.7` | F1 and F4 `CreateVm window missed (op state 'Succeeded')` | kill-window heuristic; recovery assertions unchanged and passed |
| `m4.8` | soak preamble VMs remain visible in the BFF list and retain rows/backings | documented M2.5 deferred scope; each cycle's physical cleanup is asserted |

The m4.8 pass is a runner-local performance/soak baseline only, not a scale or
throughput qualification.

## Uploaded artifact verification

Both GitHub artifacts were downloaded through the API and their SHA-256
digests matched GitHub's artifact metadata:

```text
aca2f93a3d4f4718f40d02f886e6268de094f5be2091258e6631a7c604f1c3f7  nightly-kvm-full-50303508733 (artifact 17234791009)
8c863c4222af2b07222b60d532fd2eebf9a0792b0c47adee5e95fb771fdf26a0  nightly-kvm-full-50303508733-results (artifact 17234016739)
```

The full and results-only `results.tsv` files are identical, the summary
records candidate `e057da25953f80c39783d9d1cd93594e56cc7300`, and the scenario
evidence directories are present for all six scenarios.

## What this does and does not claim

- It claims the six M4 scenarios pass on the rc.23 product tree in the CI
  nested-KVM environment, including an exact-tag run on the published tag. The
  tests ran on `e057da25` itself; no result is transferred from rc.22 or any
  earlier candidate.
- It does **not** claim a completed Stage C window, candidate qualification, or
  a stable `v0.4.0` tag. Stage C opens only with a clean install of the
  published rc.23 artifact after both exact-tag lanes pass; it is not opened by
  this lane record. A separate [rc.23 clean install](clean-install-day1.md)
  opened the window at `2026-12-18T15:00:19Z` with day 1 recorded; it remains
  open and incomplete, so rc.23 is still unqualified.
- It does **not** claim field, bare-metal, multi-host, or cluster-1.0
  capability evidence. The lane is single-node; cluster features retain their
  own lab/contract boundaries and remain unqualified for production.
