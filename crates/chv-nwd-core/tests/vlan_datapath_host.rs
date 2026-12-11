//! Host-level datapath verification for E03 access-mode VLAN networks
//! (ADR-032). These tests drive the real [`LinuxExecutor`] against a real
//! kernel, so they are `#[ignore]`d like the other root-only host fixtures.
//!
//! They never touch the host's network configuration: run them inside a
//! throwaway network namespace with a private `/run/netns`, and create two
//! bond uplinks (a bond is the one non-physical uplink the policy allows):
//!
//! ```text
//! sudo unshare -n -m bash -c '
//!   mkdir -p /run/netns && mount -t tmpfs tmpfs /run/netns
//!   ip link add bond0 type bond mode active-backup
//!   ip link set bond0 up mtu 9000
//!   ip link add bond1 type bond mode active-backup
//!   ip link set bond1 up mtu 9000
//!   cargo test -p chv-nwd-core --test vlan_datapath_host -- --ignored --test-threads=1'
//! ```
//!
//! CI does not run this lane; the deterministic unit/handler tests cover the
//! decisions, this fixture covers the `ip` datapath itself.

use chv_nwd_api::chv_nwd_api::TopologySpec;
use chv_nwd_core::executor::{LinuxExecutor, NetworkExecutor};
use std::path::PathBuf;

fn spec(network_id: &str, vlan: Option<u32>, uplink: &str, mtu: u32) -> TopologySpec {
    TopologySpec {
        network_id: network_id.to_string(),
        namespace_name: format!("chv-{network_id}"),
        bridge_name: chv_common::bridge_name_for_network(network_id),
        subnet_cidr: "10.99.0.0/24".to_string(),
        gateway_ip: "10.99.0.1".to_string(),
        vlan_id: vlan,
        uplink_iface: uplink.to_string(),
        mtu,
        dhcp_mode: "external".to_string(),
        ..Default::default()
    }
}

fn ip(args: &[&str]) -> String {
    let out = std::process::Command::new("ip")
        .args(args)
        .output()
        .expect("run ip");
    assert!(
        out.status.success(),
        "ip {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn block_on<F: std::future::Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio runtime")
        .block_on(future)
}

#[test]
#[ignore = "requires root + CAP_NET_ADMIN; run inside `unshare -n` with bond uplinks (see module docs)"]
fn tagged_access_mode_is_realized_on_a_bond_uplink() {
    let network_id = format!("e03tag{}", std::process::id());
    let bridge = chv_common::bridge_name_for_network(&network_id);
    let executor = LinuxExecutor::new(PathBuf::from("/tmp/chv-nwd-host-fixture"));
    let topology = spec(&network_id, Some(100), "bond0", 9000);

    block_on(executor.ensure_topology(&topology)).expect("ensure tagged access topology");

    let subinterface = ip(&["-d", "link", "show", "bond0.100"]);
    assert!(
        subinterface.contains("vlan protocol 802.1Q id 100"),
        "expected 802.1Q tag 100 on bond0.100: {subinterface}"
    );
    assert!(
        subinterface.contains(&format!("master {bridge}")),
        "subinterface must be enslaved to {bridge}: {subinterface}"
    );
    assert!(
        subinterface.contains("mtu 9000"),
        "subinterface must inherit the network MTU: {subinterface}"
    );

    let bridge_detail = ip(&["-d", "link", "show", &bridge]);
    assert!(
        bridge_detail.contains("mtu 9000"),
        "bridge must carry the network MTU: {bridge_detail}"
    );

    // External DHCP means CHV must not take the gateway address: a second
    // host on the same L2 would otherwise duplicate the router's address.
    let addresses = ip(&["-4", "addr", "show", "dev", &bridge]);
    assert!(
        !addresses.contains("10.99.0.1"),
        "external-DHCP network must not get a CHV gateway: {addresses}"
    );

    // A re-ensure is idempotent: the existing subinterface is reused, never
    // duplicated or re-created under a second name.
    block_on(executor.ensure_topology(&topology)).expect("re-ensure tagged access topology");
    let links = ip(&["-o", "link", "show"]);
    assert_eq!(
        links.matches("bond0.100@bond0").count(),
        1,
        "re-ensure must reuse the one subinterface: {links}"
    );

    let _ = std::process::Command::new("ip")
        .args(["netns", "delete", &topology.namespace_name])
        .output();
}

