# E12 nested lab — three L2 nodes and an L3 boot proof

**Status:** lab infrastructure stood up; initial L3 proof, a managed tenant
VM boot, and the agent-restart/power/volume-boundary plus snapshot/clone
accept-time-refusal observations captured. **Lab-only.**
This is **not** production qualification, not KVM qualification, and not the
E12 HA-lite lane. There is no NFS, shared-storage, live-migration, HA, quorum,
fencing, 3-node cluster, or 5-node cluster claim in this file. E12 HA-lite still
requires bare metal plus BMC/PDU and is not satisfied by this document.
**Program:** `cluster-1.0` (lab prerequisite for the nested-KVM lanes)
**Runbook:** [`docs/labs/nested-lab.md`](../../labs/nested-lab.md)
**Source:** `feat/nested-lab` at `5ebc36bf` (`origin/main` at worktree creation),
CHV `VERSION` `0.4.0`, Cloud Hypervisor v55.0.
**Date:** 2026-12-11 (UTC)

## 1. Environment

| Field | Value |
|---|---|
| Host | AMD EPYC 9554P **L1 KVM guest** — not bare metal |
| Host kernel | `6.8.0-155-generic` |
| Host CPU/RAM | 32 vCPU, 62 GiB |
| Nested KVM | `kvm_amd nested=1`; host exposes `svm` and `npt`; `/dev/kvm` present |
| VMM | Cloud Hypervisor v55.0 static binary at `/tmp/opencode/lab/bin/cloud-hypervisor` |
| Node OS | Ubuntu 24.04.5 cloud image, kernel `6.8.0-147-generic` |
| Node resource | 6 vCPU, 7939 MiB RAM, 12 GiB qcow2 disk |
| Lab root | `/tmp/opencode/lab` |
| Worktree | `/tmp/opencode/chv-lab` |

Captured host facts:

```text
date_utc=2026-12-11T20:40:02Z
uname=Linux dev 6.8.0-155-generic #155-Ubuntu SMP PREEMPT_DYNAMIC ...
nproc=32
memory=62Gi
kvm_amd_nested=1
svm=1
npt=1
kvm_device=crw-rw---- 1 root kvm 10, 232 ... /dev/kvm
cloud_hypervisor=cloud-hypervisor v55.0
repo_head=5ebc36bfd4eca09a0f8ed7d1685c851ba388fc9c
version_file=0.4.0
```

## 2. Lab network

Dedicated bridges and one tap per node per network. The host's primary NIC
(`eth0`, `10.1.199.0/24`), default route, DNS, and SSH path were not modified.
NAT is scoped to the lab management subnet only.

| Network | Host | node1 | node2 | node3 |
|---|---|---|---|---|
| management | `192.168.122.1/24` | `.11` | `.12` | `.13` |
| storage | `192.168.123.1/24` | `.11` | `.12` | `.13` |
| migration | `10.77.0.1/24` | `.11` | `.12` | `.13` |

Captured host network state:

```text
br-lab-mgmt      UP  192.168.122.1/24
br-lab-storage   UP  192.168.123.1/24
br-lab-mig       UP  10.77.0.1/24
tap-n1-mgmt      UP  ... <BROADCAST,MULTICAST,UP,LOWER_UP>
tap-n1-stor      UP  ...
tap-n1-mig       UP  ...
tap-n2-mgmt      UP  ...
tap-n2-stor      UP  ...
tap-n2-mig       UP  ...
tap-n3-mgmt      UP  ...
tap-n3-stor      UP  ...
tap-n3-mig       UP  ...
-A POSTROUTING -s 192.168.122.0/24 ! -d 192.168.122.0/24 -j MASQUERADE
net.ipv4.ip_forward = 1
```

SSH from the host works on every node with the lab key
`/tmp/opencode/lab/id_lab`:

```bash
ssh -i /tmp/opencode/lab/id_lab ubuntu@192.168.122.11   # node1
ssh -i /tmp/opencode/lab/id_lab ubuntu@192.168.122.12   # node2
ssh -i /tmp/opencode/lab/id_lab ubuntu@192.168.122.13   # node3
```

## 3. Node verification

`nproc`, memory, `svm`, `npt`, `kvm_amd`, `/dev/kvm`, and `KVM_CREATE_VM` were
checked inside each node:

