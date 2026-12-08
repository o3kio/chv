# rc.17 clean install — DeleteVm / VM-drift re-verification (#857)

- **Candidate:** `v0.4.0-rc.17`
- **Tag commit:** `f0a505bd6496b4a8127999e9f30cab7bf67f61f1`
- **Published:** 2026-12-08 (GitHub pre-release)
- **Host:** Ubuntu 24.04.5 LTS, KVM, previously on `v0.4.0-rc.12`
  (`c4e588e4`, 2026-12-03)
- **Operator:** `@senolcolak`
- **Scope:** re-run the #857 create → delete drill on the clean rc.17 install
  that started the rc.17 Stage C window. This records day-1 verification; it
  does not complete the window.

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

### Evidence capture and provenance

The operator ran a scripted drill and captured its raw output. Three probes in
that script were mis-targeted and produced inconclusive blank/error output:
the tap check searched for the full VM id (taps are hashed, e.g.
`tap-3c1babdc`), the backing-file check searched `/var/lib/chv/storage`
instead of the agent's VM runtime directory, the DHCP check searched the host
file for the VM id although entries are `MAC,IP`, and the tombstone query
selected a non-existent `error_message` column. The delete itself and the
`live_vms`/VM-drift results were valid in the raw capture.

To close those gaps, the operator ran a follow-up set of read-only queries
against the same post-delete state (`captured 2026-12-08T21:47:29Z`). Those
queries are reproduced in [Appendix A](#appendix-a-supplemental-post-delete-capture)
and are the source for criteria 3 and 5, the tombstone `desired_generation`
equality/`last_error`, and the operation rows below. No operator-initiated
state change occurred between the delete and the supplemental capture; the
control plane continued its normal telemetry/reconcile loop.

## Acceptance criteria (#857)

| # | Criterion | Result |
|---|---|---|
| 1 | `DeleteVm` reaches terminal `Succeeded` | **Pass** — `Succeeded`, no error code. The concurrent `StartVm` was superseded by the delete (`Stale` / `SUPERSEDED`). |
| 2 | Cloud Hypervisor process is gone | **Pass** — no `cloud-hypervisor` process for the VM id. |
| 3 | Tap and MAC→IP line removed | **Pass** — the only remaining tap is `tap-3c1babdc`, which `/var/lib/chv/agent/vms/668abfd5…/vm-config.json` assigns to the still-running seeded `dev-vm-1`; `dnsmasq-db6fdd8c43a5f233e575c72983ee71e8.hosts` contains only `dev-vm-1`'s `02:9a:8e:b3:10:8f,10.200.0.34`. No file under `/var/lib/chv/nwd` or `/run/chv/nwd` references the deleted VM id. |
| 4 | `live_vms` excludes the row | **Pass** — `live_vms` count `0` for the VM; `live_vms` total is `1` (the seeded VM). |
| 5 | `attached_vm_id` cleared, backing file retained | **Pass** — `volume_desired_state.attached_vm_id = NULL`; the backing file remains at `/var/lib/chv/agent/vms/4f076e8cde8a973450cefa360e04554a/0a54fe9439f7364cf36764ab0006526a.img` with size `10737418240` bytes (10 GiB). |
| 6 | VM drift returns to `0` | **Pass** — VM-drift query is `0` immediately after delete and again after a 30 s reconcile/telemetry cycle. The tombstone stayed `Deleted`/converged. |

The exact VM-drift query is the orchestrator's #855 query (join `live_vms`,
compare generations against `vm_observed_state`).

## Residuals (not regressions, out of scope)

- **Total drift before and after the drill.** The fresh-install baseline
  before creating the drill VM read `total = 2`. After the drill it read `3`:
  both volumes lack an observed row (`volume drift = 2` — the seeded
  `dev-vm-1` volume and the retained drill volume, each `observed = -1`), and
  the default network is still `Pending` (`network drift = 1`), with VM
  drift `0`. The drill therefore added exactly the retained-volume unit; the
  seeded-volume and network observed-state gaps pre-date it. The metric read
  `4` transiently immediately after delete and settled to `3` after the
  reconcile/telemetry cycle. Retaining the volume is the intended `DeleteVm`
  behavior, so that extra unit is expected. The pre-existing volume/network
  observed-state gap is not caused by delete. No claim is made that total
  drift is zero.
- **Live-VM generation skew.** While the drill VM was live, VM drift briefly
  read `1` because the start bumped `desired_generation` to a wall-clock
  millisecond value while `vm_observed_state` still carried the create
  generation (the agent's observed counter does not track the control plane's
  millisecond generation). This is the pre-existing live-VM generation-scale
  skew tracked by **#860**; it is not the tombstone path, which converged
  exactly on delete.
- **Superseded start.** The dispatched start that lost the race to delete
  logged `start_vm failed: ... resource ... was not found` and was marked
  `Stale / SUPERSEDED`, consistent with the supersession behavior for an
  in-flight operation overtaken by delete.

## What this does not claim

- It does not complete the rc.17 Stage C window or qualify `v0.4.0`.
- It is not exact-tag real-KVM (`m4.x`) qualification evidence.
- It does not transfer rc.12 evidence to rc.17.

## Appendix A: supplemental post-delete capture

Read-only queries run at `2026-12-08T21:47:29Z`, after the drill reached its
terminal state. Secrets are not included.

```
--- tombstone ---
vm_id                             desired_generation  observed_generation  runtime_status  last_error
--------------------------------  ------------------  -------------------  --------------  ----------
4f076e8cde8a973450cefa360e04554a  1796765735742       1796765735742        Deleted         <null>

--- operations ---
operation_type  status     desired_generation  error_code
--------------  ---------  ------------------  ----------
CreateVm        Succeeded  1                   -
StartVm         Stale      1796765735741       SUPERSEDED
DeleteVm        Succeeded  1796765735742       -

--- backing file ---
/var/lib/chv/agent/vms/4f076e8cde8a973450cefa360e04554a/0a54fe9439f7364cf36764ab0006526a.img 10737418240 bytes

--- dev-vm-1 tap/mac ---
"mac":"02:9a:8e:b3:10:8f"
"tap":"tap-3c1babdc"

--- live taps ---
tap-3c1babdc

--- dhcp hosts ---
02:9a:8e:b3:10:8f,10.200.0.34

--- nwd refs to deleted vm ---
none

--- drift counts ---
vm=0
volume=2
network=1

--- volume observed rows ---
volume_id                         attached_vm_id                    desired_generation  observed_generation
--------------------------------  --------------------------------  ------------------  -------------------
5e2f836343dcefee2b0df9a41527001b  668abfd513f6c9c29255ecfd10260ecd  1                   -1
0a54fe9439f7364cf36764ab0006526a                                    2                   -1

--- start dispatch warning ---
Dec 08 21:35:36 dev chv-controlplane[3401250]: 2026-12-08T21:35:36.595855Z  WARN chv_controlplane_service::orchestrator: dispatch failed operation_id=StartVm-6ba376a38178896d575b777428d20bbb operation_type=StartVm error=internal error: start_vm failed: code: 'Some requested entity was not found', message: "resource vm 4f076e8cde8a973450cefa360e04554a was not found"
```

The raw scripted capture additionally recorded: pre-drill `live_vms = 1`,
VM drift `0`, total metric `2`; `StartVm` observed `Running` with a
`cloud-hypervisor` process; `DeleteVm` `Succeeded` with `live_vms` row `0`;
VM drift `0` immediately after delete and after the 30 s cycle.