#[test]
#[ignore = "requires root + CAP_NET_ADMIN; run inside `unshare -n` with bond uplinks (see module docs)"]
fn vm_tap_lands_untagged_on_the_deterministic_bridge_and_never_moves() {
    let network_id = format!("e03tap{}", std::process::id());
    let bridge = chv_common::bridge_name_for_network(&network_id);
    let executor = LinuxExecutor::new(PathBuf::from("/tmp/chv-nwd-host-fixture"));
    let topology = spec(&network_id, Some(101), "bond0", 9000);

    block_on(executor.ensure_topology(&topology)).expect("ensure tagged access topology");
    let (_, tap) = block_on(executor.attach_vm_nic(
        &network_id,
        &format!("{network_id}-nic"),
        &network_id,
        &bridge,
        Some(9000),
        "02:00:00:00:00:2a",
        "10.99.0.10",
    ))
    .expect("attach nic");

    let tap_detail = ip(&["-d", "link", "show", &tap]);
    assert!(
        tap_detail.contains(&format!("master {bridge}")),
        "tap must be enslaved to {bridge}: {tap_detail}"
    );
    assert!(
        !tap_detail.contains("vlan protocol"),
        "the VM tap must stay untagged (no trunking): {tap_detail}"
    );
    assert!(
        tap_detail.contains("mtu 9000"),
        "tap must carry the network MTU: {tap_detail}"
    );

    // The tap is owned by this bridge; attaching the same NIC to another
    // network must fail closed instead of silently reparenting the guest.
    ip(&["link", "add", "br-e03-other", "type", "bridge"]);
    let err = block_on(executor.attach_vm_nic(
        &network_id,
        &format!("{network_id}-nic"),
        &network_id,
        "br-e03-other",
        Some(9000),
        "02:00:00:00:00:2a",
        "10.99.0.10",
    ))
    .expect_err("a tap must never move to a second bridge");
    assert!(
        err.to_string().contains("already enslaved") || err.to_string().contains("belongs to"),
        "expected an ownership refusal, got: {err}"
    );

    let _ = std::fs::remove_file(format!("/run/chv/nwd/dnsmasq-{network_id}.hosts"));
    let _ = std::process::Command::new("ip")
        .args(["netns", "delete", &topology.namespace_name])
        .output();
}

#[test]
#[ignore = "requires root + CAP_NET_ADMIN; run inside `unshare -n` with bond uplinks (see module docs)"]
fn untagged_access_mode_enslaves_the_uplink_directly() {
    let network_id = format!("e03unt{}", std::process::id());
    let bridge = chv_common::bridge_name_for_network(&network_id);
    let executor = LinuxExecutor::new(PathBuf::from("/tmp/chv-nwd-host-fixture"));
    let topology = spec(&network_id, None, "bond1", 9000);

    block_on(executor.ensure_topology(&topology)).expect("ensure untagged access topology");

    let uplink = ip(&["-d", "link", "show", "bond1"]);
    assert!(
        uplink.contains(&format!("master {bridge}")),
        "native-VLAN uplink must be enslaved to {bridge}: {uplink}"
    );
    assert!(
        uplink.contains("mtu 9000"),
        "uplink must carry the network MTU: {uplink}"
    );

    let links = ip(&["-o", "link", "show"]);
    assert!(
        !links.contains("bond1."),
        "untagged access mode must not create a subinterface: {links}"
    );

    let _ = std::process::Command::new("ip")
        .args(["netns", "delete", &topology.namespace_name])
        .output();
}