```text
=== node1 192.168.122.11 ===
node1
nproc=6
mem_mb=7939
svm_flag=1
npt_flag=1
kvm_amd               212992  0
kvm                  1404928  1 kvm_amd
crw-rw---- 1 root kvm 10, 232 ... /dev/kvm
KVM_GET_API_VERSION 12
KVM_CREATE_VM_OK fd=4
mgmt0        UP  192.168.122.11/24
storage0     UP  192.168.123.11/24
migration0   UP  10.77.0.11/24
```

node2 and node3 report the same CPU/memory/KVM facts with `.12`/`.13`
addresses. The launch required **`--cpus boot=6,nested=on,profile=host`**.
Without `nested=on,profile=host` the node does not expose `svm`; this is the
same fact established by the earlier probe and it is a hard requirement.

Node launch command (node1 shown; repeat per node):

```bash
/tmp/opencode/lab/bin/cloud-hypervisor \
  --cpus boot=6,nested=on,profile=host \
  --memory size=8G \
  --kernel /tmp/opencode/lab/vmlinuz \
  --initramfs /tmp/opencode/lab/initrd.img \
  --cmdline 'root=/dev/vda1 ro console=ttyS0' \
  --disk path=/tmp/opencode/lab/node1.qcow2,image_type=qcow2 \
  --disk path=/tmp/opencode/lab/node1/seed-node1.img,image_type=raw,readonly=on \
  --net tap=tap-n1-mgmt,mac=52:54:00:01:00:01 \
  --net tap=tap-n1-stor,mac=52:54:00:01:00:02 \
  --net tap=tap-n1-mig,mac=52:54:00:01:00:03 \
  --serial file=/tmp/opencode/lab/serial-node1.log --console off
```

## 4. L3 proof (node1)

Inside node1, a minimal L3 guest booted under Cloud Hypervisor with a copy of
the same kernel/initrd and prepared image, a distinct `instance-id`
(`chv-lab-l3-proof-1`), **no `--net` device**, 2 vCPU and 2 GiB RAM:

```bash
sudo /tmp/opencode/l3/bin/cloud-hypervisor \
  --cpus boot=2 --memory size=2G \
  --kernel /tmp/opencode/l3/vmlinuz \
  --initramfs /tmp/opencode/l3/initrd.img \
  --cmdline 'root=/dev/vda1 ro console=ttyS0' \
  --disk path=/tmp/opencode/l3/l3.qcow2,image_type=qcow2 \
  --disk path=/tmp/opencode/l3/seed-l3.img,image_type=raw,readonly=on \
  --serial file=/tmp/opencode/l3/serial-l3.log --console off
```

Captured L3 serial excerpt (`/tmp/opencode/lab/serial-l3.log`):

```text
[    0.000000] Linux version 6.8.0-147-generic ... Ubuntu 6.8.0-147.147-generic 6.8.12
[    0.000000] Command line: root=/dev/vda1 ro console=ttyS0
[   12.858955] systemd[1]: Detected virtualization kvm.
Welcome to Ubuntu 24.04.5 LTS!
l3-proof login: [   33.927308] cloud-init[847]: Cloud-init v. 26.1-0ubuntu1~24.04.1 running 'modules:final' ...
[   34.026318] cloud-init[847]: L3_CLOUD_INIT_FINAL_DONE
[   94.054537] cloud-init[847]: L3_POWEROFF
[   94.140286] cloud-init[847]: Powering off.
[   95.351014] reboot: Power down
```

This is a Linux boot completion (login prompt **and** cloud-init final), not
just CHV startup. The guest then powered off cleanly. The L3 kernel reports
`Hypervisor detected: KVM`, confirming it runs under the node's nested KVM.

### 4.1 Managed tenant VM (CHV lifecycle path)

Separately from the manual L3 proof, a tenant VM
`81722f2205a9db541f90f6b935d3944a` was created and started through node1's CHV
management path (`create_vm` → `start_vm`; both journaled `succeeded`). The
guest has 2 vCPU, 2 GiB RAM, a 4 GiB raw disk, one tap
(`tap-16a0dbde`), and a static tenant address `10.90.0.175/24`, gateway
`10.90.0.1`, from its NoCloud seed.

Captured live state:

```text
cloud-hypervisor --no-shutdown --api-socket /var/lib/chv/agent/vms/81722f2205a9db541f90f6b935d3944a/vm.sock
core.db vms: vm_id=81722f22…, resource_version=5, requested_power_state=running
operations: create_vm succeeded; start_vm succeeded
```

The serial console (CHV serial socket) shows a complete boot — userspace,
`multi-user.target`, `graphical.target`, cloud-init final, then a login prompt:

