#!/usr/bin/env python3
"""Repeatable nested-virtualization multi-node lab harness (#480).

This is enabling lab infrastructure only. It is not a qualification lane and
makes no production, HA, live-migration, storage, networking, or cluster claim.

The harness defines the 3-node and parameterized 5-node topologies, renders
cloud-init and Cloud Hypervisor launch assets, performs read-only host-safety
preflight checks, and provides strictly scoped deprovision/cleanup paths that
only touch resources recorded in a harness-owned state file.
"""

from __future__ import annotations

import argparse
import ipaddress
import json
import os
import platform
import re
import shlex
import shutil
import signal
import stat
import subprocess
import sys
import time
from pathlib import Path

sys.dont_write_bytecode = True

SCRIPT_DIR = Path(__file__).resolve().parent
TOPOLOGY_PATH = SCRIPT_DIR / "topology.json"
CREATED_BY = "scripts/labs/nested-lab/nested_lab.py"
SAFE_BASENAME = re.compile(r"^[a-z0-9][a-z0-9._-]{2,63}$")
DENIED_ROOTS = {
    Path("/"),
    Path("/tmp"),
    Path("/var"),
    Path("/var/tmp"),
    Path("/etc"),
    Path("/home"),
    Path("/root"),
    Path("/usr"),
    Path("/opt"),
    Path("/dev"),
    Path("/proc"),
    Path("/sys"),
}
REQUIRED_TOOLS = ("ip", "iptables", "qemu-img", "cloud-localds", "ssh", "ssh-keygen")
SSH_PUBKEY_PREFIXES = ("ssh-", "ecdsa-", "sk-ssh-", "sk-ecdsa-")


class LabError(RuntimeError):
    """Fail-closed harness error."""


def _q(value: object) -> str:
    return shlex.quote(str(value))


def load_topology_definition(path: Path = TOPOLOGY_PATH) -> dict:
    try:
        return json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError) as error:
        raise LabError(f"cannot read topology definition {path}: {error}") from error


def build_topology(
    profile: str,
    definition: dict | None = None,
    control_plane_node: str | None = None,
) -> dict:
    """Build a deterministic topology snapshot for the named profile."""
    definition = definition or load_topology_definition()
    profiles = definition.get("profiles", {})
    if profile not in profiles:
        raise LabError(
            f"unknown topology profile '{profile}' (expected one of: {', '.join(sorted(profiles))})"
        )
    profile_def = profiles[profile]
    node_count = int(profile_def["node_count"])
    if node_count < 2 or node_count > 9:
        raise LabError(f"profile {profile} node_count {node_count} must be between 2 and 9")
    control_plane = control_plane_node or profile_def["control_plane_node"]
    node_names = [f"node{index}" for index in range(1, node_count + 1)]
    if control_plane not in node_names:
        raise LabError(
            f"control-plane node '{control_plane}' is not in profile {profile} "
            f"({', '.join(node_names)})"
        )

    defaults = definition["node_defaults"]
    networks = []
    for network_name in definition["network_order"]:
        raw = definition["networks"][network_name]
        host_net = ipaddress.ip_network(raw["host_cidr"])
        host_address = ipaddress.ip_interface(raw["host_address"])
        if host_address.ip not in host_net:
            raise LabError(
                f"network {network_name} host address {host_address} is outside {host_net}"
            )
        network = dict(raw)
        network["name"] = network_name
        network["host_cidr"] = str(host_net)
        network["host_address"] = str(host_address)
        network["host_ip"] = str(host_address.ip)
        network["prefixlen"] = host_net.prefixlen
        networks.append(network)

    nodes = []
    for index, name in enumerate(node_names, start=1):
        addresses: dict[str, str] = {}
        macs: dict[str, str] = {}
        taps: dict[str, str] = {}
        for network in networks:
            last_octet = int(network["octet_base"]) + index
            if last_octet > 254:
                raise LabError(f"node {name} overflows network {network['name']}")
            address = str(ipaddress.ip_address(f"{network['node_prefix']}.{last_octet}"))
            if ipaddress.ip_address(address) not in ipaddress.ip_network(network["host_cidr"]):
                raise LabError(
                    f"node {name} address {address} is outside {network['name']} {network['host_cidr']}"
                )
            addresses[network["name"]] = f"{address}/{network['prefixlen']}"
            macs[network["name"]] = (
                f"52:54:00:{index:02x}:00:{int(network['mac_suffix']):02x}"
            )
            taps[network["name"]] = (
                f"{definition['prefixes']['tap']}{index}-{network['tap_suffix']}"
            )
        nodes.append(
            {
                "name": name,
                "index": index,
                "instance_id": f"chv-lab-{name}-1",
                "role": "control-plane" if name == control_plane else "agent",
                "addresses": addresses,
                "macs": macs,
                "taps": taps,
                "disk_file": f"{name}.qcow2",
                "seed_file": f"{name}/seed-{name}.img",
                "serial_file": f"serial-{name}.log",
                "pid_file": f"{name}.pid",
                "vcpus": int(defaults["vcpus"]),
                "memory_gb": int(defaults["memory_gb"]),
                "disk_gb": int(defaults["disk_gb"]),
            }
        )

    topology = {
        "schema": definition["schema"],
        "lab_state_schema": definition["lab_state_schema"],
        "lab_marker": definition["lab_marker"],
        "profile": profile,
        "control_plane_node": control_plane,
        "agent_nodes": [node["name"] for node in nodes if node["role"] == "agent"],
        "enrolled_agent_count": sum(1 for node in nodes if node["role"] == "agent"),
        "prefixes": dict(definition["prefixes"]),
        "protected": {
            "interfaces": list(definition["protected"]["interfaces"]),
            "cidrs": list(definition["protected"]["cidrs"]),
        },
        "node_defaults": dict(defaults),
        "host_reserve": dict(definition["host_reserve"]),
        "networks": networks,
        "nodes": nodes,
        "totals": {
            "nodes": node_count,
            "vcpus": sum(node["vcpus"] for node in nodes),
            "memory_gb": sum(node["memory_gb"] for node in nodes),
            "disk_gb": sum(node["disk_gb"] for node in nodes),
        },
    }
    validate_topology(topology)
    return topology


