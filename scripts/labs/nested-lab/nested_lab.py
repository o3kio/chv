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
import errno
import hashlib
import ipaddress
import json
import os
import platform
import re
import secrets
import shlex
import shutil
import signal
import stat
import subprocess
import sys
import tempfile
import time
from datetime import datetime
from pathlib import Path

sys.dont_write_bytecode = True

SCRIPT_DIR = Path(__file__).resolve().parent
TOPOLOGY_PATH = SCRIPT_DIR / "topology.json"
SCENARIO_MANIFEST_PATH = SCRIPT_DIR / "scenarios.json"
CREATED_BY = "scripts/labs/nested-lab/nested_lab.py"
SAFE_BASENAME = re.compile(r"^[a-z0-9][a-z0-9._-]{2,63}$")
OWNER_TOKEN_FILE = ".lab-owner-token"
OWNERSHIP_NONCE_RE = re.compile(r"^[0-9a-f]{64}$")
WINDOW_HOST_MARKER_ENV = "CHV_WINDOW_HOST_MARKER"
DEFAULT_WINDOW_HOST_MARKER = "/run/chv/window-host.lock"
SCENARIO_MANIFEST_SCHEMA = "chv-nested-lab-scenario-manifest-v1"
SCENARIO_PLAN_SCHEMA = "chv-nested-lab-scenario-plan-v1"
RUN_RECORD_SCHEMA = "chv-nested-lab-run-record-v1"
RUN_BUNDLE_INIT_SCHEMA = "chv-nested-lab-run-bundle-init-v1"
RUN_BUNDLE_SEAL_SCHEMA = "chv-nested-lab-run-bundle-seal-v1"
RUN_BUNDLE_VALIDATE_SCHEMA = "chv-nested-lab-run-bundle-validate-v1"
SHA256SUMS_NAME = "SHA256SUMS"
SCENARIO_ID_RE = re.compile(r"^NL-[A-Z]+[0-9]+$")
SCENARIO_MANIFEST_KEYS = frozenset({"schema", "profiles", "scenarios"})
SCENARIO_ROW_KEYS = frozenset(
    {
        "id",
        "spec",
        "profiles",
        "assertion",
        "forbidden_outcomes",
        "prerequisites",
        "expected_evidence",
        "stop_conditions",
    }
)
SCENARIO_PLAN_LIST_FIELDS = (
    ("prerequisites", "required prerequisites"),
    ("expected_evidence", "expected evidence/artifacts"),
    ("stop_conditions", "stop conditions"),
)
RUN_RECORD_STATUSES = ("pass", "refusal", "fail", "blocker")
RUN_RECORD_OVERALL_STATUSES = ("pass", "fail", "blocker")
RUN_ID_RE = re.compile(
    r"^(?P<date>[0-9]{4}-[0-9]{2}-[0-9]{2})T(?P<time>[0-9]{6})Z-"
    r"(?P<profile>3|5)-node-(?P<sha>[0-9a-f]{7,40})$"
)
COMMIT_RE = re.compile(r"^[0-9a-f]{7,40}$")
SHA256_RE = re.compile(r"^[0-9a-f]{64}$")
SHA256SUMS_LINE_RE = re.compile(r"^(?P<digest>[0-9a-f]{64})  (?P<path>.+)$")
LINKED_ISSUE_RE = re.compile(
    r"^(#[0-9]+|https://github\.com/[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+/issues/[0-9]+)$"
)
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


WINDOW_HOST_MARKER_REFUSAL_PREFIX = (
    "refusing to run on host reserved for the Stage C window"
)
WINDOW_HOST_MARKER_REFUSAL_SUFFIX = (
    "lab/qualification runs must use a separate host"
)


def window_host_marker_path() -> Path:
    raw = os.environ.get(WINDOW_HOST_MARKER_ENV)
    return Path(raw if raw is not None else DEFAULT_WINDOW_HOST_MARKER)


def _validate_window_host_marker_path(raw: str) -> list[str]:
    if not isinstance(raw, str) or not raw:
        raise LabError("window-host reservation marker path must be non-empty")
    if "\x00" in raw:
        raise LabError("window-host reservation marker path contains a NUL byte")
    if not raw.startswith("/"):
        raise LabError(
            f"window-host reservation marker path must be absolute: {raw!r}"
        )
    if raw == "/" or raw.endswith("/"):
        raise LabError(
            f"window-host reservation marker path is ambiguous or names a directory: {raw!r}"
        )
    if "//" in raw:
        raise LabError(
            f"window-host reservation marker path contains an ambiguous '//': {raw!r}"
        )
    parts = raw[1:].split("/")
    if any(part in ("", ".", "..") for part in parts):
        raise LabError(
            f"window-host reservation marker path contains an ambiguous component: {raw!r}"
        )
    return parts


def _window_host_marker_entry_present(raw: str, parts: list[str]) -> bool:
    """Walk parent components fd-relative without following symlinks.

    A missing parent or final entry means no marker is present. A symlinked
    or non-directory parent component, or another inspection error, fails
    closed as an invalid marker path.
    """
    current_fd = os.open("/", os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC)
    try:
        walked = ""
        for component in parts[:-1]:
            walked += "/" + component
            try:
                next_fd = os.open(
                    component,
                    os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC,
                    dir_fd=current_fd,
                )
            except FileNotFoundError:
                return False
            except OSError as error:
                if error.errno in (errno.ELOOP, errno.ENOTDIR):
                    raise LabError(
                        f"window-host reservation marker path component {walked} "
                        f"is not a real directory ({error.strerror or error})"
                    ) from error
                raise LabError(
                    f"cannot open window-host reservation marker path component "
                    f"{walked}: {error}"
                ) from error
            os.close(current_fd)
            current_fd = next_fd
        try:
            os.lstat(parts[-1], dir_fd=current_fd)
        except FileNotFoundError:
            return False
        except OSError as error:
            raise LabError(
                f"cannot inspect window-host reservation marker {raw}: {error}"
            ) from error
        return True
    finally:
        try:
            os.close(current_fd)
        except OSError:
            pass


def refuse_if_window_host_reserved(marker: Path | None = None) -> None:
    """Fail closed while the host is claimed for the Stage C window.

    Any lstat entry (regular file, directory, symlink, or dangling symlink)
    counts as a reservation; only a missing marker in a validated path allows
    lab host access. Relative, ambiguous, or symlinked-parent marker paths
    fail closed as well.
    """
    if marker is not None:
        raw = str(marker)
    else:
        env_value = os.environ.get(WINDOW_HOST_MARKER_ENV)
        raw = env_value if env_value is not None else DEFAULT_WINDOW_HOST_MARKER
    try:
        parts = _validate_window_host_marker_path(raw)
        present = _window_host_marker_entry_present(raw, parts)
    except (LabError, OSError) as error:
        raise LabError(
            f"{WINDOW_HOST_MARKER_REFUSAL_PREFIX} (invalid marker path: {error}); "
            f"{WINDOW_HOST_MARKER_REFUSAL_SUFFIX}"
        ) from error
    if present:
        raise LabError(
            f"{WINDOW_HOST_MARKER_REFUSAL_PREFIX} (marker present: {raw}); "
            f"{WINDOW_HOST_MARKER_REFUSAL_SUFFIX}"
        )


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
    protected_interfaces = set(topology["protected"].get("interfaces", []))
    if not protected_interfaces or "" in protected_interfaces:
        raise LabError("topology protected interfaces must be non-empty names")
    planned_cidrs = []
    protected_cidrs = [
        ipaddress.ip_network(cidr) for cidr in topology["protected"]["cidrs"]
    ]
    network_host_ips: dict[str, ipaddress.IPv4Address | ipaddress.IPv6Address] = {}
    for network in networks:
        net = ipaddress.ip_network(network["host_cidr"])
        if not network["bridge"].startswith(topology["prefixes"]["bridge"]):
            raise LabError(
                f"bridge {network['bridge']} must start with {topology['prefixes']['bridge']}"
            )
        if network["bridge"] in protected_interfaces:
            raise LabError(
                f"network {network['name']} bridge {network['bridge']} is a protected host interface"
            )
        host_address = ipaddress.ip_interface(network["host_address"])
        if host_address.ip not in net:
            raise LabError(
                f"network {network['name']} host address {host_address} is outside {net}"
            )
        network_host_ips[network["name"]] = host_address.ip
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
            if tap in protected_interfaces:
                raise LabError(f"node {node['name']} tap {tap} is a protected host interface")
            if not tap.startswith(topology["prefixes"]["tap"]):
                raise LabError(f"tap {tap} must start with {topology['prefixes']['tap']}")
            address_obj = ipaddress.ip_address(address)
            if address_obj not in ipaddress.ip_network(network["host_cidr"]):
                raise LabError(f"address {address} is outside {network['host_cidr']}")
            if address_obj == network_host_ips[name]:
                raise LabError(
                    f"node {node['name']} address {address} collides with "
                    f"{name} host/gateway {network_host_ips[name]}"
                )
            seen_addresses.add(address)
            seen_macs.add(mac)
            seen_taps.add(tap)


# ---------------------------------------------------------------------------
# Offline scenario manifest and evidence run-record validation
# ---------------------------------------------------------------------------
def _is_nonempty_str(value: object) -> bool:
    return isinstance(value, str) and bool(value.strip())


def _load_json_without_duplicate_keys(text: str) -> object:
    """Parse JSON while rejecting duplicate object keys (fail closed on typos)."""

    def reject_duplicates(pairs: list[tuple[str, object]]) -> dict:
        result: dict[str, object] = {}
        for key, value in pairs:
            if key in result:
                raise ValueError(f"duplicate object key {key!r}")
            result[key] = value
        return result

    return json.loads(text, object_pairs_hook=reject_duplicates)


def load_scenario_manifest(path: Path = SCENARIO_MANIFEST_PATH) -> dict:
    """Load the declared scenario manifest without touching any host state."""
    try:
        text = Path(path).read_text(encoding="utf-8")
        manifest = _load_json_without_duplicate_keys(text)
    except (OSError, ValueError) as error:
        raise LabError(f"cannot read scenario manifest {path}: {error}") from error
    validate_scenario_manifest(manifest)
    return manifest


def _validate_string_list_field(
    scenario: dict, field: str, label: str, description: str, errors: list[str]
) -> None:
    if field not in scenario:
        return
    value = scenario[field]
    if (
        not isinstance(value, list)
        or not value
        or any(not _is_nonempty_str(item) for item in value)
        or len(set(value)) != len(value)
    ):
        errors.append(
            f"{label}.{field} must be a non-empty list of unique non-empty strings "
            f"({description})"
        )


def validate_scenario_manifest(manifest: object) -> dict:
    """Fail closed unless the declared scenario manifest matches its contract."""
    if not isinstance(manifest, dict):
        raise LabError("invalid scenario manifest: expected a JSON object")
    errors: list[str] = []
    unknown_top_level = sorted(set(manifest) - SCENARIO_MANIFEST_KEYS)
    if unknown_top_level:
        errors.append(
            "unknown manifest field(s): " + ", ".join(repr(key) for key in unknown_top_level)
        )
    if manifest.get("schema") != SCENARIO_MANIFEST_SCHEMA:
        errors.append(
            f"unsupported schema {manifest.get('schema')!r} "
            f"(expected {SCENARIO_MANIFEST_SCHEMA})"
        )
    profiles = manifest.get("profiles")
    if (
        not isinstance(profiles, list)
        or not profiles
        or any(profile not in ("3-node", "5-node") for profile in profiles)
        or len(set(profiles)) != len(profiles)
    ):
        errors.append("profiles must be a unique non-empty subset of ['3-node', '5-node']")
        profile_set: set[str] = set()
    else:
        profile_set = set(profiles)

    scenarios = manifest.get("scenarios")
    if not isinstance(scenarios, list) or not scenarios:
        errors.append("scenarios must be a non-empty list")
        scenarios = []
    seen_ids: set[str] = set()
    for index, scenario in enumerate(scenarios):
        label = f"scenarios[{index}]"
        if not isinstance(scenario, dict):
            errors.append(f"{label} must be an object")
            continue
        unknown_scenario_fields = sorted(set(scenario) - SCENARIO_ROW_KEYS)
        if unknown_scenario_fields:
            errors.append(
                f"{label} has unknown field(s): "
                + ", ".join(repr(key) for key in unknown_scenario_fields)
            )
        scenario_id = scenario.get("id")
        if not isinstance(scenario_id, str) or not SCENARIO_ID_RE.fullmatch(scenario_id):
            errors.append(f"{label}.id must match {SCENARIO_ID_RE.pattern}")
        elif scenario_id in seen_ids:
            errors.append(f"duplicate scenario id {scenario_id}")
        else:
            seen_ids.add(scenario_id)
            label = scenario_id
        if not _is_nonempty_str(scenario.get("spec")):
            errors.append(f"{label}.spec must be a non-empty string")
        if not _is_nonempty_str(scenario.get("assertion")):
            errors.append(f"{label}.assertion must be a non-empty string")
        scenario_profiles = scenario.get("profiles")
        if (
            not isinstance(scenario_profiles, list)
            or not scenario_profiles
            or any(profile not in ("3-node", "5-node") for profile in scenario_profiles)
            or len(set(scenario_profiles)) != len(scenario_profiles)
        ):
            errors.append(
                f"{label}.profiles must be a unique non-empty subset of "
                "['3-node', '5-node']"
            )
        elif profile_set and not set(scenario_profiles) <= profile_set:
            errors.append(f"{label}.profiles contains a profile missing from the manifest")
        forbidden = scenario.get("forbidden_outcomes")
        if (
            not isinstance(forbidden, list)
            or not forbidden
            or any(not _is_nonempty_str(item) for item in forbidden)
            or len(set(forbidden)) != len(forbidden)
        ):
            errors.append(
                f"{label}.forbidden_outcomes must be a non-empty list of unique strings"
            )
        for field, description in SCENARIO_PLAN_LIST_FIELDS:
            _validate_string_list_field(scenario, field, label, description, errors)
    if errors:
        raise LabError("invalid scenario manifest: " + "; ".join(errors))
    return manifest


