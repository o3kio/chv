# Phase-4 nested-lab entry smoke — 2026-12-20

Status: **bounded Phase-4 isolated nested-KVM entry smoke complete; lab evidence
only.** This is the first Phase-4 test-environment entry smoke described by
the Phase-4 plan §3.12. It is **not** the expanded #480 failure, fabric,
storage-migration or live-migration matrix, and it is **not** rc.23, stable
promotion, bare-metal/recovery, HA, multi-host production or KVM-hardware
qualification evidence.

- **Reviewed/merged source commit:** `c290e16818ed0f2065b029c0f268aa504be9421b`
  (`test(ui): add reproducible UX16 operator qualification evidence (#1133)`)
- **Window:** `2026-12-20T11:34:20Z`–`2026-12-20T11:51:11Z`
- **Raw lab evidence:** `/tmp/opencode/lab/evidence/p4-lab-20261220T113420Z/`
  (63 payload files plus manifest `SHA256SUMS.txt`, manifest sha256
  `00fcf8a32011249cb351123cc97c6af6a2316d2b4394a3080d5def072f0f8044`;
  pointer `/tmp/opencode/lab/evidence/p4-lab-current.txt`)
- **Boundary:** raw artifacts remain under `/tmp/opencode/lab` and are lab-only
  evidence, not release evidence or retained release assets.
- **Non-claims:** `#1050` remains **OPEN/NO-GO**. `#480` remains open, and its
  expanded failure/fabric/storage/migration rows remain owned by Track C /
  E07 / E08 / E09 / E13.

## 1. Host preflight and isolation

Raw evidence: `host-baseline-before.txt`, `preflight-host.txt`,
`host-baseline-after.txt`, `host-isolation-comparison.txt`,
`unrelated-host-vm-check.txt`.

- Host `dev`, Linux `6.8.0-155-generic`, 32 vCPU, 62 GiB class host, AMD
  `svm`/`npt`, `kvm_amd nested=1`, `/dev/kvm` present (`10,232`).
- Tools verified included `qemu-system-x86_64 8.2.2`, `qemu-img 8.2.2`,
  `cloud-localds`, `genisoimage`, `fdisk`, `ip`, `ssh`, `cargo`/`rustc 1.98.1`,
  Node `v22.24.0` via `/tmp/opencode/node22`, npm `10.9.9`, `nfpm`, `envsubst`
  and lab Cloud Hypervisor `v55.0`.
- Network collision check: host `eth0` was `10.1.199.188/24` with default route
  `10.1.199.254 dev eth0`; unrelated `virbr0` was `192.168.124.1/24`. Lab
  management/storage/migration subnets `192.168.122.0/24`,
  `192.168.123.0/24`, `10.77.0.0/24` did not collide.
- Host rc.23 isolation before → after matched exactly: `chv-agent`,
  `chv-stord`, `chv-nwd` (and host `chv-controlplane`) retained the same
  active/running state, PIDs and start times; `/etc/chv` stayed
  `2026-12-18 16:13:40.629035104 +0000`; `/var/lib/chv` stayed
  `2026-12-18 15:00:52.637765884 +0000`; `eth0` and the default route were
  unchanged. Expected lab-only additions were lab bridges/taps.
- **Recorded `/dev/kvm` metadata anomaly:** `/dev/kvm` mtime/ctime changed from
  `Dec 19 21:15` to `2026-12-20 11:34:24.416493289 +0000` at lab-node launch
  time. Device identity (`10,232`), ownership/perms (`root:kvm`, `0660`), Birth
  time (`2026-12-11 19:44:23Z`), nested settings and host services were
  unchanged; no host KVM module reload or host service restart occurred. The
  metadata-only cause was not established and is recorded rather than hidden.

## 2. Lab environment and nested-KVM / L3 proof

Raw evidence: `net-setup.out`, `net-bridges.txt`, `launch-nodes.out`,
`cloud-hypervisor-processes.txt`, `node-nested-kvm.txt`, `l3-proof-run.out`,
`l3-serial-node1.log`, `l3-proof-markers.txt`, `l3-serial-sha256.txt`,
`node1-l3-scratch-cleanup.txt`.