def validate_topology(topology: dict) -> None:
    """Reject duplicate names/addresses/MACs or cross-network collisions."""
    networks = topology["networks"]
    if len({network["name"] for network in networks}) != len(networks):
        raise LabError("topology has duplicate network names")
    if len({network["bridge"] for network in networks}) != len(networks):
        raise LabError("topology has duplicate bridge names")
    planned_cidrs = []
    protected_cidrs = [
        ipaddress.ip_network(cidr) for cidr in topology["protected"]["cidrs"]
    ]
    for network in networks:
        net = ipaddress.ip_network(network["host_cidr"])
        if not network["bridge"].startswith(topology["prefixes"]["bridge"]):
            raise LabError(
                f"bridge {network['bridge']} must start with {topology['prefixes']['bridge']}"
            )
        for existing_name, existing_cidr in planned_cidrs:
            if net.overlaps(existing_cidr):
                raise LabError(
                    f"network {network['name']} {net} overlaps {existing_name} {existing_cidr}"
                )
        for protected in protected_cidrs:
            if net.overlaps(protected):
                raise LabError(
                    f"network {network['name']} {net} overlaps protected CIDR {protected}"
                )
        planned_cidrs.append((network["name"], net))

    seen_addresses: set[str] = set()
    seen_macs: set[str] = set()
    seen_taps: set[str] = set()
    for node in topology["nodes"]:
        for network in networks:
            name = network["name"]
            address = node["addresses"][name].split("/", 1)[0]
            mac = node["macs"][name].lower()
            tap = node["taps"][name]
            if address in seen_addresses:
                raise LabError(f"duplicate node address {address}")
            if mac in seen_macs:
                raise LabError(f"duplicate node MAC {mac}")
            if tap in seen_taps:
                raise LabError(f"duplicate node tap {tap}")
            if not tap.startswith(topology["prefixes"]["tap"]):
                raise LabError(f"tap {tap} must start with {topology['prefixes']['tap']}")
            if ipaddress.ip_address(address) not in ipaddress.ip_network(network["host_cidr"]):
                raise LabError(f"address {address} is outside {network['host_cidr']}")
            seen_addresses.add(address)
            seen_macs.add(mac)
            seen_taps.add(tap)


# ---------------------------------------------------------------------------
# Host safety (pure evaluation over a read-only host observation)
# ---------------------------------------------------------------------------
def evaluate_network_safety(
    topology: dict,
    observation: dict,
    owned_links: set[str] | None = None,
) -> list[str]:
    """Return fail-closed network collision/ownership problems."""
    owned = set(owned_links or ())
    problems: list[str] = []
    planned_bridges = {network["bridge"] for network in topology["networks"]}
    planned_taps = {
        tap for node in topology["nodes"] for tap in node["taps"].values()
    }
    planned_names = planned_bridges | planned_taps
    links = {link.get("name"): link for link in observation.get("links", [])}
    protected_interfaces = set(topology["protected"].get("interfaces", []))
    default_interface = observation.get("default_interface")
    if default_interface and default_interface in planned_names:
        problems.append(
            f"planned lab link {default_interface} is the host default-route interface"
        )
    for name in sorted(planned_names):
        if name in protected_interfaces:
            problems.append(f"planned lab link {name} is a protected host interface")
        if name in links and name not in owned:
            problems.append(
                f"planned lab link {name} already exists and is not owned by {topology['lab_marker']}"
            )

    planned_cidrs = [
        (network["name"], ipaddress.ip_network(network["host_cidr"]))
        for network in topology["networks"]
    ]
    for protected_cidr in topology["protected"].get("cidrs", []):
        protected = ipaddress.ip_network(protected_cidr)
        for name, planned in planned_cidrs:
            if planned.overlaps(protected):
                problems.append(
                    f"planned {name} network {planned} overlaps protected CIDR {protected}"
                )

    for link in observation.get("links", []):
        link_name = link.get("name")
        if not link_name or link_name == "lo" or link_name in planned_names:
            continue
        for address in link.get("addresses", []):
            try:
                host_address = ipaddress.ip_interface(address)
            except ValueError:
                continue
            for name, planned in planned_cidrs:
                if host_address.ip in planned:
                    problems.append(
                        f"planned {name} network {planned} overlaps host address "
                        f"{address} on {link_name}"
                    )

    for route in observation.get("routes", []):
        destination = route.get("dst")
        device = route.get("dev")
        if not destination or destination in ("default", "0.0.0.0/0"):
            continue
        try:
            route_net = ipaddress.ip_network(destination, strict=False)
        except ValueError:
            continue
        for name, planned in planned_cidrs:
            if not route_net.overlaps(planned):
                continue
            if device in planned_names and device in owned:
                continue
            problems.append(
                f"planned {name} network {planned} overlaps host route "
                f"{route_net} via {device or 'unknown'}"
            )
    return problems


def evaluate_preflight(
    topology: dict,
    observation: dict,
    owned_links: set[str] | None = None,
) -> list[dict]:
    """Evaluate read-only host observations; one dict per named check."""
    validate_topology(topology)
    checks: list[dict] = []

    def check(name: str, ok: bool, detail: str) -> None:
        checks.append({"name": name, "ok": bool(ok), "detail": detail})

    check(
        "root",
        observation.get("uid") == 0,
        f"euid={observation.get('uid')} (live lab operations require root)",
    )
    check(
        "architecture",
        observation.get("arch") in ("x86_64", "amd64"),
        f"arch={observation.get('arch')} kernel={observation.get('kernel')}",
    )

    kvm = observation.get("kvm_device") or {}
    check(
        "kvm_device",
        bool(kvm.get("exists")) and bool(kvm.get("is_char")),
        f"/dev/kvm exists={kvm.get('exists')} char_device={kvm.get('is_char')}",
    )
    flags = set(observation.get("cpu_flags", []))
    nested_flags = ({"svm", "npt"} <= flags) or ({"vmx"} <= flags)
    check(
        "nested_kvm",
        bool(observation.get("nested_enabled")) and nested_flags,
        f"module={observation.get('nested_module')} enabled="
        f"{observation.get('nested_enabled')} flags={'svm+ npt' if {'svm', 'npt'} <= flags else 'vmx' if 'vmx' in flags else 'missing'}",
    )
    check(
        "ip_forward",
        bool(observation.get("ip_forward")),
        f"net.ipv4.ip_forward={'1' if observation.get('ip_forward') else '0'} "
        "(the harness refuses to change host forwarding itself)",
    )

    totals = topology["totals"]
    reserve = topology["host_reserve"]
    required_vcpus = totals["vcpus"] + int(reserve["vcpus"])
    required_memory_mib = totals["memory_gb"] * 1024 + int(reserve["memory_mib"])
    required_disk_gib = totals["disk_gb"] + int(reserve["disk_gib"])
    nproc = int(observation.get("nproc", 0))
    mem_available = int(observation.get("mem_available_mib", 0))
    free_disk = float(observation.get("free_disk_gib", 0))
    check(
        "cpu_capacity",
        nproc >= required_vcpus,
        f"host vcpus={nproc} required={required_vcpus} "
        f"({totals['nodes']} nodes x {topology['node_defaults']['vcpus']} + {reserve['vcpus']} reserve)",
    )
    check(
        "memory_capacity",
        mem_available >= required_memory_mib,
        f"available_mib={mem_available} required_mib={required_memory_mib}",
    )
    check(
        "disk_capacity",
        free_disk >= required_disk_gib,
        f"free_gib={free_disk:.1f} required_gib={required_disk_gib}",
    )

    tools = observation.get("tools", {})
    missing_tools = [tool for tool in REQUIRED_TOOLS if not tools.get(tool)]
    check(
        "required_tools",
        not missing_tools,
        "present=" + ",".join(tool for tool in REQUIRED_TOOLS if tools.get(tool))
        + (f" missing={','.join(missing_tools)}" if missing_tools else ""),
    )

    ch = observation.get("cloud_hypervisor") or {}
    ch_version = str(ch.get("version", ""))
    check(
        "cloud_hypervisor",
        bool(ch.get("executable")) and ch_version.startswith("cloud-hypervisor"),
        f"path={ch.get('path')} executable={ch.get('executable')} version={ch_version or 'unavailable'}",
    )

    network_problems = evaluate_network_safety(topology, observation, owned_links)
    check(
        "network_safety",
        not network_problems,
        "; ".join(network_problems)
        if network_problems
        else "no collisions with protected interfaces, host addresses, or foreign routes",
    )
    return checks