def profile_plan_prerequisites(topology: dict) -> list[str]:
    """Build profile-level offline prerequisites without reading host state."""
    totals = topology["totals"]
    reserve = topology["host_reserve"]
    required_vcpus = totals["vcpus"] + int(reserve["vcpus"])
    required_memory_mib = totals["memory_gb"] * 1024 + int(reserve["memory_mib"])
    required_disk_gib = totals["disk_gb"] + int(reserve["disk_gib"])
    agents = ", ".join(topology["agent_nodes"])
    return [
        "Obtain the explicit exclusive lab slot first; no concurrent live /dev/kvm "
        "or deployment-root leg may run",
        "x86_64 host with /dev/kvm, nested svm/npt or vmx, net.ipv4.ip_forward=1 "
        "already set, and required tools installed (the harness never changes host sysctl state)",
        f"Profile {topology['profile']} host capacity: at least {required_vcpus} vCPU, "
        f"{required_memory_mib} MiB available memory, and {required_disk_gib} GiB free "
        "disk on the lab-root filesystem (aggregate plus declared reserve)",
        "Recorded-commit release binaries, Cloud Hypervisor executable under test, "
        "and base image/kernel/initramfs with 64-hex sha256 inputs",
        "Fresh disposable lab root: read-only preflight, then render, then "
        "provision --execute only after the exclusive slot is confirmed",
        "Manual package installation, PKI/bootstrap material, role configuration, "
        "service startup, and agent enrollment per docs/labs/nested-lab.md and "
        "docs/runbooks/multi-host-pki.md",
        f"Profile {topology['profile']} placement: control plane {topology['control_plane_node']}; "
        f"enrolled agents {agents}; profile status is declared/unrun unless a dated evidence record exists",
    ]


def _plan_scenario_row(scenario: dict) -> dict:
    assertion = scenario["assertion"]
    forbidden = list(scenario["forbidden_outcomes"])
    prerequisites = list(scenario.get("prerequisites") or [
        "Complete the selected profile prerequisites and the setup described by the assertion."
    ])
    expected_evidence = list(scenario.get("expected_evidence") or [
        f"Raw command outputs/logs/state captures proving: {assertion}"
    ])
    stop_conditions = list(scenario.get("stop_conditions") or [
        f"Stop immediately if forbidden outcome observed: {outcome}"
        for outcome in forbidden
    ])
    return {
        "id": scenario["id"],
        "spec": scenario["spec"],
        "profiles": list(scenario["profiles"]),
        "assertion": assertion,
        "prerequisites": prerequisites,
        "forbidden_outcomes": forbidden,
        "expected_evidence": expected_evidence,
        "stop_conditions": stop_conditions,
    }


def build_scenario_plan(
    profile: str,
    scenario_ids: list[str] | None,
    manifest: dict | None = None,
    select_all: bool = False,
) -> dict:
    """Resolve an offline, deterministic scenario dry-run plan.

    Reads only the local topology/scenario manifest and never constructs HostOps,
    invokes subprocesses, or mutates host/VM/network/storage state.
    """
    manifest = manifest if manifest is not None else load_scenario_manifest()
    validate_scenario_manifest(manifest)
    if profile not in manifest["profiles"]:
        raise LabError(
            f"unknown scenario profile {profile!r} "
            f"(declared: {', '.join(manifest['profiles'])})"
        )
    topology = build_topology(profile)
    if topology["profile"] != profile:
        raise LabError(f"topology profile {topology['profile']!r} does not match {profile!r}")

    by_id = {scenario["id"]: scenario for scenario in manifest["scenarios"]}
    requested = list(scenario_ids or [])
    if select_all and requested:
        raise LabError("--all cannot be combined with explicit --scenario selections")
    if select_all or not requested:
        selected_ids = [
            scenario["id"]
            for scenario in manifest["scenarios"]
            if profile in scenario["profiles"]
        ]
    else:
        seen: set[str] = set()
        for scenario_id in requested:
            if scenario_id in seen:
                raise LabError(f"duplicate scenario selection {scenario_id!r}")
            seen.add(scenario_id)
            if scenario_id not in by_id:
                raise LabError(
                    f"unknown scenario id {scenario_id!r} "
                    f"(declared: {', '.join(by_id)})"
                )
            scenario_profiles = by_id[scenario_id]["profiles"]
            if profile not in scenario_profiles:
                raise LabError(
                    f"scenario {scenario_id} is not declared for topology profile {profile} "
                    f"(declared: {', '.join(scenario_profiles)})"
                )
        selected_ids = requested
    if not selected_ids:
        raise LabError(f"no scenarios are declared for topology profile {profile!r}")

    scenarios = [_plan_scenario_row(by_id[scenario_id]) for scenario_id in selected_ids]
    return {
        "schema": SCENARIO_PLAN_SCHEMA,
        "mode": "offline-dry-run",
        "executes_scenarios": False,
        "host_access": False,
        "profile": {
            "name": topology["profile"],
            "control_plane_node": topology["control_plane_node"],
            "agent_nodes": list(topology["agent_nodes"]),
            "enrolled_agent_count": topology["enrolled_agent_count"],
            "totals": dict(topology["totals"]),
            "host_reserve": dict(topology["host_reserve"]),
        },
        "profile_prerequisites": profile_plan_prerequisites(topology),
        "scenarios": scenarios,
        "run_record_validation": {
            "schema": RUN_RECORD_SCHEMA,
            "run_id_format": "YYYY-MM-DDTHHMMSSZ-<profile>-<shortsha>",
            "row_statuses": list(RUN_RECORD_STATUSES),
            "overall_statuses": list(RUN_RECORD_OVERALL_STATUSES),
            "command": "python3 -B scripts/labs/nested-lab/nested_lab.py "
            "validate-run-record --record <run-record.json> --artifact-base <artifact-dir>",
        },
        "global_stop_conditions": [
            "Stop the leg, preserve logs/state, and record fail or blocker if the "
            "exclusive slot or a declared prerequisite/gate is missing",
            "Stop if preflight fails, a planned link collides with a foreign/protected "
            "link, or host guards are not already satisfied",
            "Never broad-sweep or force-delete host paths; stop on unresolved PID "
            "ownership, tamper, or cleanup residue",
            "Stop if offline validation/invariants fail or the recorded binary/commit "
            "is not the artifact under test",
        ],
        "non_claims": [
            "Offline plan only: no scenario was executed and no host/VM/network/storage state was read or mutated.",
            "Intended artifacts listed here are expectations only, not evidence; no qualification, approval, enablement, closure, or release claim is made.",
            "A profile row remains declared/unrun until a dated evidence record passes validate-run-record.",
        ],
    }


def _validate_artifact_reference(value: object, label: str, errors: list[str]) -> Path | None:
    if not _is_nonempty_str(value):
        errors.append(f"{label} must be a non-empty relative path")
        return None
    if "\0" in value:
        errors.append(f"{label} contains a NUL byte")
        return None
    path = Path(value)
    if path.is_absolute() or value.startswith("//") or ".." in path.parts:
        errors.append(f"{label} must be a relative path without '..': {value}")
        return None
    if not path.parts or path in (Path("."), Path("./")):
        errors.append(f"{label} must name a relative artifact file, not '.': {value}")
        return None
    return path


def _validate_run_identity(
    profile: object,
    run_id: object,
    commit: object,
    manifest_profiles: set[str],
    errors: list[str],
) -> tuple[str | None, re.Match[str] | None]:
    if profile not in manifest_profiles:
        errors.append(
            f"topology_profile must be one of {sorted(manifest_profiles)} "
            f"(found {profile!r})"
        )
        profile = None

    run_match = None
    if not _is_nonempty_str(run_id):
        errors.append("run_id must be a non-empty string")
    else:
        run_match = RUN_ID_RE.fullmatch(run_id)
        if run_match is None:
            errors.append(
                "run_id must match YYYY-MM-DDTHHMMSSZ-{3,5}-node-<shortsha> "
                f"(found {run_id!r})"
            )
        else:
            stamp = run_match.group("date") + run_match.group("time")
            try:
                datetime.strptime(stamp, "%Y-%m-%d%H%M%S")
            except ValueError:
                errors.append(
                    f"run_id timestamp must be a valid UTC date/time "
                    f"(found {run_match.group('date')}T{run_match.group('time')}Z)"
                )
            if profile is not None:
                run_profile = f"{run_match.group('profile')}-node"
                if run_profile != profile:
                    errors.append(
                        f"run_id profile {run_profile} does not match topology_profile {profile}"
                    )

    if not _is_nonempty_str(commit) or not COMMIT_RE.fullmatch(commit):
        errors.append("commit must be a 7-40 character lowercase hex SHA")
    elif run_match is not None and not commit.startswith(run_match.group("sha")):
        errors.append(
            f"commit {commit} does not match run_id short sha {run_match.group('sha')}"
        )
    return profile, run_match


