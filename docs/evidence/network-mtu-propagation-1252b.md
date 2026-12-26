# Issue #1252b: network MTU propagation live qualification

**Date:** 2026-12-26
**Verdict:** Qualification passed for the effective network MTU propagating from
a fabric plan through nwd's real `LinuxExecutor` and `NwdFabricProvider` into
real kernel VXLAN/bridge/veth/TAP links and dnsmasq DHCP option 26, then
through the Cloud Hypervisor runtime into CH's persisted NIC MTU and the
generated cloud-init network config for both a DHCP guest and a static-IP
guest. Both guests booted on real Cloud Hypervisor v53.0 and observed MTU 1380
in the guest, matching the daemon-default resolved from `tenant_mtu=0`.

**Scope disclosure (non-claim):** The run used a throwaway network namespace
and real host `ip`/kernel objects (real WireGuard link, real VXLAN VNI 1252,
real fabric veth, tenant bridge, TAPs, and real dnsmasq). The host has the
kernel WireGuard module but no `wg` binary, so the test's command runner passed
all `ip`/`ss`/`iptables` commands through to the real binaries and shimmed only
`wg genkey`/`wg pubkey`/`wg set` with valid synthetic keys/no-op set (no peer
was configured and no encrypted WireGuard dataplane or multi-host traffic was
tested). The test drove `LinuxExecutor` and `ProcessCloudHypervisorAdapter`
directly; a full `chvctl -> BFF -> CP -> agent -> nwd` create path was not run
live, and no cross-host VXLAN/WireGuard forwarding or throughput/performance
is claimed. DHCP option 26 was verified in the generated dnsmasq config and
through the DHCP guest's lease/address; the DHCP guest's interface MTU was
applied by the runtime-rendered cloud-init DHCP config (no packet capture of
option 26 was taken). The temporary test and temporary dev-dependency change
were removed before commit.

## Environment and artifacts

| Item | Value |
|------|-------|
| Host | Ubuntu 24.04.5 LTS, 32 CPUs, `/dev/kvm` present |
| Host kernel | `Linux dev 6.8.0-155-generic #155-Ubuntu SMP PREEMPT_DYNAMIC Wed Dec 2 12:32:28 UTC 2026 x86_64` |
| Hypervisor binary | `/usr/local/bin/cloud-hypervisor`, sha256 `448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc` |
| Hypervisor version | `cloud-hypervisor v53.0` |
| Firmware | `/var/lib/chv/hypervisor-fw`, sha256 `dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624` |
| Guest image (source) | `/tmp/opencode/qual-1251/root.qcow2`, sha256 `916a18848a08c74f355cd191907e8e150a2cc017909306397edaed7845c4191c`; reflink copies per VM |
| Topology plan | `network_id=netqual`, VNI 1252, subnet `10.99.0.0/24`, gateway `10.99.0.1`, fabric plan `tenant_mtu=0`/`fabric_mtu=0`, daemon defaults 1380/1440 |
| Adapter VM configs | 1 vCPU, 1 GiB RAM, pinned firmware, one qcow2 root disk, one NIC; DHCP guest `52:54:00:12:52:01`; static guest `52:54:00:12:52:02` / `10.99.0.50/24` |
| Run log | `/tmp/opencode/qual-1252b/run2.log`, sha256 `26d1604b93ff6ac2f3ca5cb11cd92085016535a6cfe41654e702db1b899237b7` |
| Temporary harness | `crates/chv-nwd-core/tests/qual_live_1252b_tmp.rs`, sha256 `2db519519fdc137ef672d82b3db55cc78773bde95c19fa7d64271a2adc6f5f1c`, removed after run |
| Lab workdir | `/tmp/opencode/qual-1252b` (preserved logs/artifacts; no committed dependency) |

Exact command shape (run inside a throwaway `unshare -n -m` with a private
`/run/netns`; the temporary test file plus one temporary dev-dependency on
`chv-agent-runtime-ch` were used only for the run and reverted):

```bash
cd /tmp/opencode/chv-1252b
unshare -n -m bash -c '
  mount --make-rprivate / 2>/dev/null || true
  mkdir -p /run/netns && mount -t tmpfs tmpfs /run/netns
  cargo test -p chv-nwd-core --test qual_live_1252b_tmp -- --ignored --nocapture
'
# test qual_live_1252b_vxlan_dhcp_static_mtu ... ok
# test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 53.85s
```

### Observed host datapath

- `ensure_topology` returned `tenant_mtu=Some(1380)`
  (`fabric_plan_generation=Some(1)`, `binding_generation=Some(1)`), resolved
  from the plan's `tenant_mtu=0` via the provider defaults.
- Tenant bridge `br-netqual`: `mtu 1380`.
- Fabric namespace `qcb-fabric` contained:
  - kernel WireGuard link `qcb-wg` (`wireguard`, `mtu 1440`);
  - kernel VXLAN `qcb-x-604cee77`: `vxlan id 1252 local 10.251.0.1 dev qcb-wg srcport 0 0 dstport 4789`, `mtu 1380`, enslaved to `qcb-b-604cee77` (also `mtu 1380`);
  - fabric port veth `qcb-p-604cee77` (`mtu 1380`).
- Host consumer veth `qcb-c-604cee77` was enslaved to `br-netqual` with
  `mtu 1380`.
- dnsmasq config generated for `netqual` contained:

```text
interface=br-netqual
bind-interfaces
port=0
dhcp-range=10.99.0.50,10.99.0.205,255.255.255.0,12h
dhcp-option=3,10.99.0.1
dhcp-option=6,1.1.1.1
dhcp-option=26,1380
dhcp-hostsfile=/tmp/opencode/qual-1252b/runtime/nwd-state/dnsmasq-netqual.hosts
except-interface=lo
no-resolv
```

- Both nwd-attached TAPs (`tap-854e0013`, `tap-c328242a`) were enslaved to
  `br-netqual` with `mtu 1380`.

### Observed runtime and guest behavior

- **DHCP guest (`qual-1252b-dhcp`):**
  - Generated cloud-init `network-config` had `dhcp4: true` and `mtu: 1380`.
  - CH persisted `net` entry: `{"id":"nic-dhcp","mac":"52:54:00:12:52:01","mtu":1380,"tap":"tap-854e0013"}`.
  - Guest acquired DHCP address `10.99.0.81/24`, gateway `10.99.0.1`
    (`networkctl`: `DHCP4 via 10.99.0.1`), and observed
    `GUEST_MTU=1380` / `MTU: 1380 (min: 68, max: 1380)`.
  - dnsmasq lease file recorded `52:54:00:12:52:01 10.99.0.81 qual-1252b-dhcp`.
- **Static guest (`qual-1252b-static`):**
  - Generated cloud-init `network-config` had `mtu: 1380`,
    `dhcp4: false`, `addresses: 10.99.0.50/24`, default route via
    `10.99.0.1`.
  - CH persisted `net` entry: `{"id":"nic-static","mac":"52:54:00:12:52:02","mtu":1380,"tap":"tap-c328242a"}`.
  - Guest observed `GUEST_MTU=1380`, `inet 10.99.0.50/24`, default route via
    `10.99.0.1`, and netplan retained the static MTU.
- Run ended with `QUAL1252B_DONE`; the test binary completed with
  `test result: ok`.