def report_ok(checks: list[dict]) -> bool:
    return all(check.get("ok") for check in checks)


# ---------------------------------------------------------------------------
# Lab-root ownership and filesystem safety
# ---------------------------------------------------------------------------
def _ensure_no_symlink_components(path: Path) -> None:
    if not path.is_absolute():
        raise LabError(f"path must be absolute: {path}")
    if any(part in (".", "..") for part in path.parts):
        raise LabError(f"path must be normalised without '.' or '..': {path}")
    current = Path(path.anchor)
    for part in path.parts[1:]:
        current = current / part
        if current.is_symlink():
            raise LabError(f"refusing path with symlink component: {current}")


def validate_new_lab_root_path(lab_root: Path) -> None:
    _ensure_no_symlink_components(lab_root)
    if lab_root in DENIED_ROOTS:
        raise LabError(f"refusing insecure lab root: {lab_root}")
    if not SAFE_BASENAME.fullmatch(lab_root.name):
        raise LabError(
            f"lab root basename '{lab_root.name}' must match {SAFE_BASENAME.pattern}"
        )
    if lab_root.exists() or lab_root.is_symlink():
        raise LabError(f"refusing to reuse existing lab root: {lab_root}")
    if not lab_root.parent.is_dir():
        raise LabError(f"lab root parent directory does not exist: {lab_root.parent}")


def _state_path(lab_root: Path) -> Path:
    return lab_root / "lab-state.json"


def load_lab_state(lab_root: Path) -> dict:
    """Load and validate a harness ownership marker before any mutation."""
    _ensure_no_symlink_components(lab_root)
    if not lab_root.is_dir():
        raise LabError(f"lab root is not an existing directory: {lab_root}")
    state_file = _state_path(lab_root)
    if state_file.is_symlink() or not state_file.is_file():
        raise LabError(f"missing harness ownership marker: {state_file}")
    try:
        state = json.loads(state_file.read_text(encoding="utf-8"))
    except (OSError, ValueError) as error:
        raise LabError(f"cannot parse ownership marker {state_file}: {error}") from error
    if state.get("schema") != "chv-nested-lab-state-v1":
        raise LabError(f"unsupported lab state schema: {state.get('schema')}")
    if state.get("marker") != "chv-nested-lab-disposable-v1":
        raise LabError(f"lab state marker is not a harness ownership marker: {state.get('marker')}")
    if state.get("created_by") != CREATED_BY:
        raise LabError(f"lab state created_by mismatch: {state.get('created_by')}")
    if state.get("lab_root") != str(lab_root):
        raise LabError(
            f"lab state belongs to {state.get('lab_root')}, not {lab_root}; refusing to touch it"
        )
    topology = state.get("topology")
    if not isinstance(topology, dict) or topology.get("profile") not in ("3-node", "5-node"):
        raise LabError("lab state lacks a supported topology snapshot")
    expected = build_topology(
        topology["profile"],
        control_plane_node=topology.get("control_plane_node"),
    )
    if topology != expected:
        raise LabError("lab state topology does not match the shipped topology definition")
    owned = state.get("owned_resources") or {}
    expected_bridges = {network["bridge"] for network in expected["networks"]}
    expected_taps = {tap for node in expected["nodes"] for tap in node["taps"].values()}
    if set(owned.get("bridges", [])) != expected_bridges:
        raise LabError("lab state bridge ownership does not match the topology")
    if set(owned.get("taps", [])) != expected_taps:
        raise LabError("lab state tap ownership does not match the topology")
    management = next(net for net in expected["networks"] if net["name"] == "management")
    expected_rule = {
        "table": "nat",
        "chain": "POSTROUTING",
        "source": management["host_cidr"],
        "destination": management["host_cidr"],
    }
    if owned.get("nat_rules") != [expected_rule]:
        raise LabError("lab state NAT ownership does not match the topology")
    expected_pids = [node["pid_file"] for node in expected["nodes"]]
    if owned.get("node_pids") != expected_pids:
        raise LabError("lab state node PID ownership does not match the topology")
    return state


def _write_new_file(path: Path, content: str, mode: int) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_NOFOLLOW", 0)
    try:
        fd = os.open(path, flags, mode)
    except OSError as error:
        raise LabError(f"cannot create {path} exclusively: {error}") from error
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as handle:
            handle.write(content)
    except OSError as error:
        raise LabError(f"cannot write {path}: {error}") from error
    os.chmod(path, mode)


# ---------------------------------------------------------------------------
# Render path
# ---------------------------------------------------------------------------
def _validate_regular_file(path: Path, label: str, executable: bool = False) -> Path:
    resolved = path.expanduser().resolve()
    if not resolved.is_file():
        raise LabError(f"{label} is not a regular file: {resolved}")
    if executable and not os.access(resolved, os.X_OK):
        raise LabError(f"{label} is not executable: {resolved}")
    return resolved