def validate_run_record(
    record: object,
    manifest: dict | None = None,
    artifact_base: Path | None = None,
) -> dict:
    """Validate an offline evidence run record; never executes a scenario.

    Enforces the declared status vocabulary, run-id/profile/commit consistency,
    input hashes, per-row artifact references, explicit non-run/non-claim rows,
    and failure preservation (a record can never report overall pass while any
    row is fail or blocker).
    """
    manifest = manifest if manifest is not None else load_scenario_manifest()
    validate_scenario_manifest(manifest)
    scenario_profiles = {
        scenario["id"]: set(scenario["profiles"]) for scenario in manifest["scenarios"]
    }
    manifest_profiles = set(manifest["profiles"])

    if not isinstance(record, dict):
        raise LabError("invalid run record: expected a JSON object")
    errors: list[str] = []

    def require_string(container: dict, key: str, label: str) -> str | None:
        value = container.get(key)
        if not _is_nonempty_str(value):
            errors.append(f"{label} must be a non-empty string")
            return None
        return value

    if record.get("schema") != RUN_RECORD_SCHEMA:
        errors.append(
            f"schema must be {RUN_RECORD_SCHEMA} (found {record.get('schema')!r})"
        )

    profile = record.get("topology_profile")
    run_id = record.get("run_id")
    commit = record.get("commit")
    profile, run_match = _validate_run_identity(
        profile, run_id, commit, manifest_profiles, errors
    )

    host_facts = record.get("host_facts")
    if not isinstance(host_facts, dict):
        errors.append("host_facts must be an object")
    else:
        if not isinstance(host_facts.get("nested_kvm"), bool):
            errors.append("host_facts.nested_kvm must be a boolean (no inferred/nested claim)")
        require_string(host_facts, "kernel", "host_facts.kernel")
        require_string(host_facts, "cloud_hypervisor", "host_facts.cloud_hypervisor")

    inputs = record.get("inputs")
    if not isinstance(inputs, dict):
        errors.append("inputs must be an object")
    else:
        for name in ("base_image", "ch_binary", "kernel", "initramfs"):
            entry = inputs.get(name)
            if not isinstance(entry, dict):
                errors.append(f"inputs.{name} must be an object with path and sha256")
                continue
            require_string(entry, "path", f"inputs.{name}.path")
            digest = entry.get("sha256")
            if not _is_nonempty_str(digest) or not SHA256_RE.fullmatch(digest):
                errors.append(f"inputs.{name}.sha256 must be 64 lowercase hex characters")

    package_versions = record.get("package_versions")
    if not isinstance(package_versions, dict) or not package_versions:
        errors.append("package_versions must be a non-empty object")
    else:
        for package, version in package_versions.items():
            if not _is_nonempty_str(package) or not _is_nonempty_str(version):
                errors.append(
                    f"package_versions entry {package!r} must map a package name to a version string"
                )

    status_counts = {status: 0 for status in RUN_RECORD_STATUSES}
    row_ids: set[str] = set()
    artifact_refs: list[tuple[str, Path]] = []
    rows = record.get("rows")
    if not isinstance(rows, list) or not rows:
        errors.append("rows must be a non-empty list of scenario outcomes")
        rows = []
    for index, row in enumerate(rows):
        label = f"rows[{index}]"
        if not isinstance(row, dict):
            errors.append(f"{label} must be an object")
            continue
        row_id = row.get("id")
        if not isinstance(row_id, str) or not row_id:
            errors.append(f"{label}.id must be a non-empty string")
        elif row_id not in scenario_profiles:
            errors.append(f"{label}.id {row_id!r} is not in the declared scenario manifest")
        elif row_id in row_ids:
            errors.append(f"duplicate row id {row_id}")
        else:
            row_ids.add(row_id)
            label = row_id
            if profile is not None and profile not in scenario_profiles[row_id]:
                errors.append(
                    f"{label} is not declared for topology profile {profile} "
                    f"(declared: {sorted(scenario_profiles[row_id])})"
                )
        status = row.get("status")
        if status not in RUN_RECORD_STATUSES:
            errors.append(
                f"{label}.status must be one of {list(RUN_RECORD_STATUSES)} "
                f"(found {status!r})"
            )
        else:
            status_counts[status] += 1
        if status == "refusal":
            require_string(row, "refusal_code", f"{label}.refusal_code (required for refusal)")
        elif status == "fail":
            require_string(row, "failure_reason", f"{label}.failure_reason (required for fail)")
        elif status == "blocker":
            linked_issue = require_string(
                row, "linked_issue", f"{label}.linked_issue (required for blocker)"
            )
            if linked_issue is not None and not LINKED_ISSUE_RE.fullmatch(linked_issue):
                errors.append(
                    f"{label}.linked_issue must be a #issue number or GitHub issue URL"
                )
        artifacts = row.get("artifacts")
        if not isinstance(artifacts, list) or not artifacts:
            errors.append(f"{label}.artifacts must be a non-empty list of relative paths")
        else:
            for artifact_index, artifact in enumerate(artifacts):
                artifact_path = _validate_artifact_reference(
                    artifact, f"{label}.artifacts[{artifact_index}]", errors
                )
                if artifact_path is not None:
                    artifact_refs.append((f"{label}.artifacts[{artifact_index}]", artifact_path))

    not_run = record.get("not_run")
    not_run_ids: set[str] = set()
    if not isinstance(not_run, list):
        errors.append("not_run must be a list (use [] when every planned row ran)")
        not_run = []
    for index, entry in enumerate(not_run):
        label = f"not_run[{index}]"
        if not isinstance(entry, dict):
            errors.append(f"{label} must be an object with id and reason")
            continue
        entry_id = entry.get("id")
        if not isinstance(entry_id, str) or entry_id not in scenario_profiles:
            errors.append(f"{label}.id {entry_id!r} is not in the declared scenario manifest")
        elif entry_id in row_ids:
            errors.append(f"{label}.id {entry_id} is also present in rows")
        elif entry_id in not_run_ids:
            errors.append(f"duplicate not_run id {entry_id}")
        else:
            not_run_ids.add(entry_id)
            if profile is not None and profile not in scenario_profiles[entry_id]:
                errors.append(
                    f"{label}.id {entry_id} is not declared for topology profile {profile} "
                    f"(declared: {sorted(scenario_profiles[entry_id])})"
                )
        require_string(entry, "reason", f"{label}.reason")

    non_claims = record.get("non_claims")
    if (
        not isinstance(non_claims, list)
        or not non_claims
        or any(not _is_nonempty_str(item) for item in non_claims)
    ):
        errors.append("non_claims must be a non-empty list of explicit non-claim strings")

    overall_status = record.get("overall_status")
    if overall_status not in RUN_RECORD_OVERALL_STATUSES:
        errors.append(
            f"overall_status must be one of {list(RUN_RECORD_OVERALL_STATUSES)} "
            f"(found {overall_status!r})"
        )
    else:
        if status_counts["fail"]:
            expected_overall = "fail"
        elif status_counts["blocker"]:
            expected_overall = "blocker"
        else:
            expected_overall = "pass"
        if overall_status != expected_overall:
            errors.append(
                "failure preservation: overall_status must be "
                f"{expected_overall} for row status counts {status_counts}, "
                f"not {overall_status}"
            )

    if artifact_base is not None:
        base = Path(artifact_base).expanduser()
        if not base.is_dir():
            errors.append(f"artifact base is not a directory: {base}")
        else:
            resolved_base = base.resolve()
            for label, relative in artifact_refs:
                candidate = (resolved_base / relative).resolve()
                if candidate != resolved_base and resolved_base not in candidate.parents:
                    errors.append(f"{label} escapes artifact base: {relative}")
                elif not candidate.exists():
                    errors.append(f"{label} artifact does not exist: {relative}")

    if errors:
        raise LabError("invalid run record: " + "; ".join(errors))
    return {
        "run_id": run_id,
        "topology_profile": profile,
        "commit": commit,
        "overall_status": overall_status,
        "rows": len(rows),
        "status_counts": status_counts,
        "not_run": len(not_run),
        "artifacts": len(artifact_refs),
    }


def load_run_record(path: Path) -> dict:
    try:
        raw = Path(path).read_text(encoding="utf-8")
    except (OSError, ValueError) as error:
        raise LabError(f"cannot read run record {path}: {error}") from error
    try:
        record = _load_json_without_duplicate_keys(raw)
    except ValueError as error:
        raise LabError(f"cannot parse run record {path}: {error}") from error
    if not isinstance(record, dict):
        raise LabError(f"cannot parse run record {path}: expected a JSON object")
    return record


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
        f"free_gib={free_disk:.1f} required_gib={required_disk_gib} "
        f"path={observation.get('disk_path', 'unknown')}",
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
    if path.anchor != "/":
        raise LabError(f"refusing unsupported path anchor in lab root: {path}")
    current = Path("/")
    for part in path.parts[1:]:
        current = current / part
        if current.is_symlink():
            raise LabError(f"refusing path with symlink component: {current}")


def _dir_open_flags() -> int:
    return (
        os.O_RDONLY
        | getattr(os, "O_DIRECTORY", 0)
        | getattr(os, "O_NOFOLLOW", 0)
        | getattr(os, "O_CLOEXEC", 0)
    )


def _file_open_flags() -> int:
    # O_NONBLOCK keeps a FIFO/special leaf from blocking before fstat can reject
    # it as non-regular; regular-file reads are unaffected.
    return (
        os.O_RDONLY
        | getattr(os, "O_NOFOLLOW", 0)
        | getattr(os, "O_NONBLOCK", 0)
        | getattr(os, "O_CLOEXEC", 0)
    )


def _verify_safe_ancestor_fd(fd: int, path: Path) -> None:
    try:
        details = os.fstat(fd)
    except OSError as error:
        raise LabError(f"cannot inspect lab root parent {path}: {error}") from error
    if not stat.S_ISDIR(details.st_mode):
        raise LabError(f"lab root parent is not a directory: {path}")
    euid = os.geteuid()
    if details.st_uid not in (0, euid):
        raise LabError(
            f"unsafe lab root parent {path} is owned by uid {details.st_uid}; "
            f"expected root or euid {euid}"
        )
    mode = stat.S_IMODE(details.st_mode)
    if mode & 0o022 and not (mode & stat.S_ISVTX):
        raise LabError(
            f"unsafe lab root parent {path} is group/other writable without sticky bit "
            f"(mode {mode:04o})"
        )


def _verify_safe_bundle_dir_fd(fd: int, path: Path) -> None:
    try:
        details = os.fstat(fd)
    except OSError as error:
        raise LabError(f"cannot inspect run bundle dir {path}: {error}") from error
    if not stat.S_ISDIR(details.st_mode):
        raise LabError(f"run bundle dir is not a directory: {path}")
    euid = os.geteuid()
    if details.st_uid not in (0, euid):
        raise LabError(
            f"unsafe run bundle dir {path} is owned by uid {details.st_uid}; "
            f"expected root or euid {euid}"
        )
    mode = stat.S_IMODE(details.st_mode)
    if mode & 0o022 and not (mode & stat.S_ISVTX):
        raise LabError(
            f"unsafe run bundle dir {path} is group/other writable without sticky bit "
            f"(mode {mode:04o})"
        )


def _open_safe_parent_fd(parent: Path) -> int:
    if not parent.is_absolute():
        raise LabError(f"lab root parent must be absolute: {parent}")
    if any(part in (".", "..") for part in parent.parts):
        raise LabError(f"lab root parent must be normalised: {parent}")
    if parent.anchor != "/":
        raise LabError(f"Lab root parent has unsupported anchor: {parent}")
    flags = _dir_open_flags()
    fd = None
    try:
        try:
            fd = os.open("/", flags)
        except OSError as error:
            raise LabError(f"cannot open filesystem root for validation: {error}") from error
        current = Path("/")
        _verify_safe_ancestor_fd(fd, current)
        for part in parent.parts[1:]:
            current = current / part
            try:
                next_fd = os.open(part, flags, dir_fd=fd)
            except FileNotFoundError as error:
                raise LabError(
                    f"lab root parent directory does not exist: {current}"
                ) from error
            except OSError as error:
                if error.errno in (errno.ELOOP, errno.ENOTDIR):
                    raise LabError(
                        f"refusing path with symlink component: {current}"
                    ) from error
                raise LabError(
                    f"cannot open lab root parent {current}: {error}"
                ) from error
            try:
                _verify_safe_ancestor_fd(next_fd, current)
            except BaseException:
                os.close(next_fd)
                raise
            os.close(fd)
            fd = next_fd
        parent_fd = fd
        fd = None
        return parent_fd
    finally:
        if fd is not None:
            os.close(fd)


def _verify_owned_fd(
    details: os.stat_result,
    path: Path,
    label: str,
    expected_mode: int,
    *,
    directory: bool,
) -> None:
    if directory and not stat.S_ISDIR(details.st_mode):
        raise LabError(f"{label} is not a directory: {path}")
    if not directory and not stat.S_ISREG(details.st_mode):
        raise LabError(f"{label} is not a regular file: {path}")
    euid = os.geteuid()
    if details.st_uid != euid:
        raise LabError(
            f"{label} {path} is owned by uid {details.st_uid}, expected euid {euid}"
        )
    mode = stat.S_IMODE(details.st_mode)
    if mode != expected_mode:
        raise LabError(
            f"{label} {path} must have mode {expected_mode:04o} (found {mode:04o})"
        )
    if not directory and details.st_nlink != 1:
        raise LabError(f"{label} {path} must not be hard-linked")


def _read_fd_all(fd: int) -> bytes:
    chunks = []
    while True:
        chunk = os.read(fd, 65536)
        if not chunk:
            break
        chunks.append(chunk)
    return b"".join(chunks)


def _read_owned_file_at(
    root_fd: int,
    name: str,
    path: Path,
    label: str,
    *,
    missing_message: str,
) -> bytes:
    try:
        fd = os.open(name, _file_open_flags(), dir_fd=root_fd)
    except FileNotFoundError as error:
        raise LabError(f"{missing_message}: {path}") from error
    except OSError as error:
        if error.errno == errno.ELOOP:
            raise LabError(
                f"refusing {label} with symlink component: {path}"
            ) from error
        raise LabError(f"cannot inspect {label} {path}: {error}") from error
    try:
        details = os.fstat(fd)
        _verify_owned_fd(details, path, label, 0o600, directory=False)
        return _read_fd_all(fd)
    except OSError as error:
        raise LabError(f"cannot read {label} {path}: {error}") from error
    finally:
        os.close(fd)


class _LabRootHandle:
    def __init__(
        self,
        lab_root: Path,
        parent_fd: int,
        root_fd: int,
        root_stat: os.stat_result,
        state: dict,
    ):
        self.lab_root = lab_root
        self.parent_fd = parent_fd
        self.root_fd = root_fd
        self.root_stat = root_stat
        self.state = state

    def __enter__(self) -> "_LabRootHandle":
        return self

    def __exit__(self, exc_type, exc, tb) -> None:
        self.close()

    def close(self) -> None:
        if self.root_fd is not None:
            os.close(self.root_fd)
            self.root_fd = None
        if self.parent_fd is not None:
            os.close(self.parent_fd)
            self.parent_fd = None


def _validate_lab_root_path_shape(lab_root: Path) -> None:
    raw = os.fspath(lab_root)
    if raw.startswith("//"):
        raise LabError(f"refusing lab root with ambiguous '//' anchor: {lab_root}")
    _ensure_no_symlink_components(lab_root)
    if lab_root in DENIED_ROOTS:
        raise LabError(f"refusing insecure lab root: {lab_root}")
    if not SAFE_BASENAME.fullmatch(lab_root.name):
        raise LabError(
            f"lab root basename '{lab_root.name}' must match {SAFE_BASENAME.pattern}"
        )


def validate_new_lab_root_path(lab_root: Path) -> None:
    _validate_lab_root_path_shape(lab_root)
    if lab_root.exists() or lab_root.is_symlink():
        raise LabError(f"refusing to reuse existing lab root: {lab_root}")
    parent_fd = _open_safe_parent_fd(lab_root.parent)
    os.close(parent_fd)


def _state_path(lab_root: Path) -> Path:
    return lab_root / "lab-state.json"


def _owner_token_path(lab_root: Path) -> Path:
    return lab_root / OWNER_TOKEN_FILE