- Used only `/tmp/opencode/lab`, lab key `/tmp/opencode/lab/id_lab`, known-hosts
  file `/tmp/opencode/lab/known_hosts`, and existing isolated nodes
  `192.168.122.11/12/13`. Existing lab bridges/taps/NAT were started with
  `/tmp/opencode/lab/net-setup.sh`; existing node qcow2 images were launched with
  `/tmp/opencode/lab/launch-nodes.sh` (`--cpus boot=6,nested=on,profile=host`).
- SSH ready 3/3. Each node reported 6 vCPU, `svm=1`, `npt=1`, `/dev/kvm`
  present and `KVM_CREATE_VM` successful (`KVM_CREATE_VM_FD 4`).
- Fresh L3 guest boot under lab Cloud Hypervisor inside node1 ran
  `2026-12-20T11:35:10Z`→`11:38:42Z`. Serial log
  `l3-serial-node1.log` (sha256
  `85d49a1000f55f57bfe110c421e953ad40108671bea867149df1b414d23ca0ab`)
  contained Linux `6.8.0-147-generic`, `l3-proof login:`,
  `L3_CLOUD_INIT_FINAL_DONE`, `L3_POWEROFF` and `reboot: Power down`.
  Node1 L3 scratch directory was removed afterward.

## 3. Phase-4 build and lab-only install

Raw evidence: `build-source-identity.txt`, `build-release-command.txt`,
`build-release.log`, `build-identity.txt`, `node-state-before.txt`,
`lab-node-install.out`, `lab-node-installed-verify.txt`,
`lab-node-final-state.txt`.

- Built in isolated short-path clone `/tmp/opencode/chv-p4-lab` at merged commit
  `c290e16818ed0f2065b029c0f268aa504be9421b` with clean status:
  ```bash
  PATH=/tmp/opencode/node22/bin:$PATH CARGO_BUILD_JOBS=8 ./scripts/build-release.sh
  ```
  Build exit 0 (`11:38:51Z`–`11:42:18Z`).
- Artifact identity:
  - `dist/chv-0.4.0-linux-amd64.tar.gz` sha256
    `00624759a8de62e0a985dfe8d50bb7cfc32253f90e20e00bd2f9bff332722204`
  - `chv-controlplane` sha256
    `00ebdd2ba2dea4e8fb669dd5ef6ef487fd9ae0f142b99013024093613b76cbae`
  - `chv-agent` sha256
    `88fa2c7f9c7dc50f019dadd7f9292809a7c2d27a70516e559f7010c9ed2e1b8d`
  - `chv-stord` sha256
    `4325b0e2211a30ead7e0b0bd3e3d2f51f35f76d7794bd375a365cf678c796634`
  - `chv-nwd` sha256
    `27f51c36fe7c508ade9047a409c6f534a5b0ae402128f962ace37207f3c09f07`
  - `chvctl` sha256
    `cd2b0b4716a78c6a31ecb312e809ad90ddc123ebfd6791f432f6cd06a25afbf2`
  - All binaries reported `0.4.0 (commit c290e168, build 2026-12-20, channel
    stable)`; `chvctl 0.4.0`.
- Install occurred **only inside lab nodes**: node2 control plane
  (`chv-controlplane`, `/usr/bin/chvctl`, `/opt/chv/ui` 211 files, migrations
  102 files); node1/node3 node role (`chv-agent`, `chv-stord`, `chv-nwd`,
  `/usr/bin/chvctl`). Lab-node configs/PKI/enrollment DB and lab SSH were
  preserved; per-node lab backups were made. The exact file-copy shell
  transcript was not retained separately, but installed hashes/logs are in
  `lab-node-installed-verify.txt`; this is a recording limitation, not a build
  identity claim.
- Lab nodes retain configured `/usr/bin/cloud-hypervisor` v53.0 for lifecycle
  runs; the separate L3 proof used copied lab v55.0.

## 4. Enrollment evidence

Raw evidence: `enrollment-node-list.txt`, `enrollment-db-after-install.txt`,
`smoke-consolidated-state.txt`.

`chvctl` logged in on lab node2 using the lab-only admin credential and ran
`chvctl --server http://127.0.0.1:8080 --output json node list`. Both enrolled
nodes reported active, version/control-plane version `0.4.0`, authority
`core-managed`, hypervisor `["kvm"]`, network `["bridge"]`, storage `["local"]`:
node1 `192.168.122.11:9443` and node3 `192.168.122.13:9443`.

