"""Offline unit tests for the #480 nested-lab harness.

No test in this module runs a live lab command, touches host networking,
opens /dev/kvm, or starts a VM. Host observations are plain dictionaries and
deprovision/cleanup operations use a recording fake host-ops object.
"""

from __future__ import annotations

import contextlib
import copy
import importlib.util
import io
import json
import shutil
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.dont_write_bytecode = True

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts/labs/nested-lab/nested_lab.py"
TOPOLOGY = ROOT / "scripts/labs/nested-lab/topology.json"

SPEC = importlib.util.spec_from_file_location("nested_lab_harness", SCRIPT)
NESTED_LAB = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(NESTED_LAB)


def good_observation() -> dict:
    return {
        "uid": 0,
        "kernel": "6.8.0-fixture",
        "arch": "x86_64",
        "nproc": 64,
        "mem_available_mib": 64 * 1024,
        "cpu_flags": ["npt", "svm"],
        "nested_module": "kvm_amd",
        "nested_enabled": True,
        "kvm_device": {"exists": True, "is_char": True},
        "ip_forward": True,
        "free_disk_gib": 200.0,
        "default_interface": "eth0",
        "links": [
            {"name": "lo", "addresses": ["127.0.0.1/8"]},
            {"name": "eth0", "addresses": ["10.1.199.5/24"]},
        ],
        "routes": [{"dst": "default", "dev": "eth0"}],
        "tools": {tool: f"/usr/bin/{tool}" for tool in NESTED_LAB.REQUIRED_TOOLS},
        "cloud_hypervisor": {
            "path": "/usr/bin/cloud-hypervisor",
            "executable": True,
            "version": "cloud-hypervisor v55.0",
        },
    }


def checks_by_name(checks: list[dict]) -> dict[str, dict]:
    return {check["name"]: check for check in checks}