def _open_lab_root_handle(lab_root: Path) -> _LabRootHandle:
    """Open and validate the lab root/state/token via fd-relative operations."""
    _validate_lab_root_path_shape(lab_root)
    parent_fd = _open_safe_parent_fd(lab_root.parent)
    root_fd = None
    try:
        try:
            root_fd = os.open(lab_root.name, _dir_open_flags(), dir_fd=parent_fd)
        except FileNotFoundError as error:
            raise LabError(f"lab root is not an existing directory: {lab_root}") from error
        except OSError as error:
            if error.errno == errno.ELOOP:
                raise LabError(
                    f"refusing path with symlink component: {lab_root}"
                ) from error
            raise LabError(f"cannot open lab root directory {lab_root}: {error}") from error
        root_stat = os.fstat(root_fd)
        _verify_owned_fd(root_stat, lab_root, "lab root", 0o700, directory=True)

        state_file = _state_path(lab_root)
        raw_state = _read_owned_file_at(
            root_fd,
            "lab-state.json",
            state_file,
            "ownership marker",
            missing_message="missing harness ownership marker",
        )
        try:
            state = json.loads(raw_state.decode("utf-8"))
        except (UnicodeDecodeError, ValueError) as error:
            raise LabError(
                f"cannot parse ownership marker {state_file}: {error}"
            ) from error
        if not isinstance(state, dict):
            raise LabError(f"cannot parse ownership marker {state_file}: expected object")
        if state.get("schema") != "chv-nested-lab-state-v1":
            raise LabError(f"unsupported lab state schema: {state.get('schema')}")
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
        nonce = state.get("ownership_nonce")
        marker = state.get("marker")
        base_marker = expected["lab_marker"]
        if not isinstance(marker, str) or not marker.startswith(base_marker + ":"):
            raise LabError(f"lab state marker is not a harness ownership marker: {marker}")
        if not isinstance(nonce, str) or not OWNERSHIP_NONCE_RE.fullmatch(nonce):
            raise LabError("lab state lacks a valid per-render ownership nonce")
        if marker != f"{base_marker}:{nonce}":
            raise LabError("lab state marker is not bound to the render ownership nonce")
        token_file = _owner_token_path(lab_root)
        raw_token = _read_owned_file_at(
            root_fd,
            OWNER_TOKEN_FILE,
            token_file,
            "ownership token file",
            missing_message="missing lab ownership token file",
        )
        try:
            token = raw_token.decode("utf-8").strip()
        except UnicodeDecodeError as error:
            raise LabError(
                f"cannot read lab ownership token file {token_file}: {error}"
            ) from error
        if token != nonce:
            raise LabError("lab ownership token file does not match the render ownership nonce")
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
        inputs = state.get("inputs")
        if (
            not isinstance(inputs, dict)
            or not isinstance(inputs.get("ch_binary"), str)
            or not Path(inputs["ch_binary"]).is_absolute()
        ):
            raise LabError("lab state lacks a recorded cloud-hypervisor binary path")
        return _LabRootHandle(lab_root, parent_fd, root_fd, root_stat, state)
    except BaseException:
        if root_fd is not None:
            os.close(root_fd)
        os.close(parent_fd)
        raise


def load_lab_state(lab_root: Path) -> dict:
    """Load and validate a harness ownership marker before any mutation."""
    with _open_lab_root_handle(lab_root) as handle:
        return handle.state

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
# Offline run-bundle skeleton initializer
# ---------------------------------------------------------------------------
def _validate_new_run_bundle_dir(bundle_dir: Path | str) -> Path:
    try:
        raw = os.fspath(bundle_dir)
    except (TypeError, ValueError) as error:
        raise LabError(
            f"invalid bundle dir path {bundle_dir!r}: {error}"
        ) from error
    if not isinstance(raw, str) or not raw:
        raise LabError(f"bundle dir must be a non-empty filesystem path: {bundle_dir!r}")
    if "\0" in raw:
        raise LabError(f"bundle dir contains a NUL byte: {raw!r}")
    if raw.startswith("//"):
        raise LabError(f"refusing bundle dir with ambiguous '//' anchor: {raw}")
    if any(part in (".", "..") for part in raw.split("/")):
        raise LabError(
            f"bundle dir must be normalised without '.' or '..': {raw}"
        )
    try:
        path = Path(raw)
    except (TypeError, ValueError) as error:
        raise LabError(f"invalid bundle dir path {raw!r}: {error}") from error
    if not path.is_absolute():
        raise LabError(f"bundle dir must be absolute: {path}")
    _ensure_no_symlink_components(path)
    if path.name in ("", ".", ".."):
        raise LabError(f"bundle dir must name a directory below '/': {path}")
    if path.exists() or path.is_symlink():
        raise LabError(f"refusing to reuse existing bundle dir: {path}")
    if not path.parent.is_dir():
        raise LabError(
            f"bundle dir parent must exist as a directory: {path.parent}"
        )
    return path


def _write_all_fd(fd: int, data: bytes, path: Path) -> None:
    view = memoryview(data)
    while view:
        try:
            written = os.write(fd, view)
        except OSError as error:
            raise LabError(f"cannot write {path}: {error}") from error
        if written <= 0:
            raise LabError(f"cannot write {path}: short write")
        view = view[written:]


def init_run_bundle(
    profile: str,
    commit: str,
    run_id: str,
    bundle_dir: Path | str,
    manifest: dict | None = None,
) -> dict:
    """Initialize an offline run bundle containing a fail-closed record skeleton.

    Reads only the local topology/scenario manifest and writes only the fresh
    bundle directory through validated parent/bundle directory descriptors. It
    never constructs HostOps, runs subprocesses, reads host/installed CHV
    state, or makes a qualification/evidence claim.
    """
    manifest = manifest if manifest is not None else load_scenario_manifest()
    validate_scenario_manifest(manifest)
    if profile not in manifest["profiles"]:
        raise LabError(
            f"unknown scenario profile {profile!r} "
            f"(declared: {', '.join(manifest['profiles'])})"
        )
    build_topology(profile)

    identity_errors: list[str] = []
    profile, _ = _validate_run_identity(
        profile, run_id, commit, set(manifest["profiles"]), identity_errors
    )
    if identity_errors:
        raise LabError("; ".join(identity_errors))

    scenario_ids = [
        scenario["id"]
        for scenario in manifest["scenarios"]
        if profile in scenario["profiles"]
    ]
    if not scenario_ids:
        raise LabError(f"no scenarios are declared for topology profile {profile!r}")
    bundle = _validate_new_run_bundle_dir(bundle_dir)

    record_path = bundle / "run-record.json"
    artifacts_dir = bundle / "artifacts"
    record = {
        "schema": RUN_RECORD_SCHEMA,
        "run_id": run_id,
        "topology_profile": profile,
        "commit": commit,
        "host_facts": {
            "nested_kvm": None,
            "kernel": "",
            "cloud_hypervisor": "",
        },
        "inputs": {
            key: {"path": "", "sha256": ""}
            for key in ("base_image", "ch_binary", "kernel", "initramfs")
        },
        "package_versions": {},
        "rows": [],
        "not_run": [
            {"id": scenario_id, "reason": ""} for scenario_id in scenario_ids
        ],
        "non_claims": [],
        "overall_status": "PENDING",
    }
    serialized = (json.dumps(record, indent=2) + "\n").encode("utf-8")

    parent_fd: int | None = None
    bundle_fd: int | None = None
    artifacts_fd: int | None = None
    record_fd: int | None = None
    created_bundle = False
    created_artifacts = False
    created_record = False
    try:
        parent_fd = _open_safe_parent_fd(bundle.parent)
        try:
            existing = os.stat(
                bundle.name, dir_fd=parent_fd, follow_symlinks=False
            )
        except FileNotFoundError:
            existing = None
        except OSError as error:
            raise LabError(
                f"cannot inspect bundle dir destination {bundle}: {error}"
            ) from error
        if existing is not None:
            raise LabError(f"refusing to reuse existing bundle dir: {bundle}")
        try:
            os.mkdir(bundle.name, 0o700, dir_fd=parent_fd)
        except FileExistsError as error:
            raise LabError(
                f"refusing to reuse existing bundle dir: {bundle}"
            ) from error
        except OSError as error:
            raise LabError(f"cannot create run bundle dir {bundle}: {error}") from error
        created_bundle = True

        try:
            bundle_fd = os.open(bundle.name, _dir_open_flags(), dir_fd=parent_fd)
        except OSError as error:
            if error.errno == errno.ELOOP:
                raise LabError(
                    f"refusing path with symlink component: {bundle}"
                ) from error
            raise LabError(f"cannot open run bundle dir {bundle}: {error}") from error
        bundle_details = os.fstat(bundle_fd)
        if not stat.S_ISDIR(bundle_details.st_mode):
            raise LabError(f"run bundle path is not a directory: {bundle}")
        os.fchmod(bundle_fd, 0o700)

        try:
            os.mkdir("artifacts", 0o700, dir_fd=bundle_fd)
        except OSError as error:
            raise LabError(
                f"cannot create artifacts dir {artifacts_dir}: {error}"
            ) from error
        created_artifacts = True
        try:
            artifacts_fd = os.open("artifacts", _dir_open_flags(), dir_fd=bundle_fd)
        except OSError as error:
            raise LabError(
                f"cannot open artifacts dir {artifacts_dir}: {error}"
            ) from error
        artifacts_details = os.fstat(artifacts_fd)
        if not stat.S_ISDIR(artifacts_details.st_mode):
            raise LabError(f"artifacts path is not a directory: {artifacts_dir}")
        os.fchmod(artifacts_fd, 0o700)
        os.close(artifacts_fd)
        artifacts_fd = None

        record_flags = (
            os.O_WRONLY
            | os.O_CREAT
            | os.O_EXCL
            | getattr(os, "O_NOFOLLOW", 0)
            | getattr(os, "O_CLOEXEC", 0)
        )
        try:
            record_fd = os.open(
                "run-record.json", record_flags, 0o600, dir_fd=bundle_fd
            )
        except OSError as error:
            raise LabError(
                f"cannot create {record_path} exclusively: {error}"
            ) from error
        created_record = True
        try:
            os.fchmod(record_fd, 0o600)
            _write_all_fd(record_fd, serialized, record_path)
        finally:
            os.close(record_fd)
            record_fd = None
    except (LabError, OSError) as error:
        if created_record and bundle_fd is not None:
            try:
                os.unlink("run-record.json", dir_fd=bundle_fd)
            except OSError:
                pass
        if created_artifacts and bundle_fd is not None:
            try:
                os.rmdir("artifacts", dir_fd=bundle_fd)
            except OSError:
                pass
        if created_bundle and parent_fd is not None:
            try:
                os.rmdir(bundle.name, dir_fd=parent_fd)
            except OSError:
                pass
        if isinstance(error, LabError):
            raise
        raise LabError(f"cannot initialize run bundle {bundle}: {error}") from error
    finally:
        if record_fd is not None:
            os.close(record_fd)
        if artifacts_fd is not None:
            os.close(artifacts_fd)
        if bundle_fd is not None:
            os.close(bundle_fd)
        if parent_fd is not None:
            os.close(parent_fd)

    return {
        "schema": RUN_BUNDLE_INIT_SCHEMA,
        "mode": "offline-skeleton",
        "offline": True,
        "skeleton": True,
        "is_evidence": False,
        "bundle_dir": str(bundle),
        "record_path": str(record_path),
        "artifacts_path": str(artifacts_dir),
        "profile": profile,
        "commit": commit,
        "run_id": run_id,
        "not_run_count": len(scenario_ids),
    }


# ---------------------------------------------------------------------------
# Offline run-bundle sealing and integrity validation
# ---------------------------------------------------------------------------
def _validate_existing_run_bundle_dir(bundle_dir: Path | str) -> Path:
    try:
        raw = os.fspath(bundle_dir)
    except (TypeError, ValueError) as error:
        raise LabError(
            f"invalid bundle dir path {bundle_dir!r}: {error}"
        ) from error
    if not isinstance(raw, str) or not raw:
        raise LabError(f"bundle dir must be a non-empty filesystem path: {bundle_dir!r}")
    if "\0" in raw:
        raise LabError(f"bundle dir contains a NUL byte: {raw!r}")
    if raw.startswith("//"):
        raise LabError(f"refusing bundle dir with ambiguous '//' anchor: {raw}")
    if "//" in raw:
        raise LabError(f"bundle dir must be normalised without '//': {raw}")
    if raw != "/" and raw.endswith("/"):
        raise LabError(f"bundle dir must be normalised without a trailing '/': {raw}")
    if any(part in (".", "..") for part in raw.split("/")):
        raise LabError(
            f"bundle dir must be normalised without '.' or '..': {raw}"
        )
    try:
        path = Path(raw)
    except (TypeError, ValueError) as error:
        raise LabError(f"invalid bundle dir path {raw!r}: {error}") from error
    if not path.is_absolute():
        raise LabError(f"bundle dir must be absolute: {path}")
    _ensure_no_symlink_components(path)
    if path.name in ("", ".", ".."):
        raise LabError(f"bundle dir must name a directory below '/': {path}")
    return path