Node1 was `Degraded`/`schedulable=false` because its lab disk free space was
below the agent's 5 GiB pressure threshold; node3 remained
`TenantReady`/healthy/schedulable. Enrollment remained active on both; the
lifecycle smoke used explicit `--node node1` placement.

## 5. Bounded lifecycle smoke (create/start/stop/delete)

Raw evidence: `p4-lab-userdata.yaml`, `lab-vm-create*.out`, `lab-vm-console-*.log`,
`lab-vm-stop*.out`, `lab-vm-start*`, `lab-vm-delete*`,
`lab-vm-final-state-and-logs.txt`, `smoke-consolidated-state.txt`,
`smoke-evidence-details.txt`, `lifecycle-proof-markers.txt`.

Cloud-init marker:
```yaml
#cloud-config
runcmd:
  - [ sh, -c, "echo P4_LAB_LIFECYCLE_BOOTED > /dev/console; sleep 300" ]
```

### 5.1 Invalid-size attempt (expected fail-closed, not a pass row)

Create with `--disk-size-gb 4` was accepted (`vm_id
1f203236f1d133cd6d9433ba053fa2fb`) then failed deterministically
`INVALID_REQUEST`: the 4 GiB request was smaller than the 6 GiB materialized
`lab-guest.qcow2` seed. Cleanup `DeleteVm` (`12192d828638807f5c80dd8f1eb251fc`)
succeeded at the control plane and no runtime boot volume file remained on
node1. However, node1 agent logs at delete time recorded `hypervisor delete
failed; draining tracked side effects best-effort`, `no in-memory side-effect
state available for delete; leaking stord/nwd handles is a documented crash
residual (no durable handle persistence in M2.2a)`, and a `NotFound`
runtime-effector warning (`lab-vm-final-state-and-logs.txt`). One detached
volume metadata record `008073916411f80331fdc92c42e65b62`
(`p4-lab-smoke-1-disk`, `4.0 GiB`, `Detached`) remained in the control-plane
volume list with no runtime file on node1. This failure is recorded as an
invalid test-sizing attempt, not a product pass.

### 5.2 Valid lifecycle pass — `p4-lab-smoke-2`

Exact create command on node2:
```bash
chvctl --server http://127.0.0.1:8080 vm create p4-lab-smoke-2 \
  --cpu 2 --memory 1G --image lab-guest --network default --node node1 \
  --disk-size-gb 8 --cloud-init @/tmp/p4-lab-userdata.yaml
```

Subsequent lifecycle steps were issued on node2 with
`chvctl --server http://127.0.0.1:8080 vm stop|start|delete <vm_id>` for
`3105ad2ffe496e3e52b1adf532e67b2f`, waiting on each terminal operation before
the next step. Recording limitation: these command lines are documented from
the lane record and are not independently captured in a raw shell/argv
transcript in the manifest; raw CLI output, state, task, and service-log
artifacts corroborate the resulting VM properties and operations.

| Step | Result | Evidence |
|---|---|---|
| Create | accepted `2026-12-20T11:44:38Z`; `vm_id 3105ad2ffe496e3e52b1adf532e67b2f`; operation `713ace88854a0e9044af697b733536af`; `CreateVm Succeeded`; NIC `default` IP `10.90.0.22`; volume `db9bbac3106f2b5ddc5e9d5a5c2d0bba` 8 GiB raw | `lab-vm-create-good.out`, task/state outputs |
| Guest boot | node1 agent spawned `/usr/bin/cloud-hypervisor` (PID observed `3203`); serial `lab-vm-console-boot1.log` sha256 `ea8b8059635e4f5eeebe5700bdbce73770620160d993dc159984474aa3533398` showed Linux `6.8.0-147-generic`, cloud-init final, login prompt and `P4_LAB_LIFECYCLE_BOOTED` exactly once; guest console showed KVM virtualization | `lab-vm-console-boot1.log`, `lab-vm-create-guest-boot.txt`, `lifecycle-proof-markers.txt` |
| Stop #1 | `chvctl ... vm stop 3105...` operation `StopVm-69dae3ddbee8ce964407abfa4db74761` `Succeeded` `11:47:42Z`; state `Stopped`; CHV process exited | `lab-vm-stop1.out`, `lab-vm-stop1-state.txt` |
| Start | `chvctl ... vm start 3105...` operation `StartVm-65e2e0c953b018051160347beee47dbd` `Succeeded` `11:47:50Z`; agent re-spawned CHV (PID `4762`); state `Running`; serial `lab-vm-console-boot2.log` sha256 `0a47171bfc9c4999d68d6b179fc2275a64f702ae973bd45dfd7101653a82b718` showed fresh Linux boot/login (one-shot cloud-init marker did not repeat, expected on same disk/instance-id) | `lab-vm-start.out`, `lab-vm-console-boot2.log` |
| Stop #2 | `chvctl ... vm stop 3105...` operation `StopVm-699ab601c5164e587c1d12475769e12e` `Succeeded` `11:49:50Z`; state `Stopped`; CHV process exited | `lab-vm-stop2.out`, `lab-vm-stop2-wait.txt` |
| Delete | `chvctl ... vm delete 3105...` operation `0281ab00b2a725dda8ddd3c0636185fa` `Succeeded` `11:49:54Z`; `vm list` returned `[]`; no cloud-hypervisor process remained; stord detached/closed volume `db9bbac3...`; control plane retained detached volume metadata `p4-lab-smoke-2-disk` and DB retirement through generation `1797767394734`; runtime raw file intentionally retained on node1 | `lab-vm-delete.out`, `lab-vm-final-state-and-logs.txt`, `smoke-consolidated-state.txt` |