def _read_pubkeys(lab_key: Path) -> tuple[Path, list[str]]:
    key = _validate_regular_file(lab_key, "lab SSH private key")
    pub_file = Path(str(key) + ".pub")
    if not pub_file.is_file():
        raise LabError(f"lab SSH public key is missing: {pub_file}")
    lines = [line.strip() for line in pub_file.read_text(encoding="utf-8").splitlines() if line.strip()]
    if not lines:
        raise LabError(f"lab SSH public key file is empty: {pub_file}")
    for line in lines:
        if not line.startswith(SSH_PUBKEY_PREFIXES):
            raise LabError(f"lab SSH public key has an unsupported format: {pub_file}")
    return key, lines


def _render_network_config(topology: dict, node: dict) -> str:
    lines = ["version: 2", "ethernets:"]
    for network in topology["networks"]:
        name = network["name"]
        lines.extend(
            [
                f"  {name}:",
                f'    match: {{ macaddress: "{node["macs"][name]}" }}',
                f"    set-name: {network['iface_name']}",
                f"    addresses: [{node['addresses'][name]}]",
            ]
        )
        if network.get("default_route"):
            lines.extend(
                [
                    "    routes:",
                    "      - to: default",
                    f"        via: {network['host_ip']}",
                    "    nameservers:",
                    "      addresses: [1.1.1.1, 8.8.8.8]",
                ]
            )
    return "\n".join(lines) + "\n"


def _render_user_data(pubkeys: list[str]) -> str:
    key_lines = "\n".join(f"      - {key}" for key in pubkeys)
    return (
        "#cloud-config\n"
        "manage_etc_hosts: true\n"
        "users:\n"
        "  - name: ubuntu\n"
        "    groups: [adm, sudo]\n"
        "    sudo: ALL=(ALL) NOPASSWD:ALL\n"
        "    shell: /bin/bash\n"
        "    lock_passwd: true\n"
        "    ssh_authorized_keys:\n"
        f"{key_lines}\n"
        "ssh_pwauth: false\n"
        "disable_root: true\n"
        "package_update: false\n"
        "package_upgrade: false\n"
        "runcmd:\n"
        '  - [ sh, -c, "modprobe kvm_amd || modprobe kvm_intel || true; ls -l /dev/kvm || true" ]\n'
    )


def _render_meta_data(node: dict) -> str:
    return f"instance-id: {node['instance_id']}\nlocal-hostname: {node['name']}\n"


def render_net_setup(topology: dict, lab_root: Path) -> str:
    management = next(net for net in topology["networks"] if net["name"] == "management")
    cidr = management["host_cidr"]
    lines = [
        "#!/bin/bash",
        "set -euo pipefail",
        f"# Generated by {CREATED_BY} for {topology['profile']} (lab-only).",
        f"# Owned lab root: {lab_root}",
        "# Creates only lab-prefixed bridges/taps and one scoped management NAT rule.",
        "# It never changes the host primary NIC, default route, DNS, or /dev/kvm.",
        "",
        'if [ "$(cat /proc/sys/net/ipv4/ip_forward)" != "1" ]; then',
        '  echo "refusing: net.ipv4.ip_forward is not enabled; enable it explicitly per docs/labs/nested-lab.md" >&2',
        "  exit 1",
        "fi",
        "",
        "ensure_bridge() {",
        '  local name="$1" address="$2"',
        '  if ip link show "$name" >/dev/null 2>&1; then',
        '    ip addr replace "$address" dev "$name"',
        "  else",
        '    ip link add name "$name" type bridge',
        '    ip addr replace "$address" dev "$name"',
        "  fi",
        '  ip link set "$name" up',
        "}",
        "ensure_tap() {",
        '  local name="$1" bridge="$2"',
        '  ip link show "$name" >/dev/null 2>&1 || ip tuntap add dev "$name" mode tap user root',
        '  ip link set "$name" master "$bridge"',
        '  ip link set "$name" up',
        "}",
        "",
    ]
    for network in topology["networks"]:
        lines.append(
            f"ensure_bridge {_q(network['bridge'])} {_q(network['host_address'])}"
        )
    for node in topology["nodes"]:
        for network in topology["networks"]:
            lines.append(
                f"ensure_tap {_q(node['taps'][network['name']])} {_q(network['bridge'])}"
            )
    lines.extend(
        [
            "",
            f"iptables -t nat -C POSTROUTING -s {cidr} ! -d {cidr} -j MASQUERADE 2>/dev/null \\",
            f"  || iptables -t nat -A POSTROUTING -s {cidr} ! -d {cidr} -j MASQUERADE",
            "",
        ]
    )
    return "\n".join(lines)


def render_prepare_disks(topology: dict, lab_root: Path, base_image: Path) -> str:
    lines = [
        "#!/bin/bash",
        "set -euo pipefail",
        f"# Generated by {CREATED_BY} for {topology['profile']} (lab-only).",
        "# Cloud Hypervisor v55 rejects qcow2 backing chains; always copy standalone.",
        f"LAB_ROOT={_q(lab_root)}",
        f"BASE_IMAGE={_q(base_image)}",
        "",
        "prepare_node() {",
        '  local name="$1" disk_gb="$2"',
        '  local disk="$LAB_ROOT/${name}.qcow2"',
        '  local seed="$LAB_ROOT/${name}/seed-${name}.img"',
        '  if [ ! -e "$disk" ]; then',
        '    qemu-img convert -f raw -O qcow2 -c "$BASE_IMAGE" "$disk"',
        '    qemu-img resize "$disk" "${disk_gb}G"',
        "  fi",
        '  cloud-localds --network-config="$LAB_ROOT/${name}/network-config" \\',
        '    "$seed" "$LAB_ROOT/${name}/user-data" "$LAB_ROOT/${name}/meta-data"',
        "}",
        "",
    ]
    for node in topology["nodes"]:
        lines.append(
            f"prepare_node {_q(node['name'])} {int(node['disk_gb'])}"
        )
    lines.append("")
    return "\n".join(lines)