class TopologyTests(unittest.TestCase):
    def test_three_node_profile_matches_documented_lab_conventions(self):
        topology = NESTED_LAB.build_topology("3-node")

        self.assertEqual(topology["profile"], "3-node")
        self.assertEqual(topology["control_plane_node"], "node2")
        self.assertEqual(topology["agent_nodes"], ["node1", "node3"])
        self.assertEqual(topology["enrolled_agent_count"], 2)
        self.assertEqual(topology["totals"], {"nodes": 3, "vcpus": 18, "memory_gb": 24, "disk_gb": 36})

        node1 = topology["nodes"][0]
        self.assertEqual(node1["name"], "node1")
        self.assertEqual(node1["role"], "agent")
        self.assertEqual(
            node1["addresses"],
            {
                "management": "192.168.122.11/24",
                "storage": "192.168.123.11/24",
                "migration": "10.77.0.11/24",
            },
        )
        self.assertEqual(
            node1["macs"],
            {
                "management": "52:54:00:01:00:01",
                "storage": "52:54:00:01:00:02",
                "migration": "52:54:00:01:00:03",
            },
        )
        self.assertEqual(
            node1["taps"],
            {
                "management": "tap-n1-mgmt",
                "storage": "tap-n1-stor",
                "migration": "tap-n1-mig",
            },
        )
        self.assertEqual(topology["nodes"][1]["role"], "control-plane")
        self.assertEqual(topology["networks"][0]["bridge"], "br-lab-mgmt")
        self.assertEqual(topology["networks"][0]["host_address"], "192.168.122.1/24")
        self.assertIn("eth0", topology["protected"]["interfaces"])
        self.assertIn("10.1.199.0/24", topology["protected"]["cidrs"])

    def test_five_node_profile_is_parameterized_without_live_claim(self):
        topology = NESTED_LAB.build_topology("5-node")

        self.assertEqual([node["name"] for node in topology["nodes"]], [f"node{i}" for i in range(1, 6)])
        self.assertEqual(topology["control_plane_node"], "node2")
        self.assertEqual(topology["agent_nodes"], ["node1", "node3", "node4", "node5"])
        self.assertEqual(topology["enrolled_agent_count"], 4)
        self.assertEqual(topology["totals"], {"nodes": 5, "vcpus": 30, "memory_gb": 40, "disk_gb": 60})
        self.assertEqual(topology["nodes"][4]["addresses"]["management"], "192.168.122.15/24")
        self.assertEqual(topology["nodes"][4]["taps"]["storage"], "tap-n5-stor")

    def test_control_plane_override_and_invalid_inputs_fail_closed(self):
        topology = NESTED_LAB.build_topology("3-node", control_plane_node="node1")
        self.assertEqual(topology["control_plane_node"], "node1")
        self.assertEqual(topology["agent_nodes"], ["node2", "node3"])

        with self.assertRaisesRegex(NESTED_LAB.LabError, "unknown topology profile"):
            NESTED_LAB.build_topology("4-node")
        with self.assertRaisesRegex(NESTED_LAB.LabError, "not in profile 3-node"):
            NESTED_LAB.build_topology("3-node", control_plane_node="node9")

    def test_validate_topology_rejects_collisions_and_protected_overlap(self):
        base = NESTED_LAB.build_topology("3-node")

        duplicate_bridge = copy.deepcopy(base)
        duplicate_bridge["networks"][1]["bridge"] = duplicate_bridge["networks"][0]["bridge"]
        with self.assertRaisesRegex(NESTED_LAB.LabError, "duplicate bridge"):
            NESTED_LAB.validate_topology(duplicate_bridge)

        overlapping_cidr = copy.deepcopy(base)
        overlapping_cidr["networks"][1]["host_cidr"] = "192.168.122.128/25"
        with self.assertRaisesRegex(NESTED_LAB.LabError, "overlaps"):
            NESTED_LAB.validate_topology(overlapping_cidr)

        protected_overlap = copy.deepcopy(base)
        protected_overlap["networks"][2]["host_cidr"] = "10.1.199.0/24"
        with self.assertRaisesRegex(NESTED_LAB.LabError, "protected CIDR"):
            NESTED_LAB.validate_topology(protected_overlap)

        duplicate_mac = copy.deepcopy(base)
        for network in base["networks"]:
            duplicate_mac["nodes"][1]["macs"][network["name"]] = base["nodes"][0]["macs"][network["name"]]
        with self.assertRaisesRegex(NESTED_LAB.LabError, "duplicate node MAC"):
            NESTED_LAB.validate_topology(duplicate_mac)

        duplicate_address = copy.deepcopy(base)
        duplicate_address["nodes"][1]["addresses"]["storage"] = base["nodes"][0]["addresses"]["storage"]
        with self.assertRaisesRegex(NESTED_LAB.LabError, "duplicate node address"):
            NESTED_LAB.validate_topology(duplicate_address)

    def test_network_safety_rejects_collisions_and_accepts_owned_links(self):
        topology = NESTED_LAB.build_topology("3-node")

        default_route_collision = good_observation()
        default_route_collision["default_interface"] = "br-lab-mgmt"
        problems = NESTED_LAB.evaluate_network_safety(topology, default_route_collision)
        self.assertTrue(any("default-route interface" in problem for problem in problems))

        numeric_default_route = good_observation()
        numeric_default_route["routes"].append({"dst": "0.0.0.0/0", "dev": "eth0"})
        self.assertEqual(NESTED_LAB.evaluate_network_safety(topology, numeric_default_route), [])

        foreign_link = good_observation()
        foreign_link["links"].append({"name": "br-lab-mgmt", "addresses": ["192.168.122.1/24"]})
        problems = NESTED_LAB.evaluate_network_safety(topology, foreign_link)
        self.assertTrue(any("already exists and is not owned" in problem for problem in problems))

        owned_observation = copy.deepcopy(foreign_link)
        owned_observation["routes"].append({"dst": "192.168.122.0/24", "dev": "br-lab-mgmt"})
        self.assertEqual(
            NESTED_LAB.evaluate_network_safety(
                topology, owned_observation, owned_links={"br-lab-mgmt"}
            ),
            [],
        )

        host_address_overlap = good_observation()
        host_address_overlap["links"].append({"name": "eth1", "addresses": ["192.168.122.50/24"]})
        problems = NESTED_LAB.evaluate_network_safety(topology, host_address_overlap)
        self.assertTrue(any("overlaps host address" in problem for problem in problems))

        route_overlap = good_observation()
        route_overlap["routes"].append({"dst": "192.168.123.0/24", "dev": "eth0"})
        problems = NESTED_LAB.evaluate_network_safety(topology, route_overlap)
        self.assertTrue(any("overlaps host route" in problem for problem in problems))

        protected_interface = copy.deepcopy(topology)
        protected_interface["protected"]["interfaces"].append("br-lab-mgmt")
        problems = NESTED_LAB.evaluate_network_safety(protected_interface, good_observation())
        self.assertTrue(any("protected host interface" in problem for problem in problems))


