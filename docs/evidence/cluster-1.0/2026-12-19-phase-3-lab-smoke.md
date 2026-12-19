# Phase-3 nested-lab first smoke — 2026-12-19

Status: **nested-KVM lab smoke complete for the recorded lifecycle and L1
refusal checks; lab evidence only.**

Environment: nested-virt lab on host `dev`, three L2 nodes under a dedicated
`br-lab-*` mesh. This is **not** KVM-hardware/bare-metal production
qualification, not shared-storage/performance qualification, and not rc.23
Stage C or stable-promotion evidence. No rc.23 service/state, release status,
tag, asset or evidence was changed.

| Node | Address | Role | Authority mode |
|------|---------|------|----------------|
| node1 | 192.168.122.11 | node/agent | core-managed |
| node2 | 192.168.122.12 | control plane / BFF | n/a |
| node3 | 192.168.122.13 | node/agent | core-managed |

Networks: management `192.168.122.0/24`, storage `192.168.123.0/24`,
migration `10.77.0.0/24`; lab-backed tenant network `default`
`10.90.0.0/24`. Host `eth0` remained `10.1.199.188/24`.

## 1. Preflight and nested-KVM proof

Original preflight artifact (`/tmp/opencode/lab/evidence/preflight-environment.txt`,
sha256 `94a8d2ccbd0c25a3e6491820838c7c049cc61a5c22365ce58ffd5298f4b2940e`):

- host kernel `6.8.0-155-generic`, AMD EPYC 9554P, 32 vCPU, ~62 GiB RAM,
  ~1.1 TiB free; `/dev/kvm` present; nested=`1`;
- lab bridges `br-lab-mgmt` `192.168.122.1/24`, `br-lab-storage`
  `192.168.123.1/24`, `br-lab-mig` `10.77.0.1/24`; host `eth0`
  `10.1.199.188/24` remained separate;
- `node_ssh_ready=3/3`, node serial markers present, and L3 proof inside
  `node1` reached `l3-proof login:`, printed `L3_CLOUD_INIT_FINAL_DONE` and
  `L3_POWEROFF`, then `reboot: Power down` (`l3-serial-node1.log`, sha256
  `cb273c5bf4f40d1e51f05e18cf584d86c8eb14e078f40e965a29768aeb30d8df`).

During evidence review, a supplemental read-only preflight probe was captured
at `2026-12-19T08:46:02Z` to record host and all three node CPU/KVM facts that
the original preflight artifact did not include
(`/tmp/opencode/lab/evidence/supplemental-kvm-preflight-20261219T084500Z.txt`,
sha256 `06e8955775aa0def3dc109295f00aa4b4480d2e5e5d73603fe34d3d2ad6278cb`):

- host: kernel `6.8.0-155-generic`, 32 vCPU, `MemTotal` `65296896` kB,
  CPU flags `npt svm`, `/dev/kvm` present, `KVM_CREATE_VM=ok`;
- `node1`/`node2`/`node3`: kernel `6.8.0-147-generic`, 6 vCPU each,
  `MemTotal` `8130208`/`8130208`/`8130212` kB, CPU flags `npt svm`,
  `/dev/kvm` present, and `KVM_CREATE_VM=ok` inside each node.

The nodes were booted under the lab Cloud Hypervisor v55 binary (`lab_chv` in
the original preflight artifact). Lab base image
`/tmp/opencode/lab/l3/l3-base.qcow2` sha256
`6f9473acd33d98228d46c790240eac80d15b6a8664746961e56e6aa16fff4d54`.

## 2. Install and enrollment

Baseline package tarball built from `9f0d0778f78241fbddaeb7334babe3d8af4a2989`
(`chv-0.4.0-linux-amd64.tar.gz`, sha256
`03903d04c0907ae21a95d374f69a9ca0f04057b6ab11290434c2428b733f7c77`) was
installed on `node2` (control plane role) and on `node1`/`node3` (node role)
inside the lab nodes only.

- Both enrolled nodes report version `0.4.0`, authority mode `core-managed`,
  capabilities `kvm`/`bridge`/`local`.
