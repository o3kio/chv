#![allow(clippy::expect_used, reason = "integration test code")]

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
//!   ip link add d0 type dummy && ip link add bond0 type bond mode active-backup
//!   ip link set d0 master bond0 && ip link set bond0 up mtu 9000
//!   ip link add d1 type dummy && ip link add bond1 type bond mode active-backup
//!   ip link set d1 master bond1 && ip link set bond1 up mtu 9000
//!   cargo test -p chv-nwd-core --test vlan_datapath_host -- --ignored --test-threads=1'
//! ```
//!
//! A bond with no slave is `NO-CARRIER`/`state DOWN` even when administratively
//! up, and the live uplink gate correctly refuses it; the dummy slave gives
//! the fixture bond a carrier without touching a real NIC.
//!
//! CI does not run this lane; the deterministic unit/handler tests cover the
//! decisions, this fixture covers the `ip` datapath itself.
//!
//! Safety: every test calls [`require_private_netns`] and refuses to run when
//! the process shares PID 1's network namespace, so a forgotten `unshare -n`
//! can never reconfigure the host. Each fixture also removes the links and
//! namespace it created on drop.

use chv_nwd_api::chv_nwd_api::TopologySpec;
use chv_nwd_core::executor::{LinuxExecutor, NetworkExecutor};
use chv_nwd_core::state::TopologyL2;
use std::path::PathBuf;

/// Refuse to run against the host network namespace. The tests create and
/// delete bridges and VLAN devices; that is only safe in a throwaway netns.
fn require_private_netns() {
    use std::os::unix::fs::MetadataExt;
    let current = std::fs::metadata("/proc/self/ns/net")
        .expect("read current netns")
        .ino();
    let init = std::fs::metadata("/proc/1/ns/net")
        .expect("read pid 1 netns")
        .ino();
    assert_ne!(
        current, init,
        "refusing to run the E03 host fixture in the host network namespace; \
         run it inside `sudo unshare -n -m ...` (see module docs)"
    );
}

fn delete_link(name: &str) {
    let _ = std::process::Command::new("ip")
        .args(["link", "del", "dev", name])
        .output();
}

fn delete_netns(name: &str) {
    let _ = std::process::Command::new("ip")
        .args(["netns", "delete", name])
        .output();
}

fn link_exists(name: &str) -> bool {
    std::process::Command::new("ip")
        .args(["link", "show", "dev", name])
        .output()
        .map(|out| out.status.success())
        .unwrap_or(false)
}

/// Best-effort cleanup that runs even when an assertion panics.
struct Fixture {
    namespace: String,
    links: Vec<String>,
}

impl Fixture {
    fn new(namespace: String, links: Vec<String>) -> Self {
        delete_netns(&namespace);
        Self { namespace, links }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for link in &self.links {
            delete_link(link);
        }
        delete_netns(&self.namespace);
    }
}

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
    require_private_netns();
    let network_id = format!("e03tag{}", std::process::id());
    let bridge = chv_common::bridge_name_for_network(&network_id);
    let executor = LinuxExecutor::new(PathBuf::from("/tmp/chv-nwd-host-fixture"));
    let topology = spec(&network_id, Some(100), "bond0", 9000);
    let _fixture = Fixture::new(
        topology.namespace_name.clone(),
        vec![bridge.clone(), "bond0.100".to_string()],
    );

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
    require_private_netns();
    let network_id = format!("e03tap{}", std::process::id());
    let bridge = chv_common::bridge_name_for_network(&network_id);
    let executor = LinuxExecutor::new(PathBuf::from("/tmp/chv-nwd-host-fixture"));
    let topology = spec(&network_id, Some(101), "bond0", 9000);
    let mut fixture = Fixture::new(
        topology.namespace_name.clone(),
        vec![
            bridge.clone(),
            "bond0.101".to_string(),
            "br-e03-other".to_string(),
        ],
    );

    block_on(executor.ensure_topology(&topology)).expect("ensure tagged access topology");
    let tap = block_on(executor.attach_vm_nic(
        &network_id,
        &format!("{network_id}-nic"),
        &network_id,
        &bridge,
        Some(9000),
        "02:00:00:00:00:2a",
        "10.99.0.10",
        "",
        true,
    ))
    .expect("attach nic")
    .tap_handle;
    fixture.links.push(tap.clone());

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
        "",
        true,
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
    require_private_netns();
    let network_id = format!("e03unt{}", std::process::id());
    let bridge = chv_common::bridge_name_for_network(&network_id);
    let executor = LinuxExecutor::new(PathBuf::from("/tmp/chv-nwd-host-fixture"));
    let topology = spec(&network_id, None, "bond1", 9000);
    let _fixture = Fixture::new(topology.namespace_name.clone(), vec![bridge.clone()]);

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