def render_launch_nodes(
    topology: dict,
    lab_root: Path,
    ch_binary: Path,
    kernel: Path,
    initramfs: Path,
) -> str:
    defaults = topology["node_defaults"]
    lines = [
        "#!/bin/bash",
        "set -euo pipefail",
        f"# Generated by {CREATED_BY} for {topology['profile']} (lab-only).",
        f"LAB_ROOT={_q(lab_root)}",
        f"CH_BINARY={_q(ch_binary)}",
        f"KERNEL={_q(kernel)}",
        f"INITRAMFS={_q(initramfs)}",
        f"CMDLINE={_q(defaults['kernel_cmdline'])}",
        "",
    ]
    for node in topology["nodes"]:
        index = node["index"]
        function = f"launch_node_{index}"
        lines.extend(
            [
                f"{function}() {{",
                f'  local pid_file="$LAB_ROOT/{node["pid_file"]}"',
                '  if [ -f "$pid_file" ] && kill -0 "$(cat "$pid_file")" 2>/dev/null; then',
                f'    echo "{node["name"]} already running (pid $(cat "$pid_file"))" >&2',
                "    return 0",
                "  fi",
                '  "$CH_BINARY" \\',
                f'    --cpus "boot={int(node["vcpus"])},nested=on,profile=host" \\',
                f'    --memory "size={int(node["memory_gb"])}G" \\',
                '    --kernel "$KERNEL" \\',
                '    --initramfs "$INITRAMFS" \\',
                '    --cmdline "$CMDLINE" \\',
                f'    --disk "path=$LAB_ROOT/{node["disk_file"]},image_type=qcow2" \\',
                f'    --disk "path=$LAB_ROOT/{node["seed_file"]},image_type=raw,readonly=on" \\',
            ]
        )
        for network in topology["networks"]:
            network_name = network["name"]
            lines.append(
                f'    --net "tap={node["taps"][network_name]},mac={node["macs"][network_name]}" \\'
            )
        lines.extend(
            [
                f'    --serial "file=$LAB_ROOT/{node["serial_file"]}" \\',
                "    --console off \\",
                f'    >"$LAB_ROOT/{node["name"]}-chv.log" 2>&1 &',
                '  echo $! > "$pid_file"',
                "}",
                "",
            ]
        )
    for node in topology["nodes"]:
        lines.append(f"launch_node_{node['index']}")
    lines.append("")
    return "\n".join(lines)


def render_verify_nodes(topology: dict, lab_root: Path, lab_key: Path) -> str:
    addresses = [
        node["addresses"]["management"].split("/", 1)[0] for node in topology["nodes"]
    ]
    lines = [
        "#!/bin/bash",
        "set -euo pipefail",
        f"# Generated by {CREATED_BY} for {topology['profile']} (lab-only).",
        f"LAB_ROOT={_q(lab_root)}",
        f"LAB_KEY={_q(lab_key)}",
        'SSH_TIMEOUT="${SSH_TIMEOUT:-240}"',
        'SSHOPTS=(-i "$LAB_KEY" -o BatchMode=yes -o StrictHostKeyChecking=no '
        '-o UserKnownHostsFile="$LAB_ROOT/known_hosts" -o ConnectTimeout=5)',
        "",
        "for ip in " + " ".join(_q(address) for address in addresses) + "; do",
        "  ok=0",
        '  deadline=$((SECONDS + SSH_TIMEOUT))',
        '  while [ "$SECONDS" -lt "$deadline" ]; do',
        '    if ssh "${SSHOPTS[@]}" "ubuntu@${ip}" true >/dev/null 2>&1; then',
        "      ok=1",
        "      break",
        "    fi",
        "    sleep 2",
        "  done",
        '  if [ "$ok" != 1 ]; then',
        '    echo "node at ${ip} did not become SSH-ready within ${SSH_TIMEOUT}s" >&2',
        "    exit 1",
        "  fi",
        '  ssh "${SSHOPTS[@]}" "ubuntu@${ip}" \'',
        '    set -eu',
        '    hostname',
        '    test -c /dev/kvm',
        '    grep -qw svm /proc/cpuinfo || grep -qw vmx /proc/cpuinfo',
        '    sudo modprobe kvm_amd || sudo modprobe kvm_intel || true',
        '    sudo python3 -c "import fcntl, os; fd=os.open(\\"/dev/kvm\\", os.O_RDWR); fcntl.ioctl(fd, 0xAE01, 0); print(\\"KVM_CREATE_VM_OK\\")"',
        "  '",
        "done",
        "",
    ]
    return "\n".join(lines)


def render_lab(
    topology: dict,
    lab_root: Path,
    lab_key: Path,
    base_image: Path,
    ch_binary: Path,
    kernel: Path,
    initramfs: Path,
) -> dict:
    """Render the lab workspace without mutating host network or processes."""
    validate_new_lab_root_path(lab_root)
    lab_key, pubkeys = _read_pubkeys(lab_key)
    base_image = _validate_regular_file(base_image, "base image")
    ch_binary = _validate_regular_file(ch_binary, "cloud-hypervisor binary", executable=True)
    kernel = _validate_regular_file(kernel, "kernel")
    initramfs = _validate_regular_file(initramfs, "initramfs")

    try:
        lab_root.mkdir(mode=0o700)
    except OSError as error:
        raise LabError(f"cannot create lab root {lab_root}: {error}") from error
    os.chmod(lab_root, 0o700)
    if lab_root.is_symlink() or not lab_root.is_dir():
        raise LabError(f"lab root was replaced while created: {lab_root}")

    for node in topology["nodes"]:
        node_dir = lab_root / node["name"]
        node_dir.mkdir(mode=0o700)
        _write_new_file(
            node_dir / "network-config",
            _render_network_config(topology, node),
            0o600,
        )
        _write_new_file(node_dir / "user-data", _render_user_data(pubkeys), 0o600)
        _write_new_file(node_dir / "meta-data", _render_meta_data(node), 0o600)

    _write_new_file(
        lab_root / "net-setup.sh", render_net_setup(topology, lab_root), 0o755
    )
    _write_new_file(
        lab_root / "prepare-disks.sh",
        render_prepare_disks(topology, lab_root, base_image),
        0o755,
    )
    _write_new_file(
        lab_root / "launch-nodes.sh",
        render_launch_nodes(topology, lab_root, ch_binary, kernel, initramfs),
        0o755,
    )
    _write_new_file(
        lab_root / "verify-nodes.sh",
        render_verify_nodes(topology, lab_root, lab_key),
        0o755,
    )

    management = next(net for net in topology["networks"] if net["name"] == "management")
    state = {
        "schema": topology["lab_state_schema"],
        "marker": topology["lab_marker"],
        "created_by": CREATED_BY,
        "lab_root": str(lab_root),
        "profile": topology["profile"],
        "topology": topology,
        "inputs": {
            "lab_key": str(lab_key),
            "base_image": str(base_image),
            "ch_binary": str(ch_binary),
            "kernel": str(kernel),
            "initramfs": str(initramfs),
        },
        "owned_resources": {
            "bridges": [network["bridge"] for network in topology["networks"]],
            "taps": [
                tap for node in topology["nodes"] for tap in node["taps"].values()
            ],
            "nat_rules": [
                {
                    "table": "nat",
                    "chain": "POSTROUTING",
                    "source": management["host_cidr"],
                    "destination": management["host_cidr"],
                }
            ],
            "node_pids": [node["pid_file"] for node in topology["nodes"]],
            "node_disks": [node["disk_file"] for node in topology["nodes"]],
            "node_seeds": [node["seed_file"] for node in topology["nodes"]],
        },
    }
    _write_new_file(_state_path(lab_root), json.dumps(state, indent=2) + "\n", 0o600)
    return state