- Control plane created network `default` (`1d5f3d73425f243e4e8b5962b6c3160e`,
  `10.90.0.0/24`) and imported image `lab-guest`
  (`1f426ca094bf190192301832a25f4374`, source
  `/var/lib/chv/images/lab-guest.qcow2`, format `qcow2`, status `available`).
- For the L1 refusal smoke, only the lab `node2` control-plane binary was
  replaced with the release build of reviewed L1 commit
  `72720d536c6b841c20ae7428996f5a583474ef06`
  (`/usr/bin/chv-controlplane`, sha256
  `8bc30937587d123cd935d66ea4d2068b790122b3aca496ce990f494d5742ed35`;
  `chv-controlplane 0.4.0 (commit 72720d53, build 2026-12-19, channel stable)`).
  `node1`/`node3` agents and stord/nwd remained the baseline `9f0d0778` build;
  the baseline binary was backed up on the lab node before replacement.

## 3. Baseline lifecycle smoke (create / start / stop / delete)

Commands were run on `node2` against `http://127.0.0.1:8080` with `chvctl`.

| Action | Result | Evidence |
|--------|--------|----------|
| `vm create lab-smoke-1 --cpu 2 --memory 1G --image lab-guest --network default --node node1 --disk-size-gb 10 --cloud-init @/tmp/lab-vm-userdata.yaml` | accepted (`vm_id 99baa56e9aad4954c7fbd0a01514f3fe`, `task cea6ef2bc9d2231ce6a533a5a367d1a4`); `CreateVm Succeeded` | `lab-vm-create.out`, `operations.tsv` |
| guest boot on node1 | Cloud Hypervisor spawned with `/usr/bin/cloud-hypervisor`; guest console printed the Linux 6.8 banner and cloud-init finished; `LAB_LIFECYCLE_SMOKE_BOOTED` was observed live on first boot but not retained in a console capture | retained `node1-guest-console-markers.txt`; stord/agent logs (`node1-agent-lifecycle.log`, `node1-stord-lifecycle.log`) |
| `vm stop 99baa...` | `StopVm Succeeded`; Cloud Hypervisor process exited | `lab-vm-stop.out`, `operations.tsv` |
| `vm start 99baa...` | `StartVm Succeeded`; Cloud Hypervisor respawned; guest booted again | `lab-vm-restart.out`, `operations.tsv` |
| `vm stop 99baa...` | `StopVm Succeeded` | `lab-vm-stop2.out`, `operations.tsv` |
| `vm delete 99baa...` | accepted (`task 2fd6940d2d82e751f8d2bad9709eee84`); `DeleteVm Succeeded`; `chvctl vm list` returned `[]`; agent removed VM runtime and stord detached/closed volume | `lab-vm-delete.out`, `operations.tsv`, logs |

Notes/limited observations:

- `DeleteVm` retained the boot volume (`daa20da46c7edf5111e35dfbfde77e25`) by
  design (`VM delete succeeded; volumes detached and retained`); the volume
  file remained under the agent VM directory.
- After the 10 GiB raw volume allocation, `node1` crossed the agent's 5 GiB
  disk-pressure threshold and reported `Degraded` (`schedulable=false`); this
  is the health model reflecting lab disk capacity, not a lifecycle failure.
- The retained `node1-guest-console-markers.txt` contains the Linux 6.8
  banner and the cloud-init finished line; it does not contain
  `LAB_LIFECYCLE_SMOKE_BOOTED`. The marker was a live-only first-boot
  observation with no retained capture. The retained `console.log.last` is
  from the second boot and does not contain the marker (expected one-shot
  cloud-init behavior).

## 4. L1 admission refusal smoke (reviewed L1 build)

Environment: grpcurl v1.9.3 (pinned `linux_x86_64` tarball sha256
`a926b62a85787ccf73ef8736b3ae554f1242e39d92bb8767a79d6dd23b11d1d5`),
protobuf contract `proto/controlplane/control-plane-node.proto`, mTLS client
certificate `node1` signed by the lab node CA, request node `node1` (exact
`core-managed` inventory), target `192.168.122.12:8443`. The lab-generated
client key stayed under `/tmp/opencode/lab` only.