The retained raw boot volume consumed lab node1 space (node1 `/` ended at
~3.4 GiB available); no volume-delete cleanup was performed in this lane.
This is the expected detach-retain delete semantics.

## 6. Scope boundaries and explicit gaps

Raw evidence: `scope-gap-probes.txt`, `enrollment-db-after-install.txt`,
`lab-node-installed-verify.txt`, `controlplane-inventory-before-smoke.txt`.

Exercised: pre-existing `default` bridge network attached to the VM, existing
`lab-guest` qcow2 image, local storage class, stord qcow2→raw seeding/attach/
detach-retain, Cloud Hypervisor spawn/stop/re-spawn, cloud-init guest boot,
control-plane orchestration/operation status, and basic read-only
network/image/volume/migrate-list probes.

Out-of-lane / not exercised (owned by Track C / E07 / E08 / E09 / E13 and
expanded #480):

- Network fabric extension / stretched L2 / VTEP / overlay: node runtime logs
  (`lab-node-installed-verify.txt`, `lab-vm-final-state-and-logs.txt`) show
  `stretched-L2 fabric provider disabled; fabric RPCs fail closed` and fabric
  identity lookup failing `INVALID_ARGUMENT`; no fabric network was created.
- Storage migration / NFS / shared storage / snapshot-clone matrix: node
  storage class was only `["local"]`, storage migration disabled in config;
  snapshot/clone CLI was not exercised because it is out of lane.
- Live migration: `migrate list` was empty and control-plane startup logged no
  migration signing secret / migration fail-closed; no migration was started.
- Failure injection/recovery, HA, multi-host production, bare-metal or
  KVM-hardware qualification: not claimed or run.

## 7. Final lab state

Raw evidence: `lab-node-final-state.txt`, `source-identity-final.txt`,
`smoke-consolidated-state.txt`, `host-baseline-after.txt`.

Lab nodes were left running (not stopped): Cloud Hypervisor PIDs node1
`1426518`, node2 `1426521`, node3 `1426525`. All lab-node CHV services report
`0.4.0 commit c290e168`; node2 control plane and UI served from `/opt/chv/ui`;
control-plane `vm list` was `[]`; detached retained lab volumes remain; no
smoke VM process remains. Host rc.23 services, `/etc/chv`, `/var/lib/chv`,
`eth0`/default route and nested settings remained unchanged; the only
metadata change was the transparently recorded `/dev/kvm` timestamp anomaly in
§1.

## 8. Evidence boundary and non-claims

- All results are **isolated nested-KVM lab evidence only**, not rc.23 Stage C,
  stable-promotion, release, hardware, HA, multi-host production or human
  qualification evidence.
- `#1050` remains **OPEN/NO-GO**. `#480` remains open with its expanded
  failure/fabric/storage/migration rows explicitly out of this lane.
- No host rc.23 service, host `/etc/chv` or host `/var/lib/chv`, release
  branch/tag/asset/evidence was modified. Raw evidence remains isolated under
  `/tmp/opencode/lab`.