# ---------------------------------------------------------------------------
# Live host operations (never invoked by offline tests)
# ---------------------------------------------------------------------------
class HostOps:
    def euid(self) -> int:
        return os.geteuid()

    def run(
        self,
        argv: list[str],
        check: bool = False,
        timeout: int = 120,
    ) -> subprocess.CompletedProcess:
        try:
            result = subprocess.run(
                argv, capture_output=True, text=True, timeout=timeout, check=False
            )
        except (OSError, subprocess.TimeoutExpired) as error:
            raise LabError(f"command failed to start: {' '.join(argv)}: {error}") from error
        if check and result.returncode != 0:
            detail = (result.stderr or result.stdout or "").strip()
            raise LabError(
                f"command failed ({result.returncode}): {' '.join(argv)}"
                + (f": {detail}" if detail else "")
            )
        return result

    def process_cmdline(self, pid: int) -> list[str] | None:
        try:
            raw = Path(f"/proc/{pid}/cmdline").read_bytes()
        except OSError:
            return None
        parts = [part.decode("utf-8", "replace") for part in raw.split(b"\0") if part]
        return parts or None

    def kill(self, pid: int, sig: int) -> None:
        try:
            os.kill(pid, sig)
        except OSError:
            pass

    def sleep(self, seconds: float) -> None:
        time.sleep(seconds)

    def link_exists(self, name: str) -> bool:
        return self.run(["ip", "link", "show", "dev", name], timeout=15).returncode == 0

    def nat_rule_exists(self, rule: dict) -> bool:
        result = self.run(
            [
                "iptables",
                "-t",
                "nat",
                "-C",
                rule["chain"],
                "-s",
                rule["source"],
                "!",
                "-d",
                rule["destination"],
                "-j",
                "MASQUERADE",
            ],
            timeout=15,
        )
        return result.returncode == 0

    def remove_tree(self, path: Path) -> None:
        shutil.rmtree(path)


def collect_host_observation(ops: HostOps, ch_binary: Path) -> dict:
    """Collect read-only host facts for evaluate_preflight (no mutations)."""
    ip_addr = ops.run(["ip", "-j", "addr", "show"], check=True, timeout=15).stdout
    ip_route = ops.run(["ip", "-j", "route", "show"], check=True, timeout=15).stdout
    links = []
    default_interface = None
    try:
        addr_data = json.loads(ip_addr)
    except ValueError as error:
        raise LabError(f"cannot parse ip addr JSON: {error}") from error
    for entry in addr_data:
        addresses = []
        for info in entry.get("addr_info", []):
            if info.get("family") == "inet" and info.get("local") is not None:
                addresses.append(f"{info['local']}/{info['prefixlen']}")
        links.append({"name": entry.get("ifname", ""), "addresses": addresses})
    routes = []
    try:
        route_data = json.loads(ip_route)
    except ValueError as error:
        raise LabError(f"cannot parse ip route JSON: {error}") from error
    for entry in route_data:
        dst = entry.get("dst")
        if dst is None:
            dst = "default"
        routes.append({"dst": dst, "dev": entry.get("dev")})
        if dst in ("default", "0.0.0.0/0") and default_interface is None:
            default_interface = entry.get("dev")

    cpu_flags: set[str] = set()
    try:
        for line in Path("/proc/cpuinfo").read_text(encoding="utf-8").splitlines():
            if line.startswith("flags"):
                cpu_flags = set(line.split(":", 1)[1].split())
                break
    except OSError:
        pass

    nested_module = None
    nested_enabled = False
    for module in ("kvm_amd", "kvm_intel"):
        param = Path(f"/sys/module/{module}/parameters/nested")
        if param.is_file():
            nested_module = module
            nested_enabled = param.read_text(encoding="utf-8").strip().lower() in (
                "1",
                "y",
                "yes",
                "true",
            )
            break

    kvm_device = {"exists": False, "is_char": False}
    kvm_path = Path("/dev/kvm")
    if kvm_path.exists() or kvm_path.is_symlink():
        try:
            details = os.stat(kvm_path, follow_symlinks=True)
            kvm_device = {
                "exists": True,
                "is_char": stat.S_ISCHR(details.st_mode),
            }
        except OSError:
            pass

    mem_available_mib = 0
    try:
        for line in Path("/proc/meminfo").read_text(encoding="utf-8").splitlines():
            if line.startswith("MemAvailable:"):
                mem_available_mib = int(line.split()[1]) // 1024
                break
    except (OSError, ValueError, IndexError):
        pass

    ip_forward = False
    try:
        ip_forward = Path("/proc/sys/net/ipv4/ip_forward").read_text().strip() == "1"
    except OSError:
        pass

    try:
        affinity = len(os.sched_getaffinity(0))
    except AttributeError:
        affinity = os.cpu_count() or 0

    free_disk_gib = 0.0
    try:
        usage = os.statvfs(Path("/tmp"))
        free_disk_gib = usage.f_bavail * usage.f_frsize / (1024**3)
    except OSError:
        pass

    tools = {tool: shutil.which(tool) for tool in REQUIRED_TOOLS}
    ch_path = ch_binary.expanduser()
    ch_observation = {
        "path": str(ch_path),
        "executable": ch_path.is_file() and os.access(ch_path, os.X_OK),
        "version": "",
    }
    if ch_observation["executable"]:
        result = ops.run([str(ch_path), "--version"], timeout=10)
        version = (result.stdout or result.stderr or "").strip().splitlines()
        if result.returncode == 0 and version:
            ch_observation["version"] = version[0]

    return {
        "uid": ops.euid(),
        "kernel": platform.release(),
        "arch": platform.machine(),
        "nproc": affinity,
        "mem_available_mib": mem_available_mib,
        "cpu_flags": sorted(cpu_flags),
        "nested_module": nested_module,
        "nested_enabled": nested_enabled,
        "kvm_device": kvm_device,
        "ip_forward": ip_forward,
        "free_disk_gib": free_disk_gib,
        "default_interface": default_interface,
        "links": links,
        "routes": routes,
        "tools": tools,
        "cloud_hypervisor": ch_observation,
    }