class PreflightTests(unittest.TestCase):
    def assert_single_failure(self, observation: dict, check_name: str, contains: str, profile: str = "3-node"):
        topology = NESTED_LAB.build_topology(profile)
        checks = NESTED_LAB.evaluate_preflight(topology, observation)
        by_name = checks_by_name(checks)
        self.assertFalse(by_name[check_name]["ok"], by_name[check_name])
        self.assertIn(contains, by_name[check_name]["detail"])
        failures = [check["name"] for check in checks if not check["ok"]]
        self.assertIn(check_name, failures)
        return checks

    def test_good_observation_passes_for_three_and_five_nodes(self):
        for profile in ("3-node", "5-node"):
            topology = NESTED_LAB.build_topology(profile)
            checks = NESTED_LAB.evaluate_preflight(topology, good_observation())
            failures = [check for check in checks if not check["ok"]]
            self.assertEqual(failures, [], profile)
            self.assertTrue(NESTED_LAB.report_ok(checks))

        # 5-node requires 30 vCPU + 2 reserve and 40 GiB + 4 GiB memory reserve.
        exactly_enough = good_observation()
        exactly_enough["nproc"] = 32
        exactly_enough["mem_available_mib"] = 45056
        exactly_enough["free_disk_gib"] = 65.0
        checks = NESTED_LAB.evaluate_preflight(NESTED_LAB.build_topology("5-node"), exactly_enough)
        self.assertTrue(NESTED_LAB.report_ok(checks), checks)

    def test_preflight_rejects_missing_host_prerequisites(self):
        observation = good_observation()
        observation["uid"] = 1000
        self.assert_single_failure(observation, "root", "euid=1000")

        observation = good_observation()
        observation["arch"] = "aarch64"
        self.assert_single_failure(observation, "architecture", "arch=aarch64")

        observation = good_observation()
        observation["kvm_device"] = {"exists": True, "is_char": False}
        self.assert_single_failure(observation, "kvm_device", "char_device=False")

        observation = good_observation()
        observation["nested_enabled"] = False
        self.assert_single_failure(observation, "nested_kvm", "enabled=False")

        observation = good_observation()
        observation["cpu_flags"] = ["svm"]
        self.assert_single_failure(observation, "nested_kvm", "flags=missing")

        observation = good_observation()
        observation["ip_forward"] = False
        self.assert_single_failure(observation, "ip_forward", "ip_forward=0")

        observation = good_observation()
        observation["nproc"] = 19
        self.assert_single_failure(observation, "cpu_capacity", "required=20")

        observation = good_observation()
        observation["mem_available_mib"] = 28671
        self.assert_single_failure(observation, "memory_capacity", "required_mib=28672")

        observation = good_observation()
        observation["free_disk_gib"] = 40.9
        self.assert_single_failure(observation, "disk_capacity", "required_gib=41")

        observation = good_observation()
        observation["tools"]["cloud-localds"] = None
        self.assert_single_failure(observation, "required_tools", "missing=cloud-localds")

        observation = good_observation()
        observation["cloud_hypervisor"] = {
            "path": "/usr/bin/cloud-hypervisor",
            "executable": False,
            "version": "",
        }
        self.assert_single_failure(observation, "cloud_hypervisor", "executable=False")

        observation = good_observation()
        observation["cloud_hypervisor"]["version"] = "not-cloud-hypervisor"
        self.assert_single_failure(observation, "cloud_hypervisor", "version=not-cloud-hypervisor")

        observation = good_observation()
        observation["links"].append({"name": "br-lab-storage", "addresses": []})
        self.assert_single_failure(observation, "network_safety", "br-lab-storage")

    def test_intel_vmx_flag_is_accepted(self):
        observation = good_observation()
        observation["cpu_flags"] = ["vmx"]
        observation["nested_module"] = "kvm_intel"
        checks = NESTED_LAB.evaluate_preflight(NESTED_LAB.build_topology("3-node"), observation)
        self.assertTrue(checks_by_name(checks)["nested_kvm"]["ok"])


