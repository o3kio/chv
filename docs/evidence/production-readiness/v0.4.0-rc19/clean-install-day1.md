# rc.19 clean install and day-1 drill — v0.4.0-rc.19

- **Candidate:** `v0.4.0-rc.19`
- **Tag commit:** `8d7b3a94f4790c0a48318d865cd76097b45871ca`
- **Published:** 2026-12-14T15:39:30Z (GitHub pre-release;
  <https://github.com/o3kio/chv/releases/tag/v0.4.0-rc.19>). Release workflow
  [49317234150](https://github.com/o3kio/chv/actions/runs/49317234150)
  concluded `success`.
- **Host:** the test instance — Ubuntu 24.04.5 LTS, kernel `6.8.0-155-generic`,
  32 vCPU, 62.3 GiB RAM, nested KVM (`systemd-detect-virt` = `kvm`,
  `kvm_amd nested=1`). It is a KVM guest, not bare metal.
- **Operator:** `@senolcolak`
- **Scope:** the clean install that opens the rc.19 Stage C window, plus the
  same #857 create → start → delete drill as rc.17/rc.18. This records day 1;
  it does not complete the window and does not qualify `v0.4.0`.

## Artifact verification

| Check | Result |
|---|---|
| Tarball | `chv-0.4.0-rc.19-linux-amd64.tar.gz` |
| SHA-256 | `91bcf5f0506db0a55ebca7714ba0205381176866464fe44fe014c12239c3b20c` |
| Tarball checksum | `sha256sum -c chv-0.4.0-rc.19-linux-amd64.tar.gz.sha256` → **OK** |
| Tarball signature | `chv-0.4.0-rc.19-linux-amd64.tar.gz.sha256.sig` → **Good signature** from `CHV Release Signing (v0.4.0 release key) <chv-release@kubedo.com>` |
| Package checksums | `SHA256SUMS.sig` → **Good signature** from the same key; all four `.deb` and all four `.rpm` entries in `SHA256SUMS` → **OK** |
| Release key fingerprint | `0F0F 4FC4 30EE 3A2D 5D32 33A8 D5AE B88E 373E 9107` |
| Tag signature | SSH signature by `senol.colak@sap.com`; tag object points at `8d7b3a94` |
| Release channel | `isPrerelease=true`, `isDraft=false`; `releases/latest` still resolves to **v0.3.0** |

The install used `install.sh --wipe` with the published tarball and
`INSTALL_CHV_TARBALL_SHA256` set to the digest above. Local-tarball mode
verifies that SHA-256 and does not fetch the published signature, so the
signature checks were run separately against the downloaded release assets
before the install.

## Installed state

| Item | Value |
|---|---|
| `chv-controlplane` | `0.4.0 (commit 8d7b3a94, build 2026-12-14, channel stable)` |
| `chv-agent` | `0.4.0 (commit 8d7b3a94, build 2026-12-14, channel stable)` |
| `chv-stord` | `0.4.0 (commit 8d7b3a94, build 2026-12-14, channel stable)` |
| `chv-nwd` | `0.4.0 (commit 8d7b3a94, build 2026-12-14, channel stable)` |
| Node id / name | `c95d7733-9d0b-4d94-81a5-7db248cf0426` (`dev`) |
| Node state | `TenantReady`, `healthy`, `schedulable = true` |
| Services | `chv-controlplane`, `chv-agent`, `chv-stord`, `chv-nwd`, `nginx` all `active` |
| BFF health | `GET /health` → HTTP `200` |
| Database migrations | max applied version `95` |
| Cloud Hypervisor | `v53.0` (installer pin) |
| UEFI firmware | `/var/lib/chv/hypervisor-fw`, `4194304` bytes, `chv:chv 0644`, sha256 `dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624` (the #1002 `ch-97eeb7b09` edk2 pin) |
| Default network | `78e677b70102e57b495fee81b2e848fb`, `healthy`, `internal` IPAM, bridge `br-78e677b7d4d8` |

The first login was the seeded `admin` account; the forced
`must_change_password` gate was satisfied with `POST /v1/auth/change-password`
before any management call, and `chvctl login` was repeated with the rotated
password.

**Installer gap observed (not a qualification result).** The all-in-one
tarball path (`install_binaries_and_assets`) installs the four daemons but not
`chvctl`, so `install.sh --wipe` left the previous `0.4.0 (77017121)` `chvctl`
in `/usr/bin`. The tarball's `chvctl` was installed manually for this drill.
This is filed as **#1037** (`chvctl` is missing on a fresh all-in-one tarball
host and stale after upgrade); it does not affect the daemons under test.

## Day-1 drill (#857)

1. Created `drill-rc19` through `chvctl` on the seeded default network
   (`--cpu 2 --memory 1G --image ubuntu-noble --network default`).
2. Observed the create task reach terminal state.
3. Stopped and explicitly started the VM, then confirmed the guest actually
   executed (see "Guest boot" below).
4. Deleted it through `chvctl` and waited for the `DeleteVm` operation to
   reach terminal state.

| Item | Value |
|---|---|
| VM id | `9004fa3f505a31916bfa5db38c92d2ff` |
| Network | `78e677b70102e57b495fee81b2e848fb` (default) |
| Volume | `912e0d443d5e9914bef9247a4041ed1e` (10 GiB) |
| Create task | `20f719dfec5992bc47a950fa71c556cb` → `Succeeded` |
| Start operation | `StartVm-5bb772ab44a31cc0734ec93136ee6790` → `Succeeded` |
| Delete task | `f1af95a65c148c23b3335d455d40b709` → `Succeeded` (≈3 s) |
| Tombstone | `desired_generation = observed_generation = 1797264269895`, `desired_status = Deleting`, `runtime_status = Deleted`, `last_error` empty |
| Volume after delete | `desired_generation = observed_generation = 1797264270903`, `desired_status = Detached`, `attached_vm_id = NULL`, `runtime_status = Available` |
| Backing file | retained at `/var/lib/chv/agent/vms/9004fa3f…/912e0d44….img`, `10737418240` bytes |

### Guest boot

The rc.18 drill stopped at "observed runtime status = Running". That field is
not proof the guest executed, so this drill also checked the VMM and the guest
console.

After the explicit start, the agent logged `booting vm via ch api` and
`respawning console broadcaster`; Cloud Hypervisor reported `state: Running`,
and `console.log` grew to `138578` bytes with:

- `Linux version 6.8.0`
- `Ubuntu 24.04.5 LTS … ttyS0`
- `Cloud-init v. 26.1-0ubuntu1~24.04.1 finished … Datasource DataSourceNoCloud`
  (`seed=/dev/vdb`)
- a `login:` prompt

So the guest executed under the pinned UEFI firmware and the seeded
`ubuntu-noble` image, and the delete removed the VMM, its tap, and its
`live_vms` row. VM generation drift and "live but not running" drift were both
`0` after the delete.

### Create-with-`Running` does not boot (open defect, #1036)

The create path left `vm_desired_state.desired_power_state = 'Running'` and the
API reported `power_state = Running`, but the VMM was in Cloud Hypervisor state
`Created` with a `0`-byte console and no guest disk progress. The operation
journal for the create contains only `CreateVm`; no `StartVm`/`vm.boot` was
issued. The guest only executed after an explicit `vm stop` + `vm start` (or a
manual `ch-remote … boot`).

This is the false-`Running` class in **#1032**, with a concrete cause on the
create path; it is tracked separately as **#1036**. It is pre-existing (the
BFF has inserted `desired_power_state = 'Running'` at create since
`c6cd4e55`), so it is not an rc.19 regression — but it means "create succeeds"
alone did not prove a VM was usable on this host, and the seeded `dev-vm-1` is
in the same `Created` state.

The drill above is only valid because the start was explicit and the guest
console is recorded. On a release where the desired state is the only signal,
the create result is not sufficient evidence of a running guest.

### Host anomaly that failed two create attempts (not a product result)

Two earlier create attempts (`93acf81bb1bae5d5a19cb89efecbcaba`,
`0231fae3e1b4e1f23b30c502e334edcc`) terminally failed with
`INTERNAL`. The agent log shows the spawn error:

```text
vm runtime effector failed; mapping to public-safe failure code
error=Io { path: "/usr/bin/cloud-hypervisor",
           source: Os { code: 13, kind: PermissionDenied, message: "Permission denied" } }
```

The cause was host-level, not CHV: `/dev/null` had been replaced by a
root-owned regular file (`-rwxr-xr-x root root`) instead of a character
device, so the unprivileged agent's spawn (`Stdio::null()`) failed. Restoring
the device (`mknod -m 666 /dev/null c 1 3`) made the next create succeed.
`chv-stord` was logging the same symptom (`Failed to open /dev/null for OFD
lock probing: Permission denied`). The replacement predates the rc.19 install
and is not attributable to a CHV code path in this run; the two failed rows
were deleted (tombstoned `Deleted`) before the drill. The fresh-host lane was
then re-run in full while `/dev/null` was correct and did not change it, so the
replacement is not reproducible from that driver. This is disclosed so the
failed attempts are not mistaken for rc.19 product failures — and so a real
host with a broken `/dev/null` is not misdiagnosed. A wrong-type `/dev/null`
is a host fault; the agent's `spawn` error is the symptom, not the cause.

## What this does not claim

- It does not complete the rc.19 Stage C window or qualify `v0.4.0`.
- It is not bare-metal, cloud-VM, or a GitHub Actions run: the host is a
  nested KVM guest, and there is no registered self-hosted runner.
- It does not run the exact-tag real-KVM 6/6 lane. The local attempt was
  abandoned as non-evidence: the shared host fails the lane's host-wide
  "one `cloud-hypervisor` process" assertion (lab nodes, an unrelated
  `mcc-ci` VM, and qual VMs share the kernel), and a control-plane restart
  raced the agent's one-shot enrollment (#1035).
- It does not qualify multi-host placement, migration, snapshot/backup, or
  guest networking. The guest booted and cloud-init finished, but the default
  network showed no guest↔host frame exchange (`rx_frames = 0`), so network
  reachability is **not** claimed.
- It does not transfer rc.18 or earlier evidence to rc.19.
- It does not make the qualification tree a trust boundary (**#1033**) or
  reclaim never-materialised volume rows (**#974**).
