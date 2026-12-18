# Exact-tag real-KVM full lane (m4.3–m4.8) — v0.4.0-rc.22

**Status:** `FAILED — NON-QUALIFYING` — exact-tag run
[50099726769](https://github.com/o3kio/chv/actions/runs/50099726769)
completed with conclusion `failure`. Three of six scenarios passed; m4.5,
m4.6, and m4.7 failed. This immutable tag cannot supply exact-tag
qualification, and no rerun can erase that result. Fresh-host and Stage C
remain closed.

## Candidate and release evidence

- **Candidate:** `v0.4.0-rc.22`.
- **Tag object:** `97410911c7e303333a77c962cc67983ab4903435`.
- **Tag commit:** `a353b5ea3bc88770bbd4108715fda1decf7b60b7` — the commit the
  exact-tag lane measured, not a branch head.
- **Exact-tag run:** [50099726769](https://github.com/o3kio/chv/actions/runs/50099726769),
  `workflow_dispatch` `full` on ref `v0.4.0-rc.22`, on the isolated ephemeral
  runner `chv-kvm-qual-vm-20261217T162009Z`. It ran from
  `2026-12-17T16:21:21Z` to `17:31:27Z` and finished `failure`.
- **Superseded dispatch:** run
  [50098941285](https://github.com/o3kio/chv/actions/runs/50098941285) was
  cancelled before any scenario executed because GitHub assigned it to the
  non-qualification runner `runner-2404`. It produced no artifacts and is not
  evidence for or against rc.22.
- **Pre-tag authorization smoke:** [run 50096134056](https://github.com/o3kio/chv/actions/runs/50096134056)
  on `release/0.4` at commit `a353b5ea` passed `m4.3-lifecycle` (`rc=0`, 503 s).
  It is commit-equivalent to the tag but is **not** exact-tag or full-lane
  evidence.
- **Blocked predecessors:** `v0.4.0-rc.20` and `v0.4.0-rc.21` are published but
  blocked and unqualified. rc.21's tag contains only `CHANGELOG.md` and the
  #1098 m4.3 harness change; it lacks #1096 and #1095 and failed its exact-tag
  lane [50093303894](https://github.com/o3kio/chv/actions/runs/50093303894) at
  enrollment in all six scenarios. Neither tag was moved and no evidence is
  transferred from those artifacts.

## Environment

The lane ran on the isolated ephemeral self-hosted `chv-kvm` runner VM:
Ubuntu 24.04.5 LTS, kernel `6.8.0-147-generic`, 12 vCPU, approximately 23 GiB
RAM, and `/dev/kvm` with nested KVM. It is a dedicated
nested-virtualization runner, **not bare metal or a field host**. The
fresh-host lane uses systemd-nspawn separately and was not run for rc.22.

## Verified results

The following table is from the downloaded `results.tsv`, cross-checked
against `summary.md`, each scenario log, the runner's retained copy, and the
final GitHub run conclusion.

| Scenario | Result | rc | Duration | Evidence |
|---|---|---:|---:|---|
| `m4.3-lifecycle` | **PASS** | 0 | 492 s | `m4.3-artifacts` |
| `m4.4-network` | **PASS** | 0 | 493 s | `m4.4-artifacts` |
| `m4.5-storage` | **FAIL** | 1 | 1065 s | `m4.5-artifacts`, `logs/m4.5-storage.log` |
| `m4.6-migration` | **FAIL** | 1 | 283 s | `m4.6-artifacts`, `logs/m4.6-migration.log` |
| `m4.7-faults` | **FAIL** | 1 | 913 s | `m4.7-artifacts`, `logs/m4.7-faults.log` |
| `m4.8-perf-soak` | **PASS** | 0 | 881 s | `m4.8-artifacts` |

The environment preflight built and staged the candidate binaries from
`a353b5ea3bc88770bbd4108715fda1decf7b60b7`; all four daemon binaries and
`chvctl` report that commit. Every scenario reached the initial
`TenantReady` gate and the post-network-create gate (two recorded
`node state TenantReady` gates per scenario). m4.3 and m4.8 each ended with
zero errors and one warning; m4.4 recorded zero errors and one warning. The
three failing scenarios ended with one error. No `TenantReady` gate converts
a failed scenario into a pass.

### Failure record

- **m4.5 Leg G (LVM boot volume):** the create-time LVM boot flow reached
  `qemu-img convert` and logged the out-of-band seed, but the guest produced
  no kernel banner within 420 s and the leg failed with
  `guest did not boot from the LVM boot volume`. The lane exposed an unsafe
  create-time VMM/LV ordering window. The successor harness must settle the
  asynchronous create task, stop and reap the create-time VMM, prove the LV
  OFD write lock is free, seed out-of-band, then start and verify persistence.
- **m4.6 Leg N9 (#1057 destination recovery):** after the destination stord
  was killed during `BULK_COPY`, the source task correctly became `FAILED`
  with a non-empty transport error and the restarted destination re-bound its
  receiver listener. The old harness then waited for the superseded
  `refusing to truncate` behavior and manually removed the partial. The
  product had already applied #1057 recovery semantics; the retry remained
  blocked by the destination's unresolved migration journal and the leg
  aborted. The successor harness must verify automatic cleanup of
  stord-created destination partial/journal state without operator deletion.
- **m4.7 F2 (agent kill during start):** the blind second start remained
  accepted, but the durable Core `start_vm` operation remained
  `accepted`/`running`, no advancing guest-logind evidence appeared, and the
  Core-journal terminal gate timed out. Agent restart classification marked
  the running start operation `InspectRequired`. The successor harness must
  inspect actual VMM/API/CP state, resolve the exact `InspectRequired`
  operation via `ResolveInspectRequiredOperation`, then retry and require
  fresh guest-userspace evidence.
- **m4.7 F5 (#1057 source/destination recovery):** the killed source task was
  durably rehydrated as `FAILED`, and the destination removed its
  stord-created partial. The old harness instead treated the terminal
  `FAILED` task as a forbidden zombie, expected the partial to be retained,
  and required the obsolete `refusing to truncate` refusal. The successor
  harness must test the implemented #1057 recovery contract.

Warnings in the logs did not change any verdict. They covered the documented
M2.5 delete-retention residuals (m4.3, m4.5, and m4.8), one missing ARP-entry
observation (m4.4), two fault-injection windows that were missed because
`CreateVm` had already succeeded (m4.7 F1/F4), and re-opening a refused
hydrated migration handle (m4.7 F5). The m4.8 pass is a runner-local
performance/soak baseline only, not a scale or throughput qualification.

## Uploaded artifact verification

Both GitHub artifacts were downloaded through the API and their SHA-256
digests matched GitHub's artifact metadata:

```text
5ee90ab85d918060424579f8fbe837701bd5047ffa58f16c6d27e2cbe67f5fbd  nightly-kvm-full-50099726769 (artifact 17144561498)
acb76598c7dea32dec4ab0d019bd18bbaaa607c15427a81271bbbe931545c54e  nightly-kvm-full-50099726769-results (artifact 17142094847)
```

The full and results-only `results.tsv` files are identical, the summary
records candidate `a353b5ea3bc88770bbd4108715fda1decf7b60b7`, and the
scenario evidence directories are present for all six scenarios. Failed
post-mortem deployments remained on the runner at
`/var/lib/chv-qual/deployments/chv-qual-failed-chv-qual-AKSkpz` (m4.5),
`chv-qual-failed-chv-qual-Fjerfx` (m4.6), and
`chv-qual-failed-chv-qual-mSI3Kk` (m4.7).

## Successor boundary

Qualification-harness corrections belong on `main`, not on the frozen rc.22
tag. PR [#1100](https://github.com/o3kio/chv/pull/1100) updates the m4.5 Leg
G VMM/lock ordering, m4.6 N9 and m4.7 F5 #1057 recovery assertions, m4.7 F2
health-based `InspectRequired` resolution, and deterministic receiver-listener
waits. It cannot retroactively qualify rc.22. A successor RC must be cut and
must pass its own exact-tag real-KVM and fresh-host lanes before Stage C opens.

## What this does and does not claim

- The passing scenarios are evidence for those scenarios on the rc.22 product
  tree in the disclosed nested-KVM CI environment only. The overall lane is a
  failure and rc.22 is **not qualified**.
- This record does not claim a completed Stage C window, stable `v0.4.0`,
  field or bare-metal evidence, or multi-host qualification.
- It does not transfer any result to or from rc.20, rc.21, a future candidate,
  or a pre-tag smoke.
- Stage C is **not open**. A new 21–30 day window requires a clean install of
  a published successor artifact after both successor exact-tag lanes pass.