class RenderTests(unittest.TestCase):
    def setUp(self):
        self.tempdir = tempfile.TemporaryDirectory()
        self.temp = Path(self.tempdir.name)
        self.lab_root = self.temp / "nested-lab"
        self.lab_key = self.temp / "id_lab"
        self.lab_key.write_text("private fixture\n", encoding="utf-8")
        Path(str(self.lab_key) + ".pub").write_text(
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIfixture fixture@example.invalid\n",
            encoding="utf-8",
        )
        self.base_image = self.temp / "base.raw"
        self.base_image.write_bytes(b"raw fixture")
        self.ch_binary = self.temp / "cloud-hypervisor"
        self.ch_binary.write_text("#!/bin/sh\necho cloud-hypervisor v55.0\n", encoding="utf-8")
        self.ch_binary.chmod(0o755)
        self.kernel = self.temp / "vmlinuz"
        self.kernel.write_bytes(b"kernel fixture")
        self.initramfs = self.temp / "initrd.img"
        self.initramfs.write_bytes(b"initrd fixture")

    def tearDown(self):
        self.tempdir.cleanup()

    def render(self, profile: str = "3-node", lab_root: Path | None = None, **kwargs) -> dict:
        topology = kwargs.pop("topology", None) or NESTED_LAB.build_topology(profile)
        return NESTED_LAB.render_lab(
            topology,
            lab_root or self.lab_root,
            kwargs.get("lab_key", self.lab_key),
            kwargs.get("base_image", self.base_image),
            kwargs.get("ch_binary", self.ch_binary),
            kwargs.get("kernel", self.kernel),
            kwargs.get("initramfs", self.initramfs),
        )

    def test_render_is_offline_and_state_scoped(self):
        with mock.patch.object(
            NESTED_LAB.subprocess, "run", side_effect=AssertionError("render must not invoke host commands")
        ):
            state = self.render("3-node")

        self.assertEqual(state["schema"], "chv-nested-lab-state-v1")
        self.assertEqual(state["marker"], "chv-nested-lab-disposable-v1")
        self.assertEqual(state["created_by"], "scripts/labs/nested-lab/nested_lab.py")
        self.assertEqual(state["lab_root"], str(self.lab_root))
        self.assertEqual(state["profile"], "3-node")
        self.assertEqual(
            state["owned_resources"]["bridges"],
            ["br-lab-mgmt", "br-lab-storage", "br-lab-mig"],
        )
        self.assertEqual(len(state["owned_resources"]["taps"]), 9)
        self.assertIn("tap-n3-mig", state["owned_resources"]["taps"])
        self.assertEqual(
            state["owned_resources"]["nat_rules"],
            [
                {
                    "table": "nat",
                    "chain": "POSTROUTING",
                    "source": "192.168.122.0/24",
                    "destination": "192.168.122.0/24",
                }
            ],
        )
        self.assertEqual(state["owned_resources"]["node_pids"], ["node1.pid", "node2.pid", "node3.pid"])

        self.assertEqual((self.lab_root / "lab-state.json").stat().st_mode & 0o777, 0o600)
        for node_name in ("node1", "node2", "node3"):
            node_dir = self.lab_root / node_name
            for filename in ("network-config", "user-data", "meta-data"):
                self.assertEqual((node_dir / filename).stat().st_mode & 0o777, 0o600)
        for script_name in ("net-setup.sh", "prepare-disks.sh", "launch-nodes.sh", "verify-nodes.sh"):
            script = self.lab_root / script_name
            self.assertEqual(script.stat().st_mode & 0o777, 0o755)
            result = NESTED_LAB.subprocess.run(
                ["bash", "-n", str(script)], capture_output=True, text=True, check=False
            )
            self.assertEqual(result.returncode, 0, f"{script_name}: {result.stderr}")

        network_config = (self.lab_root / "node1/network-config").read_text(encoding="utf-8")
        self.assertIn('macaddress: "52:54:00:01:00:01"', network_config)
        self.assertIn("set-name: mgmt0", network_config)
        self.assertIn("192.168.122.11/24", network_config)

        launch = (self.lab_root / "launch-nodes.sh").read_text(encoding="utf-8")
        self.assertEqual(launch.count("nested=on,profile=host"), 3)
        self.assertIn("path=$LAB_ROOT/node3.qcow2,image_type=qcow2", launch)
        self.assertIn("tap=tap-n2-mig,mac=52:54:00:02:00:03", launch)

        net_setup = (self.lab_root / "net-setup.sh").read_text(encoding="utf-8")
        self.assertIn("ensure_bridge br-lab-mgmt 192.168.122.1/24", net_setup)
        self.assertIn("iptables -t nat", net_setup)
        self.assertNotIn("sysctl -w", net_setup)
        self.assertNotIn("eth0", net_setup)

        verify = (self.lab_root / "verify-nodes.sh").read_text(encoding="utf-8")
        for address in ("192.168.122.11", "192.168.122.12", "192.168.122.13"):
            self.assertIn(address, verify)
        self.assertIn("KVM_CREATE_VM_OK", verify)

        self.assertTrue((self.lab_root / "node1/user-data").read_text(encoding="utf-8").startswith("#cloud-config\n"))
        self.assertIn("instance-id: chv-lab-node1-1", (self.lab_root / "node1/meta-data").read_text(encoding="utf-8"))

    def test_five_node_render_has_five_launch_blocks(self):
        state = self.render("5-node", lab_root=self.temp / "nested-lab-five")
        root = Path(state["lab_root"])
        launch = (root / "launch-nodes.sh").read_text(encoding="utf-8")
        self.assertEqual(launch.count("--cpus"), 5)
        self.assertEqual(launch.count("nested=on,profile=host"), 5)
        self.assertIn("tap-n5-stor,mac=52:54:00:05:00:02", launch)
        self.assertEqual(len(state["owned_resources"]["taps"]), 15)
        for node_name in ("node1", "node2", "node3", "node4", "node5"):
            self.assertTrue((root / node_name / "network-config").is_file())

    def test_render_refuses_unsafe_or_reused_lab_roots(self):
        with self.assertRaisesRegex(NESTED_LAB.LabError, "refusing insecure lab root"):
            self.render(lab_root=Path("/tmp"))
        with self.assertRaisesRegex(NESTED_LAB.LabError, "must match"):
            self.render(lab_root=self.temp / "x")
        with self.assertRaisesRegex(NESTED_LAB.LabError, "refusing to reuse existing lab root"):
            self.lab_root.mkdir()
            self.render()

        real = self.temp / "nested-real"
        real.mkdir()
        link = self.temp / "nested-link"
        link.symlink_to(real)
        with self.assertRaisesRegex(NESTED_LAB.LabError, "symlink component"):
            self.render(lab_root=link / "nested-lab")
        self.assertFalse((real / "nested-lab").exists())

    def test_render_refuses_bad_inputs_without_creating_lab_root(self):
        bad_key = self.temp / "bad_key"
        bad_key.write_text("private fixture\n", encoding="utf-8")
        Path(str(bad_key) + ".pub").write_text("not-a-key\n", encoding="utf-8")
        with self.assertRaisesRegex(NESTED_LAB.LabError, "unsupported format"):
            self.render(lab_key=bad_key)
        self.assertFalse(self.lab_root.exists())

        not_executable = self.temp / "not-executable"
        not_executable.write_text("#!/bin/sh\n", encoding="utf-8")
        not_executable.chmod(0o644)
        with self.assertRaisesRegex(NESTED_LAB.LabError, "not executable"):
            self.render(ch_binary=not_executable)
        self.assertFalse(self.lab_root.exists())

        with self.assertRaisesRegex(NESTED_LAB.LabError, "base image is not a regular file"):
            self.render(base_image=self.temp / "missing.raw")
        self.assertFalse(self.lab_root.exists())

    def test_provision_without_execute_refuses_before_touching_host_ops(self):
        with mock.patch.object(NESTED_LAB, "HostOps", side_effect=AssertionError("host ops must not run")):
            stderr = io.StringIO()
            with contextlib.redirect_stderr(stderr):
                rc = NESTED_LAB.main(
                    [
                        "provision",
                        "--profile",
                        "3-node",
                        "--lab-root",
                        str(self.lab_root),
                        "--lab-key",
                        str(self.lab_key),
                        "--base-image",
                        str(self.base_image),
                        "--ch-binary",
                        str(self.ch_binary),
                        "--kernel",
                        str(self.kernel),
                        "--initramfs",
                        str(self.initramfs),
                    ]
                )
        self.assertEqual(rc, 2)
        self.assertIn("without --execute", stderr.getvalue())
        self.assertFalse(self.lab_root.exists())