```text
[  OK  ] Reached target multi-user.target - Multi-User System.
[  OK  ] Reached target graphical.target - Graphical Interface.
[  130.316625] cloud-init[674]: Cloud-init v. 26.1-0ubuntu1~24.04.1 running 'modules:final' ...
[  130.354942] cloud-init[674]: Cloud-init v. 26.1-0ubuntu1~24.04.1 finished ... Datasource DataSourceNoCloud [seed=/dev/vdb].
Ubuntu 24.04.5 LTS 81722f2205a9db541f90f6b935d3944a ttyS0

81722f2205a9db541f90f6b935d3944a login:
```

**Tenant data plane is gated, not qualified.** nwd installs
`chv-cb9b332818723921fd07bf6f475e0681` with `chv-policy-in/fwd/out`; the
`chv-policy-out` chain accepts only established/related traffic and DHCP, then
drops everything else. Because the seed assigns a static address (no DHCP),
guest non-DHCP egress is dropped — captured counter `63 packets / 4600 bytes`
— and `systemd-networkd-wait-online` stalls until its ~120 s timeout before the
login prompt appears. This is the expected default-drop/exposure policy, not a
network-qualified path: no tenant reachability, DHCP lease, DNS, or exposure
claim is made here.

### 4.2 Agent restart recovery and power lifecycle

The agent process was stopped manually during the earlier lab shutdown step
(21:06–22:30 UTC) while the tenant VM kept running. On restart it recovered the
adopted runtime record and reconnected without operator action:

```text
recovered adopted vm runtime record vm_id=81722f22… state=Running runtime_status=Running
external chv-stord daemon is already listening … skipping sub-process spawn
connected to control plane
```

`chvctl vm list` reported the VM `Running`; `chvctl node list` reported node1
`TenantReady` / health `degraded` / `schedulable false`, matching the
disabled-nwd-fabric warning in the journal.

A graceful `StopVm` at 22:32:23 powered the guest off in ~3 s (journal:
`truncated console.log on graceful stop`) and finished `Succeeded`. `StartVm`
at 22:32:38 returned `Running` on the first poll and the serial log resumed at
cloud-init. Both operations dispatched with no retry after the agent restart.

### 4.3 Volume verbs remain unsupported on core-managed nodes

`POST /v1/volumes/mutate` accepted `attach` and `detach` for a spare 4 GiB
volume and journaled tasks, but dispatch failed terminally at the agent:

```text
AttachVolume-816c7df677488c2cfab7e1f966b10d47  Failed  UNSUPPORTED_BY_AGENT
  attach_volume is unsupported in core-managed mode
DetachVolume-a31b8bd6bc974187d7d96bb406ecb66a  Failed  (same class)
```