The harness was executed twice sequentially; both runs sent the same five
RPCs with valid resource IDs (`vm_id
99baa56e9aad4954c7fbd0a01514f3fe`; `network_id
1d5f3d73425f243e4e8b5962b6c3160e`) and explicit
`desired_state_version = "1"`. Every RPC in both runs returned the following:

| RPC | Result |
|-----|--------|
| `LifecycleService/AddDisk` | gRPC `Unimplemented`: `add_disk is unsupported in core-managed mode` |
| `LifecycleService/RemoveDevice` | gRPC `Unimplemented`: `remove_device is unsupported in core-managed mode` |
| `LifecycleService/AddNet` | gRPC `Unimplemented`: `add_net is unsupported in core-managed mode` |
| `LifecycleService/ResizeDisk` | gRPC `Unimplemented`: `resize_disk is unsupported in core-managed mode` |
| `LifecycleService/SendGratuitousArp` | gRPC `Unimplemented`: `send_gratuitous_arp is unsupported in core-managed mode` |

Before/after SQLite counters on `node2` (`controlplane.db`) per run, and
captured aggregate counters across the lane:

```text
run 20261219T011533Z (retained metadata; refusal_events was not yet captured):
  operations:      5 -> 5
  events:        388 -> 389  (total includes background StateTransition activity)
  audit_outbox:   12 -> 12
  audit_log:      13 -> 18   (five direct failed gRPC audit rows; row capture
                              file is empty, not retained)
run 20261219T011551Z:
  operations:      5 -> 5
  refusal events:  0 -> 0
  events:        392 -> 392
  audit_outbox:   12 -> 12
  audit_log:      18 -> 23   (five direct failed gRPC audit rows captured)
lane aggregate (captured counters):
  operations:      5 -> 5
  refusal events:  captured only for run 20261219T011551Z (0 -> 0); run 1
                   metadata has no refusal_events field
  audit_outbox:   12 -> 12
  audit_log:      13 -> 23   (10 refused RPCs, 10 audit rows across two runs)
```

In the captured run `20261219T011551Z`, the five new `audit_log` rows were
`failed`/HTTP-equivalent `501` for the expected action, `resource_kind` (`vm`
or `network`) and resource ID. No operation row, acceptance ack, or orphan
audit-outbox row was created in either run. Run 1's retained metadata records
total `events` changing independently (`388 -> 389`) due background
`StateTransition` activity while `node1`'s lab disk stayed below the agent's
free-space threshold, but it predates the refusal-specific event fields; the
zero refusal-event count is captured only in run `20261219T011551Z` (where
`refusal_events` stayed `0 -> 0` and total events stayed `392 -> 392`).

## 5. Evidence boundary and non-claims

- All results above are **isolated nested-KVM lab evidence only**; raw artifacts
  remain under `/tmp/opencode/lab` and are not release evidence or retained
  release artifacts.
- No rc.23 Stage C service, `/etc/chv`, `/var/lib/chv`, release branch, tag,
  asset, or evidence on host `dev` was changed or stopped.
- No stable promotion, release qualification, KVM-hardware qualification,
  bare-metal/multi-host production readiness or capability claim is made.
- #1050 remains **OPEN/NO-GO**; no legacy code/dispatch/reconcile arm was
  removed in this lane.

### Not run / owning lanes

| Item not run | Owning lane |
|---|---|
| BFF/HTTP refusal paths for the L1 RPCs | Web/API compatibility and BFF validation lanes |
| Legacy-authority (non-core-managed) refusal paths | Legacy-authority regression/parity lane; retirement remains blocked by #1050 OPEN/NO-GO |
| Lifecycle create/start/stop/delete on `node3` or across multiple nodes | Cluster-1.0 3-/5-node KVM lifecycle lanes and E02/E13 |
| Shared-storage, live-migration, failure-injection, and 40–100 VM scale/soak | E07/E09/E13 qualification lanes |
| Bare-metal and KVM-hardware production qualification | E13 |