class FakeHostOps(NESTED_LAB.HostOps):
    def __init__(
        self,
        *,
        euid: int = 0,
        cmdlines: dict[int, list[str]] | None = None,
        links: set[str] | None = None,
        nat_rules: set[tuple[str, str, str]] | None = None,
        sticky_links: set[str] | None = None,
    ):
        self._euid = euid
        self.cmdlines = {pid: list(cmdline) for pid, cmdline in (cmdlines or {}).items()}
        self.links = set(links or ())
        self.nat_rules = set(nat_rules or ())
        self.sticky_links = set(sticky_links or ())
        self.calls: list[tuple[str, object]] = []
        self.kills: list[tuple[int, int]] = []
        self.removed: list[Path] = []
        self.sleeps = 0

    def euid(self) -> int:
        return self._euid

    @staticmethod
    def nat_key(rule: dict) -> tuple[str, str, str]:
        return (rule["chain"], rule["source"], rule["destination"])

    def run(self, argv, check=False, timeout=120):
        self.calls.append(("run", list(argv)))
        if argv[:3] == ["ip", "link", "show"] and len(argv) == 5 and argv[3] == "dev":
            return mock.Mock(returncode=0 if argv[4] in self.links else 1, stdout="", stderr="")
        if argv[:3] == ["ip", "link", "del"] and len(argv) == 4:
            if argv[3] not in self.sticky_links:
                self.links.discard(argv[3])
            return mock.Mock(returncode=0, stdout="", stderr="")
        if argv[:4] == ["iptables", "-t", "nat", "-C"] and len(argv) == 12:
            key = (argv[4], argv[6], argv[9])
            return mock.Mock(returncode=0 if key in self.nat_rules else 1, stdout="", stderr="")
        if argv[:4] == ["iptables", "-t", "nat", "-D"] and len(argv) == 12:
            key = (argv[4], argv[6], argv[9])
            self.nat_rules.discard(key)
            return mock.Mock(returncode=0, stdout="", stderr="")
        raise AssertionError(f"unexpected host command in offline test: {argv}")

    def process_cmdline(self, pid: int):
        cmdline = self.cmdlines.get(pid)
        return list(cmdline) if cmdline else None

    def kill(self, pid: int, sig: int) -> None:
        self.kills.append((pid, sig))
        if sig in (NESTED_LAB.signal.SIGTERM, NESTED_LAB.signal.SIGKILL):
            self.cmdlines.pop(pid, None)

    def sleep(self, seconds: float) -> None:
        self.sleeps += 1

    def link_exists(self, name: str) -> bool:
        self.calls.append(("link_exists", name))
        return name in self.links

    def nat_rule_exists(self, rule: dict) -> bool:
        self.calls.append(("nat_rule_exists", dict(rule)))
        return self.nat_key(rule) in self.nat_rules

    def remove_tree(self, path: Path) -> None:
        self.calls.append(("remove_tree", str(path)))
        self.removed.append(path)
        shutil.rmtree(path)


