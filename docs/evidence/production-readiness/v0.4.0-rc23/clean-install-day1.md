# rc.23 clean install and day-1 drill — v0.4.0-rc.23

- **Candidate:** `v0.4.0-rc.23`
- **Tag commit:** `e057da25953f80c39783d9d1cd93594e56cc7300`
- **Published:** 2026-12-18T00:12:11Z (GitHub pre-release;
  <https://github.com/o3kio/chv/releases/tag/v0.4.0-rc.23>). Release workflow
  [50184436905](https://github.com/o3kio/chv/actions/runs/50184436905)
  concluded `success`.
- **Host:** the qualification/test instance `dev`
  (`dev.cos1.cluster.local`, `10.1.199.188`) — Ubuntu 24.04.5 LTS, kernel
  `6.8.0-155-generic`, 32 vCPU, 62.3 GiB RAM, nested KVM
  (`systemd-detect-virt` = `kvm`; `/dev/kvm` is character device `10:232`). It
  is a KVM guest, not bare metal, and unrelated lab/runner VMs share the host
  kernel.
- **Operator:** `@senolcolak`
- **Scope:** the clean install that opens the rc.23 Stage C window at
  `2026-12-18T15:00:19Z`, plus the same #857 create → start/stop/start →
  delete drill as rc.19. This records day 1; it does not complete the 21–30 day
  window and does not qualify `v0.4.0`.

## Artifact verification

| Check | Result |
|---|---|
| Tarball | `chv-0.4.0-rc.23-linux-amd64.tar.gz` |
| SHA-256 | `6ded8fc5adc69e2bea36edc8775102f7749f1262e34cd468988a90fe311a6266` |
| Install command | `install.sh --wipe` with `INSTALL_CHV_TARBALL_PATH=/tmp/opencode/rc23-verify/chv-0.4.0-rc.23-linux-amd64.tar.gz` and `INSTALL_CHV_TARBALL_SHA256` set to the digest above |
| Tarball checksum | matched the published `.sha256` sidecar and the local file digest |
| Tarball/package signatures | GPG verification, `SHA256SUMS` package set, and GitHub attestations passed separately against the downloaded release assets ([release-verification record](release-verification.md)) |
| Release channel | `isPrerelease=true`, `isDraft=false`; `releases/latest` still resolves to `v0.3.0` |

Local-tarball mode verifies the SHA-256 and does not fetch the published
signature, so the signature/attestation checks were run separately against the
downloaded release assets before the install. The install began at
`2026-12-18T15:00:19Z` and the installer log reached its completion banner at
`2026-12-18T15:00:53Z`. The window-opening timestamp recorded in
`status.yaml` is the install start time (`2026-12-18T15:00:19Z`), not the
completion-banner time. The sidecar `/tmp/opencode/rc23-clean-install.rc`
contains only an empty `INSTALL_RC=` (no numeric status was captured); success
is evidenced by the completion banner, seeded resources, active services, and
HTTP `200` health responses below. The install log contained only non-CHV apt
warnings. Unlike rc.19 (#1037), the all-in-one tarball path installed `chvctl`
and it reports the rc.23 commit.

## Installed state

| Item | Value |
|---|---|
| `chv-controlplane` | `0.4.0 (commit e057da25, build 2026-12-17, channel stable)` |
| `chv-agent` | `0.4.0 (commit e057da25, build 2026-12-17, channel stable)` |
| `chv-stord` | `0.4.0 (commit e057da25, build 2026-12-17, channel stable)` |
| `chv-nwd` | `0.4.0 (commit e057da25, build 2026-12-17, channel stable)` |
| `chvctl` | `chvctl 0.4.0 (commit e057da25, build 2026-12-17, channel stable)` |
| Node id / name | `8d79ff4d-dd39-4b72-956a-6f4584ca5345` (`dev`) |
| Node state | `TenantReady`, `healthy`, `schedulable = true`; 32 vCPU, 62.3 GiB |
| Services | `chv-controlplane`, `chv-agent`, `chv-stord`, `chv-nwd`, `nginx` all `active`/`running`, `NRestarts=0` |
| BFF health | `GET /health` → HTTP `200 {"status":"ok"}` on `:8080` and `:443` (captured `15:01:12Z`); HTTP `:80` returns `301` to HTTPS |
| Database migrations | `_sqlx_migrations` count `100`, max applied version `100` (latest description `node agent credentials`) |
| Cloud Hypervisor | `v53.0` (installer pin) |
| UEFI firmware | `/var/lib/chv/hypervisor-fw`, `4194304` bytes, `chv:chv 0644`, sha256 `dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624`; provenance `ch-97eeb7b09`, `pin_match: true` |
| Default network | `4f10802abc15edcfcb37d5d076d7afcb`, `internal` IPAM, gateway `10.200.0.1`, bridge `br-4f10802a8272` |
| Seeded image | `4618146b37acf2ecafeb159329045b70` (`ubuntu-noble`, `/var/lib/chv/images/ubuntu-noble-amd64.img`) |
| Seeded VM | `dev-vm-1`, id `2ba1c40c2b89007e0ac9d0e8fd9437ca`, MAC `02:04:6f:26:60:da`, IP `10.200.0.114`, tap `tap-f5408c8d`, volume `ba19215f8836fed977818f66620eb6a1` |

The first login was the seeded `admin` account; the forced
`must_change_password` gate returned `200` with `must_change_password=true`,
`POST /v1/auth/change-password` returned `200`, and a repeat login returned
`200` with `must_change_password=false` before any management call. The
rotated credential was kept local in a mode-`0600` file and is not reproduced
here.

## Day-1 drill (#857)

1. Created `drill-rc23` through `chvctl` on the seeded default network
   (`--cpu 2 --memory 1G --image ubuntu-noble --network default`). The create
   task reached `Succeeded`.
2. Confirmed that create with `desired_power_state = Running` actually booted
   the guest (unlike rc.19, where #1036 left it in Cloud Hypervisor `Created`).
3. Stopped the VM, confirmed the VMM was gone and the console was retained,
   then explicitly started it and confirmed the guest booted again.
4. Deleted it through `chvctl` and waited for `DeleteVm` to reach `Succeeded`.

| Item | Value |
|---|---|
| VM id | `25c4f72728854795d9d9107f2114eda9` |
| Network | `4f10802abc15edcfcb37d5d076d7afcb` (default) |
| NIC | IP `10.200.0.176`, MAC `02:12:57:75:ec:7a`, tap `tap-5a123ee4` |
| Volume | `f5408f56f02570bc8a24da1bd9ade226` (`drill-rc23-disk`, 10 GiB) |
| Create task | `852ae85ff5322ccc8cbad5ffd280e87c` (`CreateVm`) → `Succeeded` `15:01:42Z`→`15:01:44Z` |
| Stop task | `StopVm-0c6935159d68de65e43f1de072c11778` → `Succeeded` `15:02:55Z`→`15:02:58Z` |
| Start task | `StartVm-19f5845e2b637a7f0747d5b08051a84f` → `Succeeded` `15:03:03Z`→`15:03:04Z` |
| Delete task | `467eba083de6cbf66fddece6d725700d` (`DeleteVm`) → `Succeeded` `15:03:37Z`→`15:03:38Z` |
| Tombstone | `desired_generation = observed_generation = 1797606217569`, `desired_status = Deleting`, `runtime_status = Deleted`, `last_error` empty, pid/socket NULL, observed `15:03:38Z` |
| Volume after delete | `desired_generation = observed_generation = 1797606218676`, `desired_status = Detached`, `attached_vm_id = NULL`, `runtime_status = Available`, observed `15:03:38Z` |
| Backing file | retained at `/var/lib/chv/agent/vms/25c4f72728854795d9d9107f2114eda9/f5408f56f02570bc8a24da1bd9ade226.img`, `10737418240` bytes, `chv:chv 0644` |
| Attachment retirement | `volume_attachment_retirement` / `_source` rows at `retired_through_generation = 1797606218676`, `operation_id = 467eba083de6cbf66fddece6d725700d`, `retired_at = 15:03:38Z` |

### Guest boot

The create path booted the guest under the pinned UEFI firmware and the seeded
`ubuntu-noble` image. The retained `/var/lib/chv/agent/vms/25c4f72728854795d9d9107f2114eda9/console.log.last`
(`77,999` bytes after stop) contains:

- `Linux version 6.8.0-147-generic`
- `Ubuntu 24.04.5 LTS`
- `Cloud-init v. 26.1-0ubuntu1~24.04.1 finished at Fri, 18 Dec 2026 15:02:44 +0000. Datasource DataSourceNoCloud [seed=/dev/vdb]`
- a `login:` prompt

After the stop removed the VMM, the explicit start booted it again. The
current `console.log` (`60,077` bytes) contains `Linux version
6.8.0-147-generic`, `Ubuntu 24.04.5 LTS`, cloud-init `init-local` at
`15:03:24 +0000`, cloud-init finished at `15:03:31 +0000` with
`Datasource DataSourceNoCloud [seed=/dev/vdb]`, and a `login:` prompt. The
create-path boot is the concrete rc.23 check that the #1036 false-`Running`
defect seen on rc.19 did not reproduce here; this drill does not reuse rc.19
evidence.

### Delete cleanup and residual state

- `chvctl vm list` shows only `dev-vm-1`; `chvctl vm get
  25c4f72728854795d9d9107f2114eda9` returns HTTP `404` (`NOT_FOUND`);
  `live_vms` has one row (`dev-vm-1`).
- Only the CHV-owned `cloud-hypervisor` process for `dev-vm-1` remains (pid
  `2180413`, api socket under
  `/var/lib/chv/agent/vms/2ba1c40c2b89007e0ac9d0e8fd9437ca/`). Other
  `cloud-hypervisor` processes on the host are unrelated lab/runner VMs.
- The drill tap `tap-5a123ee4` is gone; the only CHV tap is `tap-f5408c8d` on
  `br-4f10802a8272`. The nwd DHCP hosts file contains only
  `02:04:6f:26:60:da,10.200.0.114` (`dev-vm-1`), and nwd files reference only
  the default network.
- `chvctl volume list` shows `drill-rc23-disk` as `Detached` with empty
  `attached_vm_id`; the M2.5 retained volume row and backing file remain by
  design.
- Exact orchestrator drift queries: `{'vm_drift': 0, 'volume_drift': 0,
  'network_drift': 1, 'total': 1}`; metrics reported
  `chv_cp_drift_count 1` and `chv_cp_reconcile_ticks_total 149`.
- **Disclosed residuals:** (1) `volume_attachment_observed_state` still holds
  the drill row with `runtime_status = Attached`, `attached_vm_id =
  25c4f72728854795d9d9107f2114eda9`, `observed_generation = 1`, `observed_at =
  2026-12-18T15:03:37Z`; the retirement rows acknowledge the delete at the new
  generation, so this is stale attachment telemetry, not a live attachment.
  (2) The default network remains at `network_desired_state` generation `1`
  (`Pending`) versus `network_observed_state` generation `0` (`Ready`), the
  one unit of reported drift. (3) The installer sidecar recorded no numeric
  `INSTALL_RC` (see above). (4) No host reboot was attempted.

## What this does not claim

- It does not complete the rc.23 Stage C window or qualify `v0.4.0`. The
  earliest possible close is 2027-01-08; the stable tag still requires a
  completed 21–30 day window, zero blocker-class defects, and the stable
  promotion gate including second-custodian key recovery.
- It is not bare-metal, cloud-VM, or a GitHub Actions run: the host is a
  nested-KVM test instance and unrelated lab/runner VMs share its kernel. The
  exact-tag real-KVM and fresh-host lanes are separate CI nested-KVM/container
  records ([real-KVM](real-kvm-full-lane.md),
  [fresh-host](fresh-host-qualification.md)) and are not evidence transferred
  to this drill.
- It does not claim guest network reachability, a DHCP lease, DNS, or service
  exposure from the assigned NIC address, and it does not exercise network
  attach/detach, firewall policy changes, multi-host placement, migration,
  snapshot/backup, or guest I/O.
- It does not transfer rc.22 or any earlier candidate's evidence, and it leaves
  the immutable rc.23 tag and published assets unchanged.
