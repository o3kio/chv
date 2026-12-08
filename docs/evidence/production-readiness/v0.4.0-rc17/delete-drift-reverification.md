# rc.17 clean install — DeleteVm / VM-drift re-verification (#857)

**Candidate:** `v0.4.0-rc.17`  
**Tag commit:** `f0a505bd6496b4a8127999e9f30cab7bf67f61f1`  
**Published:** 2026-12-08 (GitHub pre-release)  
**Host:** Ubuntu 24.04.5 LTS, KVM, previously on `v0.4.0-rc.12`
(`c4e588e4`, 2026-12-03)  
**Operator:** `@senolcolak`  
**Scope:** re-run the #857 create → delete drill on the clean rc.17 install
that started the rc.17 Stage C window. This records day-1 verification; it does
not complete the window.

## Why rc.17 and not rc.16

`v0.4.0-rc.16` was cut from `628e412b` and predates both delete/drift fixes:

- #855 (PR #858) — converge `vm_observed_state` on delete and exclude
  succeeded-delete tombstones from VM drift.
- #856 (PR #859) — `chvctl` control-plane build handshake.

rc.17 is cut from `f0a505bd`, the merge of both. It also contains #706
(pause/resume/delete audit-outbox adoption) and the rc.16 governance/docs
work. rc.12 evidence was **not** transferred; the pre-upgrade host was
re-installed from scratch.

## Artifact verification

| Check | Result |
|---|---|
| Tarball | `chv-0.4.0-rc.17-linux-amd64.tar.gz` |
| SHA-256 | `1a5d16d592a19b734a113ea5e98cd5e3866a97589d1d673b26a094e01ffaf8e4` |
| Checksum file | `.sha256` matches; installer enforced `INSTALL_CHV_TARBALL_SHA256` |
| GPG signature | Good signature on the tarball checksum and on `SHA256SUMS` from `CHV Release Signing (v0.4.0 release key) <chv-release@kubedo.com>`, fingerprint `0F0F 4FC4 30EE 3A2D 5D32 33A8 D5AE B88E 373E 9107` |
| Binaries | `chv-controlplane`, `chv-agent` report `0.4.0 (commit f0a505bd, build 2026-12-08, channel stable)` |

The installer's local-tarball path warns that it does not fetch the published
signature, so the GPG checks above were run manually against
[`CHV-RELEASE-KEY.asc`](../../../release/CHV-RELEASE-KEY.asc).

## Install and build handshake

Installed with the release tarball's own `install.sh --wipe` (seeding
enabled), so the control-plane database and VMs were recreated. All four CHV
services are active and `/health` is OK.

`chvctl version` after install:

```
chvctl 0.4.0 (commit f0a505bd, build 2026-12-08, channel stable)
server: 0.4.0 (commit f0a505bd, build 2026-12-08, channel stable, api schema v1)
```

Client and server build identities match; the server line is the new #856
handshake output. Before the reinstall, the same rc.17 `chvctl` binary run
against the rc.12 server printed the unverified 404 path instead:

```
server: unavailable (does not expose /api/v1/version (404); compatibility cannot be verified — check the server URL and version)
```

The same-schema skew warning and the schema-mismatch refusal are covered by
the automated `chvctl` tests (14 compat tests, 53 contract tests); this host
run exercises the match and old-server branches.

## Drill

1. Created `drill-855` through `chvctl` on the seeded default network.
2. Started it and waited until `vm_observed_state.runtime_status = Running`;
   the Cloud Hypervisor process was present.
3. Deleted it through `chvctl` and waited for the `DeleteVm` operation.

| Item | Value |
|---|---|
| VM id | `4f076e8cde8a973450cefa360e04554a` |
| Network | `db6fdd8c43a5f233e575c72983ee71e8` |
| Volume | `0a54fe9439f7364cf36764ab0006526a` |
| `DeleteVm` operation | `Succeeded`, no error code/message |
| Tombstone | `desired_generation = observed_generation = 1796765735742`, `runtime_status = Deleted`, `last_error = NULL` |

## Acceptance criteria (#857)

| # | Criterion | Result |
|---|---|---|
| 1 | `DeleteVm` reaches terminal `Succeeded` | **Pass** — `Succeeded`. The concurrent `StartVm` was superseded by the delete (`Stale` / `SUPERSEDED`). |
| 2 | Cloud Hypervisor process is gone | **Pass** — no `cloud-hypervisor` process for the VM id. |
| 3 | Tap and MAC→IP line removed | **Pass** — the only remaining tap belongs to the still-running seeded `dev-vm-1`; `dnsmasq-db6fdd8c43a5f233e575c72983ee71e8.hosts` contains only `dev-vm-1`'s `02:9a:8e:b3:10:8f,10.200.0.34`. No `chv-nwd` file references the deleted VM id. |
| 4 | `live_vms` excludes the row | **Pass** — `live_vms` count `0` for the VM; `live_vms` total is `1` (the seeded VM). |
| 5 | `attached_vm_id` cleared, backing file retained | **Pass** — `volume_desired_state.attached_vm_id = NULL`; the 10 GiB file remains at `/var/lib/chv/agent/vms/4f076e8cde8a973450cefa360e04554a/0a54fe9439f7364cf36764ab0006526a.img`. |
| 6 | VM drift returns to `0` | **Pass** — VM-drift query is `0` immediately after delete and again after a 30 s reconcile/telemetry cycle. The tombstone stayed `Deleted`/converged. |

The exact VM-drift query is the orchestrator's #855 query (join `live_vms`,
compare generations against `vm_observed_state`).

## Residuals (not regressions, out of scope)

- The total `chv_cp_drift_count` metric is `3` after the drill, made up of
  `volume drift = 2` and `network drift = 1`; VM drift is `0`. This is
  pre-existing on the fresh install: `volume_observed_state` is empty even for
  the seeded `dev-vm-1`, and the default network is still `Pending`. No claim
  is made that total drift is zero.
- While the drill VM was live, VM drift briefly read `1` because the start
  bumped `desired_generation` to a wall-clock millisecond value while
  `vm_observed_state` still carried the create generation (the agent's observed
  counter does not track the control plane's millisecond generation). This is
  the pre-existing live-VM generation-scale skew tracked by **#860**; it is not
  the tombstone path, which converged exactly on delete.
- The dispatched start that lost the race to delete logged
  `start_vm failed: ... resource ... was not found` and was marked
  `Stale / SUPERSEDED`, consistent with the supersession behavior for an
  in-flight operation overtaken by delete.

## What this does not claim

- It does not complete the rc.17 Stage C window or qualify `v0.4.0`.
- It is not exact-tag real-KVM (`m4.x`) qualification evidence.
- It does not transfer rc.12 evidence to rc.17.