def execute_provision(
    topology: dict,
    lab_root: Path,
    lab_key: Path,
    base_image: Path,
    ch_binary: Path,
    kernel: Path,
    initramfs: Path,
    ops: HostOps | None = None,
    execute: bool = False,
) -> None:
    if not execute:
        raise LabError("refusing to provision without --execute")
    ops = ops or HostOps()
    if ops.euid() != 0:
        raise LabError("provision --execute must run as root")
    validate_new_lab_root_path(lab_root)
    observation = collect_host_observation(ops, ch_binary.expanduser().resolve())
    checks = evaluate_preflight(topology, observation)
    if not report_ok(checks):
        failures = [f"{c['name']}: {c['detail']}" for c in checks if not c["ok"]]
        raise LabError("preflight failed: " + "; ".join(failures))
    render_lab(topology, lab_root, lab_key, base_image, ch_binary, kernel, initramfs)
    for script in ("prepare-disks.sh", "net-setup.sh", "launch-nodes.sh", "verify-nodes.sh"):
        try:
            ops.run(["bash", str(lab_root / script)], check=True, timeout=600)
        except LabError as error:
            raise LabError(
                f"{script} failed during provisioning: {error}; "
                f"run destructive cleanup with: nested_lab.py cleanup --lab-root {lab_root} --execute"
            ) from error


# ---------------------------------------------------------------------------
# Deprovision / cleanup (state-scoped only)
# ---------------------------------------------------------------------------
def _owned_pid_for_node(state: dict, node: dict, ops: HostOps) -> tuple[int | None, str]:
    lab_root = Path(state["lab_root"])
    pid_file = lab_root / node["pid_file"]
    if not pid_file.is_file() or pid_file.is_symlink():
        return None, "pid file absent"
    try:
        pid = int(pid_file.read_text(encoding="utf-8").strip())
    except (OSError, ValueError):
        return None, "pid file unreadable"
    if pid <= 1:
        return None, f"refusing invalid pid {pid}"
    cmdline = ops.process_cmdline(pid)
    if not cmdline:
        return None, f"pid {pid} not running"
    disk_path = str(lab_root / node["disk_file"])
    executable = Path(cmdline[0]).name
    if executable != "cloud-hypervisor" or not any(disk_path in arg for arg in cmdline):
        return None, f"pid {pid} is not this lab's cloud-hypervisor (not killed)"
    return pid, "owned"


def deprovision_actions(state: dict, ops: HostOps) -> list[str]:
    """Compute a read-only deprovision plan without mutating anything."""
    actions: list[str] = []
    for node in state["topology"]["nodes"]:
        pid, detail = _owned_pid_for_node(state, node, ops)
        if pid is None:
            actions.append(f"skip stop {node['name']}: {detail}")
        else:
            actions.append(f"stop {node['name']} pid {pid} (cloud-hypervisor for lab disk)")
    owned = state["owned_resources"]
    for tap in owned["taps"]:
        if ops.link_exists(tap):
            actions.append(f"delete tap {tap}")
    for bridge in owned["bridges"]:
        if ops.link_exists(bridge):
            actions.append(f"delete bridge {bridge}")
    for rule in owned["nat_rules"]:
        if ops.nat_rule_exists(rule):
            actions.append(
                f"delete iptables -t {rule['table']} {rule['chain']} "
                f"-s {rule['source']} ! -d {rule['destination']} -j MASQUERADE"
            )
    return actions


def execute_deprovision(
    state: dict,
    ops: HostOps | None = None,
    execute: bool = False,
) -> list[str]:
    """Stop only recorded lab VMMs and delete only recorded lab links/rules."""
    ops = ops or HostOps()
    if execute and ops.euid() != 0:
        raise LabError("deprovision --execute must run as root")
    if not execute:
        return deprovision_actions(state, ops)
    actions: list[str] = []

    for node in state["topology"]["nodes"]:
        pid, detail = _owned_pid_for_node(state, node, ops)
        if pid is None:
            if detail != "pid file absent" and detail != "pid file unreadable":
                actions.append(f"skip stop {node['name']}: {detail}")
            continue
        ops.kill(pid, signal.SIGTERM)
        for _ in range(15):
            if not ops.process_cmdline(pid):
                break
            ops.sleep(1)
        if ops.process_cmdline(pid):
            ops.kill(pid, signal.SIGKILL)
            ops.sleep(0.2)
        actions.append(f"stopped {node['name']} pid {pid}")

    for tap in state["owned_resources"]["taps"]:
        if ops.link_exists(tap):
            ops.run(["ip", "link", "del", tap], check=True, timeout=30)
            actions.append(f"deleted tap {tap}")
    for bridge in state["owned_resources"]["bridges"]:
        if ops.link_exists(bridge):
            ops.run(["ip", "link", "del", bridge], check=True, timeout=30)
            actions.append(f"deleted bridge {bridge}")
    for rule in state["owned_resources"]["nat_rules"]:
        if ops.nat_rule_exists(rule):
            ops.run(
                [
                    "iptables",
                    "-t",
                    rule["table"],
                    "-D",
                    rule["chain"],
                    "-s",
                    rule["source"],
                    "!",
                    "-d",
                    rule["destination"],
                    "-j",
                    "MASQUERADE",
                ],
                check=True,
                timeout=30,
            )
            actions.append(f"deleted nat rule for {rule['source']}")
    return actions


def cleanup_residuals(state: dict, ops: HostOps) -> list[str]:
    residuals: list[str] = []
    for node in state["topology"]["nodes"]:
        pid, detail = _owned_pid_for_node(state, node, ops)
        if pid is not None:
            residuals.append(f"lab VMM still running for {node['name']} pid {pid} ({detail})")
    for tap in state["owned_resources"]["taps"]:
        if ops.link_exists(tap):
            residuals.append(f"tap still exists: {tap}")
    for bridge in state["owned_resources"]["bridges"]:
        if ops.link_exists(bridge):
            residuals.append(f"bridge still exists: {bridge}")
    for rule in state["owned_resources"]["nat_rules"]:
        if ops.nat_rule_exists(rule):
            residuals.append(f"NAT rule still exists for {rule['source']}")
    return residuals


