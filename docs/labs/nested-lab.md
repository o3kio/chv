# Nested-virtualization lab runbook (lab-only)

This runbook stands up a three-node L2 lab on a single nested-KVM host and
proves that an L3 guest boots under Cloud Hypervisor inside one of those nodes.
It is **lab infrastructure**, not a product feature and not a qualification
lane. Nothing here makes a production, HA, NFS, or live-migration claim.

- Evidence: [`docs/evidence/cluster-1.0/E12-nested-lab.md`](../evidence/cluster-1.0/E12-nested-lab.md)
- Harness slice (#480, code/offline-test only; **no live run**):
  [`scripts/labs/nested-lab/nested_lab.py`](../../scripts/labs/nested-lab/nested_lab.py),
  [`topology.json`](../../scripts/labs/nested-lab/topology.json), and the
  declared scenario/failure matrix in
  [`nested-lab-matrix.md`](nested-lab-matrix.md). The manual runbook below is
  the existing three-node lab path; the harness slice adds no live evidence
  and no qualification claim.
- Host lab root in this run: `/tmp/opencode/lab`
- Worktree used for repo changes: `/tmp/opencode/chv-lab`

## 1. Prerequisites

| Requirement | Check |
|---|---|
| AMD L1 KVM host with nested SVM/NPT | `grep -c svm /proc/cpuinfo`, `sysctl kernel.kvm-amd.nested` or `cat /sys/module/kvm_amd/parameters/nested` |
| `/dev/kvm` on the host | `ls -l /dev/kvm` |
| Cloud Hypervisor static binary | `/tmp/opencode/lab/bin/cloud-hypervisor --version` (v55.0 in this run) |
| Image/seed tools | `qemu-img`, `cloud-localds`, `genisoimage`, `fdisk` |
| Build tools for CHV packages | `cargo`, Node.js >= 22.17 for the UI, `nfpm`, `envsubst` |
| ~40 GiB free under `/tmp/opencode` | three 12 GiB sparse qcow2 nodes + a ~1 GiB L3 disk |

The host used here is an AMD EPYC 9554P L1 KVM guest: 32 vCPU, 62 GiB RAM,
`kvm_amd nested=1`, `svm` and `npt` exposed. The kernel is a single host kernel;
the three node VMs are independent kernels under nested KVM. That is still a
lab, not bare metal.

## 2. Network and safety boundary

Do **not** use `10.1.199.0/24` and do not touch the host's primary NIC
(`eth0`), default route, DNS, or SSH path. The lab uses dedicated Linux bridges
and one tap per node per network. NAT is scoped to the lab management subnet
only, so node package installs work without exposing or changing anything else.

| Network | Bridge | Host address | Nodes | Taps |
|---|---|---|---|---|
| management | `br-lab-mgmt` | `192.168.122.1/24` | `.11`–`.13` | `tap-n{1,2,3}-mgmt` |
| storage | `br-lab-storage` | `192.168.123.1/24` | `.11`–`.13` | `tap-n{1,2,3}-stor` |
| migration | `br-lab-mig` | `10.77.0.1/24` | `.11`–`.13` | `tap-n{1,2,3}-mig` |
| tenant | `br-lab-tenant` (only when needed) | `10.90.0.1/24` | opt-in | opt-in |

Idempotent setup (`/tmp/opencode/lab/net-setup.sh`):

```bash
#!/bin/bash
set -euo pipefail
ensure_bridge() { ip link show "$1" >/dev/null 2>&1 || ip link add name "$1" type bridge; ip addr replace "$2" dev "$1"; ip link set "$1" up; }
ensure_tap()    { ip link show "$1" >/dev/null 2>&1 || ip tuntap add dev "$1" mode tap user root; ip link set "$1" master "$2"; ip link set "$1" up; }

ensure_bridge br-lab-mgmt    192.168.122.1/24
ensure_bridge br-lab-storage 192.168.123.1/24
ensure_bridge br-lab-mig     10.77.0.1/24
for n in 1 2 3; do
  ensure_tap "tap-n${n}-mgmt" br-lab-mgmt
  ensure_tap "tap-n${n}-stor" br-lab-storage
  ensure_tap "tap-n${n}-mig"  br-lab-mig
done

sysctl -qw net.ipv4.ip_forward=1
iptables -t nat -C POSTROUTING -s 192.168.122.0/24 ! -d 192.168.122.0/24 -j MASQUERADE 2>/dev/null \
  || iptables -t nat -A POSTROUTING -s 192.168.122.0/24 ! -d 192.168.122.0/24 -j MASQUERADE
```

Verify after every network change:

```bash
for ip in 192.168.122.11 192.168.122.12 192.168.122.13; do ping -c1 -W2 "$ip"; done
```

## 3. Lab SSH key

Generate a lab-only key, never reuse a production credential:

```bash
ssh-keygen -t ed25519 -N '' -f /tmp/opencode/lab/id_lab -C chv-nested-lab
chmod 600 /tmp/opencode/lab/id_lab
```

Use it explicitly for every host→node command:

```bash
SSHOPTS=(-i /tmp/opencode/lab/id_lab -o StrictHostKeyChecking=no -o UserKnownHostsFile=/tmp/opencode/lab/known_hosts)
ssh "${SSHOPTS[@]}" ubuntu@192.168.122.11
```

## 4. Base image preparation (once)

Start from an Ubuntu 24.04 cloud image (`noble.raw`). Prepare it once via
cloud-init so the node packages are installed before the first real boot, not
on every boot. The preparation boot uses the lab management bridge + NAT.

`base-prep/network-config`:

```yaml
version: 2
ethernets:
  mgmt:
    match: { macaddress: "52:54:00:00:00:01" }
    set-name: mgmt0
    addresses: [192.168.122.10/24]
    routes:
      - to: default
        via: 192.168.122.1
    nameservers:
      addresses: [1.1.1.1, 8.8.8.8]
```

`base-prep/user-data` (replace the key placeholder):

```yaml
#cloud-config
hostname: lab-base
manage_etc_hosts: true
users:
  - name: ubuntu
    groups: [adm, sudo]
    sudo: ALL=(ALL) NOPASSWD:ALL
    shell: /bin/bash
    lock_passwd: true
    ssh_authorized_keys:
      - <lab public key>
ssh_pwauth: false
disable_root: true
package_update: true
package_upgrade: false
packages:
  - openssh-server
  - qemu-utils
  - curl
  - jq
  - python3
  - python3-venv
  - iproute2
  - nftables
  - iptables
  - wireguard-tools
  - ca-certificates
  - rsync
  - net-tools
  - tcpdump
  - less
  - vim-tiny
runcmd:
  - [ sh, -c, "DEBIAN_FRONTEND=noninteractive apt-get install -y linux-modules-extra-$(uname -r) || true" ]
  - [ sh, -c, "modprobe kvm_amd || true; ls -l /dev/kvm || true" ]
  - [ sh, -c, "cloud-init clean --logs --seed; sync; echo BASE_PREP_DONE; poweroff -f" ]
```

Boot the preparation VM, wait for `BASE_PREP_DONE` and `reboot: Power down`,
then keep `noble.raw` as the prepared base:

```bash
cd /tmp/opencode/lab/base-prep
sed "s|SSH_PUBKEY_PLACEHOLDER|$(cat /tmp/opencode/lab/id_lab.pub)|" user-data > user-data.rendered
cloud-localds --network-config=network-config seed-base.img user-data.rendered meta-data
ip link show tap-prep >/dev/null 2>&1 || ip tuntap add dev tap-prep mode tap user root
ip link set tap-prep master br-lab-mgmt; ip link set tap-prep up
/tmp/opencode/lab/bin/cloud-hypervisor \
  --cpus boot=4 --memory size=4G \
  --kernel /tmp/opencode/lab/vmlinuz --initramfs /tmp/opencode/lab/initrd.img \
  --cmdline 'root=/dev/vda1 ro console=ttyS0' \
  --disk path=/tmp/opencode/lab/noble.raw,image_type=raw \
  --disk path=/tmp/opencode/lab/base-prep/seed-base.img,image_type=raw,readonly=on \
  --net tap=tap-prep,mac=52:54:00:00:00:01 \
  --serial file=/tmp/opencode/lab/serial-base-prep.log --console off
```

`cloud-init clean` is required so the per-node seeds re-run on first boot. The
base image ends up with `openssh-server`, `qemu-utils`, `wireguard-tools`
(a `chv-node` package dependency), and the KVM module set.

## 5. Node disks and cloud-init seeds

Cloud Hypervisor v55 refuses qcow2 **backing chains** (`Maximum disk nesting
depth exceeded`). Use a standalone qcow2 per node, not an overlay:

```bash
for n in 1 2 3; do qemu-img convert -f raw -O qcow2 -c noble.raw node$n.qcow2; done
# The prepared image initially left only ~0 free in the 2.5 GiB root partition.
for n in 1 2 3; do qemu-img resize node$n.qcow2 12G; done
# After the next boot, cloud-init growpart/resize2fs expands /dev/vda1 to ~11 GiB.
```

Each node gets a unique `instance-id`, hostname, static addresses matched by
MAC, and the same lab SSH key. Example for node1 (repeat with `.12`/`.13`,
`node2`/`node3`, and the MAC table below):

```yaml
# node1/network-config
version: 2
ethernets:
  mgmt:
    match: { macaddress: "52:54:00:01:00:01" }
    set-name: mgmt0
    addresses: [192.168.122.11/24]
    routes:
      - to: default
        via: 192.168.122.1
    nameservers:
      addresses: [1.1.1.1, 8.8.8.8]
  storage:
    match: { macaddress: "52:54:00:01:00:02" }
    set-name: storage0
    addresses: [192.168.123.11/24]
  migration:
    match: { macaddress: "52:54:00:01:00:03" }
    set-name: migration0
    addresses: [10.77.0.11/24]
```

```yaml
# node1/meta-data
instance-id: chv-lab-node1-1
local-hostname: node1
```

```yaml
# node1/user-data
#cloud-config
hostname: node1
manage_etc_hosts: true
users:
  - name: ubuntu
    groups: [adm, sudo]
    sudo: ALL=(ALL) NOPASSWD:ALL
    shell: /bin/bash
    lock_passwd: true
    ssh_authorized_keys:
      - <lab public key>
ssh_pwauth: false
disable_root: true
package_update: false
package_upgrade: false
runcmd:
  - [ sh, -c, "modprobe kvm_amd || true; ls -l /dev/kvm || true" ]
```

MAC plan:

| Node | mgmt | storage | migration |
|---|---|---|---|
| node1 | `52:54:00:01:00:01` | `52:54:00:01:00:02` | `52:54:00:01:00:03` |
| node2 | `52:54:00:02:00:01` | `52:54:00:02:00:02` | `52:54:00:02:00:03` |
| node3 | `52:54:00:03:00:01` | `52:54:00:03:00:02` | `52:54:00:03:00:03` |

Build the seeds:

```bash
for n in 1 2 3; do
  cloud-localds --network-config=node$n/network-config \
    node$n/seed-node$n.img node$n/user-data node$n/meta-data
done
```

## 6. Launch the three L2 nodes

The required nested settings are **`nested=on,profile=host`**. Without them the
node does not expose `svm` and cannot create an L3 VM. Keep `image_type=` set
explicitly on every disk.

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
  --serial file=/tmp/opencode/lab/serial-node1.log \
  --console off
```

Repeat for node2/node3, changing the disk, seed, taps, and MACs. Keep the CHV
PID in `/tmp/opencode/lab/node<N>.pid` and the serial log at
`/tmp/opencode/lab/serial-node<N>.log`.

Verify from the host:

```bash
for ip in 192.168.122.11 192.168.122.12 192.168.122.13; do
  ssh "${SSHOPTS[@]}" ubuntu@$ip '
    hostname; nproc; free -m | awk "/Mem:/{print \$2}";
    grep -m1 "^flags" /proc/cpuinfo | tr " " "\n" | grep -cx svm;
    sudo modprobe kvm_amd; ls -l /dev/kvm;
    sudo python3 -c "import os,fcntl;fd=os.open(\"/dev/kvm\",os.O_RDWR);print(fcntl.ioctl(fd,0xAE01,0))"'
done
```

Expected: 6 vCPU, ~7939 MiB, `svm` count 1, `/dev/kvm` present,
`KVM_CREATE_VM` returns a non-negative fd.

## 7. L3 proof inside a node

The L3 guest uses a copy of the same prepared image, a distinct `instance-id`,
and **no `--net` device**. Build an L3 seed with
`network: {config: disabled}` and a `runcmd` that prints a marker, sleeps long
enough for the login prompt to appear, and powers off:

```yaml
#cloud-config
hostname: l3-proof
network:
  config: disabled
# users/ssh key as usual
runcmd:
  - [ sh, -c, "echo L3_CLOUD_INIT_FINAL_DONE; sleep 60; echo L3_POWEROFF; poweroff -f" ]
```

```bash
# on the host: make a standalone L3 base (no backing chain) and a seed
qemu-img convert -f raw -O qcow2 -c noble.raw l3/l3-base.qcow2
cloud-localds l3/seed-l3.img l3/user-data.rendered l3/meta-data

# copy into node1
tar -C /tmp/opencode/lab -cf - vmlinuz initrd.img bin/cloud-hypervisor \
  | ssh "${SSHOPTS[@]}" ubuntu@192.168.122.11 'tar -C /tmp/opencode/l3 -xf -'
tar -C /tmp/opencode/lab/l3 -cf - l3-base.qcow2 seed-l3.img run-l3.sh \
  | ssh "${SSHOPTS[@]}" ubuntu@192.168.122.11 'tar -C /tmp/opencode/l3 -xf -'
```

Inside node1 (copy, not overlay, because of the v55 backing-chain limit):

```bash
cp /tmp/opencode/l3/l3-base.qcow2 /tmp/opencode/l3/l3.qcow2
sudo /tmp/opencode/l3/bin/cloud-hypervisor \
  --cpus boot=2 --memory size=2G \
  --kernel /tmp/opencode/l3/vmlinuz --initramfs /tmp/opencode/l3/initrd.img \
  --cmdline 'root=/dev/vda1 ro console=ttyS0' \
  --disk path=/tmp/opencode/l3/l3.qcow2,image_type=qcow2 \
  --disk path=/tmp/opencode/l3/seed-l3.img,image_type=raw,readonly=on \
  --serial file=/tmp/opencode/l3/serial-l3.log --console off
```

The proof is the serial log, not CHV startup. Require a Linux boot completion
marker (`l3-proof login:` or `cloud-init ... final`) and a clean
`reboot: Power down`. Capture the log back to the host.

## 8. Install the CHV build in the nodes (lab path)

```bash
cd /tmp/opencode/chv-lab
PATH=/tmp/opencode/lab/node22/bin:$PATH npm --prefix ui run build   # UI needs Node >= 22.17
cargo build --workspace --release
PATH=/tmp/opencode/lab/node22/bin:$PATH ./scripts/build-packages.sh --skip-build --format deb
```

Install `chv-node` + `chvctl` on all nodes and `chv-controlplane` on node1:

```bash
dpkg -i /tmp/chv-node_0.4.0_amd64.deb /tmp/chvctl_0.4.0_amd64.deb
dpkg -i /tmp/chv-controlplane_0.4.0_amd64.deb   # node1 only
install -m 0755 /tmp/cloud-hypervisor /usr/bin/cloud-hypervisor
```

Verify `dpkg-query`, `chv-agent --version`, and the `0.4.0` version match:

```bash
dpkg-query -W -f='${Package} ${Version} ${Status}\n' chv-node chv-controlplane chvctl
chv-agent --version
```

The shipped `chv-controlplane` config is a template: it has no `[tls]` section
and fails closed with `mTLS required: set client_ca_path ...`. The shipped
`agent.toml` is single-host-shaped (`https://127.0.0.1:8443`). To exercise the
stack on node1, generate a lab CA/server/agent-client set, write
`/etc/chv/controlplane.toml` with `[tls]`, write `agent.toml` with a real
`node_id`/`jwt_secret`, seed a one-time bootstrap token via
`POST /internal/bootstrap-token`, place the bootstrap client pair at
`/run/chv/agent/agent.{crt,key}`, and start the units. The bootstrap certificate
**CN must equal the agent's `node_id`**; otherwise enrollment fails with
`peer node_id ... does not match request node_id ...`.

This run used `node_id = "node1"`. `chv-agent` logged
`enrollment complete node_id=node1` and
`state transition from=Bootstrapping to=HostReady`.

Multi-host enrollment was **not** part of this lab run: at the time,
`scripts/install.sh` refused `--role node|control-plane` because it only wrote
the single-host all-in-one shape (one CA, loopback control-plane address),
which a multi-host control plane rejects. The installer now supports
`--role=control-plane` / `--role=node` (see
[`docs/DEPLOYMENT.md`](../DEPLOYMENT.md)), and `v0.4.0-rc.19+` release tarballs
ship the three helpers under `scripts/`; this lab run predates that and still
configures the nodes by hand. The transport and enrollment path is documented in
[`docs/runbooks/multi-host-pki.md`](../runbooks/multi-host-pki.md)
(`scripts/gen-multi-host-pki.sh`, `scripts/gen-node-bootstrap-cert.sh`,
`scripts/mint-node-bootstrap.sh`).

## 9. Teardown

```bash
# stop L2 nodes (abrupt CHV kill is acceptable for the lab; guests are idle)
for n in 1 2 3; do [ -f /tmp/opencode/lab/node$n.pid ] && kill "$(cat /tmp/opencode/lab/node$n.pid)" || true; done
# delete lab bridges/taps and the scoped NAT rule
for n in 1 2 3; do for s in mgmt stor mig; do ip link del "tap-n${n}-${s}" 2>/dev/null || true; done; done
ip link del br-lab-mgmt 2>/dev/null || true
ip link del br-lab-storage 2>/dev/null || true
ip link del br-lab-mig 2>/dev/null || true
iptables -t nat -D POSTROUTING -s 192.168.122.0/24 ! -d 192.168.122.0/24 -j MASQUERADE 2>/dev/null || true
ip link del tap-prep 2>/dev/null || true
```

Keep the disk images if you want to preserve node state; delete
`/tmp/opencode/lab/node*.qcow2` for a clean rebuild.

## 10. Known limitations

- Lab-only, nested KVM. This is **not** bare-metal qualification and makes no
  production or KVM-qualified claim.
- The repeatable harness slice under `scripts/labs/nested-lab/` is code and
  offline-test only: its provision/deprovision/cleanup paths and 5-node
  topology have **not** been live-verified, and it adds no qualification
  claim. See [`nested-lab-matrix.md`](nested-lab-matrix.md) for the declared,
  unrun scenario/failure matrix.
- No NFS/shared storage, no live migration, no 3-/5-node cluster qualification.
- Cloud Hypervisor v55 does not open qcow2 backing chains; every writable disk
  must be standalone.
- The prepared Ubuntu image's root partition was too small for the L3 image;
  resize the node disk (`qemu-img resize ... 12G`) and let cloud-init grow the
  filesystem before staging 1 GiB of L3 assets.
- `chv-agent` runs as `chv` and cannot read `/dev/kvm` unless the `chv` user is
  in `kvm` and the unit's `SupplementaryGroups=kvm` applies. The package
  postinstall handles this; verify `sudo -u chv test -r /dev/kvm` after install.
- Multi-host enrollment needs the manual E01 PKI/config path; automated
  role-based install is not implemented. Neither is covered here.