class StateAndCleanupTests(unittest.TestCase):
    def setUp(self):
        self.tempdir = tempfile.TemporaryDirectory()
        self.temp = Path(self.tempdir.name)
        self.lab_root = self.temp / "nested-lab"
        self.lab_key = self.temp / "id_lab"
        self.lab_key.write_text("private fixture\n", encoding="utf-8")
        Path(str(self.lab_key) + ".pub").write_text(
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIfixture fixture@example.invalid\n",
            encoding="utf-8",
        )
        self.base_image = self.temp / "base.raw"
        self.base_image.write_bytes(b"raw fixture")
        self.ch_binary = self.temp / "cloud-hypervisor"
        self.ch_binary.write_text("#!/bin/sh\n", encoding="utf-8")
        self.ch_binary.chmod(0o755)
        self.kernel = self.temp / "vmlinuz"
        self.kernel.write_bytes(b"kernel fixture")
        self.initramfs = self.temp / "initrd.img"
        self.initramfs.write_bytes(b"initrd fixture")
        self.state = NESTED_LAB.render_lab(
            NESTED_LAB.build_topology("3-node"),
            self.lab_root,
            self.lab_key,
            self.base_image,
            self.ch_binary,
            self.kernel,
            self.initramfs,
        )

    def tearDown(self):
        self.tempdir.cleanup()

    def owned_ops(self, **kwargs) -> FakeHostOps:
        cmdlines = {}
        for node in self.state["topology"]["nodes"]:
            pid = 1000 + node["index"]
            (self.lab_root / node["pid_file"]).write_text(f"{pid}\n", encoding="utf-8")
            cmdlines[pid] = [
                "/usr/bin/cloud-hypervisor",
                "--disk",
                f"path={self.lab_root}/{node['disk_file']},image_type=qcow2",
            ]
        return FakeHostOps(
            cmdlines=cmdlines,
            links=set(self.state["owned_resources"]["bridges"]) | set(self.state["owned_resources"]["taps"]),
            nat_rules={
                FakeHostOps.nat_key(rule) for rule in self.state["owned_resources"]["nat_rules"]
            },
            **kwargs,
        )

    def rewrite_state(self, mutate) -> None:
        state_file = self.lab_root / "lab-state.json"
        state = json.loads(state_file.read_text(encoding="utf-8"))
        mutate(state)
        state_file.write_text(json.dumps(state, indent=2) + "\n", encoding="utf-8")

    def test_load_lab_state_validates_ownership_marker(self):
        loaded = NESTED_LAB.load_lab_state(self.lab_root)
        self.assertEqual(loaded, self.state)
        self.assertTrue((self.lab_root / "lab-state.json").is_file())

    def test_load_lab_state_rejects_tampering(self):
        original = (self.lab_root / "lab-state.json").read_text(encoding="utf-8")

        mutations = [
            (lambda state: state.update(schema="other"), "unsupported lab state schema"),
            (lambda state: state.update(marker="not-ours"), "not a harness ownership marker"),
            (lambda state: state.update(created_by="someone-else"), "created_by mismatch"),
            (lambda state: state.update(lab_root="/tmp/other-lab"), "refusing to touch it"),
            (lambda state: state["topology"].update(control_plane_node="node1"), "does not match"),
            (lambda state: state["owned_resources"].update(bridges=["br-lab-mgmt"]), "bridge ownership"),
            (lambda state: state["owned_resources"].update(taps=[]), "tap ownership"),
            (lambda state: state["owned_resources"].update(nat_rules=[]), "NAT ownership"),
            (lambda state: state["owned_resources"].update(node_pids=[]), "PID ownership"),
        ]
        for mutate, expected in mutations:
            with self.subTest(expected=expected):
                (self.lab_root / "lab-state.json").write_text(original, encoding="utf-8")
                self.rewrite_state(mutate)
                with self.assertRaisesRegex(NESTED_LAB.LabError, expected):
                    NESTED_LAB.load_lab_state(self.lab_root)

        (self.lab_root / "lab-state.json").unlink()
        with self.assertRaisesRegex(NESTED_LAB.LabError, "missing harness ownership marker"):
            NESTED_LAB.load_lab_state(self.lab_root)

    def test_load_lab_state_rejects_symlink_marker_and_root(self):
        state_file = self.lab_root / "lab-state.json"
        real = self.temp / "real-state.json"
        real.write_text(state_file.read_text(encoding="utf-8"), encoding="utf-8")
        state_file.unlink()
        state_file.symlink_to(real)
        with self.assertRaisesRegex(NESTED_LAB.LabError, "symlink component|missing harness ownership marker"):
            NESTED_LAB.load_lab_state(self.lab_root)

    def test_deprovision_dry_run_never_mutates(self):
        ops = self.owned_ops()
        actions = NESTED_LAB.execute_deprovision(self.state, ops, execute=False)
        self.assertEqual(ops.kills, [])
        self.assertFalse(any(name == "run" for name, _ in ops.calls))
        self.assertTrue(any(action.startswith("stop node1 pid 1001") for action in actions))
        self.assertTrue(any(action == "delete bridge br-lab-mgmt" for action in actions))
        self.assertTrue(any("delete iptables -t nat POSTROUTING" in action for action in actions))
        self.assertEqual(
            sorted(action for action in actions if action.startswith("delete tap ")),
            sorted(f"delete tap {tap}" for tap in self.state["owned_resources"]["taps"]),
        )

    def test_deprovision_execute_stops_only_owned_vms_and_links(self):
        ops = self.owned_ops()
        foreign_pid = 2001
        ops.cmdlines[foreign_pid] = [
            "/usr/bin/cloud-hypervisor",
            "--disk",
            "path=/tmp/some-other-lab/node1.qcow2,image_type=qcow2",
        ]
        state = copy.deepcopy(self.state)
        # Point node1 at the foreign process without changing the owned name:
        # the ownership check must reject the mismatched disk path.
        (self.lab_root / "node1.pid").write_text(f"{foreign_pid}\n", encoding="utf-8")
        pid, detail = NESTED_LAB._owned_pid_for_node(state, state["topology"]["nodes"][0], ops)
        self.assertIsNone(pid)
        self.assertIn("not this lab's cloud-hypervisor", detail)

        actions = NESTED_LAB.execute_deprovision(state, ops, execute=True)
        self.assertNotIn((foreign_pid, NESTED_LAB.signal.SIGTERM), ops.kills)
        self.assertTrue(any("not this lab's cloud-hypervisor" in action for action in actions))
        self.assertIn((1002, NESTED_LAB.signal.SIGTERM), ops.kills)
        self.assertIn((1003, NESTED_LAB.signal.SIGTERM), ops.kills)
        self.assertEqual(ops.links, set())
        self.assertEqual(ops.nat_rules, set())
        self.assertTrue(any(action.startswith("deleted bridge br-lab-mgmt") for action in actions))
        self.assertTrue(any("deleted nat rule" in action for action in actions))

    def test_deprovision_execute_requires_root(self):
        ops = self.owned_ops(euid=1000)
        with self.assertRaisesRegex(NESTED_LAB.LabError, "must run as root"):
            NESTED_LAB.execute_deprovision(self.state, ops, execute=True)
        self.assertEqual(ops.kills, [])
        self.assertFalse(any(name == "run" for name, _ in ops.calls))

    def test_cleanup_dry_run_and_execute_remove_only_after_residue_check(self):
        ops = self.owned_ops()
        plan = NESTED_LAB.execute_cleanup(self.state, ops, execute=False)
        self.assertEqual(ops.kills, [])
        self.assertEqual(ops.removed, [])
        self.assertIn(f"remove lab root {self.lab_root}", plan)
        self.assertTrue(self.lab_root.is_dir())

        blocked_ops = self.owned_ops(sticky_links={"tap-n1-mgmt"})
        with self.assertRaisesRegex(NESTED_LAB.LabError, "refusing to remove lab root"):
            NESTED_LAB.execute_cleanup(self.state, blocked_ops, execute=True)
        self.assertEqual(blocked_ops.removed, [])
        self.assertTrue(self.lab_root.is_dir())

        clean_ops = self.owned_ops()
        actions = NESTED_LAB.execute_cleanup(self.state, clean_ops, execute=True)
        self.assertEqual(clean_ops.removed, [self.lab_root])
        self.assertFalse(self.lab_root.exists())
        self.assertIn(f"removed lab root {self.lab_root}", actions)

    def test_cleanup_execute_requires_root_and_refuses_missing_marker(self):
        ops = self.owned_ops(euid=1000)
        with self.assertRaisesRegex(NESTED_LAB.LabError, "must run as root"):
            NESTED_LAB.execute_cleanup(self.state, ops, execute=True)
        self.assertEqual(ops.removed, [])

        root_ops = self.owned_ops()
        (self.lab_root / "lab-state.json").unlink()
        with self.assertRaisesRegex(NESTED_LAB.LabError, "ownership marker disappeared"):
            NESTED_LAB.execute_cleanup(self.state, root_ops, execute=True)
        self.assertEqual(root_ops.removed, [])

    def test_cli_deprovision_dry_run_uses_no_real_host_ops(self):
        fake = self.owned_ops()
        stdout = io.StringIO()
        with mock.patch.object(NESTED_LAB, "HostOps", return_value=fake):
            with contextlib.redirect_stdout(stdout):
                rc = NESTED_LAB.main(
                    ["deprovision", "--lab-root", str(self.lab_root)]
                )
        self.assertEqual(rc, 0)
        self.assertIn("plan (no mutation; pass --execute to apply)", stdout.getvalue())
        self.assertEqual(fake.kills, [])
        self.assertFalse(any(name == "run" for name, _ in fake.calls))

    def test_cli_preflight_rejects_existing_root_before_collecting_host_state(self):
        with mock.patch.object(NESTED_LAB, "HostOps", side_effect=AssertionError("must not collect host state")):
            stderr = io.StringIO()
            with contextlib.redirect_stderr(stderr):
                rc = NESTED_LAB.main(
                    [
                        "preflight",
                        "--profile",
                        "3-node",
                        "--lab-root",
                        str(self.lab_root),
                        "--ch-binary",
                        str(self.ch_binary),
                    ]
                )
        self.assertEqual(rc, 2)
        self.assertIn("refusing to reuse existing lab root", stderr.getvalue())


if __name__ == "__main__":
    unittest.main()