def _open_existing_run_bundle(bundle_dir: Path | str) -> tuple[Path, int, int]:
    path = _validate_existing_run_bundle_dir(bundle_dir)
    parent_fd = _open_safe_parent_fd(path.parent)
    bundle_fd: int | None = None
    try:
        try:
            existing = os.lstat(path.name, dir_fd=parent_fd)
        except FileNotFoundError as error:
            raise LabError(
                f"run bundle dir is not an existing directory: {path}"
            ) from error
        except OSError as error:
            raise LabError(f"cannot inspect run bundle dir {path}: {error}") from error
        if stat.S_ISLNK(existing.st_mode):
            raise LabError(f"refusing path with symlink component: {path}")
        if not stat.S_ISDIR(existing.st_mode):
            raise LabError(f"run bundle path is not a directory: {path}")
        try:
            bundle_fd = os.open(path.name, _dir_open_flags(), dir_fd=parent_fd)
        except OSError as error:
            if error.errno == errno.ELOOP:
                raise LabError(
                    f"refusing path with symlink component: {path}"
                ) from error
            raise LabError(f"cannot open run bundle dir {path}: {error}") from error
        _verify_safe_bundle_dir_fd(bundle_fd, path)
        return path, parent_fd, bundle_fd
    except BaseException:
        if bundle_fd is not None:
            os.close(bundle_fd)
        os.close(parent_fd)
        raise


def _open_bundle_regular_file(bundle_fd: int, relative: str, display: Path) -> int:
    parts = relative.split("/")
    current_fd = bundle_fd
    opened_dirs: list[int] = []
    try:
        for component in parts[:-1]:
            try:
                next_fd = os.open(component, _dir_open_flags(), dir_fd=current_fd)
            except FileNotFoundError as error:
                raise LabError(f"run bundle missing file: {display}") from error
            except OSError as error:
                if error.errno == errno.ELOOP:
                    raise LabError(
                        f"run bundle contains symlink: {display}"
                    ) from error
                if error.errno == errno.ENOTDIR:
                    raise LabError(
                        f"run bundle path component is not a directory: {display}"
                    ) from error
                raise LabError(f"cannot open run bundle path {display}: {error}") from error
            opened_dirs.append(next_fd)
            current_fd = next_fd
        try:
            fd = os.open(parts[-1], _file_open_flags(), dir_fd=current_fd)
        except FileNotFoundError as error:
            raise LabError(f"run bundle missing file: {display}") from error
        except OSError as error:
            if error.errno == errno.ELOOP:
                raise LabError(f"run bundle contains symlink: {display}") from error
            if error.errno == errno.EISDIR:
                raise LabError(
                    f"run bundle entry is not a regular file: {display}"
                ) from error
            raise LabError(f"cannot open run bundle file {display}: {error}") from error
        try:
            details = os.fstat(fd)
            if not stat.S_ISREG(details.st_mode):
                raise LabError(f"run bundle entry is not a regular file: {display}")
        except BaseException:
            os.close(fd)
            raise
        return fd
    finally:
        for dir_fd in opened_dirs:
            os.close(dir_fd)


def _read_fd_bytes(fd: int, label: str) -> bytes:
    chunks: list[bytes] = []
    while True:
        try:
            chunk = os.read(fd, 65536)
        except OSError as error:
            raise LabError(f"cannot read {label}: {error}") from error
        if not chunk:
            break
        chunks.append(chunk)
    return b"".join(chunks)


def _sha256_fd(fd: int, label: str) -> str:
    hasher = hashlib.sha256()
    while True:
        try:
            chunk = os.read(fd, 65536)
        except OSError as error:
            raise LabError(f"cannot read {label}: {error}") from error
        if not chunk:
            break
        hasher.update(chunk)
    return hasher.hexdigest()


def _load_bundle_run_record(bundle_fd: int, bundle: Path) -> tuple[dict, bytes]:
    record_path = bundle / "run-record.json"
    fd = _open_bundle_regular_file(bundle_fd, "run-record.json", record_path)
    try:
        raw = _read_fd_bytes(fd, f"run record {record_path}")
    finally:
        os.close(fd)
    try:
        text = raw.decode("utf-8")
    except UnicodeDecodeError as error:
        raise LabError(f"cannot read run record {record_path}: {error}") from error
    try:
        record = _load_json_without_duplicate_keys(text)
    except ValueError as error:
        raise LabError(f"cannot parse run record {record_path}: {error}") from error
    if not isinstance(record, dict):
        raise LabError(
            f"cannot parse run record {record_path}: expected a JSON object"
        )
    return record, raw


def _validate_relative_bundle_path(
    value: object, label: str, errors: list[str]
) -> str | None:
    """Validate a SHA256SUMS-safe relative path (no whitespace/control/backslash)."""
    if not isinstance(value, str) or not value:
        errors.append(f"{label} must be a non-empty relative path")
        return None
    try:
        value.encode("utf-8")
    except UnicodeEncodeError:
        errors.append(f"{label} must be valid UTF-8: {value!r}")
        return None
    if any(
        character.isspace()
        or ord(character) < 0x20
        or 0x7F <= ord(character) <= 0x9F
        or character == "\\"
        for character in value
    ):
        errors.append(
            f"{label} contains whitespace, control, or backslash characters: {value!r}"
        )
        return None
    if value.startswith("/"):
        errors.append(f"{label} must be a relative path: {value}")
        return None
    parts = value.split("/")
    if any(part in ("", ".", "..") for part in parts):
        errors.append(
            f"{label} must be a normalised relative path without empty, '.' or "
            f"'..' segments: {value}"
        )
        return None
    if value == SHA256SUMS_NAME:
        errors.append(
            f"{label} uses reserved bundle file name {SHA256SUMS_NAME}: {value}"
        )
        return None
    return value


def _expected_run_bundle_entries(record: dict) -> tuple[set[str], list[str]]:
    errors: list[str] = []
    artifacts: set[str] = set()
    rows = record.get("rows")
    if isinstance(rows, list):
        for row_index, row in enumerate(rows):
            if not isinstance(row, dict):
                continue
            row_artifacts = row.get("artifacts")
            if not isinstance(row_artifacts, list):
                continue
            for artifact_index, raw_artifact in enumerate(row_artifacts):
                label = f"rows[{row_index}].artifacts[{artifact_index}]"
                relative = _validate_relative_bundle_path(
                    raw_artifact, label, errors
                )
                if relative is None:
                    continue
                if relative == "artifacts":
                    errors.append(
                        f"{label} conflicts with required artifacts directory: {relative}"
                    )
                    continue
                artifacts.add(relative)
    expected = {"run-record.json"} | artifacts
    for relative in sorted(artifacts):
        parts = relative.split("/")
        for depth in range(1, len(parts)):
            parent = "/".join(parts[:depth])
            if parent in expected:
                errors.append(
                    f"artifact path {relative} conflicts with file path {parent}"
                )
    return expected, errors


def _bundle_shape_errors(
    bundle_fd: int,
    bundle: Path,
    expected_files: set[str],
    *,
    allow_sha256sums: bool,
) -> list[str]:
    errors: list[str] = []
    allowed_files = set(expected_files)
    if allow_sha256sums:
        allowed_files.add(SHA256SUMS_NAME)
    required_dirs = {"artifacts"}
    for relative in expected_files:
        parts = relative.split("/")
        for depth in range(1, len(parts)):
            required_dirs.add("/".join(parts[:depth]))
    for relative in sorted(expected_files & required_dirs):
        errors.append(
            f"run bundle path is both a regular file and a directory: {relative}"
        )
    found_files: set[str] = set()
    found_dirs: set[str] = set()

    def walk(directory_fd: int, prefix: str) -> None:
        try:
            names = sorted(os.listdir(directory_fd))
        except OSError as error:
            raise LabError(
                f"cannot list run bundle directory {bundle / prefix if prefix else bundle}: {error}"
            ) from error
        for name in names:
            relative = f"{prefix}/{name}" if prefix else name
            try:
                details = os.lstat(name, dir_fd=directory_fd)
            except OSError as error:
                raise LabError(
                    f"cannot inspect run bundle entry {bundle / relative}: {error}"
                ) from error
            mode = details.st_mode
            if stat.S_ISLNK(mode):
                errors.append(f"run bundle contains symlink: {relative}")
            elif stat.S_ISDIR(mode):
                found_dirs.add(relative)
                if relative in expected_files:
                    errors.append(
                        "run bundle expected regular file but found directory: "
                        f"{relative}"
                    )
                elif relative not in required_dirs:
                    errors.append(
                        f"run bundle contains unexpected directory: {relative}"
                    )
                else:
                    try:
                        child_fd = os.open(name, _dir_open_flags(), dir_fd=directory_fd)
                    except OSError as error:
                        if error.errno == errno.ELOOP:
                            errors.append(f"run bundle contains symlink: {relative}")
                        else:
                            raise LabError(
                                f"cannot open run bundle directory {bundle / relative}: {error}"
                            ) from error
                    else:
                        try:
                            walk(child_fd, relative)
                        finally:
                            os.close(child_fd)
            elif stat.S_ISREG(mode):
                found_files.add(relative)
                if relative not in allowed_files:
                    errors.append(f"run bundle contains unreferenced file: {relative}")
            else:
                errors.append(f"run bundle contains non-regular file: {relative}")

    walk(bundle_fd, "")
    for relative in sorted(required_dirs):
        if relative not in found_dirs:
            errors.append(f"run bundle missing required directory: {relative}")
    for relative in sorted(expected_files):
        if relative not in found_files:
            if relative == "run-record.json":
                errors.append("run bundle missing run-record.json")
            else:
                errors.append(
                    f"run bundle missing referenced artifact: {relative}"
                )
    return errors


def _refuse_existing_sha256sums(bundle_fd: int, sum_path: Path) -> None:
    try:
        os.lstat(SHA256SUMS_NAME, dir_fd=bundle_fd)
    except FileNotFoundError:
        return
    except OSError as error:
        raise LabError(f"cannot inspect {sum_path}: {error}") from error
    raise LabError(f"refusing to overwrite existing SHA256SUMS: {sum_path}")


def _require_sha256sums_regular(bundle_fd: int, sum_path: Path) -> None:
    try:
        details = os.lstat(SHA256SUMS_NAME, dir_fd=bundle_fd)
    except FileNotFoundError as error:
        raise LabError(f"run bundle missing SHA256SUMS: {sum_path}") from error
    except OSError as error:
        raise LabError(f"cannot inspect SHA256SUMS {sum_path}: {error}") from error
    if stat.S_ISLNK(details.st_mode):
        raise LabError(f"run bundle contains symlink: SHA256SUMS")
    if not stat.S_ISREG(details.st_mode):
        raise LabError(f"SHA256SUMS is not a regular file: {sum_path}")


def _hash_bundle_relative_file(bundle_fd: int, relative: str, bundle: Path) -> str:
    display = bundle / relative
    fd = _open_bundle_regular_file(bundle_fd, relative, display)
    try:
        return _sha256_fd(fd, f"run bundle file {display}")
    finally:
        os.close(fd)


def _parse_sha256sums(
    raw: bytes, expected_files: set[str], sum_path: Path
) -> dict[str, str]:
    try:
        text = raw.decode("utf-8")
    except UnicodeDecodeError as error:
        raise LabError(
            f"malformed SHA256SUMS {sum_path}: invalid UTF-8: {error}"
        ) from error
    if not text:
        raise LabError(f"malformed SHA256SUMS {sum_path}: file is empty")
    if not text.endswith("\n"):
        raise LabError(
            f"malformed SHA256SUMS {sum_path}: last line must end with a newline"
        )
    lines = text.split("\n")[:-1]
    parsed: dict[str, str] = {}
    errors: list[str] = []
    for number, line in enumerate(lines, 1):
        if line == "":
            errors.append(f"blank line at line {number}")
            continue
        match = SHA256SUMS_LINE_RE.fullmatch(line)
        if match is None:
            errors.append(f"malformed line {number}")
            continue
        digest = match.group("digest")
        relative = match.group("path")
        path_errors: list[str] = []
        safe_relative = _validate_relative_bundle_path(
            relative, f"line {number}", path_errors
        )
        if safe_relative is None:
            errors.extend(path_errors)
            continue
        if safe_relative in parsed:
            errors.append(f"duplicate entry for {safe_relative}")
            continue
        if safe_relative not in expected_files:
            errors.append(f"unknown entry {safe_relative}")
            continue
        parsed[safe_relative] = digest
    for relative in sorted(expected_files):
        if relative not in parsed:
            errors.append(f"missing entry for {relative}")
    if errors:
        raise LabError(
            f"invalid SHA256SUMS {sum_path}: " + "; ".join(errors)
        )
    return parsed


def _bundle_summary(
    schema: str,
    mode: str,
    bundle: Path,
    validation: dict,
    entry_count: int,
    sum_path: Path,
    sum_digest: str,
) -> dict:
    return {
        "schema": schema,
        "mode": mode,
        "offline": True,
        "is_evidence": False,
        "executes_scenarios": False,
        "host_access": False,
        "bundle_dir": str(bundle),
        "run_id": validation["run_id"],
        "profile": validation["topology_profile"],
        "topology_profile": validation["topology_profile"],
        "commit": validation["commit"],
        "overall_status": validation["overall_status"],
        "entry_count": entry_count,
        "sha256sums_path": str(sum_path),
        "sha256sums_sha256": sum_digest,
    }


