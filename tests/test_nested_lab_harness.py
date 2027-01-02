"""Offline unit tests for the #480 nested-lab harness.

No test in this module runs a live lab command, touches host networking,
opens /dev/kvm, or starts a VM. Host observations are plain dictionaries and
deprovision/cleanup operations use a recording fake host-ops object.
"""

from __future__ import annotations

import contextlib
import copy
import errno
import importlib.util
import io
import json
import os
import re
import shutil
import stat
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
        overlapping_cidr["networks"][1]["host_address"] = "192.168.122.129/25"
        with self.assertRaisesRegex(NESTED_LAB.LabError, "overlaps"):
            NESTED_LAB.validate_topology(overlapping_cidr)

        protected_overlap = copy.deepcopy(base)
        protected_overlap["networks"][2]["host_cidr"] = "10.1.199.0/24"
        protected_overlap["networks"][2]["host_address"] = "10.1.199.1/24"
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

        gateway_collision = copy.deepcopy(base)
        gateway_collision["nodes"][0]["addresses"]["management"] = "192.168.122.1/24"
        with self.assertRaisesRegex(NESTED_LAB.LabError, "host/gateway"):
            NESTED_LAB.validate_topology(gateway_collision)

        protected_bridge = copy.deepcopy(base)
        protected_bridge["protected"]["interfaces"].append("br-lab-mgmt")
        with self.assertRaisesRegex(NESTED_LAB.LabError, "protected host interface"):
            NESTED_LAB.validate_topology(protected_bridge)

        protected_tap = copy.deepcopy(base)
        protected_tap["protected"]["interfaces"].append("tap-n1-mgmt")
        with self.assertRaisesRegex(NESTED_LAB.LabError, "protected host interface"):
            NESTED_LAB.validate_topology(protected_tap)

        empty_protected = copy.deepcopy(base)
        empty_protected["protected"]["interfaces"] = []
        with self.assertRaisesRegex(NESTED_LAB.LabError, "protected interfaces must be non-empty"):
            NESTED_LAB.validate_topology(empty_protected)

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

    def test_collect_host_observation_checks_target_lab_root_filesystem(self):
        tempdir = tempfile.TemporaryDirectory()
        self.addCleanup(tempdir.cleanup)
        temp = Path(tempdir.name)
        target_parent = temp / "target"
        target_parent.mkdir()
        lab_root = target_parent / "nested-lab"
        ch_binary = temp / "cloud-hypervisor"
        ch_binary.write_text("#!/bin/sh\necho cloud-hypervisor v55.0\n", encoding="utf-8")
        ch_binary.chmod(0o755)

        class ProbeOps(NESTED_LAB.HostOps):
            def euid(self):
                return 0

            def run(self, argv, check=False, timeout=120):
                if argv == ["ip", "-j", "addr", "show"]:
                    return mock.Mock(
                        returncode=0,
                        stdout=json.dumps(
                            [
                                {"ifname": "lo", "addr_info": []},
                                {
                                    "ifname": "eth0",
                                    "addr_info": [
                                        {
                                            "family": "inet",
                                            "local": "10.1.199.5",
                                            "prefixlen": 24,
                                        }
                                    ],
                                },
                            ]
                        ),
                        stderr="",
                    )
                if argv == ["ip", "-j", "route", "show"]:
                    return mock.Mock(
                        returncode=0,
                        stdout=json.dumps([{"dst": "default", "dev": "eth0"}]),
                        stderr="",
                    )
                if argv == [str(ch_binary), "--version"]:
                    return mock.Mock(
                        returncode=0,
                        stdout="cloud-hypervisor v55.0\n",
                        stderr="",
                    )
                raise AssertionError(f"unexpected probe command: {argv}")

        fake_usage = mock.Mock(f_bavail=100, f_frsize=1024**3)
        with mock.patch.object(NESTED_LAB.os, "statvfs", return_value=fake_usage) as statvfs_mock:
            observation = NESTED_LAB.collect_host_observation(
                ProbeOps(), ch_binary, lab_root
            )
        statvfs_mock.assert_called_once_with(target_parent)
        self.assertEqual(observation["disk_path"], str(target_parent))
        self.assertEqual(observation["free_disk_gib"], 100.0)
        checks = NESTED_LAB.evaluate_preflight(
            NESTED_LAB.build_topology("3-node"), observation
        )
        detail = checks_by_name(checks)["disk_capacity"]["detail"]
        self.assertIn(f"path={target_parent}", detail)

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
        nonce = state["ownership_nonce"]
        self.assertRegex(nonce, r"^[0-9a-f]{64}$")
        self.assertEqual(state["marker"], f"chv-nested-lab-disposable-v1:{nonce}")
        self.assertEqual(state["created_by"], "scripts/labs/nested-lab/nested_lab.py")
        token_file = self.lab_root / NESTED_LAB.OWNER_TOKEN_FILE
        self.assertEqual(token_file.read_text(encoding="utf-8").strip(), nonce)
        self.assertEqual(token_file.stat().st_mode & 0o777, 0o600)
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
        self.assertIn("require_lab_link", net_setup)
        self.assertIn(f"chv-nested-lab:{nonce}", net_setup)
        self.assertIn('require_lab_link "$name" bridge', net_setup)
        self.assertIn('require_lab_link "$name" tun', net_setup)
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

    def test_failed_render_cleans_staging_without_leaving_partial_lab_root(self):
        original = NESTED_LAB._write_new_file
        calls = 0

        def failing_write(path, content, mode):
            nonlocal calls
            calls += 1
            if calls == 4:
                raise NESTED_LAB.LabError("injected render failure")
            return original(path, content, mode)

        with mock.patch.object(NESTED_LAB, "_write_new_file", side_effect=failing_write):
            with self.assertRaisesRegex(NESTED_LAB.LabError, "injected render failure"):
                self.render()
        self.assertFalse(self.lab_root.exists())
        self.assertEqual(list(self.temp.glob(".nested-lab.staging-*")), [])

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
        start_times: dict[int, str] | None = None,
        exes: dict[int, str | None] | None = None,
        links: set[str] | None = None,
        nat_rules: set[tuple[str, str, str]] | None = None,
        sticky_links: set[str] | None = None,
        sticky_pids: set[int] | None = None,
        pidfd_supported: bool = True,
        kill_error: Exception | None = None,
        on_kill=None,
    ):
        self._euid = euid
        self.cmdlines = {pid: list(cmdline) for pid, cmdline in (cmdlines or {}).items()}
        self.start_times = {pid: f"start-{pid}" for pid in self.cmdlines}
        if start_times:
            self.start_times.update({int(pid): str(value) for pid, value in start_times.items()})
        self.exes = {
            pid: (cmdline[0] if cmdline else None)
            for pid, cmdline in self.cmdlines.items()
        }
        if exes:
            self.exes.update({int(pid): value for pid, value in exes.items()})
        self.links = set(links or ())
        self.nat_rules = set(nat_rules or ())
        self.sticky_links = set(sticky_links or ())
        self.sticky_pids = set(sticky_pids or ())
        self.pidfd_supported = pidfd_supported
        self.kill_error = kill_error
        self.on_kill = on_kill
        self.calls: list[tuple[str, object]] = []
        self.kills: list[tuple[int, int]] = []
        self.removed: list[Path] = []
        self.sleeps = 0
        self.pidfds: dict[int, int] = {}
        self.closed_pidfds: list[int] = []
        self.next_pidfd = 500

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

    def process_start_time(self, pid: int):
        return self.start_times.get(pid)

    def process_exe(self, pid: int):
        if pid not in self.start_times:
            return None
        return self.exes.get(pid)

    def open_pidfd(self, pid: int):
        if not self.pidfd_supported:
            return None
        if pid not in self.start_times:
            return None
        fd = self.next_pidfd
        self.next_pidfd += 1
        self.pidfds[fd] = pid
        return fd

    def close_pidfd(self, fd: int) -> None:
        if self.pidfds.pop(fd, None) is None:
            raise AssertionError(f"closing unknown pidfd {fd}")
        self.closed_pidfds.append(fd)

    def kill(self, pid: int, sig: int, pidfd: int | None = None) -> None:
        self.kills.append((pid, sig))
        if pidfd is not None and self.pidfds.get(pidfd) != pid:
            raise AssertionError(f"pidfd {pidfd} does not match pid {pid}")
        if self.kill_error is not None:
            raise self.kill_error
        if pid not in self.sticky_pids:
            self.cmdlines.pop(pid, None)
            self.start_times.pop(pid, None)
            self.exes.pop(pid, None)
        if self.on_kill is not None:
            self.on_kill(pid, sig)

    def sleep(self, seconds: float) -> None:
        self.sleeps += 1

    def link_exists(self, name: str) -> bool:
        self.calls.append(("link_exists", name))
        return name in self.links

    def nat_rule_exists(self, rule: dict) -> bool:
        self.calls.append(("nat_rule_exists", dict(rule)))
        return self.nat_key(rule) in self.nat_rules

    def remove_tree(
        self,
        path: Path,
        parent_fd: int | None = None,
        root_fd: int | None = None,
        expected_stat=None,
    ) -> None:
        self.calls.append(("remove_tree", str(path)))
        self.removed.append(path)
        super().remove_tree(
            path,
            parent_fd=parent_fd,
            root_fd=root_fd,
            expected_stat=expected_stat,
        )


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
        recorded_binary = self.state["inputs"]["ch_binary"]
        for node in self.state["topology"]["nodes"]:
            pid = 1000 + node["index"]
            (self.lab_root / node["pid_file"]).write_text(f"{pid}\n", encoding="utf-8")
            cmdlines[pid] = [
                recorded_binary,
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
        self.assertTrue((self.lab_root / NESTED_LAB.OWNER_TOKEN_FILE).is_file())

    def test_load_lab_state_rejects_tampering(self):
        original = (self.lab_root / "lab-state.json").read_text(encoding="utf-8")

        mutations = [
            (lambda state: state.update(schema="other"), "unsupported lab state schema"),
            (lambda state: state.update(marker="not-ours"), "not a harness ownership marker"),
            (lambda state: state.update(marker="chv-nested-lab-disposable-v1"), "not a harness ownership marker"),
            (
                lambda state: state.update(ownership_nonce="0" * 64),
                "not bound to the render ownership nonce",
            ),
            (lambda state: state.update(ownership_nonce="not-a-nonce"), "per-render ownership nonce"),
            (lambda state: state.update(created_by="someone-else"), "created_by mismatch"),
            (lambda state: state.update(lab_root="/tmp/other-lab"), "refusing to touch it"),
            (lambda state: state["topology"].update(control_plane_node="node1"), "does not match"),
            (lambda state: state["owned_resources"].update(bridges=["br-lab-mgmt"]), "bridge ownership"),
            (lambda state: state["owned_resources"].update(taps=[]), "tap ownership"),
            (lambda state: state["owned_resources"].update(nat_rules=[]), "NAT ownership"),
            (lambda state: state["owned_resources"].update(node_pids=[]), "PID ownership"),
            (lambda state: state["inputs"].update(ch_binary="relative/cloud-hypervisor"), "recorded cloud-hypervisor binary path"),
        ]
        for mutate, expected in mutations:
            with self.subTest(expected=expected):
                (self.lab_root / "lab-state.json").write_text(original, encoding="utf-8")
                self.rewrite_state(mutate)
                with self.assertRaisesRegex(NESTED_LAB.LabError, expected):
                    NESTED_LAB.load_lab_state(self.lab_root)

        (self.lab_root / "lab-state.json").write_text(original, encoding="utf-8")
        (self.lab_root / "lab-state.json").unlink()
        with self.assertRaisesRegex(NESTED_LAB.LabError, "missing harness ownership marker"):
            NESTED_LAB.load_lab_state(self.lab_root)

    def test_load_lab_state_rejects_symlink_marker_and_root(self):
        state_file = self.lab_root / "lab-state.json"
        real = self.temp / "real-state.json"
        real.write_text(state_file.read_text(encoding="utf-8"), encoding="utf-8")
        state_file.unlink()
        state_file.symlink_to(real)
        with self.assertRaisesRegex(NESTED_LAB.LabError, "symlink component"):
            NESTED_LAB.load_lab_state(self.lab_root)

        state_file.unlink()
        state_file.write_text(real.read_text(encoding="utf-8"), encoding="utf-8")
        os.chmod(state_file, 0o600)
        root_link = self.temp / "linked-lab"
        root_link.symlink_to(self.lab_root)
        with self.assertRaisesRegex(NESTED_LAB.LabError, "symlink component"):
            NESTED_LAB.load_lab_state(root_link)

    def test_load_lab_state_rejects_token_tamper_and_missing_token(self):
        token_file = self.lab_root / NESTED_LAB.OWNER_TOKEN_FILE
        original = token_file.read_text(encoding="utf-8")
        token_file.write_text("0" * 64 + "\n", encoding="utf-8")
        os.chmod(token_file, 0o600)
        with self.assertRaisesRegex(NESTED_LAB.LabError, "does not match"):
            NESTED_LAB.load_lab_state(self.lab_root)
        token_file.write_text(original, encoding="utf-8")
        token_file.unlink()
        with self.assertRaisesRegex(NESTED_LAB.LabError, "missing lab ownership token"):
            NESTED_LAB.load_lab_state(self.lab_root)

    def test_load_lab_state_rejects_hardlinked_state_and_token(self):
        for filename in ("lab-state.json", NESTED_LAB.OWNER_TOKEN_FILE):
            with self.subTest(filename=filename):
                target = self.lab_root / filename
                extra = self.temp / f"hardlink-{filename.replace('.', '-')}"
                os.link(target, extra)
                try:
                    with self.assertRaisesRegex(NESTED_LAB.LabError, "must not be hard-linked"):
                        NESTED_LAB.load_lab_state(self.lab_root)
                finally:
                    extra.unlink()

    def test_cleanup_rejects_denied_roots_and_forged_static_marker(self):
        for denied in (Path("/tmp"), Path("/var")):
            with self.subTest(denied=denied):
                with self.assertRaisesRegex(NESTED_LAB.LabError, "refusing insecure lab root"):
                    NESTED_LAB.load_lab_state(denied)
        for ambiguous in (Path("//root"), Path("//tmp")):
            with self.subTest(ambiguous=ambiguous):
                with self.assertRaisesRegex(NESTED_LAB.LabError, "ambiguous '//' anchor"):
                    NESTED_LAB.load_lab_state(ambiguous)

        double_slash_state = copy.deepcopy(self.state)
        double_slash_state["lab_root"] = "//root"
        ops = FakeHostOps(euid=0)
        with self.assertRaisesRegex(NESTED_LAB.LabError, "ambiguous '//' anchor"):
            NESTED_LAB.execute_cleanup(double_slash_state, ops, execute=True)
        self.assertEqual(ops.removed, [])
        self.assertTrue(Path("/root").is_dir())

        denied_state = copy.deepcopy(self.state)
        denied_state["lab_root"] = "/tmp"
        ops = FakeHostOps(euid=0)
        with self.assertRaisesRegex(NESTED_LAB.LabError, "refusing insecure lab root"):
            NESTED_LAB.execute_cleanup(denied_state, ops, execute=True)
        self.assertEqual(ops.removed, [])
        self.assertTrue(Path("/tmp").is_dir())

        forged = self.temp / "forged-lab"
        forged.mkdir(mode=0o700)
        os.chmod(forged, 0o700)
        forged_state = copy.deepcopy(self.state)
        forged_state["lab_root"] = str(forged)
        forged_state["marker"] = "chv-nested-lab-disposable-v1"
        forged_state.pop("ownership_nonce", None)
        forged_state_file = forged / "lab-state.json"
        forged_state_file.write_text(json.dumps(forged_state, indent=2) + "\n", encoding="utf-8")
        os.chmod(forged_state_file, 0o600)
        with self.assertRaisesRegex(NESTED_LAB.LabError, "not a harness ownership marker"):
            NESTED_LAB.load_lab_state(forged)
        ops = FakeHostOps(euid=0)
        with self.assertRaisesRegex(NESTED_LAB.LabError, "not a harness ownership marker"):
            NESTED_LAB.execute_cleanup(forged_state, ops, execute=True)
        self.assertEqual(ops.removed, [])
        self.assertTrue(forged_state_file.is_file())

    def test_cleanup_rejects_wrong_owner_mode_or_token(self):
        state_file = self.lab_root / "lab-state.json"
        token_file = self.lab_root / NESTED_LAB.OWNER_TOKEN_FILE
        original_token = token_file.read_text(encoding="utf-8")

        os.chmod(self.lab_root, 0o755)
        with self.assertRaisesRegex(NESTED_LAB.LabError, "must have mode 0700"):
            NESTED_LAB.load_lab_state(self.lab_root)
        ops = FakeHostOps(euid=0)
        with self.assertRaisesRegex(NESTED_LAB.LabError, "must have mode 0700"):
            NESTED_LAB.execute_cleanup(self.state, ops, execute=True)
        self.assertEqual(ops.removed, [])
        os.chmod(self.lab_root, 0o700)

        os.chmod(state_file, 0o644)
        with self.assertRaisesRegex(NESTED_LAB.LabError, "must have mode 0600"):
            NESTED_LAB.load_lab_state(self.lab_root)
        os.chmod(state_file, 0o600)

        os.chmod(token_file, 0o644)
        with self.assertRaisesRegex(NESTED_LAB.LabError, "must have mode 0600"):
            NESTED_LAB.load_lab_state(self.lab_root)
        os.chmod(token_file, 0o600)

        token_file.write_text("1" * 64 + "\n", encoding="utf-8")
        os.chmod(token_file, 0o600)
        with self.assertRaisesRegex(NESTED_LAB.LabError, "does not match"):
            NESTED_LAB.load_lab_state(self.lab_root)
        token_file.write_text(original_token, encoding="utf-8")
        os.chmod(token_file, 0o600)

        if os.geteuid() == 0:
            os.chown(self.lab_root, 65534, -1)
            with self.assertRaisesRegex(NESTED_LAB.LabError, "owned by uid 65534"):
                NESTED_LAB.load_lab_state(self.lab_root)
            os.chown(self.lab_root, 0, -1)
            os.chown(state_file, 65534, -1)
            with self.assertRaisesRegex(NESTED_LAB.LabError, "owned by uid 65534"):
                NESTED_LAB.load_lab_state(self.lab_root)
            os.chown(state_file, 0, -1)
            os.chown(token_file, 65534, -1)
            try:
                with self.assertRaisesRegex(NESTED_LAB.LabError, "owned by uid 65534"):
                    NESTED_LAB.load_lab_state(self.lab_root)
                ops = FakeHostOps(euid=0)
                with self.assertRaisesRegex(NESTED_LAB.LabError, "owned by uid 65534"):
                    NESTED_LAB.execute_cleanup(self.state, ops, execute=True)
                self.assertEqual(ops.removed, [])
                self.assertTrue(self.lab_root.is_dir())
            finally:
                os.chown(token_file, 0, -1)
        self.assertTrue(self.lab_root.is_dir())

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
        actions = NESTED_LAB.execute_deprovision(self.state, ops, execute=True)
        for node in self.state["topology"]["nodes"]:
            pid = 1000 + node["index"]
            self.assertIn((pid, NESTED_LAB.signal.SIGTERM), ops.kills)
            self.assertIn(f"stopped {node['name']} pid {pid}", actions)
        self.assertNotIn(NESTED_LAB.signal.SIGKILL, [sig for _, sig in ops.kills])
        self.assertEqual(ops.links, set())
        self.assertEqual(ops.nat_rules, set())
        self.assertEqual(ops.pidfds, {})
        self.assertEqual(len(ops.closed_pidfds), 3)
        self.assertTrue(any(action.startswith("deleted bridge br-lab-mgmt") for action in actions))
        self.assertTrue(any("deleted nat rule" in action for action in actions))

    def test_deprovision_without_pidfd_uses_revalidated_fallback_signals(self):
        ops = self.owned_ops(pidfd_supported=False)
        actions = NESTED_LAB.execute_deprovision(self.state, ops, execute=True)
        for node in self.state["topology"]["nodes"]:
            pid = 1000 + node["index"]
            self.assertIn((pid, NESTED_LAB.signal.SIGTERM), ops.kills)
            self.assertIn(f"stopped {node['name']} pid {pid}", actions)
        self.assertEqual(ops.pidfds, {})
        self.assertEqual(ops.closed_pidfds, [])

    def test_pid_matching_uses_recorded_versioned_binary_and_exact_disk_argument(self):
        alt_binary = self.temp / "cloud-hypervisor-v55"
        alt_binary.write_text("#!/bin/sh\n", encoding="utf-8")
        alt_binary.chmod(0o755)
        self.rewrite_state(lambda state: state["inputs"].update(ch_binary=str(alt_binary)))
        state = NESTED_LAB.load_lab_state(self.lab_root)
        node = state["topology"]["nodes"][0]
        pid = 3001
        disk_path = str(self.lab_root / node["disk_file"])
        (self.lab_root / node["pid_file"]).write_text(f"{pid}\n", encoding="utf-8")
        ops = FakeHostOps(
            cmdlines={
                pid: [
                    str(alt_binary),
                    "--disk",
                    f"path={disk_path},image_type=qcow2",
                ]
            },
            start_times={pid: "42"},
        )
        owned_pid, detail = NESTED_LAB._owned_pid_for_node(state, node, ops)
        self.assertEqual((owned_pid, detail), (pid, "owned"))
        self.assertTrue(
            NESTED_LAB._disk_argument_matches(
                [str(alt_binary), f"--disk=path={disk_path},image_type=qcow2"],
                disk_path,
            )
        )
        actions = NESTED_LAB.execute_deprovision(state, ops, execute=True)
        self.assertIn((pid, NESTED_LAB.signal.SIGTERM), ops.kills)
        self.assertIn(f"stopped node1 pid {pid}", actions)

    def test_spoofed_argv_and_unverifiable_exe_fail_closed(self):
        node = self.state["topology"]["nodes"][0]
        pid = 3501
        disk_path = str(self.lab_root / node["disk_file"])
        recorded_binary = self.state["inputs"]["ch_binary"]
        pid_file = self.lab_root / node["pid_file"]
        pid_file.write_text(f"{pid}\n", encoding="utf-8")
        other_binary = self.temp / "unrelated-binary"
        other_binary.write_text("#!/bin/sh\n", encoding="utf-8")
        other_binary.chmod(0o755)
        cmdline = [
            recorded_binary,
            "--disk",
            f"path={disk_path},image_type=qcow2",
        ]
        for label, exe in (("mismatched exe", str(other_binary)), ("unverifiable exe", None)):
            with self.subTest(label=label):
                ops = FakeHostOps(
                    cmdlines={pid: cmdline},
                    start_times={pid: "88"},
                    exes={pid: exe},
                )
                owned_pid, detail = NESTED_LAB._owned_pid_for_node(
                    self.state, node, ops
                )
                self.assertIsNone(owned_pid)
                self.assertIn("executable identity", detail)
                with self.assertRaisesRegex(NESTED_LAB.LabError, "unresolved"):
                    NESTED_LAB.execute_cleanup(self.state, ops, execute=True)
                self.assertEqual(ops.kills, [])
                self.assertEqual(ops.removed, [])
                self.assertTrue(self.lab_root.is_dir())

    def test_live_unrecognized_prefix_and_unverifiable_pids_fail_closed(self):
        node = self.state["topology"]["nodes"][0]
        pid_file = self.lab_root / node["pid_file"]
        disk_path = str(self.lab_root / node["disk_file"])
        recorded_binary = self.state["inputs"]["ch_binary"]
        pid = 4001
        scenarios = [
            (
                "unrecognized binary",
                {
                    pid: [
                        "/usr/bin/cloud-hypervisor",
                        "--disk",
                        f"path={disk_path},image_type=qcow2",
                    ]
                },
                {pid: "50"},
            ),
            (
                "disk prefix false match",
                {
                    pid: [
                        recorded_binary,
                        "--disk",
                        f"path={disk_path}.evil,image_type=qcow2",
                    ]
                },
                {pid: "51"},
            ),
            (
                "live pid without readable cmdline",
                {},
                {pid: "52"},
            ),
        ]
        for label, cmdlines, start_times in scenarios:
            with self.subTest(label=label):
                pid_file.write_text(f"{pid}\n", encoding="utf-8")
                ops = FakeHostOps(
                    cmdlines=cmdlines,
                    start_times=start_times,
                )
                with self.assertRaisesRegex(NESTED_LAB.LabError, "unresolved"):
                    NESTED_LAB.execute_cleanup(self.state, ops, execute=True)
                self.assertEqual(ops.kills, [])
                self.assertEqual(ops.removed, [])
                self.assertTrue(self.lab_root.is_dir())

        for invalid in ("not-a-pid", "0", "-5", "1"):
            with self.subTest(invalid=invalid):
                pid_file.write_text(invalid + "\n", encoding="utf-8")
                ops = FakeHostOps(euid=0)
                with self.assertRaisesRegex(NESTED_LAB.LabError, "unresolved"):
                    NESTED_LAB.execute_cleanup(self.state, ops, execute=True)
                self.assertEqual(ops.removed, [])
                self.assertTrue(self.lab_root.is_dir())

        # Point node1 at a live process in another lab path: fail closed, never
        # kill it and never delete the lab root.
        pid = 4002
        pid_file.write_text(f"{pid}\n", encoding="utf-8")
        foreign_pid_ops = FakeHostOps(
            cmdlines={
                pid: [
                    recorded_binary,
                    "--disk",
                    "path=/tmp/some-other-lab/node1.qcow2,image_type=qcow2",
                ]
            },
            start_times={pid: "53"},
        )
        owned_pid, detail = NESTED_LAB._owned_pid_for_node(
            self.state, node, foreign_pid_ops
        )
        self.assertIsNone(owned_pid)
        self.assertIn("not this lab's cloud-hypervisor", detail)
        with self.assertRaisesRegex(NESTED_LAB.LabError, "unresolved"):
            NESTED_LAB.execute_deprovision(self.state, foreign_pid_ops, execute=True)
        self.assertEqual(foreign_pid_ops.kills, [])

    def test_stop_revalidates_before_sigkill_and_avoids_pid_reuse(self):
        ops = self.owned_ops()

        def reuse_pid(pid, sig):
            if pid == 1001 and sig == NESTED_LAB.signal.SIGTERM:
                ops.cmdlines[pid] = ["/usr/bin/unrelated-process", "--flag"]
                ops.start_times[pid] = "reused-start-time"

        ops.on_kill = reuse_pid
        actions = NESTED_LAB.execute_deprovision(self.state, ops, execute=True)
        self.assertIn((1001, NESTED_LAB.signal.SIGTERM), ops.kills)
        self.assertNotIn((1001, NESTED_LAB.signal.SIGKILL), ops.kills)
        self.assertEqual(ops.cmdlines[1001], ["/usr/bin/unrelated-process", "--flag"])
        self.assertTrue(any(action.startswith("stopped node1 pid 1001") for action in actions))

    def test_signal_failure_propagates_and_cleanup_does_not_remove_root(self):
        ops = self.owned_ops(kill_error=NESTED_LAB.LabError("injected EPERM"))
        with self.assertRaisesRegex(NESTED_LAB.LabError, "injected EPERM"):
            NESTED_LAB.execute_deprovision(self.state, ops, execute=True)
        ops = self.owned_ops(kill_error=NESTED_LAB.LabError("injected EPERM"))
        with self.assertRaisesRegex(NESTED_LAB.LabError, "injected EPERM"):
            NESTED_LAB.execute_cleanup(self.state, ops, execute=True)
        self.assertEqual(ops.removed, [])
        self.assertTrue(self.lab_root.is_dir())

    def test_sigkill_resistant_process_blocks_cleanup(self):
        ops = self.owned_ops(sticky_pids={1001, 1002, 1003})
        with self.assertRaisesRegex(NESTED_LAB.LabError, "still running after SIGKILL"):
            NESTED_LAB.execute_cleanup(self.state, ops, execute=True)
        self.assertIn((1001, NESTED_LAB.signal.SIGTERM), ops.kills)
        self.assertIn((1001, NESTED_LAB.signal.SIGKILL), ops.kills)
        self.assertEqual(ops.pidfds, {})
        self.assertEqual(ops.removed, [])
        self.assertTrue(self.lab_root.is_dir())

    def test_deprovision_execute_requires_root(self):
        ops = self.owned_ops(euid=1000)
        with self.assertRaisesRegex(NESTED_LAB.LabError, "must run as root"):
            NESTED_LAB.execute_deprovision(self.state, ops, execute=True)
        self.assertEqual(ops.kills, [])
        self.assertFalse(any(name == "run" for name, _ in ops.calls))

    def test_cleanup_rejects_unsafe_parent_hierarchy(self):
        original_mode = stat.S_IMODE(self.temp.stat().st_mode)
        os.chmod(self.temp, 0o777)
        try:
            with self.assertRaisesRegex(NESTED_LAB.LabError, "unsafe lab root parent"):
                NESTED_LAB.load_lab_state(self.lab_root)
            ops = FakeHostOps(euid=0)
            with self.assertRaisesRegex(NESTED_LAB.LabError, "unsafe lab root parent"):
                NESTED_LAB.execute_cleanup(self.state, ops, execute=True)
            self.assertEqual(ops.removed, [])
            self.assertTrue(self.lab_root.is_dir())
        finally:
            os.chmod(self.temp, original_mode)

        if os.geteuid() == 0:
            os.chown(self.temp, 65534, -1)
            try:
                with self.assertRaisesRegex(NESTED_LAB.LabError, "unsafe lab root parent"):
                    NESTED_LAB.load_lab_state(self.lab_root)
            finally:
                os.chown(self.temp, 0, -1)
        self.assertTrue(self.lab_root.is_dir())

    def test_cleanup_fd_relative_deletion_rejects_path_swap_and_symlink_escape(self):
        outside = self.temp / "outside"
        outside.mkdir(mode=0o700)
        sentinel = outside / "keep.txt"
        sentinel.write_text("keep\n", encoding="utf-8")
        (self.lab_root / "escape-link").symlink_to(outside)

        # Opening the validated handle swaps the path out from under cleanup:
        # fd-relative deletion must refuse to touch the substituted directory.
        handle = NESTED_LAB._open_lab_root_handle(self.lab_root)
        swapped = self.temp / "swapped-lab"
        os.rename(self.lab_root, swapped)
        replacement = self.lab_root
        replacement.mkdir(mode=0o700)
        replacement_sentinel = replacement / "replacement.txt"
        replacement_sentinel.write_text("do not delete\n", encoding="utf-8")
        try:
            with self.assertRaisesRegex(NESTED_LAB.LabError, "identity changed"):
                NESTED_LAB.HostOps().remove_tree(
                    self.lab_root,
                    parent_fd=handle.parent_fd,
                    root_fd=handle.root_fd,
                    expected_stat=handle.root_stat,
                )
            self.assertTrue(replacement_sentinel.is_file())
            self.assertTrue((swapped / "escape-link").is_symlink())
            self.assertTrue((swapped / NESTED_LAB.OWNER_TOKEN_FILE).is_file())
        finally:
            handle.close()
            replacement_sentinel.unlink()
            replacement.rmdir()
            os.rename(swapped, self.lab_root)

        ops = self.owned_ops()
        actions = NESTED_LAB.execute_cleanup(self.state, ops, execute=True)
        self.assertFalse(self.lab_root.exists())
        self.assertIn(f"removed lab root {self.lab_root}", actions)
        self.assertTrue(sentinel.is_file())
        self.assertEqual(sentinel.read_text(encoding="utf-8"), "keep\n")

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
        with self.assertRaisesRegex(NESTED_LAB.LabError, "missing harness ownership marker"):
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


def good_run_record() -> dict:
    return {
        "schema": NESTED_LAB.RUN_RECORD_SCHEMA,
        "run_id": "2026-12-30T120000Z-3-node-53b1fa2",
        "topology_profile": "3-node",
        "commit": "53b1fa23",
        "host_facts": {
            "nested_kvm": True,
            "kernel": "6.8.0-fixture",
            "cloud_hypervisor": "cloud-hypervisor v55.0",
        },
        "inputs": {
            "base_image": {"path": "/lab/base.raw", "sha256": "a" * 64},
            "ch_binary": {"path": "/lab/bin/cloud-hypervisor", "sha256": "b" * 64},
            "kernel": {"path": "/lab/vmlinuz", "sha256": "c" * 64},
            "initramfs": {"path": "/lab/initrd.img", "sha256": "d" * 64},
        },
        "package_versions": {"chv-node": "0.4.0", "chv-controlplane": "0.4.0"},
        "rows": [
            {
                "id": "NL-S1",
                "status": "pass",
                "artifacts": ["artifacts/nl-s1.log"],
            },
            {
                "id": "NL-M5",
                "status": "refusal",
                "refusal_code": "MIGRATION_NETWORK_UNISOLATED",
                "artifacts": ["artifacts/nl-m5.json"],
            },
        ],
        "not_run": [{"id": "NL-M6", "reason": "pause-first refusal leg not run in this prep"}],
        "non_claims": ["No live qualification claim; run record fixture only."],
        "overall_status": "pass",
    }


class ScenarioEvidenceRecordTests(unittest.TestCase):
    def test_scenario_manifest_matches_declared_matrix_rows(self):
        manifest = NESTED_LAB.load_scenario_manifest()
        self.assertEqual(manifest["schema"], NESTED_LAB.SCENARIO_MANIFEST_SCHEMA)
        manifest_ids = {scenario["id"] for scenario in manifest["scenarios"]}
        matrix = (ROOT / "docs/labs/nested-lab-matrix.md").read_text(encoding="utf-8")
        matrix_ids = set(re.findall(r"^\| (NL-[A-Z]+[0-9]+) \|", matrix, flags=re.MULTILINE))
        self.assertEqual(manifest_ids, matrix_ids)

        invalid = copy.deepcopy(manifest)
        invalid["scenarios"].append(copy.deepcopy(invalid["scenarios"][0]))
        with self.assertRaisesRegex(NESTED_LAB.LabError, "duplicate scenario id"):
            NESTED_LAB.validate_scenario_manifest(invalid)

        bad_profile = copy.deepcopy(manifest)
        bad_profile["scenarios"][0]["profiles"] = ["4-node"]
        with self.assertRaisesRegex(NESTED_LAB.LabError, "profiles must be"):
            NESTED_LAB.validate_scenario_manifest(bad_profile)

    def test_valid_run_record_passes_offline_with_no_host_side_effects(self):
        with mock.patch.object(
            NESTED_LAB,
            "HostOps",
            side_effect=AssertionError("run-record validation must not touch host ops"),
        ), mock.patch.object(
            NESTED_LAB.subprocess,
            "run",
            side_effect=AssertionError("run-record validation must not invoke commands"),
        ):
            summary = NESTED_LAB.validate_run_record(good_run_record())
        self.assertEqual(summary["overall_status"], "pass")
        self.assertEqual(summary["rows"], 2)
        self.assertEqual(summary["not_run"], 1)
        self.assertEqual(summary["status_counts"]["refusal"], 1)
        self.assertEqual(summary["artifacts"], 2)

        # A failure/blocker row may be recorded, but overall_status must preserve it.
        failing = good_run_record()
        failing["rows"][0]["status"] = "fail"
        failing["rows"][0]["failure_reason"] = "source resumed after cutover"
        failing["overall_status"] = "fail"
        summary = NESTED_LAB.validate_run_record(failing)
        self.assertEqual(summary["overall_status"], "fail")

        blocker = good_run_record()
        blocker["rows"][0]["status"] = "blocker"
        blocker["rows"][0]["linked_issue"] = "#865"
        blocker["overall_status"] = "blocker"
        self.assertEqual(NESTED_LAB.validate_run_record(blocker)["overall_status"], "blocker")

    def test_run_record_rejects_invalid_fields_and_vocabulary(self):
        mutations = [
            (lambda r: r.update(schema="other"), "schema must be"),
            (lambda r: r.update(run_id="not-a-run-id"), "run_id must match"),
            (
                lambda r: r.update(run_id="2026-12-30T120000Z-5-node-53b1fa2"),
                "does not match topology_profile",
            ),
            (lambda r: r.update(topology_profile="5-node"), "does not match topology_profile"),
            (lambda r: r.update(commit="53b1fa99"), "does not match run_id short sha"),
            (lambda r: r.update(commit="not-hex"), "commit must be"),
            (lambda r: r["host_facts"].update(nested_kvm="yes"), "nested_kvm must be a boolean"),
            (lambda r: r["inputs"]["kernel"].update(sha256="short"), "sha256 must be"),
            (lambda r: r.update(package_versions={}), "package_versions must be"),
            (lambda r: r["rows"][0].update(id="NL-Z9"), "not in the declared scenario manifest"),
            (lambda r: r["rows"].append(copy.deepcopy(r["rows"][0])), "duplicate row id"),
            (lambda r: r["rows"][0].update(status="skipped"), "status must be one of"),
            (lambda r: r["rows"][1].pop("refusal_code"), "refusal_code"),
            (lambda r: r["rows"][0].update(artifacts=[]), "artifacts must be"),
            (lambda r: r["rows"][0].update(artifacts=["/abs/log"]), "relative path"),
            (lambda r: r["rows"][0].update(artifacts=["../escape/log"]), "without '..'"),
            (lambda r: r.update(not_run=[{"id": "NL-Z9", "reason": "x"}]), "not in the declared scenario manifest"),
            (lambda r: r.update(not_run=[{"id": "NL-S1", "reason": "dup"}]), "also present in rows"),
            (lambda r: r.update(non_claims=[]), "non_claims must be"),
            (lambda r: r.update(overall_status="skipped"), "overall_status must be"),
        ]
        for mutate, expected in mutations:
            with self.subTest(expected=expected):
                record = good_run_record()
                mutate(record)
                with self.assertRaisesRegex(NESTED_LAB.LabError, expected):
                    NESTED_LAB.validate_run_record(record)

    def test_run_record_requires_failure_preservation_and_profile_declaration(self):
        fail_hidden_as_pass = good_run_record()
        fail_hidden_as_pass["rows"][0]["status"] = "fail"
        fail_hidden_as_pass["rows"][0]["failure_reason"] = "data corruption"
        with self.assertRaisesRegex(NESTED_LAB.LabError, "failure preservation"):
            NESTED_LAB.validate_run_record(fail_hidden_as_pass)

        missing_reason = good_run_record()
        missing_reason["rows"][0]["status"] = "fail"
        missing_reason["overall_status"] = "fail"
        with self.assertRaisesRegex(NESTED_LAB.LabError, "failure_reason"):
            NESTED_LAB.validate_run_record(missing_reason)

        blocker_hidden = good_run_record()
        blocker_hidden["rows"][0]["status"] = "blocker"
        blocker_hidden["rows"][0]["linked_issue"] = "#865"
        with self.assertRaisesRegex(NESTED_LAB.LabError, "failure preservation"):
            NESTED_LAB.validate_run_record(blocker_hidden)

        bad_issue = good_run_record()
        bad_issue["rows"][0]["status"] = "blocker"
        bad_issue["rows"][0]["linked_issue"] = "issue 865"
        bad_issue["overall_status"] = "blocker"
        with self.assertRaisesRegex(NESTED_LAB.LabError, "linked_issue"):
            NESTED_LAB.validate_run_record(bad_issue)

        wrong_profile = good_run_record()
        wrong_profile["run_id"] = "2026-12-30T120000Z-5-node-53b1fa2"
        wrong_profile["topology_profile"] = "5-node"
        with self.assertRaisesRegex(NESTED_LAB.LabError, "NL-M5 is not declared"):
            NESTED_LAB.validate_run_record(wrong_profile)

        wrong_not_run_profile = good_run_record()
        wrong_not_run_profile["run_id"] = "2026-12-30T120000Z-5-node-53b1fa2"
        wrong_not_run_profile["topology_profile"] = "5-node"
        wrong_not_run_profile["rows"] = [wrong_not_run_profile["rows"][0]]
        with self.assertRaisesRegex(
            NESTED_LAB.LabError, r"not_run\[0\]\.id NL-M6 is not declared"
        ):
            NESTED_LAB.validate_run_record(wrong_not_run_profile)

    def test_load_run_record_rejects_invalid_utf8_as_lab_error(self):
        tempdir = tempfile.TemporaryDirectory()
        self.addCleanup(tempdir.cleanup)
        record_path = Path(tempdir.name) / "run-record.json"
        record_path.write_bytes(b"\xff\xfe\x00")
        with self.assertRaisesRegex(NESTED_LAB.LabError, "cannot read run record"):
            NESTED_LAB.load_run_record(record_path)
        stderr = io.StringIO()
        with contextlib.redirect_stderr(stderr):
            rc = NESTED_LAB.main(["validate-run-record", "--record", str(record_path)])
        self.assertEqual(rc, 2)
        self.assertIn("cannot read run record", stderr.getvalue())

    def test_run_record_artifact_base_checks_existence_and_escape(self):
        tempdir = tempfile.TemporaryDirectory()
        self.addCleanup(tempdir.cleanup)
        base = Path(tempdir.name)
        (base / "artifacts").mkdir()
        (base / "artifacts/nl-s1.log").write_text("log\n", encoding="utf-8")
        (base / "artifacts/nl-m5.json").write_text("{}\n", encoding="utf-8")
        record = good_run_record()

        summary = NESTED_LAB.validate_run_record(record, artifact_base=base)
        self.assertEqual(summary["artifacts"], 2)

        (base / "artifacts/nl-m5.json").unlink()
        with self.assertRaisesRegex(NESTED_LAB.LabError, "artifact does not exist"):
            NESTED_LAB.validate_run_record(record, artifact_base=base)

        outside_dir = tempfile.TemporaryDirectory()
        self.addCleanup(outside_dir.cleanup)
        outside = Path(outside_dir.name) / "outside.txt"
        outside.write_text("secret\n", encoding="utf-8")
        (base / "artifacts/nl-m5.json").symlink_to(outside)
        with self.assertRaisesRegex(NESTED_LAB.LabError, "escapes artifact base"):
            NESTED_LAB.validate_run_record(record, artifact_base=base)

    def test_cli_validation_commands_are_offline_and_fail_closed(self):
        tempdir = tempfile.TemporaryDirectory()
        self.addCleanup(tempdir.cleanup)
        temp = Path(tempdir.name)
        record_path = temp / "run-record.json"
        record_path.write_text(json.dumps(good_run_record()), encoding="utf-8")

        stdout = io.StringIO()
        with mock.patch.object(
            NESTED_LAB, "HostOps", side_effect=AssertionError("must not collect host state")
        ), mock.patch.object(
            NESTED_LAB.subprocess,
            "run",
            side_effect=AssertionError("must not invoke commands"),
        ):
            with contextlib.redirect_stdout(stdout):
                rc = NESTED_LAB.main(["validate-scenarios"])
                self.assertEqual(rc, 0)
                rc = NESTED_LAB.main(["validate-run-record", "--record", str(record_path)])
                self.assertEqual(rc, 0)
        output = stdout.getvalue()
        self.assertIn("scenario-manifest ok: scenarios=23", output)
        self.assertIn("run-record ok: run_id=2026-12-30T120000Z-3-node-53b1fa2", output)

        invalid_record = good_run_record()
        invalid_record["overall_status"] = "pass"
        invalid_record["rows"][0]["status"] = "fail"
        invalid_record["rows"][0]["failure_reason"] = "kept"
        record_path.write_text(json.dumps(invalid_record), encoding="utf-8")
        stderr = io.StringIO()
        with contextlib.redirect_stderr(stderr):
            rc = NESTED_LAB.main(["validate-run-record", "--record", str(record_path)])
        self.assertEqual(rc, 2)
        self.assertIn("failure preservation", stderr.getvalue())


class ScenarioPlanTests(unittest.TestCase):
    def test_scenario_plan_resolves_manifest_rows_offline_and_deterministically(self):
        manifest = NESTED_LAB.load_scenario_manifest()
        manifest_rows = {row["id"]: row for row in manifest["scenarios"]}
        with mock.patch.object(
            NESTED_LAB, "HostOps", side_effect=AssertionError("must not collect host state")
        ), mock.patch.object(
            NESTED_LAB.subprocess, "run", side_effect=AssertionError("must not invoke commands")
        ), mock.patch.object(
            NESTED_LAB,
            "collect_host_observation",
            side_effect=AssertionError("must not probe host"),
        ), mock.patch.object(
            NESTED_LAB,
            "render_lab",
            side_effect=AssertionError("must not render or write lab assets"),
        ), mock.patch.object(
            NESTED_LAB,
            "execute_provision",
            side_effect=AssertionError("must not provision"),
        ), mock.patch.object(
            NESTED_LAB,
            "execute_deprovision",
            side_effect=AssertionError("must not deprovision"),
        ), mock.patch.object(
            NESTED_LAB,
            "execute_cleanup",
            side_effect=AssertionError("must not clean up"),
        ):
            plan = NESTED_LAB.build_scenario_plan("3-node", ["NL-E1", "NL-F2"])
            repeated = NESTED_LAB.build_scenario_plan("3-node", ["NL-E1", "NL-F2"])
        self.assertEqual(plan, repeated)
        self.assertEqual(json.dumps(plan, sort_keys=True), json.dumps(repeated, sort_keys=True))
        self.assertEqual(plan["schema"], NESTED_LAB.SCENARIO_PLAN_SCHEMA)
        self.assertEqual(plan["mode"], "offline-dry-run")
        self.assertFalse(plan["executes_scenarios"])
        self.assertFalse(plan["host_access"])
        self.assertEqual(plan["profile"]["name"], "3-node")
        self.assertEqual(plan["profile"]["control_plane_node"], "node2")
        self.assertEqual(plan["profile"]["agent_nodes"], ["node1", "node3"])
        self.assertEqual(plan["profile"]["totals"]["vcpus"], 18)
        self.assertTrue(any("20 vCPU" in item for item in plan["profile_prerequisites"]))
        self.assertTrue(any("no concurrent live /dev/kvm" in item for item in plan["profile_prerequisites"]))
        self.assertTrue(plan["global_stop_conditions"])
        self.assertTrue(plan["non_claims"])
        self.assertEqual([row["id"] for row in plan["scenarios"]], ["NL-E1", "NL-F2"])
        for planned in plan["scenarios"]:
            source = manifest_rows[planned["id"]]
            self.assertEqual(planned["assertion"], source["assertion"])
            self.assertEqual(planned["forbidden_outcomes"], source["forbidden_outcomes"])
            self.assertEqual(planned["prerequisites"], source["prerequisites"])
            self.assertEqual(planned["expected_evidence"], source["expected_evidence"])
            self.assertEqual(planned["stop_conditions"], source["stop_conditions"])
            self.assertTrue(planned["prerequisites"])
            self.assertTrue(planned["expected_evidence"])
            self.assertTrue(planned["stop_conditions"])

        stdout = io.StringIO()
        with mock.patch.object(
            NESTED_LAB, "HostOps", side_effect=AssertionError("must not collect host state")
        ), mock.patch.object(
            NESTED_LAB.subprocess, "run", side_effect=AssertionError("must not invoke commands")
        ):
            with contextlib.redirect_stdout(stdout):
                rc = NESTED_LAB.main(
                    ["scenario-plan", "--profile", "3-node", "--scenario", "NL-E1", "--json"]
                )
        self.assertEqual(rc, 0)
        cli_plan = json.loads(stdout.getvalue())
        self.assertEqual(cli_plan, NESTED_LAB.build_scenario_plan("3-node", ["NL-E1"]))

        stdout = io.StringIO()
        with contextlib.redirect_stdout(stdout):
            rc = NESTED_LAB.main(
                ["scenario-plan", "--profile", "3-node", "--scenario", "NL-E1"]
            )
        self.assertEqual(rc, 0)
        text = stdout.getvalue()
        self.assertIn("scenario-plan: offline dry-run (no host access, no scenario execution)", text)
        self.assertIn("scenario NL-E1", text)
        self.assertIn("required prerequisites:", text)
        self.assertIn("forbidden outcomes:", text)
        self.assertIn("expected evidence/artifacts:", text)
        self.assertIn("stop conditions:", text)
        self.assertIn("checksum mismatch accepted", text)
        self.assertIn("Real byte checksum/commit outputs", text)

    def test_scenario_plan_all_and_profile_filtering(self):
        manifest = NESTED_LAB.load_scenario_manifest()
        all_three = NESTED_LAB.build_scenario_plan("3-node", [], select_all=True)
        default_three = NESTED_LAB.build_scenario_plan("3-node", None)
        self.assertEqual(all_three, default_three)
        self.assertEqual(len(all_three["scenarios"]), len(manifest["scenarios"]))

        all_five = NESTED_LAB.build_scenario_plan("5-node", [], select_all=True)
        five_ids = {row["id"] for row in all_five["scenarios"]}
        expected_five = {
            row["id"] for row in manifest["scenarios"] if "5-node" in row["profiles"]
        }
        self.assertEqual(five_ids, expected_five)
        self.assertNotIn("NL-M5", five_ids)
        self.assertNotIn("NL-S3", five_ids)
        self.assertEqual(all_five["profile"]["enrolled_agent_count"], 4)
        self.assertTrue(any("32 vCPU" in item for item in all_five["profile_prerequisites"]))

        stdout = io.StringIO()
        with contextlib.redirect_stdout(stdout):
            rc = NESTED_LAB.main(
                [
                    "scenario-dry-run",
                    "--profile",
                    "3-node",
                    "--scenario",
                    "NL-E1,NL-F2",
                    "--json",
                ]
            )
        self.assertEqual(rc, 0)
        self.assertEqual(
            [row["id"] for row in json.loads(stdout.getvalue())["scenarios"]],
            ["NL-E1", "NL-F2"],
        )

        with self.assertRaisesRegex(NESTED_LAB.LabError, "--all cannot be combined"):
            NESTED_LAB.build_scenario_plan("3-node", ["NL-E1"], select_all=True)
        with self.assertRaisesRegex(NESTED_LAB.LabError, "duplicate scenario selection"):
            NESTED_LAB.build_scenario_plan("3-node", ["NL-E1", "NL-E1"])

    def test_scenario_plan_fails_closed_on_unknown_or_malformed_inputs(self):
        with self.assertRaisesRegex(NESTED_LAB.LabError, "unknown scenario profile '4-node'"):
            NESTED_LAB.build_scenario_plan("4-node", ["NL-E1"])
        with self.assertRaisesRegex(NESTED_LAB.LabError, "unknown scenario id 'NL-Z9'"):
            NESTED_LAB.build_scenario_plan("3-node", ["NL-Z9"])
        with self.assertRaisesRegex(
            NESTED_LAB.LabError, "scenario NL-M5 is not declared for topology profile 5-node"
        ):
            NESTED_LAB.build_scenario_plan("5-node", ["NL-M5"])

        manifest = NESTED_LAB.load_scenario_manifest()
        malformed_cases = [
            (
                "prerequisites must be a non-empty list",
                lambda m: m["scenarios"][0].update(prerequisites=[]),
            ),
            (
                "expected_evidence must be a non-empty list",
                lambda m: m["scenarios"][0].update(expected_evidence="not-a-list"),
            ),
            (
                "stop_conditions must be a non-empty list",
                lambda m: m["scenarios"][0].update(stop_conditions=["x", "x"]),
            ),
            (
                "unknown field",
                lambda m: m["scenarios"][0].update(unexpected="value"),
            ),
            (
                "unknown manifest field",
                lambda m: m.update(unexpected=True),
            ),
            (
                "forbidden_outcomes must be a non-empty list of unique strings",
                lambda m: m["scenarios"][0].update(forbidden_outcomes=["same", "same"]),
            ),
        ]
        for expected, mutate in malformed_cases:
            with self.subTest(expected=expected):
                broken = copy.deepcopy(manifest)
                mutate(broken)
                with self.assertRaisesRegex(NESTED_LAB.LabError, expected):
                    NESTED_LAB.build_scenario_plan("3-node", ["NL-E1"], manifest=broken)

        legacy = copy.deepcopy(manifest)
        for scenario in legacy["scenarios"]:
            for field in ("prerequisites", "expected_evidence", "stop_conditions"):
                scenario.pop(field, None)
        NESTED_LAB.validate_scenario_manifest(legacy)
        legacy_plan = NESTED_LAB.build_scenario_plan("3-node", ["NL-S3"], manifest=legacy)
        row = legacy_plan["scenarios"][0]
        self.assertTrue(row["prerequisites"])
        self.assertTrue(row["expected_evidence"])
        self.assertEqual(
            row["stop_conditions"],
            [f"Stop immediately if forbidden outcome observed: {outcome}" for outcome in row["forbidden_outcomes"]],
        )

        tempdir = tempfile.TemporaryDirectory()
        self.addCleanup(tempdir.cleanup)
        temp = Path(tempdir.name)
        duplicate_keys = temp / "duplicate-keys.json"
        duplicate_keys.write_text('{"schema": "a", "schema": "b"}', encoding="utf-8")
        with self.assertRaisesRegex(NESTED_LAB.LabError, "duplicate object key"):
            NESTED_LAB.load_scenario_manifest(duplicate_keys)
        invalid_manifest = temp / "invalid.json"
        invalid_manifest.write_text('{"schema": "wrong"}', encoding="utf-8")
        stderr = io.StringIO()
        with mock.patch.object(
            NESTED_LAB, "HostOps", side_effect=AssertionError("must not collect host state")
        ), mock.patch.object(
            NESTED_LAB.subprocess, "run", side_effect=AssertionError("must not invoke commands")
        ):
            with contextlib.redirect_stderr(stderr):
                rc = NESTED_LAB.main(
                    [
                        "scenario-plan",
                        "--profile",
                        "3-node",
                        "--scenario",
                        "NL-E1",
                        "--manifest",
                        str(invalid_manifest),
                    ]
                )
        self.assertEqual(rc, 2)
        self.assertIn("invalid scenario manifest", stderr.getvalue())

        stderr = io.StringIO()
        with contextlib.redirect_stderr(stderr):
            rc = NESTED_LAB.main(
                ["scenario-plan", "--profile", "3-node", "--scenario", "NL-Z9"]
            )
        self.assertEqual(rc, 2)
        self.assertIn("unknown scenario id 'NL-Z9'", stderr.getvalue())

    def test_run_record_rejects_invalid_timestamp_dot_artifact_and_duplicate_keys(self):
        bad_timestamp = good_run_record()
        bad_timestamp["run_id"] = "2026-13-40T250000Z-3-node-53b1fa2"
        with self.assertRaisesRegex(NESTED_LAB.LabError, "timestamp must be a valid UTC date/time"):
            NESTED_LAB.validate_run_record(bad_timestamp)

        dot_artifact = good_run_record()
        dot_artifact["rows"][0]["artifacts"] = ["."]
        with self.assertRaisesRegex(NESTED_LAB.LabError, "not '.'"):
            NESTED_LAB.validate_run_record(dot_artifact)

        tempdir = tempfile.TemporaryDirectory()
        self.addCleanup(tempdir.cleanup)
        duplicate_record = Path(tempdir.name) / "duplicate-record.json"
        duplicate_record.write_text(
            '{"schema": "x", "schema": "y"}', encoding="utf-8"
        )
        with self.assertRaisesRegex(NESTED_LAB.LabError, "duplicate object key"):
            NESTED_LAB.load_run_record(duplicate_record)


class RunBundleInitTests(unittest.TestCase):
    def setUp(self):
        self.tempdir = tempfile.TemporaryDirectory()
        self.addCleanup(self.tempdir.cleanup)
        self.temp = Path(self.tempdir.name)
        self.commit = "53b1fa23"
        self.run_id = "2026-12-30T120000Z-3-node-53b1fa2"

    def init_offline(self, profile="3-node", commit=None, run_id=None, bundle=None, **kwargs):
        bundle = bundle if bundle is not None else self.temp / "bundle"
        with mock.patch.object(
            NESTED_LAB, "HostOps", side_effect=AssertionError("must not collect host state")
        ), mock.patch.object(
            NESTED_LAB.subprocess,
            "run",
            side_effect=AssertionError("must not invoke commands"),
        ):
            return NESTED_LAB.init_run_bundle(
                profile,
                commit if commit is not None else self.commit,
                run_id if run_id is not None else self.run_id,
                bundle,
                **kwargs,
            )

    def test_init_run_bundle_creates_fail_closed_offline_skeleton(self):
        bundle = self.temp / "bundle-3"
        summary = self.init_offline(bundle=bundle)

        self.assertEqual(summary["mode"], "offline-skeleton")
        self.assertTrue(summary["offline"])
        self.assertTrue(summary["skeleton"])
        self.assertFalse(summary["is_evidence"])
        self.assertEqual(summary["bundle_dir"], str(bundle))
        self.assertEqual(summary["record_path"], str(bundle / "run-record.json"))
        self.assertEqual(summary["artifacts_path"], str(bundle / "artifacts"))
        self.assertEqual(summary["profile"], "3-node")
        self.assertEqual(summary["commit"], self.commit)
        self.assertEqual(summary["run_id"], self.run_id)
        self.assertEqual(summary["not_run_count"], 23)

        self.assertEqual(stat.S_IMODE(bundle.stat().st_mode), 0o700)
        self.assertEqual(stat.S_IMODE((bundle / "artifacts").stat().st_mode), 0o700)
        self.assertEqual(
            stat.S_IMODE((bundle / "run-record.json").stat().st_mode), 0o600
        )
        self.assertTrue((bundle / "artifacts").is_dir())

        manifest = NESTED_LAB.load_scenario_manifest()
        expected_ids = [
            scenario["id"]
            for scenario in manifest["scenarios"]
            if "3-node" in scenario["profiles"]
        ]
        self.assertEqual(len(expected_ids), 23)
        record = json.loads((bundle / "run-record.json").read_text(encoding="utf-8"))
        self.assertEqual(record["schema"], NESTED_LAB.RUN_RECORD_SCHEMA)
        self.assertEqual(record["run_id"], self.run_id)
        self.assertEqual(record["topology_profile"], "3-node")
        self.assertEqual(record["commit"], self.commit)
        self.assertEqual(
            record["host_facts"],
            {"nested_kvm": None, "kernel": "", "cloud_hypervisor": ""},
        )
        self.assertEqual(
            record["inputs"],
            {
                key: {"path": "", "sha256": ""}
                for key in ("base_image", "ch_binary", "kernel", "initramfs")
            },
        )
        self.assertEqual(record["package_versions"], {})
        self.assertEqual(record["rows"], [])
        self.assertEqual(
            [entry["id"] for entry in record["not_run"]], expected_ids
        )
        self.assertTrue(all(entry["reason"] == "" for entry in record["not_run"]))
        self.assertEqual(record["non_claims"], [])
        self.assertEqual(record["overall_status"], "PENDING")

        with self.assertRaises(NESTED_LAB.LabError) as raised:
            NESTED_LAB.validate_run_record(record)
        message = str(raised.exception)
        self.assertIn("invalid run record", message)
        self.assertIn("nested_kvm must be a boolean", message)
        self.assertIn("package_versions must be", message)
        self.assertIn("rows must be a non-empty list", message)
        self.assertIn("not_run[0].reason", message)
        self.assertIn("non_claims must be", message)
        self.assertIn("overall_status must be", message)

    def test_init_run_bundle_five_node_filters_not_run_and_cli_json(self):
        bundle = self.temp / "bundle-5"
        run_id = "2026-12-30T120000Z-5-node-53b1fa2"
        stdout = io.StringIO()
        with mock.patch.object(
            NESTED_LAB, "HostOps", side_effect=AssertionError("must not collect host state")
        ), mock.patch.object(
            NESTED_LAB.subprocess,
            "run",
            side_effect=AssertionError("must not invoke commands"),
        ):
            with contextlib.redirect_stdout(stdout):
                rc = NESTED_LAB.main(
                    [
                        "init-run-bundle",
                        "--profile",
                        "5-node",
                        "--commit",
                        self.commit,
                        "--run-id",
                        run_id,
                        "--bundle-dir",
                        str(bundle),
                        "--json",
                    ]
                )
        self.assertEqual(rc, 0)
        output = stdout.getvalue()
        summary = json.loads(output)
        self.assertEqual(output, json.dumps(summary, indent=2, sort_keys=True) + "\n")
        self.assertEqual(summary["profile"], "5-node")
        self.assertEqual(summary["not_run_count"], 19)
        self.assertEqual(summary["mode"], "offline-skeleton")
        self.assertFalse(summary["is_evidence"])

        record = json.loads((bundle / "run-record.json").read_text(encoding="utf-8"))
        not_run_ids = [entry["id"] for entry in record["not_run"]]
        manifest = NESTED_LAB.load_scenario_manifest()
        expected = [
            scenario["id"]
            for scenario in manifest["scenarios"]
            if "5-node" in scenario["profiles"]
        ]
        self.assertEqual(not_run_ids, expected)
        self.assertEqual(len(not_run_ids), 19)
        for excluded in ("NL-M5", "NL-M6", "NL-M7", "NL-S3"):
            self.assertNotIn(excluded, not_run_ids)

    def test_cli_init_run_bundle_text_output_is_non_evidence_skeleton(self):
        bundle = self.temp / "bundle-text"
        stdout = io.StringIO()
        with mock.patch.object(
            NESTED_LAB, "HostOps", side_effect=AssertionError("must not collect host state")
        ), mock.patch.object(
            NESTED_LAB.subprocess,
            "run",
            side_effect=AssertionError("must not invoke commands"),
        ):
            with contextlib.redirect_stdout(stdout):
                rc = NESTED_LAB.main(
                    [
                        "init-run-bundle",
                        "--profile",
                        "3-node",
                        "--commit",
                        self.commit,
                        "--run-id",
                        self.run_id,
                        "--bundle-dir",
                        str(bundle),
                    ]
                )
        self.assertEqual(rc, 0)
        text = stdout.getvalue()
        self.assertIn("offline skeleton only", text)
        self.assertIn("NOT evidence", text)
        self.assertIn("validate-run-record", text)
        self.assertIn("must fail until filled", text)
        self.assertIn(f"bundle_dir={bundle}", text)
        self.assertIn(f"record={bundle / 'run-record.json'}", text)
        self.assertIn(f"artifacts={bundle / 'artifacts'}", text)
        self.assertIn(f"run_id={self.run_id}", text)
        self.assertIn("not_run=23", text)
        self.assertTrue((bundle / "run-record.json").is_file())

    def test_init_run_bundle_refuses_existing_symlink_and_unsafe_paths(self):
        existing = self.temp / "existing-bundle"
        existing.mkdir(mode=0o700)
        sentinel = existing / "run-record.json"
        sentinel.write_text("do not rewrite\n", encoding="utf-8")
        with self.assertRaisesRegex(
            NESTED_LAB.LabError, "refusing to reuse existing bundle dir"
        ):
            self.init_offline(bundle=existing)
        self.assertEqual(sentinel.read_text(encoding="utf-8"), "do not rewrite\n")
        self.assertEqual([entry.name for entry in existing.iterdir()], ["run-record.json"])

        real_target = self.temp / "real-target"
        real_target.mkdir()
        symlink_bundle = self.temp / "symlink-bundle"
        symlink_bundle.symlink_to(real_target)
        with self.assertRaisesRegex(NESTED_LAB.LabError, "symlink component"):
            self.init_offline(bundle=symlink_bundle)
        self.assertEqual(list(real_target.iterdir()), [])
        self.assertTrue(symlink_bundle.is_symlink())

        real_parent = self.temp / "real-parent"
        real_parent.mkdir()
        symlink_parent = self.temp / "symlink-parent"
        symlink_parent.symlink_to(real_parent)
        with self.assertRaisesRegex(NESTED_LAB.LabError, "symlink component"):
            self.init_offline(bundle=symlink_parent / "bundle")
        self.assertEqual(list(real_parent.iterdir()), [])

        with self.assertRaisesRegex(NESTED_LAB.LabError, "must be absolute"):
            self.init_offline(bundle=Path("relative-bundle"))
        with self.assertRaisesRegex(NESTED_LAB.LabError, "normalised without"):
            self.init_offline(bundle=f"{self.temp}/x/../bundle")
        with self.assertRaisesRegex(NESTED_LAB.LabError, "normalised without"):
            self.init_offline(bundle=f"{self.temp}/./bundle")
        with self.assertRaisesRegex(
            NESTED_LAB.LabError, "parent must exist as a directory"
        ):
            self.init_offline(bundle=self.temp / "missing-parent" / "bundle")
        not_a_dir = self.temp / "not-a-dir"
        not_a_dir.write_text("x", encoding="utf-8")
        with self.assertRaisesRegex(
            NESTED_LAB.LabError, "parent must exist as a directory"
        ):
            self.init_offline(bundle=not_a_dir / "bundle")
        self.assertFalse((self.temp / "x").exists())
        self.assertFalse((self.temp / "bundle").exists())

        existing_file = self.temp / "existing-file-bundle"
        existing_file.write_text("existing file sentinel\n", encoding="utf-8")
        with self.assertRaisesRegex(
            NESTED_LAB.LabError, "refusing to reuse existing bundle dir"
        ):
            self.init_offline(bundle=existing_file)
        self.assertEqual(
            existing_file.read_text(encoding="utf-8"),
            "existing file sentinel\n",
        )

        broken_link = self.temp / "broken-bundle-link"
        broken_link.symlink_to(self.temp / "missing-target")
        with self.assertRaisesRegex(NESTED_LAB.LabError, "symlink component"):
            self.init_offline(bundle=broken_link)
        self.assertTrue(broken_link.is_symlink())

        ambiguous = "//" + str(self.temp / "bundle").lstrip("/")
        with self.assertRaisesRegex(NESTED_LAB.LabError, "ambiguous '//' anchor"):
            self.init_offline(bundle=ambiguous)
        with self.assertRaisesRegex(NESTED_LAB.LabError, "NUL byte"):
            self.init_offline(bundle=f"{self.temp}/bad\0bundle")
        with self.assertRaisesRegex(NESTED_LAB.LabError, "invalid bundle dir path"):
            self.init_offline(bundle=object())

    def test_init_run_bundle_fails_closed_before_creation_on_invalid_inputs(self):
        bundle = self.temp / "never-created"
        cases = [
            ("short commit", {"commit": "53b1fa"}, "commit must be"),
            ("uppercase commit", {"commit": "53B1FA23"}, "commit must be"),
            ("malformed run id", {"run_id": "not-a-run-id"}, "run_id must match"),
            (
                "invalid timestamp",
                {"run_id": "2026-13-40T250000Z-3-node-53b1fa2"},
                "timestamp must be a valid UTC",
            ),
            (
                "profile mismatch",
                {"run_id": "2026-12-30T120000Z-5-node-53b1fa2"},
                "does not match topology_profile",
            ),
            (
                "short sha mismatch",
                {"run_id": "2026-12-30T120000Z-3-node-deadbee"},
                "does not match run_id short sha",
            ),
            ("unknown profile", {"profile": "4-node"}, "unknown scenario profile"),
        ]
        for label, overrides, expected in cases:
            with self.subTest(label=label):
                with self.assertRaisesRegex(NESTED_LAB.LabError, expected):
                    self.init_offline(bundle=bundle, **overrides)
                self.assertFalse(bundle.exists())
                self.assertFalse(bundle.is_symlink())

        manifest = copy.deepcopy(NESTED_LAB.load_scenario_manifest())
        manifest["profiles"] = ["5-node"]
        manifest["scenarios"] = [
            scenario for scenario in manifest["scenarios"] if "5-node" in scenario["profiles"]
        ]
        for scenario in manifest["scenarios"]:
            scenario["profiles"] = ["5-node"]
        NESTED_LAB.validate_scenario_manifest(manifest)
        with self.assertRaisesRegex(NESTED_LAB.LabError, "unknown scenario profile"):
            self.init_offline(bundle=bundle, manifest=manifest)
        self.assertFalse(bundle.exists())

        malformed_manifest = self.temp / "malformed-manifest.json"
        malformed_manifest.write_text(
            json.dumps(
                {
                    "schema": NESTED_LAB.SCENARIO_MANIFEST_SCHEMA,
                    "profiles": ["3-node"],
                    "scenarios": [],
                }
            ),
            encoding="utf-8",
        )
        stderr = io.StringIO()
        with contextlib.redirect_stderr(stderr):
            rc = NESTED_LAB.main(
                [
                    "init-run-bundle",
                    "--profile",
                    "3-node",
                    "--commit",
                    self.commit,
                    "--run-id",
                    self.run_id,
                    "--bundle-dir",
                    str(bundle),
                    "--manifest",
                    str(malformed_manifest),
                ]
            )
        self.assertEqual(rc, 2)
        self.assertIn("invalid scenario manifest", stderr.getvalue())
        self.assertFalse(bundle.exists())

        stderr = io.StringIO()
        with contextlib.redirect_stderr(stderr):
            rc = NESTED_LAB.main(
                [
                    "init-run-bundle",
                    "--profile",
                    "3-node",
                    "--commit",
                    self.commit,
                    "--run-id",
                    self.run_id,
                    "--bundle-dir",
                    f"{self.temp}/bad\0bundle",
                ]
            )
        self.assertEqual(rc, 2)
        self.assertIn("NUL byte", stderr.getvalue())
        self.assertFalse((self.temp / "bad").exists())

    def test_init_run_bundle_cleans_up_only_new_dirs_after_failure(self):
        bundle = self.temp / "partial-bundle"
        original_write = NESTED_LAB._write_all_fd

        def failing_write(fd, data, path):
            original_write(fd, data, path)
            raise NESTED_LAB.LabError("injected failure after record write")

        with mock.patch.object(
            NESTED_LAB, "_write_all_fd", side_effect=failing_write
        ):
            with self.assertRaisesRegex(
                NESTED_LAB.LabError, "injected failure after record write"
            ):
                self.init_offline(bundle=bundle)
        self.assertFalse(bundle.exists())
        self.assertFalse(bundle.is_symlink())

        original_mkdir = os.mkdir

        def failing_artifacts_mkdir(path, mode=0o777, *args, **kwargs):
            if path == "artifacts":
                raise OSError(errno.ENOSPC, "injected artifacts mkdir failure")
            return original_mkdir(path, mode, *args, **kwargs)

        with mock.patch.object(
            NESTED_LAB.os, "mkdir", side_effect=failing_artifacts_mkdir
        ):
            with self.assertRaisesRegex(
                NESTED_LAB.LabError, "cannot create artifacts dir"
            ):
                self.init_offline(bundle=bundle)
        self.assertFalse(bundle.exists())

        sentinel_dir = self.temp / "preexisting"
        sentinel_dir.mkdir(mode=0o700)
        sentinel = sentinel_dir / "keep.txt"
        sentinel.write_text("keep\n", encoding="utf-8")
        with mock.patch.object(
            NESTED_LAB,
            "_write_all_fd",
            side_effect=NESTED_LAB.LabError("injected write failure"),
        ):
            with self.assertRaisesRegex(
                NESTED_LAB.LabError, "injected write failure"
            ):
                self.init_offline(bundle=bundle)
        self.assertFalse(bundle.exists())
        self.assertFalse(bundle.is_symlink())
        self.assertEqual(sentinel.read_text(encoding="utf-8"), "keep\n")


if __name__ == "__main__":
    unittest.main()