def execute_cleanup(
    state: dict,
    ops: HostOps | None = None,
    execute: bool = False,
) -> list[str]:
    """Deprovision, verify absence of owned resources, then remove lab root."""
    ops = ops or HostOps()
    lab_root = Path(state["lab_root"])
    if not execute:
        return deprovision_actions(state, ops) + [f"remove lab root {lab_root}"]
    if ops.euid() != 0:
        raise LabError("cleanup --execute must run as root")
    actions = execute_deprovision(state, ops, execute=True)
    residuals = cleanup_residuals(state, ops)
    if residuals:
        raise LabError(
            "refusing to remove lab root while owned resources remain: "
            + "; ".join(residuals)
        )
    if lab_root.is_symlink() or not lab_root.is_dir():
        raise LabError(f"lab root is not a real directory: {lab_root}")
    if not _state_path(lab_root).is_file():
        raise LabError(f"ownership marker disappeared before cleanup: {_state_path(lab_root)}")
    ops.remove_tree(lab_root)
    actions.append(f"removed lab root {lab_root}")
    return actions


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------
def _print_checks(checks: list[dict]) -> None:
    for check in checks:
        status = "ok" if check["ok"] else "FAIL"
        print(f"{status:4} {check['name']}: {check['detail']}")
    print(f"preflight: {'PASS' if report_ok(checks) else 'FAIL'}")


def _add_topology_args(parser: argparse.ArgumentParser) -> None:
    parser.add_argument("--profile", required=True, help="topology profile (3-node or 5-node)")
    parser.add_argument(
        "--control-plane-node",
        help="optional control-plane node override (default: node2 from topology.json)",
    )


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Repeatable nested-virt multi-node lab harness (#480; code/test-only, no qualification claim)"
    )
    subparsers = parser.add_subparsers(dest="command", required=True)

    topology_parser = subparsers.add_parser("topology", help="print the topology definition")
    _add_topology_args(topology_parser)
    topology_parser.add_argument("--json", action="store_true", help="emit JSON")

    preflight_parser = subparsers.add_parser(
        "preflight", help="read-only host-safety preflight for a fresh lab root"
    )
    _add_topology_args(preflight_parser)
    preflight_parser.add_argument("--lab-root", required=True, type=Path)
    preflight_parser.add_argument(
        "--ch-binary",
        type=Path,
        default=Path("/usr/bin/cloud-hypervisor"),
        help="cloud-hypervisor binary to validate (default: /usr/bin/cloud-hypervisor)",
    )
    preflight_parser.add_argument("--json", action="store_true", help="emit JSON")

    for name in ("render", "provision"):
        command_parser = subparsers.add_parser(
            name,
            help="render lab assets only" if name == "render" else "render and start the lab (requires --execute)",
        )
        _add_topology_args(command_parser)
        command_parser.add_argument("--lab-root", required=True, type=Path)
        command_parser.add_argument("--lab-key", required=True, type=Path)
        command_parser.add_argument("--base-image", required=True, type=Path)
        command_parser.add_argument("--ch-binary", required=True, type=Path)
        command_parser.add_argument("--kernel", required=True, type=Path)
        command_parser.add_argument("--initramfs", required=True, type=Path)
        if name == "provision":
            command_parser.add_argument(
                "--execute",
                action="store_true",
                help="acknowledge host network changes and node VM launch",
            )

    for name, help_text in (
        ("deprovision", "stop recorded lab VMs and remove recorded lab network resources"),
        ("cleanup", "deprovision, verify no owned residue, then delete the lab root"),
    ):
        command_parser = subparsers.add_parser(name, help=help_text)
        command_parser.add_argument("--lab-root", required=True, type=Path)
        command_parser.add_argument(
            "--execute",
            action="store_true",
            help="apply the operation; without this flag only print the plan",
        )

    args = parser.parse_args(argv)
    try:
        if args.command == "topology":
            topology = build_topology(args.profile, control_plane_node=args.control_plane_node)
            if args.json:
                print(json.dumps(topology, indent=2, sort_keys=True))
            else:
                print(
                    f"profile={topology['profile']} nodes={topology['totals']['nodes']} "
                    f"control_plane={topology['control_plane_node']} "
                    f"enrolled_agents={topology['enrolled_agent_count']} "
                    f"vcpus={topology['totals']['vcpus']} "
                    f"memory_gb={topology['totals']['memory_gb']} "
                    f"disk_gb={topology['totals']['disk_gb']}"
                )
                for node in topology["nodes"]:
                    print(
                        f"  {node['name']} role={node['role']} "
                        f"mgmt={node['addresses']['management']} "
                        f"storage={node['addresses']['storage']} "
                        f"migration={node['addresses']['migration']}"
                    )
            return 0

        if args.command == "preflight":
            topology = build_topology(args.profile, control_plane_node=args.control_plane_node)
            validate_new_lab_root_path(args.lab_root)
            ops = HostOps()
            observation = collect_host_observation(ops, args.ch_binary)
            checks = evaluate_preflight(topology, observation)
            if args.json:
                print(
                    json.dumps(
                        {
                            "profile": topology["profile"],
                            "lab_root": str(args.lab_root),
                            "ok": report_ok(checks),
                            "checks": checks,
                            "observation": observation,
                        },
                        indent=2,
                        sort_keys=True,
                    )
                )
            else:
                _print_checks(checks)
            return 0 if report_ok(checks) else 1

        if args.command == "render":
            topology = build_topology(args.profile, control_plane_node=args.control_plane_node)
            state = render_lab(
                topology,
                args.lab_root,
                args.lab_key,
                args.base_image,
                args.ch_binary,
                args.kernel,
                args.initramfs,
            )
            print(
                f"rendered {state['profile']} lab assets at {state['lab_root']} "
                f"(nodes={state['topology']['totals']['nodes']}, no host mutation)"
            )
            return 0

        if args.command == "provision":
            topology = build_topology(args.profile, control_plane_node=args.control_plane_node)
            execute_provision(
                topology,
                args.lab_root,
                args.lab_key,
                args.base_image,
                args.ch_binary,
                args.kernel,
                args.initramfs,
                execute=args.execute,
            )
            print(
                f"provisioned {topology['profile']} lab at {args.lab_root} "
                "(live lab operations are untested by this harness slice; verify before claiming)"
            )
            return 0

        if args.command in ("deprovision", "cleanup"):
            state = load_lab_state(args.lab_root)
            ops = HostOps()
            if args.command == "deprovision":
                actions = execute_deprovision(state, ops, execute=args.execute)
                label = "applied" if args.execute else "plan (no mutation; pass --execute to apply)"
            else:
                actions = execute_cleanup(state, ops, execute=args.execute)
                label = "applied" if args.execute else "plan (no mutation; pass --execute to apply)"
            print(f"{args.command} {label}:")
            for action in actions:
                print(f"  - {action}")
            return 0
    except LabError as error:
        print(f"nested-lab: error: {error}", file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