def seal_run_bundle(
    bundle_dir: Path | str,
    manifest: dict | None = None,
) -> dict:
    """Seal an existing offline run bundle with a deterministic SHA256SUMS file.

    This is offline artifact-integrity preparation only. It never executes
    scenarios, accesses host state, invokes subprocesses/network, or creates
    qualification evidence, and it never overwrites an existing SHA256SUMS.
    """
    manifest = manifest if manifest is not None else load_scenario_manifest()
    validate_scenario_manifest(manifest)
    bundle, parent_fd, bundle_fd = _open_existing_run_bundle(bundle_dir)
    sum_path = bundle / SHA256SUMS_NAME
    try:
        _refuse_existing_sha256sums(bundle_fd, sum_path)
        record, record_raw = _load_bundle_run_record(bundle_fd, bundle)
        expected_files, path_errors = _expected_run_bundle_entries(record)
        if path_errors:
            raise LabError("invalid run bundle: " + "; ".join(path_errors))
        shape_errors = _bundle_shape_errors(
            bundle_fd, bundle, expected_files, allow_sha256sums=False
        )
        if shape_errors:
            raise LabError("invalid run bundle: " + "; ".join(shape_errors))
        validation = validate_run_record(
            record, manifest=manifest, artifact_base=bundle
        )
        entries = sorted(expected_files)
        record_digest = hashlib.sha256(record_raw).hexdigest()
        digests = {
            relative: (
                record_digest
                if relative == "run-record.json"
                else _hash_bundle_relative_file(bundle_fd, relative, bundle)
            )
            for relative in entries
        }
        content = "".join(
            f"{digests[relative]}  {relative}\n" for relative in entries
        )
        data = content.encode("utf-8")
        sum_digest = hashlib.sha256(data).hexdigest()
        flags = (
            os.O_WRONLY
            | os.O_CREAT
            | os.O_EXCL
            | getattr(os, "O_NOFOLLOW", 0)
            | getattr(os, "O_CLOEXEC", 0)
        )
        try:
            fd = os.open(SHA256SUMS_NAME, flags, 0o600, dir_fd=bundle_fd)
        except FileExistsError as error:
            raise LabError(
                f"refusing to overwrite existing SHA256SUMS: {sum_path}"
            ) from error
        except OSError as error:
            raise LabError(f"cannot create {sum_path} exclusively: {error}") from error
        try:
            try:
                os.fchmod(fd, 0o600)
                _write_all_fd(fd, data, sum_path)
            except BaseException as error:
                if fd is not None:
                    os.close(fd)
                    fd = None
                try:
                    os.unlink(SHA256SUMS_NAME, dir_fd=bundle_fd)
                except OSError:
                    pass
                if isinstance(error, LabError):
                    raise
                if isinstance(error, OSError):
                    raise LabError(f"cannot write {sum_path}: {error}") from error
                raise
        finally:
            if fd is not None:
                os.close(fd)
        return _bundle_summary(
            RUN_BUNDLE_SEAL_SCHEMA,
            "offline-seal",
            bundle,
            validation,
            len(entries),
            sum_path,
            sum_digest,
        )
    finally:
        os.close(bundle_fd)
        os.close(parent_fd)


def validate_run_bundle(
    bundle_dir: Path | str,
    manifest: dict | None = None,
) -> dict:
    """Verify an offline run bundle's file shape and SHA256SUMS fail closed.

    This is an offline artifact-integrity check only. It never executes
    scenarios, accesses host state, invokes subprocesses/network, or asserts
    any qualification/evidence/claim status.
    """
    manifest = manifest if manifest is not None else load_scenario_manifest()
    validate_scenario_manifest(manifest)
    bundle, parent_fd, bundle_fd = _open_existing_run_bundle(bundle_dir)
    sum_path = bundle / SHA256SUMS_NAME
    try:
        _require_sha256sums_regular(bundle_fd, sum_path)
        record, record_raw = _load_bundle_run_record(bundle_fd, bundle)
        expected_files, path_errors = _expected_run_bundle_entries(record)
        if path_errors:
            raise LabError("invalid run bundle: " + "; ".join(path_errors))
        shape_errors = _bundle_shape_errors(
            bundle_fd, bundle, expected_files, allow_sha256sums=True
        )
        if shape_errors:
            raise LabError("invalid run bundle: " + "; ".join(shape_errors))
        validation = validate_run_record(
            record, manifest=manifest, artifact_base=bundle
        )
        fd = _open_bundle_regular_file(bundle_fd, SHA256SUMS_NAME, sum_path)
        try:
            raw_sums = _read_fd_bytes(fd, f"SHA256SUMS {sum_path}")
        finally:
            os.close(fd)
        parsed = _parse_sha256sums(raw_sums, expected_files, sum_path)
        record_digest = hashlib.sha256(record_raw).hexdigest()
        for relative in sorted(parsed):
            if relative == "run-record.json":
                actual = record_digest
            else:
                actual = _hash_bundle_relative_file(bundle_fd, relative, bundle)
            if actual != parsed[relative]:
                raise LabError(
                    f"SHA-256 mismatch for {relative}: SHA256SUMS has "
                    f"{parsed[relative]}, computed {actual}"
                )
        sum_digest = hashlib.sha256(raw_sums).hexdigest()
        return _bundle_summary(
            RUN_BUNDLE_VALIDATE_SCHEMA,
            "offline-validate",
            bundle,
            validation,
            len(parsed),
            sum_path,
            sum_digest,
        )
    finally:
        os.close(bundle_fd)
        os.close(parent_fd)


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


