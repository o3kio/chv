# rc.18 clean install — DeleteVm / VM-drift re-verification (#857)

- **Candidate:** `v0.4.0-rc.18`
- **Tag commit:** `770171215a15106890aa0b05e8127626af4dc18d`
- **Published:** 2026-12-12T04:30:42Z (GitHub pre-release)
- **Host:** Ubuntu 24.04.5 LTS, kernel `6.8.0-155-generic`, 32 vCPU,
  62.3 GiB RAM, KVM, previously on stable `v0.3.0`
- **Operator:** `@senolcolak`
- **Scope:** the same #857 create → delete drill as rc.17, run on the clean
  rc.18 install that started the rc.18 Stage C window. This records day-1
  verification; it does not complete the window.

## Artifact verification

| Check | Result |
|---|---|
| Tarball | `chv-0.4.0-rc.18-linux-amd64.tar.gz` |
| SHA-256 | `c65d5d295f77d1b5e753e975017bb844074d84d2af9944b10d44413f418ce454` |
| Tarball checksum | `sha256sum -c chv-0.4.0-rc.18-linux-amd64.tar.gz.sha256` → **OK** |
| Tarball signature | `chv-0.4.0-rc.18-linux-amd64.tar.gz.sha256.sig` → **Good signature** from `CHV Release Signing (v0.4.0 release key) <chv-release@kubedo.com>` |
| Package checksums | `SHA256SUMS.sig` → **Good signature** from the same key |
| Release key fingerprint | `0F0F 4FC4 30EE 3A2D 5D32 33A8 D5AE B88E 373E 9107` |
| Tag signature | SSH signature by `senol.colak@sap.com`; tag object points at `77017121` |

The install used `install.sh --wipe` with the published tarball. Local-tarball
mode verifies the SHA-256 from `INSTALL_CHV_TARBALL_SHA256` and does not fetch
the published signature, so the signature checks above were run separately
against the downloaded release assets before the install.

## Installed state

| Item | Value |
|---|---|
| `chvctl` | `0.4.0 (commit 77017121, build 2026-12-12, channel stable)` |
| Control plane | `0.4.0 (commit 77017121, build 2026-12-12, channel stable, api schema v1)` |
| Node id | `15f538e0-2190-47bc-b6e0-8b7a9cc573ee` (`name = dev`) |
| Node state | `TenantReady`, `healthy`, `schedulable = true` |
| Services | `chv-controlplane`, `chv-agent`, `chv-stord`, `chv-nwd`, `nginx` all `active` |
| BFF health | `GET /health` → `{"status":"ok"}` |
| Cloud Hypervisor | `v53.0` (the installer's pinned version) |
| Default network | `0fb7093f5e3667698a5081a7525d530e`, `healthy`, `internal` IPAM, bridge `br-0fb7093f55ff` |

The first login was the seeded `admin` account; the forced
`must_change_password` gate was satisfied with `POST /v1/auth/change-password`
before any management call, and `chvctl login` was repeated with the rotated
password.

## Drill

1. Created `drill-rc18` through `chvctl` on the seeded default network
   (`--cpu 2 --memory 1G --image ubuntu-noble --network default`).
2. Started it and waited for `vm_observed_state.runtime_status = Running`.
3. Deleted it through `chvctl` and waited for the `DeleteVm` operation to
   reach terminal state.

| Item | Value |
|---|---|
| VM id | `0e6b8d601e65fbc7c8e466795f49e12d` |
| Network | `0fb7093f5e3667698a5081a7525d530e` (default) |
| Volume | `08b4a55d7dfc8ef6dd60747a78743ca5` |
| Operations | `CreateVm` `Succeeded` (gen 1) → `StartVm` `Succeeded` (gen 1797050105712) → `DeleteVm` `Succeeded` (gen 1797050105713), no error code |
| Tombstone | `desired_generation = observed_generation = 1797050105713`, `desired_status = Deleting`, `runtime_status = Deleted`, `last_error = NULL` |

## Acceptance criteria (#857)

| # | Criterion | Result |
|---|---|---|
| 1 | `DeleteVm` reaches terminal `Succeeded` | **Pass** — `Succeeded`, no error code. |
| 2 | Cloud Hypervisor process is gone | **Pass** — no `cloud-hypervisor` process whose API socket is under the drill VM directory; the only CHV-owned VMM left is the seeded `dev-vm-1`. |
| 3 | Tap and MAC→IP line removed | **Pass** — the only CHV tap is `tap-16856515`, which the seeded `dev-vm-1` config assigns; the dnsmasq hosts file contains only `dev-vm-1`'s `02:1d:78:8e:d4:75,10.200.0.6`; no file under `/var/lib/chv/nwd` or `/run/chv/nwd` references the drill VM id. |
| 4 | `live_vms` excludes the row | **Pass** — `live_vms` count `0` for the drill VM; `live_vms` total is `1` (the seeded VM). |
| 5 | `attached_vm_id` cleared, backing file retained | **Pass** — `volume_desired_state.attached_vm_id = NULL`, `desired_status = Detached`; the backing file remains at `/var/lib/chv/agent/vms/0e6b8d601e65fbc7c8e466795f49e12d/08b4a55d7dfc8ef6dd60747a78743ca5.img` with size `10737418240` bytes (10 GiB). |
| 6 | VM drift returns to `0` | **Pass** — the orchestrator's #855 VM-drift query is `0` once the `DeleteVm` operation reached terminal state and again after a 35 s reconcile/telemetry cycle. The tombstone stayed `Deleted`/converged. |

The exact VM-drift query is the orchestrator's #855 query (join `live_vms`,
compare generations against `vm_observed_state`).

## Residuals (not regressions, out of scope)

- **Total drift is `1`, from the default network only.** The fresh-install
  baseline already had network drift `1`: the default network is still
  `desired_generation = 1` / `desired_status = Pending` while
  `network_observed_state` reports generation `0` / `Ready`. After the drill:
  VM drift `0`, volume drift `0`, network drift `1`, total `1`. Unlike rc.17,
  the retained drill volume is not a drift unit: its `Detached` state
  converged to an observed row. No claim is made that total drift is zero.
- **VM runtime directory and `vms` row are retained.** `DeleteVm` removes
  the authority-side VM and stops the VMM; the `vms` row (the tombstone),
  the VM runtime directory, and the detached volume remain. This is the
  documented M2.5 deferred scope recorded in m4.3/m4.5/m4.8, not a delete
  regression; the physical tap, DHCP line, and process are gone.
- **`dev-vm-1` remains.** The installer seeds it; it is the only live VM and
  owns the only live tap and DHCP reservation.

## What this does not claim

- It does not complete the rc.18 Stage C window or qualify `v0.4.0`.
- It is not exact-tag real-KVM (`m4.x`) qualification evidence; that lane is
  recorded separately.
- It does not transfer rc.17 or earlier evidence to rc.18.
- It is single-host. No multi-host, placement, migration, or cluster-1.0
  capability is claimed.