/// E03 review H2: teardown must never delete an operator-created
/// `<uplink>.<vlan>` device that nwd merely validated and reused. Only a
/// device nwd created is CHV's to remove.
#[test]
#[ignore = "requires root + CAP_NET_ADMIN; run inside `unshare -n` with bond uplinks (see module docs)"]
fn operator_owned_vlan_subinterface_survives_teardown() {
    require_private_netns();
    let pid = std::process::id();
    let operator_id = format!("e03op{pid}");
    let owned_id = format!("e03own{pid}");
    let operator_ns = format!("chv-{operator_id}");
    let owned_ns = format!("chv-{owned_id}");
    let operator_bridge = chv_common::bridge_name_for_network(&operator_id);
    let owned_bridge = chv_common::bridge_name_for_network(&owned_id);
    let _fixture = Fixture::new(
        owned_ns.clone(),
        vec![
            operator_bridge.clone(),
            owned_bridge.clone(),
            "bond0.122".to_string(),
            "bond0.123".to_string(),
        ],
    );
    delete_netns(&operator_ns);
    let executor = LinuxExecutor::new(PathBuf::from("/tmp/chv-nwd-host-fixture"));

    // Operator pre-creates the derived device and brings it up.
    ip(&[
        "link",
        "add",
        "link",
        "bond0",
        "name",
        "bond0.122",
        "type",
        "vlan",
        "id",
        "122",
    ]);
    ip(&["link", "set", "dev", "bond0.122", "up"]);

    let operator_topology = spec(&operator_id, Some(122), "bond0", 9000);
    let applied = block_on(executor.ensure_topology(&operator_topology))
        .expect("ensure reuses the operator device");
    assert!(
        !applied.vlan_device_owned,
        "a pre-existing device must never be marked CHV-owned"
    );
    let operator_l2 = TopologyL2 {
        vlan_id: Some(122),
        uplink_iface: Some("bond0".to_string()),
        vlan_device_owned: false,
        ..TopologyL2::default()
    };
    block_on(executor.delete_local_topology_by_derived_names(&operator_id, Some(&operator_l2)));
    assert!(
        link_exists("bond0.122"),
        "teardown deleted an operator-created VLAN device"
    );

    // A device CHV created is owned and is removed on teardown.
    let owned_topology = spec(&owned_id, Some(123), "bond0", 9000);
    let applied = block_on(executor.ensure_topology(&owned_topology))
        .expect("ensure creates the subinterface");
    assert!(
        applied.vlan_device_owned,
        "a device created by nwd must be marked owned"
    );
    let owned_l2 = TopologyL2 {
        vlan_id: Some(123),
        uplink_iface: Some("bond0".to_string()),
        vlan_device_owned: true,
        ..TopologyL2::default()
    };
    block_on(executor.delete_local_topology_by_derived_names(&owned_id, Some(&owned_l2)));
    assert!(
        !link_exists("bond0.123"),
        "an owned VLAN device must be removed on teardown"
    );
    delete_netns(&operator_ns);
}

/// E03 review M5: a journal-loss delete can only delete a bridge that carries
/// this network's CHV ownership alias. A same-named operator bridge survives.
#[test]
#[ignore = "requires root + CAP_NET_ADMIN; run inside `unshare -n` with bond uplinks (see module docs)"]
fn derived_teardown_refuses_a_bridge_without_the_chv_alias() {
    require_private_netns();
    let network_id = format!("e03alias{}", std::process::id());
    let bridge = chv_common::bridge_name_for_network(&network_id);
    let _fixture = Fixture::new(format!("ns-{network_id}"), vec![bridge.clone()]);
    let executor = LinuxExecutor::new(PathBuf::from("/tmp/chv-nwd-host-fixture"));

    // An operator bridge happens to use the derived name but has no alias.
    ip(&["link", "add", &bridge, "type", "bridge"]);
    block_on(executor.delete_local_topology_by_derived_names(&network_id, None));
    assert!(
        link_exists(&bridge),
        "teardown deleted a bridge without the CHV ownership alias"
    );

    // Stamp the alias nwd writes on its own bridges; teardown may now remove it.
    ip(&[
        "link",
        "set",
        "dev",
        &bridge,
        "alias",
        &format!("chv:network:{network_id}"),
    ]);
    block_on(executor.delete_local_topology_by_derived_names(&network_id, None));
    assert!(
        !link_exists(&bridge),
        "an alias-verified CHV bridge must be removed"
    );
}