def render_net_setup(topology: dict, lab_root: Path, ownership_nonce: str) -> str:
    management = next(net for net in topology["networks"] if net["name"] == "management")
    cidr = management["host_cidr"]
    owner_alias = f"chv-nested-lab:{ownership_nonce}"
    lines = [
        "#!/bin/bash",
        "set -euo pipefail",
        f"# Generated by {CREATED_BY} for {topology['profile']} (lab-only).",
        f"# Owned lab root: {lab_root}",
        "# Creates only lab-prefixed bridges/taps and one scoped management NAT rule.",
        "# Refuses to modify pre-existing links unless type and lab alias prove ownership.",
        "# It never changes the host primary NIC, default route, DNS, or /dev/kvm.",
        "",
        f"LAB_OWNER_ALIAS={_q(owner_alias)}",
        "",
        'if [ "$(cat /proc/sys/net/ipv4/ip_forward)" != "1" ]; then',
        '  echo "refusing: net.ipv4.ip_forward is not enabled; enable it explicitly per docs/labs/nested-lab.md" >&2',
        "  exit 1",
        "fi",
        "",
        "require_lab_link() {",
        '  local name="$1" kind="$2"',
        '  local details',
        '  if ! details="$(ip -d -j link show dev "$name" 2>/dev/null)"; then',
        '    echo "refusing: cannot inspect existing link $name; not mutating it" >&2',
        "    exit 1",
        "  fi",
        '  if ! printf \'%s\' "$details" | grep -Fq "\\"ifalias\\":\\"$LAB_OWNER_ALIAS\\"" \\',
        '    || ! printf \'%s\' "$details" | grep -Fq "\\"info_kind\\":\\"$kind\\""; then',
        '    echo "refusing: existing link $name is not a lab-owned $kind; not mutating it" >&2',
        "    exit 1",
        "  fi",
        "}",
        "ensure_bridge() {",
        '  local name="$1" address="$2"',
        '  if ip link show dev "$name" >/dev/null 2>&1; then',
        '    require_lab_link "$name" bridge',
        "  else",
        '    ip link add name "$name" type bridge',
        '    ip link set dev "$name" alias "$LAB_OWNER_ALIAS"',
        "  fi",
        '  ip addr replace "$address" dev "$name"',
        '  ip link set "$name" up',
        "}",
        "ensure_tap() {",
        '  local name="$1" bridge="$2"',
        '  if ip link show dev "$name" >/dev/null 2>&1; then',
        '    require_lab_link "$name" tun',
        "  else",
        '    ip tuntap add dev "$name" mode tap user root',
        '    ip link set dev "$name" alias "$LAB_OWNER_ALIAS"',
        "  fi",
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

    ownership_nonce = secrets.token_hex(32)
    marker = f"{topology['lab_marker']}:{ownership_nonce}"
    staging: Path | None = None
    try:
        staging = Path(
            tempfile.mkdtemp(
                prefix=f".{lab_root.name}.staging-",
                dir=str(lab_root.parent),
            )
        )
        os.chmod(staging, 0o700)

        for node in topology["nodes"]:
            node_dir = staging / node["name"]
            node_dir.mkdir(mode=0o700)
            _write_new_file(
                node_dir / "network-config",
                _render_network_config(topology, node),
                0o600,
            )
            _write_new_file(node_dir / "user-data", _render_user_data(pubkeys), 0o600)
            _write_new_file(node_dir / "meta-data", _render_meta_data(node), 0o600)

        _write_new_file(
            staging / "net-setup.sh",
            render_net_setup(topology, lab_root, ownership_nonce),
            0o755,
        )
        _write_new_file(
            staging / "prepare-disks.sh",
            render_prepare_disks(topology, lab_root, base_image),
            0o755,
        )
        _write_new_file(
            staging / "launch-nodes.sh",
            render_launch_nodes(topology, lab_root, ch_binary, kernel, initramfs),
            0o755,
        )
        _write_new_file(
            staging / "verify-nodes.sh",
            render_verify_nodes(topology, lab_root, lab_key),
            0o755,
        )

        management = next(net for net in topology["networks"] if net["name"] == "management")
        state = {
            "schema": topology["lab_state_schema"],
            "marker": marker,
            "ownership_nonce": ownership_nonce,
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
        _write_new_file(
            _owner_token_path(staging),
            ownership_nonce + "\n",
            0o600,
        )
        _write_new_file(
            _state_path(staging),
            json.dumps(state, indent=2) + "\n",
            0o600,
        )
        validate_new_lab_root_path(lab_root)
        os.rename(staging, lab_root)
        staging = None
    except LabError:
        if staging is not None:
            shutil.rmtree(staging, ignore_errors=True)
        raise
    except OSError as error:
        if staging is not None:
            shutil.rmtree(staging, ignore_errors=True)
        raise LabError(f"cannot render lab root {lab_root}: {error}") from error
    return state


# ---------------------------------------------------------------------------
# Live host operations (never invoked by offline tests)
# ---------------------------------------------------------------------------
def _verify_dir_entry_matches(
    parent_fd: int,
    name: str,
    expected_stat: os.stat_result,
    label: Path,
) -> None:
    try:
        current = os.stat(name, dir_fd=parent_fd, follow_symlinks=False)
    except OSError as error:
        raise LabError(f"cannot verify {label} before deletion: {error}") from error
    if stat.S_ISLNK(current.st_mode) or (
        current.st_dev,
        current.st_ino,
    ) != (expected_stat.st_dev, expected_stat.st_ino):
        raise LabError(
            f"refusing to remove {label}: directory identity changed before deletion"
        )


def _remove_directory_contents_at(root_fd: int, root_dev: int, label: Path) -> None:
    try:
        entries = list(os.scandir(root_fd))
    except OSError as error:
        raise LabError(f"cannot enumerate {label} for deletion: {error}") from error
    for entry in entries:
        name = entry.name
        try:
            details = os.stat(name, dir_fd=root_fd, follow_symlinks=False)
        except OSError as error:
            raise LabError(
                f"cannot inspect {label.name}/{name} during deletion: {error}"
            ) from error
        if stat.S_ISDIR(details.st_mode):
            if details.st_dev != root_dev:
                raise LabError(
                    f"refusing to cross filesystem boundary inside {label}: {name}"
                )
            child_fd = None
            try:
                try:
                    child_fd = os.open(name, _dir_open_flags(), dir_fd=root_fd)
                except OSError as error:
                    raise LabError(
                        f"cannot open directory {label.name}/{name} for deletion: {error}"
                    ) from error
                child_stat = os.fstat(child_fd)
                if (
                    not stat.S_ISDIR(child_stat.st_mode)
                    or (child_stat.st_dev, child_stat.st_ino)
                    != (details.st_dev, details.st_ino)
                ):
                    raise LabError(
                        f"refusing to delete {label.name}/{name}: directory identity changed"
                    )
                _remove_directory_contents_at(
                    child_fd, root_dev, label / name
                )
                _verify_dir_entry_matches(
                    root_fd, name, child_stat, label / name
                )
                os.rmdir(name, dir_fd=root_fd)
            except OSError as error:
                raise LabError(
                    f"cannot remove directory {label.name}/{name}: {error}"
                ) from error
            finally:
                if child_fd is not None:
                    os.close(child_fd)
        else:
            try:
                os.unlink(name, dir_fd=root_fd)
            except OSError as error:
                raise LabError(
                    f"cannot remove {label.name}/{name}: {error}"
                ) from error


def _remove_lab_root_fd_relative(
    parent_fd: int,
    root_fd: int,
    expected_stat: os.stat_result,
    lab_root: Path,
) -> None:
    _verify_dir_entry_matches(parent_fd, lab_root.name, expected_stat, lab_root)
    _remove_directory_contents_at(root_fd, expected_stat.st_dev, lab_root)
    _verify_dir_entry_matches(parent_fd, lab_root.name, expected_stat, lab_root)
    try:
        os.rmdir(lab_root.name, dir_fd=parent_fd)
    except OSError as error:
        raise LabError(f"cannot remove lab root {lab_root}: {error}") from error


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
        except (FileNotFoundError, ProcessLookupError):
            return None
        except OSError as error:
            raise LabError(f"cannot inspect command line for pid {pid}: {error}") from error
        parts = [part.decode("utf-8", "replace") for part in raw.split(b"\0") if part]
        return parts or None

    def process_exe(self, pid: int) -> str | None:
        try:
            return os.readlink(f"/proc/{pid}/exe")
        except (FileNotFoundError, ProcessLookupError):
            return None
        except OSError as error:
            raise LabError(f"cannot inspect executable for pid {pid}: {error}") from error

    def process_start_time(self, pid: int) -> str | None:
        try:
            stat_text = Path(f"/proc/{pid}/stat").read_text(encoding="utf-8")
        except (FileNotFoundError, ProcessLookupError):
            return None
        except OSError as error:
            raise LabError(f"cannot inspect process identity for pid {pid}: {error}") from error
        close_paren = stat_text.rfind(")")
        if close_paren == -1:
            raise LabError(f"cannot parse process identity for pid {pid}")
        fields = stat_text[close_paren + 1 :].split()
        if len(fields) < 20:
            raise LabError(f"cannot parse process identity for pid {pid}")
        state = fields[0]
        if state == "Z":
            return None
        start_time = fields[19]
        if not start_time.isdigit():
            raise LabError(f"cannot parse process start time for pid {pid}")
        return start_time

    def open_pidfd(self, pid: int) -> int | None:
        if not hasattr(signal, "pidfd_send_signal"):
            return None
        opener = getattr(os, "pidfd_open", None)
        if opener is None:
            return None
        try:
            return opener(pid, 0)
        except ProcessLookupError:
            return None
        except OSError as error:
            if error.errno in (errno.ENOSYS, errno.EINVAL):
                return None
            raise LabError(f"cannot open pidfd for pid {pid}: {error}") from error

    def close_pidfd(self, fd: int) -> None:
        try:
            os.close(fd)
        except OSError as error:
            raise LabError(f"cannot close pidfd {fd}: {error}") from error

    def kill(self, pid: int, sig: int, pidfd: int | None = None) -> None:
        try:
            if pidfd is not None:
                signal.pidfd_send_signal(pidfd, sig)
            else:
                os.kill(pid, sig)
        except ProcessLookupError:
            return
        except OSError as error:
            raise LabError(f"failed to send signal {sig} to pid {pid}: {error}") from error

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

    def remove_tree(
        self,
        path: Path,
        parent_fd: int | None = None,
        root_fd: int | None = None,
        expected_stat: os.stat_result | None = None,
    ) -> None:
        if parent_fd is None or root_fd is None or expected_stat is None:
            raise LabError(
                f"refusing path-based lab root deletion for {path}; "
                "fd-relative validated identity required"
            )
        _remove_lab_root_fd_relative(parent_fd, root_fd, expected_stat, path)


def collect_host_observation(ops: HostOps, ch_binary: Path, lab_root: Path) -> dict:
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

    disk_target = lab_root.parent
    free_disk_gib = 0.0
    try:
        usage = os.statvfs(disk_target)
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
        "disk_path": str(disk_target),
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
    observation = collect_host_observation(
        ops, ch_binary.expanduser().resolve(), lab_root
    )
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
def _recorded_ch_binary(state: dict) -> str:
    inputs = state.get("inputs")
    if not isinstance(inputs, dict):
        raise LabError("lab state lacks recorded inputs")
    value = inputs.get("ch_binary")
    if not isinstance(value, str) or not Path(value).is_absolute():
        raise LabError("lab state lacks an absolute recorded cloud-hypervisor binary path")
    return value


def _disk_argument_matches(cmdline: list[str], disk_path: str) -> bool:
    expected = f"path={disk_path}"
    for index, arg in enumerate(cmdline):
        value = None
        if arg == "--disk" and index + 1 < len(cmdline):
            value = cmdline[index + 1]
        elif arg.startswith("--disk="):
            value = arg.split("=", 1)[1]
        if value is None:
            continue
        if value == expected or value.startswith(expected + ","):
            return True
    return False


def _read_process_identity(ops: HostOps, pid: int) -> dict:
    start_time = ops.process_start_time(pid)
    if start_time is None:
        cmdline = ops.process_cmdline(pid)
        if cmdline:
            return {
                "status": "unresolved",
                "start_time": None,
                "cmdline": cmdline,
                "detail": f"pid {pid} has a live command line but no readable start time",
            }
        return {"status": "dead", "start_time": None, "cmdline": None}
    cmdline = ops.process_cmdline(pid)
    if not cmdline:
        if ops.process_start_time(pid) is None:
            return {"status": "dead", "start_time": None, "cmdline": None}
        return {
            "status": "unresolved",
            "start_time": start_time,
            "cmdline": None,
            "detail": f"pid {pid} is live but its command line cannot be read",
        }
    exe = ops.process_exe(pid)
    return {
        "status": "live",
        "start_time": start_time,
        "cmdline": cmdline,
        "exe": exe,
    }


def _exe_matches_recorded(exe: str | None, recorded_binary: str) -> bool:
    if not isinstance(exe, str) or not exe or exe.endswith(" (deleted)"):
        return False
    try:
        exe_path = Path(exe)
        recorded_path = Path(recorded_binary)
        if not exe_path.is_absolute() or not recorded_path.is_absolute():
            return False
        if os.path.realpath(exe_path) != os.path.realpath(recorded_path):
            return False
        exe_stat = os.stat(exe_path)
        recorded_stat = os.stat(recorded_path)
    except OSError:
        return False
    return (
        stat.S_ISREG(exe_stat.st_mode)
        and stat.S_ISREG(recorded_stat.st_mode)
        and (exe_stat.st_dev, exe_stat.st_ino)
        == (recorded_stat.st_dev, recorded_stat.st_ino)
    )


def _inspect_node_pid(state: dict, node: dict, ops: HostOps) -> dict:
    lab_root = Path(state["lab_root"])
    pid_file = lab_root / node["pid_file"]
    if not pid_file.exists() and not pid_file.is_symlink():
        return {"status": "absent", "detail": "pid file absent"}
    if pid_file.is_symlink() or not pid_file.is_file():
        return {
            "status": "unresolved",
            "detail": f"pid file is not a regular file: {pid_file}",
        }
    try:
        pid = int(pid_file.read_text(encoding="utf-8").strip())
    except (OSError, ValueError):
        return {
            "status": "unresolved",
            "detail": f"pid file unreadable or invalid for {node['name']}",
        }
    if pid <= 1:
        return {
            "status": "unresolved",
            "detail": f"refusing invalid pid {pid} for {node['name']}",
        }
    identity = _read_process_identity(ops, pid)
    if identity["status"] == "dead":
        return {
            "status": "dead",
            "pid": pid,
            "detail": f"pid {pid} not running (stale pid file)",
        }
    if identity["status"] == "unresolved":
        return {
            "status": "unresolved",
            "pid": pid,
            "start_time": identity.get("start_time"),
            "detail": (
                f"pid {pid} is not provably dead or foreign for {node['name']} "
                f"(not this lab's cloud-hypervisor; not killed): {identity['detail']}"
            ),
        }
    cmdline = identity["cmdline"]
    recorded_binary = _recorded_ch_binary(state)
    if cmdline[0] != recorded_binary:
        return {
            "status": "unresolved",
            "pid": pid,
            "start_time": identity["start_time"],
            "cmdline": cmdline,
            "detail": (
                f"pid {pid} is not this lab's cloud-hypervisor "
                f"(recorded executable mismatch; not killed)"
            ),
        }
    exe = identity.get("exe")
    if not _exe_matches_recorded(exe, recorded_binary):
        reason = (
            "executable identity could not be verified"
            if exe is None
            else "executable identity mismatch"
        )
        return {
            "status": "unresolved",
            "pid": pid,
            "start_time": identity["start_time"],
            "cmdline": cmdline,
            "exe": exe,
            "detail": (
                f"pid {pid} is not this lab's cloud-hypervisor "
                f"({reason}; not killed)"
            ),
        }
    disk_path = str(lab_root / node["disk_file"])
    if not _disk_argument_matches(cmdline, disk_path):
        return {
            "status": "unresolved",
            "pid": pid,
            "start_time": identity["start_time"],
            "cmdline": cmdline,
            "detail": (
                f"pid {pid} is not this lab's cloud-hypervisor "
                f"(exact disk argument mismatch; not killed)"
            ),
        }
    return {
        "status": "owned",
        "pid": pid,
        "start_time": identity["start_time"],
        "cmdline": cmdline,
        "exe": exe,
        "detail": "owned",
    }


def _owned_pid_for_node(state: dict, node: dict, ops: HostOps) -> tuple[int | None, str]:
    info = _inspect_node_pid(state, node, ops)
    if info["status"] == "owned":
        return info["pid"], "owned"
    return None, info["detail"]


def _identity_is_same_owned(
    identity: dict,
    start_time: str,
    cmdline: list[str],
    exe: str | None,
    recorded_binary: str,
) -> bool:
    return (
        identity.get("status") == "live"
        and identity.get("start_time") == start_time
        and identity.get("cmdline") == cmdline
        and identity.get("exe") == exe
        and _exe_matches_recorded(identity.get("exe"), recorded_binary)
    )


def _identity_gone_or_reused(identity: dict, expected_start_time: str) -> bool:
    if identity.get("status") == "dead":
        return True
    current_start = identity.get("start_time")
    return current_start is not None and current_start != expected_start_time


def _wait_for_process_exit(
    ops: HostOps,
    pid: int,
    expected_start_time: str,
    attempts: int,
    delay: float,
) -> bool:
    for attempt in range(attempts):
        identity = _read_process_identity(ops, pid)
        if _identity_gone_or_reused(identity, expected_start_time):
            return True
        if attempt + 1 < attempts:
            ops.sleep(delay)
    return False


def _stop_owned_process(state: dict, node: dict, info: dict, ops: HostOps) -> str:
    recorded_binary = _recorded_ch_binary(state)
    pid = int(info["pid"])
    expected_start_time = str(info["start_time"])
    expected_cmdline = list(info["cmdline"])
    expected_exe = info.get("exe")
    pidfd = ops.open_pidfd(pid)
    try:
        identity = _read_process_identity(ops, pid)
        if _identity_gone_or_reused(identity, expected_start_time):
            return f"stopped {node['name']} pid {pid} (already exited)"
        if not _identity_is_same_owned(
            identity,
            expected_start_time,
            expected_cmdline,
            expected_exe,
            recorded_binary,
        ):
            raise LabError(
                f"refusing to signal pid {pid} for {node['name']}: "
                "process identity changed before SIGTERM"
            )
        ops.kill(pid, signal.SIGTERM, pidfd=pidfd)
        stopped = _wait_for_process_exit(
            ops, pid, expected_start_time, attempts=15, delay=1.0
        )
        if not stopped:
            identity = _read_process_identity(ops, pid)
            if _identity_gone_or_reused(identity, expected_start_time):
                stopped = True
            elif _identity_is_same_owned(
                identity,
                expected_start_time,
                expected_cmdline,
                expected_exe,
                recorded_binary,
            ):
                # Revalidate immediately before the escalation signal so a
                # reused PID can never be killed.
                ops.kill(pid, signal.SIGKILL, pidfd=pidfd)
                stopped = _wait_for_process_exit(
                    ops, pid, expected_start_time, attempts=15, delay=0.2
                )
            else:
                raise LabError(
                    f"refusing to send SIGKILL to pid {pid} for {node['name']}: "
                    "ownership could not be revalidated"
                )
        if not stopped:
            identity = _read_process_identity(ops, pid)
            if _identity_gone_or_reused(identity, expected_start_time):
                stopped = True
            elif _identity_is_same_owned(
                identity,
                expected_start_time,
                expected_cmdline,
                expected_exe,
                recorded_binary,
            ):
                raise LabError(
                    f"pid {pid} for {node['name']} is still running after SIGKILL; "
                    "not reporting stopped"
                )
            else:
                raise LabError(
                    f"refusing to report stopped for pid {pid} ({node['name']}): "
                    "process absence could not be verified"
                )
        return f"stopped {node['name']} pid {pid}"
    finally:
        if pidfd is not None:
            ops.close_pidfd(pidfd)


def _require_current_state(state: dict) -> Path:
    lab_root_value = state.get("lab_root") if isinstance(state, dict) else None
    if not isinstance(lab_root_value, str) or not Path(lab_root_value).is_absolute():
        raise LabError("lab state has no absolute lab_root")
    lab_root = Path(lab_root_value)
    _validate_lab_root_path_shape(lab_root)
    if not lab_root.exists() and not lab_root.is_symlink():
        raise LabError(f"lab root disappeared before operation: {lab_root}")
    disk_state = load_lab_state(lab_root)
    if disk_state != state:
        raise LabError(
            "lab ownership state on disk no longer matches the loaded lab state; refusing to touch it"
        )
    return lab_root


def deprovision_actions(state: dict, ops: HostOps) -> list[str]:
    """Compute a read-only deprovision plan without mutating anything."""
    actions: list[str] = []
    for node in state["topology"]["nodes"]:
        info = _inspect_node_pid(state, node, ops)
        if info["status"] != "owned":
            actions.append(f"skip stop {node['name']}: {info['detail']}")
        else:
            actions.append(
                f"stop {node['name']} pid {info['pid']} "
                "(recorded cloud-hypervisor for exact lab disk)"
            )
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
    _require_current_state(state)
    if not execute:
        return deprovision_actions(state, ops)
    actions: list[str] = []
    inspections = [
        (node, _inspect_node_pid(state, node, ops))
        for node in state["topology"]["nodes"]
    ]
    unresolved = [
        f"{node['name']}: {info['detail']}"
        for node, info in inspections
        if info["status"] == "unresolved"
    ]
    if unresolved:
        raise LabError(
            "refusing deprovision while recorded PID ownership is unresolved: "
            + "; ".join(unresolved)
        )
    for node, info in inspections:
        if info["status"] == "owned":
            actions.append(_stop_owned_process(state, node, info, ops))
        elif info["status"] == "dead":
            actions.append(f"skip stop {node['name']}: {info['detail']}")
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
        info = _inspect_node_pid(state, node, ops)
        if info["status"] == "owned":
            residuals.append(
                f"lab VMM still running for {node['name']} pid {info['pid']}"
            )
        elif info["status"] == "unresolved":
            residuals.append(
                f"unresolved live PID for {node['name']}: {info['detail']}"
            )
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
    if execute and ops.euid() != 0:
        raise LabError("cleanup --execute must run as root")
    lab_root = _require_current_state(state)
    if not execute:
        return deprovision_actions(state, ops) + [f"remove lab root {lab_root}"]
    actions = execute_deprovision(state, ops, execute=True)
    residuals = cleanup_residuals(state, ops)
    if residuals:
        raise LabError(
            "refusing to remove lab root while owned resources remain: "
            + "; ".join(residuals)
        )
    # Hold an O_DIRECTORY|O_NOFOLLOW descriptor for the validated root and its
    # parent, revalidate the state/token through the root fd, and delete
    # fd-relatively so a path swap cannot redirect recursive deletion.
    with _open_lab_root_handle(lab_root) as handle:
        if handle.state != state:
            raise LabError(
                "lab ownership state on disk no longer matches the loaded lab state; refusing to touch it"
            )
        ops.remove_tree(
            lab_root,
            parent_fd=handle.parent_fd,
            root_fd=handle.root_fd,
            expected_stat=handle.root_stat,
        )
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


def _print_run_bundle_summary(summary: dict) -> None:
    print("run-bundle initialized as an offline skeleton only (NOT evidence):")
    print(f"  bundle_dir={summary['bundle_dir']}")
    print(f"  record={summary['record_path']}")
    print(f"  artifacts={summary['artifacts_path']}")
    print(
        f"  profile={summary['profile']} commit={summary['commit']} "
        f"run_id={summary['run_id']} not_run={summary['not_run_count']}"
    )
    print(
        "  validation must fail until filled: validate-run-record rejects this skeleton"
    )


def _print_run_bundle_seal_summary(summary: dict) -> None:
    print("run-bundle sealed offline (offline integrity prep only; NOT evidence):")
    print(f"  bundle_dir={summary['bundle_dir']}")
    print(
        f"  run_id={summary['run_id']} profile={summary['profile']} "
        f"commit={summary['commit']} overall={summary['overall_status']}"
    )
    print(
        f"  entries={summary['entry_count']} "
        f"sha256sums={summary['sha256sums_path']} "
        f"sha256={summary['sha256sums_sha256']}"
    )
    print("  no scenario execution, host access, or qualification/claim change")


def _print_run_bundle_validate_summary(summary: dict) -> None:
    print("run-bundle ok (offline integrity check only; NOT evidence):")
    print(f"  bundle_dir={summary['bundle_dir']}")
    print(
        f"  run_id={summary['run_id']} profile={summary['profile']} "
        f"commit={summary['commit']} overall={summary['overall_status']}"
    )
    print(
        f"  entries={summary['entry_count']} "
        f"sha256sums={summary['sha256sums_path']} "
        f"sha256={summary['sha256sums_sha256']}"
    )
    print("  offline only: no scenario execution, host access, or claim change")


def _print_scenario_plan(plan: dict) -> None:
    profile = plan["profile"]
    totals = profile["totals"]
    print(
        "scenario-plan: offline dry-run (no host access, no scenario execution)"
    )
    print(
        f"profile={profile['name']} control_plane={profile['control_plane_node']} "
        f"enrolled_agents={','.join(profile['agent_nodes'])} "
        f"vcpus={totals['vcpus']} memory_gb={totals['memory_gb']} "
        f"disk_gb={totals['disk_gb']}"
    )
    print("profile prerequisites:")
    for item in plan["profile_prerequisites"]:
        print(f"  - {item}")
    print(f"scenarios={len(plan['scenarios'])}")
    for scenario in plan["scenarios"]:
        print(
            f"scenario {scenario['id']} (spec: {scenario['spec']}; "
            f"profiles: {', '.join(scenario['profiles'])})"
        )
        print(f"  assertion: {scenario['assertion']}")
        print("  required prerequisites:")
        for item in scenario["prerequisites"]:
            print(f"    - {item}")
        print("  forbidden outcomes:")
        for item in scenario["forbidden_outcomes"]:
            print(f"    - {item}")
        print("  expected evidence/artifacts:")
        for item in scenario["expected_evidence"]:
            print(f"    - {item}")
        print("  stop conditions:")
        for item in scenario["stop_conditions"]:
            print(f"    - {item}")
    print("global stop conditions:")
    for item in plan["global_stop_conditions"]:
        print(f"  - {item}")
    run_validation = plan["run_record_validation"]
    print(
        f"run-record validation: schema={run_validation['schema']} "
        f"run_id_format={run_validation['run_id_format']}"
    )
    print("non-claims:")
    for item in plan["non_claims"]:
        print(f"  - {item}")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Repeatable nested-virt multi-node lab harness (#480; code/test-only, no qualification claim)"
    )
    subparsers = parser.add_subparsers(dest="command", required=True)

    topology_parser = subparsers.add_parser("topology", help="print the topology definition")
    _add_topology_args(topology_parser)
    topology_parser.add_argument("--json", action="store_true", help="emit JSON")

    scenarios_parser = subparsers.add_parser(
        "validate-scenarios",
        help="validate the declared offline scenario manifest (no host access)",
    )
    scenarios_parser.add_argument("--manifest", type=Path, default=SCENARIO_MANIFEST_PATH)
    scenarios_parser.add_argument("--json", action="store_true", help="emit JSON")

    scenario_plan_parser = subparsers.add_parser(
        "scenario-plan",
        aliases=["scenario-dry-run"],
        help="offline dry-run plan for declared scenarios (no host access, no execution)",
    )
    scenario_plan_parser.add_argument("--profile", required=True, help="topology profile (3-node or 5-node)")
    scenario_plan_parser.add_argument(
        "--scenario",
        action="append",
        dest="scenarios",
        metavar="ID",
        help="declared scenario ID to plan (repeatable or comma-separated; default: all rows for profile)",
    )
    scenario_plan_parser.add_argument(
        "--all",
        action="store_true",
        help="explicitly plan every scenario declared for the profile",
    )
    scenario_plan_parser.add_argument("--manifest", type=Path, default=SCENARIO_MANIFEST_PATH)
    scenario_plan_parser.add_argument("--json", action="store_true", help="emit JSON")

    run_bundle_parser = subparsers.add_parser(
        "init-run-bundle",
        help="initialize an offline fail-closed run-record skeleton (no host access, not evidence)",
    )
    run_bundle_parser.add_argument(
        "--profile", required=True, help="topology profile (3-node or 5-node)"
    )
    run_bundle_parser.add_argument(
        "--commit", required=True, help="7-40 character lowercase hex commit SHA"
    )
    run_bundle_parser.add_argument(
        "--run-id",
        required=True,
        help="run id matching YYYY-MM-DDTHHMMSSZ-{3,5}-node-<shortsha>",
    )
    run_bundle_parser.add_argument(
        "--bundle-dir",
        required=True,
        help="fresh absolute directory path for the run bundle",
    )
    run_bundle_parser.add_argument(
        "--manifest", type=Path, default=SCENARIO_MANIFEST_PATH
    )
    run_bundle_parser.add_argument("--json", action="store_true", help="emit JSON")

    seal_bundle_parser = subparsers.add_parser(
        "seal-run-bundle",
        help="seal an existing offline run bundle with SHA256SUMS (no host access, not evidence)",
    )
    seal_bundle_parser.add_argument(
        "--bundle-dir",
        required=True,
        help="existing absolute run bundle directory",
    )
    seal_bundle_parser.add_argument(
        "--manifest", type=Path, default=SCENARIO_MANIFEST_PATH
    )
    seal_bundle_parser.add_argument("--json", action="store_true", help="emit JSON")

    validate_bundle_parser = subparsers.add_parser(
        "validate-run-bundle",
        help="validate an offline run bundle and SHA256SUMS (no host access, not evidence)",
    )
    validate_bundle_parser.add_argument(
        "--bundle-dir",
        required=True,
        help="existing absolute run bundle directory",
    )
    validate_bundle_parser.add_argument(
        "--manifest", type=Path, default=SCENARIO_MANIFEST_PATH
    )
    validate_bundle_parser.add_argument("--json", action="store_true", help="emit JSON")

    run_record_parser = subparsers.add_parser(
        "validate-run-record",
        help="validate an offline evidence run record (no scenario execution)",
    )
    run_record_parser.add_argument("--record", required=True, type=Path)
    run_record_parser.add_argument("--manifest", type=Path)
    run_record_parser.add_argument(
        "--artifact-base",
        type=Path,
        help="optional directory to resolve row artifact paths against and require they exist",
    )
    run_record_parser.add_argument("--json", action="store_true", help="emit JSON")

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

        if args.command == "validate-scenarios":
            manifest = load_scenario_manifest(args.manifest)
            summary = {
                "schema": manifest["schema"],
                "profiles": manifest["profiles"],
                "scenarios": len(manifest["scenarios"]),
                "scenario_ids": [scenario["id"] for scenario in manifest["scenarios"]],
            }
            if args.json:
                print(json.dumps(summary, indent=2, sort_keys=True))
            else:
                print(
                    f"scenario-manifest ok: scenarios={summary['scenarios']} "
                    f"profiles={','.join(summary['profiles'])}"
                )
            return 0

        if args.command in ("scenario-plan", "scenario-dry-run"):
            raw_selections: list[str] = []
            for value in args.scenarios or []:
                parts = [part.strip() for part in value.split(",")]
                if any(not part for part in parts):
                    raise LabError(f"scenario selection contains an empty ID: {value!r}")
                raw_selections.extend(parts)
            manifest = load_scenario_manifest(args.manifest)
            plan = build_scenario_plan(
                args.profile,
                raw_selections,
                manifest=manifest,
                select_all=args.all,
            )
            if args.json:
                print(json.dumps(plan, indent=2, sort_keys=True))
            else:
                _print_scenario_plan(plan)
            return 0

        if args.command == "init-run-bundle":
            manifest = load_scenario_manifest(args.manifest)
            summary = init_run_bundle(
                args.profile,
                args.commit,
                args.run_id,
                args.bundle_dir,
                manifest=manifest,
            )
            if args.json:
                print(json.dumps(summary, indent=2, sort_keys=True))
            else:
                _print_run_bundle_summary(summary)
            return 0

        if args.command == "seal-run-bundle":
            manifest = load_scenario_manifest(args.manifest)
            summary = seal_run_bundle(args.bundle_dir, manifest=manifest)
            if args.json:
                print(json.dumps(summary, indent=2, sort_keys=True))
            else:
                _print_run_bundle_seal_summary(summary)
            return 0

        if args.command == "validate-run-bundle":
            manifest = load_scenario_manifest(args.manifest)
            summary = validate_run_bundle(args.bundle_dir, manifest=manifest)
            if args.json:
                print(json.dumps(summary, indent=2, sort_keys=True))
            else:
                _print_run_bundle_validate_summary(summary)
            return 0

        if args.command == "validate-run-record":
            manifest = (
                load_scenario_manifest(args.manifest) if args.manifest else None
            )
            record = load_run_record(args.record)
            summary = validate_run_record(
                record, manifest=manifest, artifact_base=args.artifact_base
            )
            if args.json:
                print(json.dumps(summary, indent=2, sort_keys=True))
            else:
                print(
                    f"run-record ok: run_id={summary['run_id']} "
                    f"profile={summary['topology_profile']} "
                    f"overall={summary['overall_status']} rows={summary['rows']} "
                    f"not_run={summary['not_run']} artifacts={summary['artifacts']}"
                )
            return 0

        if args.command == "preflight":
            refuse_if_window_host_reserved()
            topology = build_topology(args.profile, control_plane_node=args.control_plane_node)
            validate_new_lab_root_path(args.lab_root)
            ops = HostOps()
            observation = collect_host_observation(ops, args.ch_binary, args.lab_root)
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
            refuse_if_window_host_reserved()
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
            refuse_if_window_host_reserved()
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
            refuse_if_window_host_reserved()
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