No hotplug occurred: the running VM's `vm.info` disk list contained only the
boot disk and the seed ISO. The failed attach had still set `attached_vm_id`
in `volume_desired_state`; a subsequent detach cleared it. This matches the
documented core-managed boundary — the
[#378 §7](../../design/issue-378-accept-time-volume-op-rejection.md#7-the-second-independent-piece-stop-retrying-unimplemented)
`Unimplemented` terminal fast-fail for the attach/detach surfaces and the
[M2.2b core-managed execution gate](../../specs/cellhv-core-journal-executor.md)
— not a lab regression. No volume attach, detach, resize, or hotplug
qualification is claimed.

### 4.4 Transient control-plane DB I/O error

At 21:20:37, while the agent was down, the control plane logged three
`sqlite (code 522) disk I/O error` tick failures (migration reaper, alert
evaluator, orchestrator). The error did not recur after the agent recovered,
and a copy of `controlplane.db` taken afterwards passed `pragma quick_check`
(`ok`). Recorded as a lab I/O stall during the forced VMM teardown, not a
storage-integrity finding and not a production conclusion.

### 4.5 Tooling defect found and fixed

`chvctl task list | head` panicked after the first rows with
`failed printing to stdout: Broken pipe (os error 32)`. It is tracked as #909
and fixed in #910 (restore the OS-default `SIGPIPE` disposition); the fixed
binary exits 141 with no panic output.

### 4.6 Snapshot and clone are refused at accept time

The same core-managed node rejects the volume snapshot family **before** any
task or intent is journaled, which is the #378 accept-time contract:

```text
$ chvctl volume snapshot 3159d055b2ea129801c51ffcea000f74 --name e12-snapshot-probe
Error: API error (HTTP 400): {"code":"BAD_REQUEST","message":"volume snapshot is not supported on core-managed nodes","request_id":"9a632ecec9fcdc2e8174e266261eccea"}
rc=1

$ chvctl volume clone 3159d055b2ea129801c51ffcea000f74 --name e12-clone-probe
Error: API error (HTTP 400): {"code":"BAD_REQUEST","message":"volume clone is not supported on core-managed nodes","request_id":"317325809e8d338bf5bcc3fe1f73ecce"}
rc=1
```

After both attempts `chvctl task list` had zero `SnapshotVolume`/`CloneVolume`
rows and `chvctl volume list` had no `e12-clone-probe` volume — the refusal
happened before accept, unlike the attach/detach legacy path in §4.3. No
snapshot, clone, restore, or delete-snapshot execution is implemented or
claimed on a core-managed node.

## 5. CHV install status

Built from this worktree:

```bash
cargo build --workspace --release
PATH=/tmp/opencode/lab/node22/bin:$PATH ./scripts/build-packages.sh --skip-build --format deb
# dist/packages: chv-controlplane, chv-node, chvctl, chv-monitor-agent (0.4.0)
```

Installed the `.deb` packages and the v55 static CHV binary in the nodes:

| Node | Packages | Version | Services | Agent |
|---|---|---|---|---|
| node1 | `chv-node`, `chv-controlplane`, `chvctl` | all `0.4.0`, `install ok installed` | `chv-stord=active`, `chv-nwd=active`, `chv-controlplane=active`, `chv-agent=active` | enrolled `node_id=node1` |
| node2 | `chv-node`, `chvctl` | `0.4.0`, `install ok installed` | `chv-stord=active`, `chv-nwd=active` | service installed, not enrolled |
| node3 | `chv-node`, `chvctl` | `0.4.0`, `install ok installed` | `chv-stord=active`, `chv-nwd=active` | service installed, not enrolled |

Binary versions match `VERSION`:

```text
chv-agent 0.4.0 (commit 5ebc36bf, build 2026-12-11, channel stable)
chv-nwd 0.4.0 (commit 5ebc36bf, build 2026-12-11, channel stable)
chvctl 0.4.0
cloud-hypervisor v55.0
```

The packaged `controlplane.toml` is a template: it has no `[tls]` block and the
service fails closed with
`mTLS required: set client_ca_path for client certificate verification`. That
is the expected safe default, not a lab failure. For this run, node1 was
configured with a lab CA/server/agent-client set, a real `jwt_secret`, a
one-time bootstrap token seeded through `POST /internal/bootstrap-token`, and
the bootstrap client pair at `/run/chv/agent/agent.{crt,key}`. The bootstrap
certificate CN had to equal the configured node id (`node1`); with the initial
`CN=chv-agent` the control plane correctly rejected the mismatch.

Captured single-host enrollment evidence:

```text
{"status":"ok"}                     # GET /health
{"status":"ok"}                     # POST /internal/bootstrap-token
chv-agent[2693]: INFO chv_agent: enrollment complete node_id=node1 generation=g1797021558526-4cb19a00c7ad
chv-agent[2693]: INFO chv_agent: connected to control plane
chv-agent[2693]: INFO chv_agent: state transition from=Bootstrapping to=HostReady
chv-agent[2693]: INFO chv_agent: state transition from=StorageReady to=NetworkReady
```

Issued identity generation is present under
`/var/lib/chv/agent/identity/g1797021558526-4cb19a00c7ad/`
(`client.crt`, `client.key`, `server.crt`, `server.key`, `ca.crt`,
`enrollment.json`).

The package postinstall put the `chv` service user in the `kvm` group on all
three nodes. Captured on `.11`, `.12`, and `.13`:

```text
chv-in-kvm-group
chv-can-read-kvm
```

**Multi-host enrollment is not claimed.** `scripts/install.sh` refuses
`--role node|control-plane`: it only writes the single-host all-in-one
configuration (one CA for everything, a loopback control-plane address), which
a multi-host control plane rejects by design. The transport, enrollment,
rotation, and revocation path does exist (E01,
[`docs/runbooks/multi-host-pki.md`](../../runbooks/multi-host-pki.md),
`scripts/gen-multi-host-pki.sh`, `scripts/gen-node-bootstrap-cert.sh`), but
enrolling a node still means applying that configuration by hand. Node2 and
node3 have the node package installed and `stord`/`nwd` active, but their
agents are not enrolled and no cluster state is claimed.

## 6. Blockers and deviations found

| Item | Resolution |
|---|---|
| CHV v55 rejects qcow2 overlays: `Maximum disk nesting depth exceeded` | Use standalone qcow2 disks; copy rather than overlay for the L3 disk |
| Prepared base root partition was full (2.4 GiB) | `qemu-img resize node*.qcow2 12G`; cloud-init `growpart`/`resize2fs` expanded `/dev/vda1` to ~11 GiB |
| Packaged control-plane config lacks `[tls]` | Fail-closed is expected; lab config adds a local CA/server/client set |
| Bootstrap cert `CN` mismatch | Reissue bootstrap client cert with `CN=<node_id>`; enrollment then succeeds |
| `install.sh --role node/control-plane` | Refused: the installer only emits the single-host all-in-one set (one CA, loopback control-plane address), which a multi-host control plane rejects. Manual multi-host PKI/config path exists (E01 runbook); automation pending |
| `chv` user and `/dev/kvm` | Package postinstall adds `chv` to `kvm`; unit has `SupplementaryGroups=kvm` |
| Tenant VM boot delayed by `systemd-networkd-wait-online` | nwd `chv-policy-out` drops non-DHCP egress for a statically addressed seed; the guest still reaches multi-user/login after the ~120 s timeout. No data-plane claim. |
| Volume attach/detach on a core-managed node | BFF accepts and journals the mutation; agent dispatch fails terminally with `UNSUPPORTED_BY_AGENT` (“unsupported in core-managed mode”). Matches the #378 §7 terminal fast-fail and the M2.2b core-managed execution gate; no hotplug or resize claim. |
| Volume snapshot/clone on a core-managed node | Refused at accept time (HTTP 400 “... is not supported on core-managed nodes”); no task or volume row is created. #378 accept-time contract; no execution claim. |
| `chvctl … \| head` panics on a closed stdout | #909 fixed in #910: restore the default `SIGPIPE` disposition; exits 141 with no panic text. |

## 7. Not run / explicit non-claims

- No bare-metal lane; the host is itself an L1 KVM guest.
- No HA, quorum, fencing, BMC/PDU, or E12 HA-lite claim.
- No NFS/shared storage, volume migration, or live migration.
- No 3-node/5-node cluster qualification, no cross-host VLAN/MTU lane, no
  real switch, no DHCP/DNS lease exercise.
- Two L3 guests were exercised: the manual networkless proof above, and one
  managed tenant VM (static tenant address) that boots to a login prompt while
  its data plane is dropped by nwd's default policy. No tenant connectivity,
  DHCP/DNS lease, or exposure exercise is claimed.
- At the time of the original capture, node2/node3 agents were not enrolled and
  multi-host enrollment needed the manual E01 PKI/config path. §8 records the
  rc.18 refresh where node1/node3 are enrolled against a control plane on
  node2; `install.sh --role` is still the missing automation (W1).
- Volume attach/detach/resize are refused by the core-managed agent
  (`UNSUPPORTED_BY_AGENT`); no hotplug was performed.
- No snapshot, clone, restore, or delete-snapshot execution is implemented on
  a core-managed node; only the accept-time refusal above was exercised.
- The node VMs are left running for follow-on lab work; they are lab state,
  not managed product state.

**Claim boundary:** three nested L2 node VMs are reachable by SSH on dedicated
lab networks, nested KVM is usable inside them, an L3 guest boots under CHV,
and one managed tenant VM boots through node1's CHV lifecycle path to a login
prompt (tenant data plane still gated by nwd's default-drop policy). The
current CHV `0.4.0` packages (including a single-host control plane/agent
enrollment on node1) were exercised. Nothing in this file qualifies the
product for production.

## 8. rc.18 package refresh and multi-host 3-node topology (2026-12-12)

This section supersedes the single-host-only and "node2/node3 not enrolled"
statements above for the current lab. It is still **nested KVM lab evidence**,
not a qualification lane.

### 8.1 Builds and topology

| Field | Value |
|---|---|
| Packages | `chv-node`, `chv-controlplane`, `chvctl` `0.4.0`, installed with `dpkg -i` from the `v0.4.0-rc.18` release assets |
| Agent build | `chv-agent 0.4.0 (commit 77017121, build 2026-12-12, channel stable)` on node1, node2, node3 |
| Hypervisor | `cloud-hypervisor v55.0` on all three nodes |
| Control plane | node2 `192.168.122.12:8443` (mTLS gRPC), BFF `192.168.122.12:8080`, metrics `127.0.0.1:9103` |
| Agents | node1 `192.168.122.11:9443`, node3 `192.168.122.13:9443` |
| node2 role | control plane only; `chv-agent`, `chv-stord`, `chv-nwd` disabled after package install |
| PKI | `scripts/gen-multi-host-pki.sh /etc/chv/pki 192.168.122.12`; three distinct CAs; one bootstrap pair per node from `scripts/gen-node-bootstrap-cert.sh` |
| Config | manual multi-host `controlplane.toml`/`agent.toml` following `docs/runbooks/multi-host-pki.md`; `install.sh --role` is still unimplemented (W1) |

The three nodes were upgraded in place from the previous lab build with
`dpkg --force-confold -i`; node1's old single-host VM state, control-plane
database, cache, and storage were archived under `/root/old-state-*` before
re-enrollment, so no stale identity or VM row was reused.

### 8.2 Enrollment and inventory

Fresh control-plane SQLite database on node2, one-time token per node hashed
into `bootstrap_tokens`, bootstrap pair installed on each node, then:

```
NODE_ID  NAME   STATE        HEALTH   SCHEDULABLE  CPU  MEMORY
-------  -----  -----------  -------  -----------  ---  -------
node1    node1  TenantReady  healthy  true         6    7.8 GiB
node3    node3  TenantReady  healthy  true         6    7.8 GiB
```

Both agents logged `enrollment complete node_id=node1|node3`; the bootstrap
pair and `/etc/chv/bootstrap.token` were removed after enrollment. The agent
listener accepted only the control-plane client identity:

```
# openssl s_client -connect 192.168.122.11:9443 \
#   -cert cp-client.crt -key cp-client.key -CAfile node-ca.crt \
#   -servername node1 -verify_hostname node1
subject=CN = node1
issuer=O = CHV, CN = chv-node-ca
Verify return code: 0 (ok)

# node3
subject=CN = node3
Verify return code: 0 (ok)
```

### 8.3 Lifecycle through the control plane

An image row was registered for a raw Ubuntu base
(`/var/lib/chv/images/noble-lab.raw`) and a VM was created with explicit
placement on node1:

```
chvctl --server http://192.168.122.12:8080 vm create w0-smoke2 \
  --image noble-lab --cpu 2 --memory 1G --node node1
```

Observed:

- `CreateVm` task `a06322c1…` reached `Succeeded` with `node_id=node1`.
- `StartVm` task `c15584fd…` reached `Succeeded`.
- The Cloud Hypervisor API socket reported `state=Running`; the VMM process
  ran as `chv` with a 10 GiB raw disk and a cloud-init seed ISO.
- The guest consumed 522 host CPU ticks in a 5 s sample, so it was executing.
  **No OS login or data-plane claim is made** for this VM; the raw lab base is
  prepared for the external-kernel path in §4, and the serial socket produced
  no login prompt in this lane.

### 8.4 Defects surfaced by this refresh

| Finding | Detail | Disposition |
|---|---|---|
| Multi-host `CreateVm` stats the image on the **control-plane** host | `orchestrator.rs` rejects `image_ref` with `image file not found at resolved path` when the image exists only on the target node; the code comment already says the check only works all-in-one | Fix in W1: skip the local `stat` under `deployment.topology = multi-host` and rely on the agent-side check. The lane was completed by staging the same path on node2, which is a workaround, not a fix |
| `vm list` projects desired power state | After `CreateVm` the list showed `Running`, while the Cloud Hypervisor API still reported `state=Created` until an explicit `StartVm` | Recorded for the BFF projection review; create and start are separate lifecycle operations in this build. No product claim from the earlier display value |
| Deleting a VM whose create failed retries against a resource the agent never had | `DeleteVm` for the failed first attempt retried and then failed with `resource vm … was not found` | Cosmetic for the lab, but the retry budget should be reviewed with the lifecycle-error work |

### 8.5 Not run in this refresh

- Certificate rotation, revocation, partition, and node reboot in the refreshed
  topology; those remain the E01 lane's required rows and are not claimed here.
- NFS/shared storage, volume attach, volume migration, live migration, VLAN,
  MTU, DHCP/DNS, and tenant reachability.
- Guest login, workload execution, or any tenant data-plane result.
- A package-installed lane driven entirely by `install.sh --role`; this refresh
  used packages plus the documented manual PKI/config procedure.
