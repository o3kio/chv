"""Offline tests for the Stage C window-host drift guard and host marker.

Stdlib only. No test performs a live host mutation, service operation, lab
launch, or KVM/VM command. Observation fixtures are plain dictionaries; the
collection helpers are exercised with a fake command runner and temporary
SQLite/files.
"""

from __future__ import annotations

import contextlib
import copy
import hashlib
import importlib.util
import io
import json
import os
import sqlite3
import stat
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.dont_write_bytecode = True

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts/labs/window-host-guard.py"
BASELINE = ROOT / "scripts/labs/window-host-rc23-baseline.json"
NESTED_LAB = ROOT / "scripts/labs/nested-lab/nested_lab.py"
QUAL_LIB = ROOT / "scripts/integration/qual/lib.sh"
QUAL_NIGHTLY = ROOT / "scripts/integration/qual/nightly-run.sh"
QUAL_DEPLOY = ROOT / "scripts/integration/qual/deploy.sh"
QUAL_PREFLIGHT = ROOT / "scripts/integration/qual/env-preflight.sh"

SPEC = importlib.util.spec_from_file_location("window_host_guard", SCRIPT)
GUARD = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(GUARD)


def matching_observation(baseline: dict) -> dict:
    return {
        "schema": GUARD.OBSERVATION_SCHEMA,
        "captured_at": "2027-01-02T10:19:51Z",
        "binaries": {
            name: {
                "path": f"/usr/bin/{name}",
                **copy.deepcopy(baseline["binaries"][name]),
                "error": None,
            }
            for name in GUARD.BINARY_NAMES
        },
        "controlplane_migrations": {
            "db_path": "/var/lib/chv/controlplane.db",
            **copy.deepcopy(baseline["controlplane_migrations"]),
            "error": None,
        },
        "cloud_hypervisor": {
            "path": "/usr/bin/cloud-hypervisor",
            **copy.deepcopy(baseline["cloud_hypervisor"]),
            "error": None,
        },
        "host": {
            "hostname": baseline["host"]["hostname"],
            "kernel": baseline["host"]["kernel"],
            "virt": baseline["host"]["virt"],
            "kvm_device": {
                "path": "/dev/kvm",
                **copy.deepcopy(baseline["host"]["kvm_device"]),
                "error": None,
            },
            "firmware": {
                "path": "/var/lib/chv/hypervisor-fw",
                **copy.deepcopy(baseline["host"]["firmware"]),
                "error": None,
            },
            "services": {
                name: {
                    **copy.deepcopy(baseline["host"]["services"][name]),
                    "error": None,
                }
                for name in GUARD.SERVICE_NAMES
            },
            "error": None,
        },
    }


def drift_names(checks: list[dict]) -> set[str]:
    return {check["name"] for check in checks if not check["ok"]}


def run_guard(*args: str, env: dict | None = None) -> subprocess.CompletedProcess:
    full_env = dict(os.environ)
    if env:
        full_env.update(env)
    return subprocess.run(
        [sys.executable, "-B", str(SCRIPT), *args],
        capture_output=True,
        text=True,
        check=False,
        env=full_env,
    )


class BaselineAndVerifyTests(unittest.TestCase):
    def setUp(self):
        self.baseline = GUARD.load_baseline(BASELINE)
        self.observation = matching_observation(self.baseline)

    def test_rc23_baseline_and_matching_observation_pass(self):
        self.assertEqual(self.baseline["schema"], "chv-window-host-baseline-v1")
        self.assertEqual(self.baseline["candidate"], "v0.4.0-rc.23")
        self.assertEqual(
            self.baseline["tag_commit"],
            "e057da25953f80c39783d9d1cd93594e56cc7300",
        )
        self.assertEqual(self.baseline["tag_commit_short"], "e057da25")
        self.assertEqual(self.baseline["version"], "0.4.0")
        self.assertEqual(self.baseline["build"], "2026-12-17")
        self.assertEqual(self.baseline["channel"], "stable")
        self.assertEqual(len(self.baseline["binaries"]), 5)
        for name in GUARD.BINARY_NAMES:
            self.assertEqual(
                self.baseline["binaries"][name],
                {
                    "version": "0.4.0",
                    "commit": "e057da25",
                    "build": "2026-12-17",
                    "channel": "stable",
                },
            )
        self.assertEqual(
            self.baseline["controlplane_migrations"],
            {
                "count": 100,
                "max_version": 100,
                "latest_description": "node agent credentials",
            },
        )
        self.assertEqual(
            self.baseline["cloud_hypervisor"],
            {
                "version": "v53.0",
                "sha256": "448af3d4e59b22c2987f7df94c213ad40fb53a10d437e42b5ee6c4fce7c29ecc",
            },
        )
        self.assertEqual(self.baseline["host"]["hostname"], "dev.cos1.cluster.local")
        self.assertEqual(self.baseline["host"]["kernel"], "6.8.0-155-generic")
        self.assertEqual(self.baseline["host"]["virt"], "kvm")
        self.assertEqual(
            self.baseline["host"]["kvm_device"],
            {"type": "char", "major": 10, "minor": 232},
        )
        self.assertEqual(
            self.baseline["host"]["firmware"],
            {
                "size": 4194304,
                "sha256": "dc2fc8f0e43b96712d9fccc52a3a590769606412b3e1bc911d217addd3bef624",
            },
        )
        self.assertEqual(
            self.baseline["host"]["services"],
            {
                name: {
                    "active": "active",
                    "sub_state": "running",
                    "n_restarts": 0,
                }
                for name in GUARD.SERVICE_NAMES
            },
        )
        checks = GUARD.compare_observation(self.baseline, self.observation)
        self.assertTrue(checks)
        self.assertEqual(drift_names(checks), set())

    def test_baseline_rejects_unknown_keys_and_bad_schema(self):
        extra = copy.deepcopy(self.baseline)
        extra["unexpected"] = True
        with self.assertRaisesRegex(GUARD.GuardError, "unsupported key"):
            GUARD.validate_baseline(extra)

        wrong_schema = copy.deepcopy(self.baseline)
        wrong_schema["schema"] = "wrong"
        with self.assertRaisesRegex(GUARD.GuardError, "schema"):
            GUARD.validate_baseline(wrong_schema)

        inconsistent = copy.deepcopy(self.baseline)
        inconsistent["binaries"]["chv-agent"]["commit"] = "deadbeef"
        with self.assertRaisesRegex(GUARD.GuardError, "does not match"):
            GUARD.validate_baseline(inconsistent)

        annotated = copy.deepcopy(self.baseline)
        annotated["comment"] = "reviewed annotation"
        GUARD.validate_baseline(annotated)

        with tempfile.TemporaryDirectory() as temp_dir:
            duplicate = Path(temp_dir) / "duplicate.json"
            duplicate.write_text(
                '{"schema": "chv-window-host-baseline-v1", "schema": "again"}',
                encoding="utf-8",
            )
            with self.assertRaisesRegex(GUARD.GuardError, "duplicate object key"):
                GUARD.load_baseline(duplicate)
            non_finite = Path(temp_dir) / "non-finite.json"
            non_finite.write_text(
                '{"schema": "chv-window-host-baseline-v1", "count": NaN}',
                encoding="utf-8",
            )
            with self.assertRaisesRegex(GUARD.GuardError, "invalid JSON constant"):
                GUARD.load_baseline(non_finite)

    def test_each_binary_field_drift_and_missing_binary_is_flagged(self):
        for field, value in (
            ("version", "0.4.1"),
            ("commit", "16edcdb4"),
            ("build", "2026-12-22"),
            ("channel", "nightly"),
        ):
            with self.subTest(field=field):
                observation = copy.deepcopy(self.observation)
                observation["binaries"]["chv-controlplane"][field] = value
                checks = GUARD.compare_observation(self.baseline, observation)
                self.assertIn(
                    f"binaries.chv-controlplane.{field}", drift_names(checks)
                )

        missing = copy.deepcopy(self.observation)
        del missing["binaries"]["chvctl"]
        checks = GUARD.compare_observation(self.baseline, missing)
        self.assertIn("binaries.chvctl.version", drift_names(checks))
        self.assertIn("binaries.chvctl.channel", drift_names(checks))

        error_only = copy.deepcopy(self.observation)
        error_only["binaries"]["chv-nwd"] = {
            "path": "/usr/bin/chv-nwd",
            "version": None,
            "commit": None,
            "build": None,
            "channel": None,
            "error": "command not found",
        }
        checks = GUARD.compare_observation(self.baseline, error_only)
        self.assertIn("binaries.chv-nwd.version", drift_names(checks))

    def test_migration_drift_including_day2_mixed_host_is_flagged(self):
        for field, value in (
            ("count", 104),
            ("max_version", 104),
            ("latest_description", "vm observed power state"),
        ):
            with self.subTest(field=field):
                observation = copy.deepcopy(self.observation)
                observation["controlplane_migrations"][field] = value
                checks = GUARD.compare_observation(self.baseline, observation)
                self.assertIn(
                    f"controlplane_migrations.{field}", drift_names(checks)
                )

        day2 = copy.deepcopy(self.observation)
        day2["binaries"]["chv-controlplane"].update(
            {"commit": "16edcdb4", "build": "2026-12-22"}
        )
        day2["binaries"]["chv-agent"].update(
            {"commit": "16edcdb4", "build": "2026-12-22"}
        )
        day2["controlplane_migrations"].update(
            {
                "count": 104,
                "max_version": 104,
                "latest_description": "vm observed power state",
            }
        )
        drifts = drift_names(GUARD.compare_observation(self.baseline, day2))
        self.assertTrue(
            {
                "binaries.chv-controlplane.commit",
                "binaries.chv-agent.build",
                "controlplane_migrations.count",
                "controlplane_migrations.max_version",
                "controlplane_migrations.latest_description",
            }
            <= drifts
        )

    def test_cloud_hypervisor_and_host_guard_drift_is_flagged(self):
        cases = [
            ("cloud_hypervisor", "version", "v54.0"),
            ("cloud_hypervisor", "sha256", "0" * 64),
            ("host", "hostname", "other.example.invalid"),
            ("host", "kernel", "6.8.0-999-generic"),
            ("host", "virt", "none"),
        ]
        for section, field, value in cases:
            with self.subTest(section=section, field=field):
                observation = copy.deepcopy(self.observation)
                if section == "cloud_hypervisor":
                    observation[section][field] = value
                    expected_name = f"cloud_hypervisor.{field}"
                else:
                    observation[section][field] = value
                    expected_name = f"host.{field}"
                checks = GUARD.compare_observation(self.baseline, observation)
                self.assertIn(expected_name, drift_names(checks))

        kvm_cases = (("type", "block"), ("major", 9), ("minor", 233))
        for field, value in kvm_cases:
            with self.subTest(kvm=field):
                observation = copy.deepcopy(self.observation)
                observation["host"]["kvm_device"][field] = value
                checks = GUARD.compare_observation(self.baseline, observation)
                self.assertIn(f"host.kvm_device.{field}", drift_names(checks))

        firmware_cases = (("size", 2097152), ("sha256", "f" * 64))
        for field, value in firmware_cases:
            with self.subTest(firmware=field):
                observation = copy.deepcopy(self.observation)
                observation["host"]["firmware"][field] = value
                checks = GUARD.compare_observation(self.baseline, observation)
                self.assertIn(f"host.firmware.{field}", drift_names(checks))

    def test_service_drift_and_missing_service_is_flagged(self):
        cases = (("active", "failed"), ("sub_state", "dead"), ("n_restarts", 1))
        for field, value in cases:
            with self.subTest(field=field):
                observation = copy.deepcopy(self.observation)
                observation["host"]["services"]["chv-controlplane"][field] = value
                checks = GUARD.compare_observation(self.baseline, observation)
                self.assertIn(
                    f"host.services.chv-controlplane.{field}", drift_names(checks)
                )

        missing = copy.deepcopy(self.observation)
        del missing["host"]["services"]["nginx"]
        checks = GUARD.compare_observation(self.baseline, missing)
        self.assertIn("host.services.nginx.active", drift_names(checks))

    def test_error_fields_fail_matching_sections(self):
        cases = [
            (
                ("binaries", "chv-agent", "error"),
                {
                    "binaries.chv-agent.version",
                    "binaries.chv-agent.commit",
                    "binaries.chv-agent.build",
                    "binaries.chv-agent.channel",
                },
            ),
            (
                ("controlplane_migrations", "error"),
                {
                    "controlplane_migrations.count",
                    "controlplane_migrations.max_version",
                    "controlplane_migrations.latest_description",
                },
            ),
            (
                ("cloud_hypervisor", "error"),
                {"cloud_hypervisor.version", "cloud_hypervisor.sha256"},
            ),
            (
                ("host", "error"),
                {"host.hostname", "host.kernel", "host.virt"},
            ),
            (
                ("host", "kvm_device", "error"),
                {
                    "host.kvm_device.type",
                    "host.kvm_device.major",
                    "host.kvm_device.minor",
                },
            ),
            (
                ("host", "firmware", "error"),
                {"host.firmware.size", "host.firmware.sha256"},
            ),
            (
                ("host", "services", "nginx", "error"),
                {
                    "host.services.nginx.active",
                    "host.services.nginx.sub_state",
                    "host.services.nginx.n_restarts",
                },
            ),
        ]
        for keys, expected_drifts in cases:
            with self.subTest(keys=keys):
                observation = copy.deepcopy(self.observation)
                target = observation
                for key in keys[:-1]:
                    target = target[key]
                target[keys[-1]] = "read-only probe failed"
                drifts = drift_names(
                    GUARD.compare_observation(self.baseline, observation)
                )
                self.assertTrue(expected_drifts <= drifts)
                self.assertTrue(drifts <= expected_drifts)

        whitespace = copy.deepcopy(self.observation)
        whitespace["binaries"]["chv-agent"]["error"] = "   "
        self.assertIn(
            "binaries.chv-agent.version",
            drift_names(GUARD.compare_observation(self.baseline, whitespace)),
        )

        empty = copy.deepcopy(self.observation)
        empty["binaries"]["chv-agent"]["error"] = ""
        empty["host"]["services"]["nginx"]["error"] = ""
        self.assertEqual(
            drift_names(GUARD.compare_observation(self.baseline, empty)), set()
        )

    def test_observation_schema_strict_timestamp_keys_and_types(self):
        def set_path(path, value):
            def mutate(observation):
                target = observation
                for key in path[:-1]:
                    target = target[key]
                target[path[-1]] = value

            return mutate

        def del_path(path):
            def mutate(observation):
                target = observation
                for key in path[:-1]:
                    target = target[key]
                del target[path[-1]]

            return mutate

        invalid_cases = [
            ("bad timestamp format", set_path(("captured_at",), "2027-01-02 10:19:51Z"), "UTC timestamp"),
            ("offset timestamp", set_path(("captured_at",), "2027-01-02T10:19:51+00:00"), "UTC timestamp"),
            ("invalid calendar timestamp", set_path(("captured_at",), "2027-02-30T10:19:51Z"), "not a valid UTC timestamp"),
            ("trailing newline timestamp", set_path(("captured_at",), "2027-01-02T10:19:51Z\n"), "UTC timestamp"),
            ("non-string timestamp", set_path(("captured_at",), 12345), "string"),
            ("unknown top-level key", set_path(("extra",), True), "unsupported key"),
            ("unknown binary name", set_path(("binaries", "chv-extra"), {}), "unsupported key"),
            ("binary entry extra key", set_path(("binaries", "chv-agent", "extra"), 1), "unsupported key"),
            ("migrations extra key", set_path(("controlplane_migrations", "extra"), 1), "unsupported key"),
            ("cloud hypervisor extra key", set_path(("cloud_hypervisor", "extra"), 1), "unsupported key"),
            ("host extra key", set_path(("host", "extra"), 1), "unsupported key"),
            ("kvm extra key", set_path(("host", "kvm_device", "extra"), 1), "unsupported key"),
            ("firmware extra key", set_path(("host", "firmware", "extra"), 1), "unsupported key"),
            ("unknown service name", set_path(("host", "services", "chv-extra"), {}), "unsupported key"),
            ("service extra key", set_path(("host", "services", "nginx", "extra"), 1), "unsupported key"),
            ("missing top-level key", del_path(("host",)), "missing required key"),
            ("missing captured_at", del_path(("captured_at",)), "missing required key"),
            ("missing binary nested key", del_path(("binaries", "chv-agent", "version")), "missing required key"),
            ("missing migrations nested key", del_path(("controlplane_migrations", "error")), "missing required key"),
            ("missing cloud hypervisor nested key", del_path(("cloud_hypervisor", "sha256")), "missing required key"),
            ("missing host nested key", del_path(("host", "kvm_device")), "missing required key"),
            ("missing kvm nested key", del_path(("host", "kvm_device", "major")), "missing required key"),
            ("missing firmware nested key", del_path(("host", "firmware", "error")), "missing required key"),
            ("missing service nested key", del_path(("host", "services", "nginx", "error")), "missing required key"),
            ("wrong schema type", set_path(("schema",), 123), "schema"),
            ("wrong binaries container type", set_path(("binaries",), []), "JSON object"),
            ("wrong binaries entry type", set_path(("binaries", "chv-agent"), []), "JSON object"),
            ("wrong binary path type", set_path(("binaries", "chv-agent", "path"), 123), "string"),
            ("wrong binary field type", set_path(("binaries", "chv-agent", "version"), ["0.4.0"]), "string or null"),
            ("wrong binary error type", set_path(("binaries", "chv-agent", "error"), True), "string or null"),
            ("wrong migrations container type", set_path(("controlplane_migrations",), []), "JSON object"),
            ("wrong migrations count type", set_path(("controlplane_migrations", "count"), "100"), "integer"),
            ("wrong migrations bool type", set_path(("controlplane_migrations", "count"), True), "integer"),
            ("wrong migrations description type", set_path(("controlplane_migrations", "latest_description"), 5), "string or null"),
            ("wrong migrations error type", set_path(("controlplane_migrations", "error"), []), "string or null"),
            ("wrong cloud hypervisor field type", set_path(("cloud_hypervisor", "sha256"), 123), "string or null"),
            ("wrong cloud hypervisor error type", set_path(("cloud_hypervisor", "error"), 1), "string or null"),
            ("wrong host container type", set_path(("host",), []), "JSON object"),
            ("wrong host hostname type", set_path(("host", "hostname"), 123), "string or null"),
            ("wrong host error type", set_path(("host", "error"), False), "string or null"),
            ("wrong services container type", set_path(("host", "services"), []), "JSON object"),
            ("wrong kvm container type", set_path(("host", "kvm_device"), []), "JSON object"),
            ("wrong kvm type field", set_path(("host", "kvm_device", "type"), 10), "string or null"),
            ("wrong kvm major type", set_path(("host", "kvm_device", "major"), True), "integer"),
            ("wrong kvm error type", set_path(("host", "kvm_device", "error"), []), "string or null"),
            ("wrong firmware container type", set_path(("host", "firmware"), []), "JSON object"),
            ("wrong firmware size type", set_path(("host", "firmware", "size"), "4194304"), "integer"),
            ("wrong firmware sha type", set_path(("host", "firmware", "sha256"), 1), "string or null"),
            ("wrong firmware error type", set_path(("host", "firmware", "error"), True), "string or null"),
            ("wrong service container type", set_path(("host", "services", "nginx"), []), "JSON object"),
            ("wrong service active type", set_path(("host", "services", "nginx", "active"), 1), "string or null"),
            ("wrong service restarts type", set_path(("host", "services", "nginx", "n_restarts"), "0"), "integer"),
            ("wrong service error type", set_path(("host", "services", "nginx", "error"), []), "string or null"),
        ]
        for label, mutate, pattern in invalid_cases:
            with self.subTest(case=label):
                observation = copy.deepcopy(self.observation)
                mutate(observation)
                with self.assertRaises(GUARD.GuardError) as caught:
                    GUARD.validate_observation(observation)
                self.assertRegex(str(caught.exception), pattern)

    def test_observation_null_values_still_drift(self):
        cases = [
            (("binaries", "chv-agent", "version"), "binaries.chv-agent.version"),
            (("binaries", "chvctl", "channel"), "binaries.chvctl.channel"),
            (("controlplane_migrations", "count"), "controlplane_migrations.count"),
            (("controlplane_migrations", "max_version"), "controlplane_migrations.max_version"),
            (("controlplane_migrations", "latest_description"), "controlplane_migrations.latest_description"),
            (("cloud_hypervisor", "version"), "cloud_hypervisor.version"),
            (("cloud_hypervisor", "sha256"), "cloud_hypervisor.sha256"),
            (("host", "hostname"), "host.hostname"),
            (("host", "kernel"), "host.kernel"),
            (("host", "virt"), "host.virt"),
            (("host", "kvm_device", "type"), "host.kvm_device.type"),
            (("host", "kvm_device", "major"), "host.kvm_device.major"),
            (("host", "kvm_device", "minor"), "host.kvm_device.minor"),
            (("host", "firmware", "size"), "host.firmware.size"),
            (("host", "firmware", "sha256"), "host.firmware.sha256"),
            (("host", "services", "nginx", "active"), "host.services.nginx.active"),
            (("host", "services", "nginx", "sub_state"), "host.services.nginx.sub_state"),
            (("host", "services", "nginx", "n_restarts"), "host.services.nginx.n_restarts"),
        ]
        for path, expected in cases:
            with self.subTest(path=path):
                observation = copy.deepcopy(self.observation)
                target = observation
                for key in path[:-1]:
                    target = target[key]
                target[path[-1]] = None
                self.assertIn(
                    expected,
                    drift_names(GUARD.compare_observation(self.baseline, observation)),
                )

    def test_cli_verify_observation_pass_default_and_drift_exit_codes(self):
        with tempfile.TemporaryDirectory() as temp_dir:
            temp = Path(temp_dir)
            good = temp / "good-observation.json"
            good.write_text(json.dumps(self.observation), encoding="utf-8")
            explicit = run_guard("verify", "--observation", str(good))
            self.assertEqual(explicit.returncode, 0, explicit.stderr + explicit.stdout)
            self.assertIn("RESULT: OK", explicit.stdout)
            self.assertNotIn("DRIFT", explicit.stdout)

            default_command = run_guard("--observation", str(good))
            self.assertEqual(
                default_command.returncode, 0, default_command.stderr + default_command.stdout
            )

            bad_observation = copy.deepcopy(self.observation)
            bad_observation["host"]["kernel"] = "6.8.0-999-generic"
            bad = temp / "bad-observation.json"
            bad.write_text(json.dumps(bad_observation), encoding="utf-8")
            drifted = run_guard("verify", "--observation", str(bad))
            self.assertEqual(drifted.returncode, 1)
            self.assertIn("DRIFT host.kernel:", drifted.stdout)
            self.assertIn("RESULT: DRIFT", drifted.stdout)

            drifted_json = run_guard("verify", "--observation", str(bad), "--json")
            self.assertEqual(drifted_json.returncode, 1)
            payload = json.loads(drifted_json.stdout)
            self.assertFalse(payload["ok"])
            self.assertEqual(payload["drift_count"], 1)
            self.assertEqual(payload["drifts"][0]["name"], "host.kernel")

            good_json = run_guard("verify", "--observation", str(good), "--json")
            self.assertEqual(good_json.returncode, 0)
            self.assertTrue(json.loads(good_json.stdout)["ok"])

    def test_cli_verify_missing_and_malformed_inputs_fail_closed_without_traceback(self):
        with tempfile.TemporaryDirectory() as temp_dir:
            temp = Path(temp_dir)
            good = temp / "good-observation.json"
            good.write_text(json.dumps(self.observation), encoding="utf-8")

            malformed_baseline = temp / "bad-baseline.json"
            malformed_baseline.write_text("{not json", encoding="utf-8")
            extra_baseline = temp / "extra-baseline.json"
            extra = copy.deepcopy(self.baseline)
            extra["extra"] = 1
            extra_baseline.write_text(json.dumps(extra), encoding="utf-8")
            malformed_observation = temp / "bad-observation.json"
            malformed_observation.write_text("{not json", encoding="utf-8")
            wrong_schema = temp / "wrong-schema.json"
            wrong = copy.deepcopy(self.observation)
            wrong["schema"] = "wrong"
            wrong_schema.write_text(json.dumps(wrong), encoding="utf-8")

            cases = [
                ("verify", "--baseline", str(temp / "missing.json"), "--observation", str(good)),
                ("verify", "--baseline", str(malformed_baseline), "--observation", str(good)),
                ("verify", "--baseline", str(extra_baseline), "--observation", str(good)),
                ("verify", "--observation", str(temp / "missing-observation.json")),
                ("verify", "--observation", str(malformed_observation)),
                ("verify", "--observation", str(wrong_schema)),
            ]
            for args in cases:
                with self.subTest(args=args):
                    result = run_guard(*args)
                    self.assertNotEqual(result.returncode, 0)
                    combined = result.stdout + result.stderr
                    self.assertNotIn("Traceback", combined)
                    self.assertTrue(combined.strip())


    def test_cli_invalid_observation_schemas_fail_closed_without_traceback(self):
        with tempfile.TemporaryDirectory() as temp_dir:
            temp = Path(temp_dir)
            invalid_observations = []
            bad_timestamp = copy.deepcopy(self.observation)
            bad_timestamp["captured_at"] = "2027-01-02 10:19:51"
            invalid_observations.append(("bad-timestamp", bad_timestamp))
            extra_top = copy.deepcopy(self.observation)
            extra_top["extra"] = True
            invalid_observations.append(("extra-top", extra_top))
            extra_nested = copy.deepcopy(self.observation)
            extra_nested["host"]["kvm_device"]["extra"] = 1
            invalid_observations.append(("extra-nested", extra_nested))
            missing_nested = copy.deepcopy(self.observation)
            del missing_nested["host"]["services"]["nginx"]["error"]
            invalid_observations.append(("missing-nested", missing_nested))
            wrong_type = copy.deepcopy(self.observation)
            wrong_type["controlplane_migrations"]["count"] = "100"
            invalid_observations.append(("wrong-type", wrong_type))
            wrong_error_type = copy.deepcopy(self.observation)
            wrong_error_type["binaries"]["chv-agent"]["error"] = True
            invalid_observations.append(("wrong-error-type", wrong_error_type))
            for name, observation in invalid_observations:
                with self.subTest(case=name):
                    path = temp / f"{name}.json"
                    path.write_text(json.dumps(observation), encoding="utf-8")
                    result = run_guard("verify", "--observation", str(path))
                    self.assertNotEqual(result.returncode, 0)
                    combined = result.stdout + result.stderr
                    self.assertNotIn("Traceback", combined)
                    self.assertTrue(combined.strip())
                    self.assertNotIn("RESULT: OK", result.stdout)

            error_bearing = copy.deepcopy(self.observation)
            error_bearing["binaries"]["chv-agent"]["error"] = "probe failed"
            error_path = temp / "error-bearing.json"
            error_path.write_text(json.dumps(error_bearing), encoding="utf-8")
            result = run_guard("verify", "--observation", str(error_path))
            self.assertEqual(result.returncode, 1)
            self.assertIn("DRIFT binaries.chv-agent.version", result.stdout)
            self.assertIn("observation error: probe failed", result.stdout)
            self.assertNotIn("Traceback", result.stderr)


class ObservationHelperTests(unittest.TestCase):
    def setUp(self):
        self.baseline = GUARD.load_baseline(BASELINE)

    def test_parse_binary_and_cloud_hypervisor_version_strings(self):
        daemon = GUARD.parse_binary_version(
            "chv-controlplane 0.4.0 (commit e057da25, build 2026-12-17, channel stable)\n"
        )
        self.assertEqual(
            daemon,
            {
                "version": "0.4.0",
                "commit": "e057da25",
                "build": "2026-12-17",
                "channel": "stable",
            },
        )
        with self.assertRaises(GUARD.GuardError):
            GUARD.parse_binary_version("unrecognized output\n")

        rich = (
            "chvctl 0.4.0 (commit e057da25, build 2026-12-17, channel stable)\n"
            "server: 0.4.0 (commit 16edcdb4, build 2026-12-22, channel stable, api schema v1)\n"
        )
        ctl = GUARD.parse_chvctl_version(rich)
        self.assertEqual(
            ctl,
            {
                "version": "0.4.0",
                "commit": "e057da25",
                "build": "2026-12-17",
                "channel": "stable",
            },
        )
        # Server identity must never be parsed as client identity, even when
        # the server line differs or appears without a client line.
        server_only = (
            "server: 0.4.0 (commit 16edcdb4, build 2026-12-22, channel stable, api schema v1)\n"
        )
        with self.assertRaisesRegex(GUARD.GuardError, "client output"):
            GUARD.parse_chvctl_version(server_only)
        with self.assertRaisesRegex(GUARD.GuardError, "client output"):
            GUARD.parse_chvctl_version("chvctl 0.4.0\n")
        reordered = (
            "server: 0.4.0 (commit 16edcdb4, build 2026-12-22, channel stable, api schema v1)\n"
            "chvctl 0.4.0 (commit e057da25, build 2026-12-17, channel stable)\n"
        )
        self.assertEqual(GUARD.parse_chvctl_version(reordered), ctl)

        self.assertEqual(
            GUARD.parse_cloud_hypervisor_version("cloud-hypervisor v53.0\n"),
            "v53.0",
        )
        with self.assertRaises(GUARD.GuardError):
            GUARD.parse_cloud_hypervisor_version("not cloud hypervisor\n")

    def test_collect_migrations_uses_read_only_sqlite_and_reports_errors(self):
        with tempfile.TemporaryDirectory() as temp_dir:
            temp = Path(temp_dir)
            db = temp / "controlplane.db"
            conn = sqlite3.connect(db)
            conn.execute(
                "CREATE TABLE _sqlx_migrations (version INTEGER PRIMARY KEY, description TEXT NOT NULL)"
            )
            conn.execute(
                "INSERT INTO _sqlx_migrations(version, description) VALUES (100, 'node agent credentials')"
            )
            conn.execute(
                "INSERT INTO _sqlx_migrations(version, description) VALUES (99, 'older')"
            )
            conn.commit()
            conn.close()
            before = db.read_bytes()
            result = GUARD.collect_migrations(db)
            self.assertIsNone(result["error"])
            self.assertEqual(result["count"], 2)
            self.assertEqual(result["max_version"], 100)
            self.assertEqual(result["latest_description"], "node agent credentials")
            self.assertEqual(db.read_bytes(), before)

            missing = GUARD.collect_migrations(temp / "missing.db")
            self.assertIsNotNone(missing["error"])
            self.assertIsNone(missing["count"])
            self.assertIsNone(missing["max_version"])
            self.assertIsNone(missing["latest_description"])

            bad_db = temp / "bad.db"
            conn = sqlite3.connect(bad_db)
            conn.execute("CREATE TABLE unrelated (id INTEGER)")
            conn.commit()
            conn.close()
            broken = GUARD.collect_migrations(bad_db)
            self.assertIsNotNone(broken["error"])
            self.assertIsNone(broken["count"])

    def test_collect_observation_with_fake_runner_temp_db_and_files(self):
        with tempfile.TemporaryDirectory() as temp_dir:
            temp = Path(temp_dir)
            db = temp / "controlplane.db"
            conn = sqlite3.connect(db)
            conn.execute(
                "CREATE TABLE _sqlx_migrations (version INTEGER PRIMARY KEY, description TEXT NOT NULL)"
            )
            conn.execute(
                "INSERT INTO _sqlx_migrations(version, description) VALUES (100, 'node agent credentials')"
            )
            conn.commit()
            conn.close()

            ch_binary = temp / "cloud-hypervisor"
            ch_binary.write_bytes(b"cloud-hypervisor fixture\n")
            firmware = temp / "hypervisor-fw"
            firmware.write_bytes(b"firmware fixture bytes")
            kvm_fixture = temp / "kvm"
            kvm_fixture.write_bytes(b"not a device")

            calls = []

            def fake_runner(argv, timeout=10):
                calls.append((list(argv), timeout))
                if argv[0].endswith("/cloud-hypervisor"):
                    return {
                        "returncode": 0,
                        "stdout": "cloud-hypervisor v53.0\n",
                        "stderr": "",
                        "error": None,
                    }
                for name in GUARD.BINARY_NAMES:
                    if argv[0].endswith("/" + name):
                        commit = "16edcdb4" if name == "chv-controlplane" else "e057da25"
                        build = "2026-12-22" if name == "chv-controlplane" else "2026-12-17"
                        stdout = (
                            f"{name} 0.4.0 (commit {commit}, build {build}, channel stable)\n"
                        )
                        if name == "chvctl":
                            stdout = (
                                "chvctl 0.4.0 (commit e057da25, build 2026-12-17, channel stable)\n"
                                "server: 0.4.0 (commit 16edcdb4, build 2026-12-22, "
                                "channel stable, api schema v1)\n"
                            )
                        return {
                            "returncode": 0,
                            "stdout": stdout,
                            "stderr": "",
                            "error": None,
                        }
                if argv == ["hostname", "-f"]:
                    return {
                        "returncode": 0,
                        "stdout": "dev.cos1.cluster.local\n",
                        "stderr": "",
                        "error": None,
                    }
                if argv == ["uname", "-r"]:
                    return {
                        "returncode": 0,
                        "stdout": "6.8.0-155-generic\n",
                        "stderr": "",
                        "error": None,
                    }
                if argv == ["systemd-detect-virt"]:
                    return {
                        "returncode": 0,
                        "stdout": "kvm\n",
                        "stderr": "",
                        "error": None,
                    }
                if argv[:2] == ["systemctl", "show"]:
                    return {
                        "returncode": 0,
                        "stdout": "ActiveState=active\nSubState=running\nNRestarts=0\n",
                        "stderr": "",
                        "error": None,
                    }
                return {
                    "returncode": 127,
                    "stdout": "",
                    "stderr": "unexpected command",
                    "error": None,
                }

            observation = GUARD.collect_observation(
                runner=fake_runner,
                binary_dir=str(temp / "bin"),
                cloud_hypervisor_path=str(ch_binary),
                db_path=str(db),
                firmware_path=str(firmware),
                kvm_device_path=str(kvm_fixture),
            )
            self.assertEqual(observation["schema"], GUARD.OBSERVATION_SCHEMA)
            self.assertRegex(
                observation["captured_at"], r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z$"
            )
            self.assertEqual(
                observation["binaries"]["chv-controlplane"]["commit"], "16edcdb4"
            )
            self.assertEqual(
                observation["binaries"]["chv-controlplane"]["build"], "2026-12-22"
            )
            self.assertEqual(observation["binaries"]["chvctl"]["commit"], "e057da25")
            self.assertEqual(observation["binaries"]["chvctl"]["build"], "2026-12-17")
            ctl_path = str(temp / "bin" / "chvctl")
            self.assertIn(
                ([ctl_path, "--server", GUARD.CHVCTL_VERSION_PROBE_SERVER, "version"], 10),
                calls,
            )
            for name in GUARD.BINARY_NAMES:
                path = str(temp / "bin" / name)
                if name == "chvctl":
                    self.assertNotIn(([path, "--version"], 10), calls)
                else:
                    self.assertIn(([path, "--version"], 10), calls)
            self.assertEqual(
                observation["controlplane_migrations"]["count"], 1
            )
            self.assertEqual(
                observation["controlplane_migrations"]["latest_description"],
                "node agent credentials",
            )
            self.assertEqual(observation["cloud_hypervisor"]["version"], "v53.0")
            self.assertEqual(
                observation["cloud_hypervisor"]["sha256"],
                hashlib.sha256(ch_binary.read_bytes()).hexdigest(),
            )
            self.assertEqual(observation["host"]["hostname"], "dev.cos1.cluster.local")
            self.assertEqual(observation["host"]["kernel"], "6.8.0-155-generic")
            self.assertEqual(observation["host"]["virt"], "kvm")
            self.assertEqual(observation["host"]["kvm_device"]["type"], "other")
            self.assertIsNone(observation["host"]["kvm_device"]["error"])
            self.assertEqual(
                observation["host"]["firmware"]["size"], len(firmware.read_bytes())
            )
            self.assertEqual(
                observation["host"]["firmware"]["sha256"],
                hashlib.sha256(firmware.read_bytes()).hexdigest(),
            )
            for name in GUARD.SERVICE_NAMES:
                self.assertEqual(
                    observation["host"]["services"][name]["active"], "active"
                )
                self.assertEqual(
                    observation["host"]["services"][name]["sub_state"], "running"
                )
                self.assertEqual(
                    observation["host"]["services"][name]["n_restarts"], 0
                )

    def test_collect_observation_represents_missing_commands_and_files_as_errors(self):
        def missing_runner(argv, timeout=10):
            return {
                "returncode": None,
                "stdout": "",
                "stderr": "",
                "error": f"command not found: {argv[0]}",
            }

        with tempfile.TemporaryDirectory() as temp_dir:
            temp = Path(temp_dir)
            observation = GUARD.collect_observation(
                runner=missing_runner,
                binary_dir=str(temp / "missing-bin"),
                cloud_hypervisor_path=str(temp / "missing-ch"),
                db_path=str(temp / "missing.db"),
                firmware_path=str(temp / "missing-fw"),
                kvm_device_path=str(temp / "missing-kvm"),
            )
        self.assertEqual(observation["schema"], GUARD.OBSERVATION_SCHEMA)
        self.assertIsNone(observation["binaries"]["chv-agent"]["version"])
        self.assertIn("command not found", observation["binaries"]["chv-agent"]["error"])
        self.assertIsNotNone(observation["cloud_hypervisor"]["error"])
        self.assertIsNotNone(observation["controlplane_migrations"]["error"])
        self.assertIsNone(observation["host"]["hostname"])
        self.assertIsNotNone(observation["host"]["kvm_device"]["error"])
        self.assertIsNotNone(observation["host"]["firmware"]["error"])
        for name in GUARD.SERVICE_NAMES:
            self.assertIsNotNone(observation["host"]["services"][name]["error"])

        checks = GUARD.compare_observation(self.baseline, observation)
        self.assertTrue(drift_names(checks))
        self.assertNotIn("Traceback", json.dumps(observation))


class MarkerLifecycleTests(unittest.TestCase):
    def setUp(self):
        self.temp_dir = tempfile.TemporaryDirectory()
        self.temp = Path(self.temp_dir.name)
        self.marker = self.temp / "window-host.lock"

    def tearDown(self):
        self.temp_dir.cleanup()

    def test_claim_release_lifecycle_and_exclusive_refusal(self):
        path, claim = GUARD.create_claim(
            "operator@example.invalid", marker_arg=str(self.marker)
        )
        self.assertEqual(path, str(self.marker))
        self.assertEqual(claim["schema"], "chv-window-host-claim-v1")
        self.assertEqual(claim["candidate"], "v0.4.0-rc.23")
        self.assertEqual(
            claim["tag_commit"], "e057da25953f80c39783d9d1cd93594e56cc7300"
        )
        self.assertEqual(claim["owner"], "operator@example.invalid")
        self.assertEqual(claim["hostname"], GUARD._effective_hostname())
        self.assertRegex(claim["nonce"], r"^[0-9a-f]{32}$")
        self.assertEqual(stat.S_IMODE(self.marker.stat().st_mode), 0o600)
        on_disk = json.loads(self.marker.read_text(encoding="utf-8"))
        self.assertEqual(on_disk, claim)

        original = self.marker.read_bytes()
        with self.assertRaisesRegex(GUARD.GuardError, "existing claim marker"):
            GUARD.create_claim("second-owner", marker_arg=str(self.marker))
        self.assertEqual(self.marker.read_bytes(), original)

        allowed, message = GUARD.assert_lab_allowed(str(self.marker))
        self.assertFalse(allowed)
        self.assertIn("Stage C window", message)
        self.assertIn("separate host", message)

        with self.assertRaisesRegex(GUARD.GuardError, "nonce mismatch"):
            GUARD.release_claim("0" * 32, marker_arg=str(self.marker))
        self.assertTrue(self.marker.exists())

        with self.assertRaisesRegex(GUARD.GuardError, "owner"):
            GUARD.create_claim("   ", marker_arg=str(self.temp / "unused.lock"))
        self.assertFalse((self.temp / "unused.lock").exists())

        released = GUARD.release_claim(claim["nonce"], marker_arg=str(self.marker))
        self.assertEqual(released, str(self.marker))
        self.assertFalse(self.marker.exists())
        allowed, message = GUARD.assert_lab_allowed(str(self.marker))
        self.assertTrue(allowed)
        self.assertIsNone(message)

        with self.assertRaisesRegex(GUARD.GuardError, "missing claim marker"):
            GUARD.release_claim(claim["nonce"], marker_arg=str(self.marker))

    def test_release_refuses_corrupt_wrong_schema_wrong_host_and_symlink(self):
        path, claim = GUARD.create_claim("owner", marker_arg=str(self.marker))
        self.assertEqual(path, str(self.marker))

        self.marker.write_text("{not json", encoding="utf-8")
        with self.assertRaisesRegex(GUARD.GuardError, "malformed claim marker"):
            GUARD.release_claim(claim["nonce"], marker_arg=str(self.marker))
        self.assertTrue(self.marker.exists())

        wrong_schema = dict(claim)
        wrong_schema["schema"] = "wrong"
        self.marker.write_text(json.dumps(wrong_schema), encoding="utf-8")
        with self.assertRaisesRegex(GUARD.GuardError, "schema"):
            GUARD.release_claim(claim["nonce"], marker_arg=str(self.marker))
        self.assertTrue(self.marker.exists())

        wrong_host = dict(claim)
        wrong_host["hostname"] = "not-this-host.invalid"
        self.marker.write_text(json.dumps(wrong_host), encoding="utf-8")
        with self.assertRaisesRegex(GUARD.GuardError, "hostname"):
            GUARD.release_claim(claim["nonce"], marker_arg=str(self.marker))
        self.assertTrue(self.marker.exists())

        extra_key = dict(claim)
        extra_key["extra"] = True
        self.marker.write_text(json.dumps(extra_key), encoding="utf-8")
        with self.assertRaisesRegex(GUARD.GuardError, "unsupported or missing keys"):
            GUARD.release_claim(claim["nonce"], marker_arg=str(self.marker))
        self.assertTrue(self.marker.exists())

        os.chmod(self.marker, 0o644)
        with self.assertRaisesRegex(GUARD.GuardError, "expected mode 0600"):
            GUARD.release_claim(claim["nonce"], marker_arg=str(self.marker))
        self.assertTrue(self.marker.exists())
        os.chmod(self.marker, 0o600)

        directory_marker = self.temp / "release-directory.lock"
        directory_marker.mkdir()
        with self.assertRaisesRegex(GUARD.GuardError, "non-regular claim marker"):
            GUARD.release_claim(claim["nonce"], marker_arg=str(directory_marker))
        self.assertTrue(directory_marker.is_dir())

        self.marker.unlink()
        target = self.temp / "victim.json"
        target.write_text(json.dumps(claim), encoding="utf-8")
        self.marker.symlink_to(target)
        with self.assertRaisesRegex(GUARD.GuardError, "symlink"):
            GUARD.release_claim(claim["nonce"], marker_arg=str(self.marker))
        allowed, _ = GUARD.assert_lab_allowed(str(self.marker))
        self.assertFalse(allowed)
        self.assertTrue(target.exists())

    def test_claim_refuses_symlink_ambiguous_paths_and_creates_missing_parent(self):
        target = self.temp / "victim.json"
        target.write_text("do-not-touch\n", encoding="utf-8")
        symlink_marker = self.temp / "symlink.lock"
        symlink_marker.symlink_to(target)
        with self.assertRaisesRegex(GUARD.GuardError, "existing claim marker"):
            GUARD.create_claim("owner", marker_arg=str(symlink_marker))
        self.assertEqual(target.read_text(encoding="utf-8"), "do-not-touch\n")

        real_dir = self.temp / "real-dir"
        real_dir.mkdir()
        link_dir = self.temp / "link-dir"
        link_dir.symlink_to(real_dir)
        with self.assertRaisesRegex(GUARD.GuardError, "not a real directory"):
            GUARD.create_claim("owner", marker_arg=str(link_dir / "window-host.lock"))
        self.assertFalse((real_dir / "window-host.lock").exists())

        for bad_path in (
            "relative/window-host.lock",
            "/tmp//window-host.lock",
            "/tmp/../tmp/window-host.lock",
            "/tmp/./window-host.lock",
            "/",
        ):
            with self.subTest(path=bad_path):
                with self.assertRaises(GUARD.GuardError):
                    GUARD.create_claim("owner", marker_arg=bad_path)

        nested_marker = self.temp / "new-parent" / "window-host.lock"
        path, claim = GUARD.create_claim("owner", marker_arg=str(nested_marker))
        self.assertEqual(path, str(nested_marker))
        self.assertTrue(nested_marker.is_file())
        self.assertEqual(claim["candidate"], "v0.4.0-rc.23")

    def test_assert_lab_allowed_handles_absent_regular_and_broken_symlink(self):
        allowed, message = GUARD.assert_lab_allowed(str(self.marker))
        self.assertTrue(allowed)
        self.assertIsNone(message)

        self.marker.write_text("present\n", encoding="utf-8")
        allowed, message = GUARD.assert_lab_allowed(str(self.marker))
        self.assertFalse(allowed)
        self.assertIn("reserved for the Stage C window", message)
        self.assertIn("separate host", message)
        self.marker.unlink()

        broken = self.temp / "broken.lock"
        broken.symlink_to(self.temp / "missing-target")
        allowed, message = GUARD.assert_lab_allowed(str(broken))
        self.assertFalse(allowed)
        self.assertIn("Stage C window", message)
        self.assertTrue(broken.is_symlink())

    def test_assert_lab_allowed_refuses_directory_invalid_and_symlinked_parent_paths(self):
        directory_marker = self.temp / "directory.lock"
        directory_marker.mkdir()
        allowed, message = GUARD.assert_lab_allowed(str(directory_marker))
        self.assertFalse(allowed)
        self.assertIn("Stage C window", message)
        self.assertIn("separate host", message)

        real_dir = self.temp / "real-dir"
        real_dir.mkdir()
        link_dir = self.temp / "link-dir"
        link_dir.symlink_to(real_dir)
        linked_parent_marker = link_dir / "window-host.lock"
        with self.assertRaisesRegex(GUARD.GuardError, "not a real directory"):
            GUARD.assert_lab_allowed(str(linked_parent_marker))

        invalid_paths = (
            "",
            "relative/window-host.lock",
            f"{self.temp}//window-host.lock",
            f"{self.temp}/../{self.temp.name}/window-host.lock",
            f"{self.temp}/./window-host.lock",
            f"{self.temp}/window-host.lock/",
            "/",
        )
        for bad_path in invalid_paths:
            with self.subTest(path=bad_path):
                with self.assertRaises(GUARD.GuardError):
                    GUARD.assert_lab_allowed(bad_path)

        for bad_path in invalid_paths + (str(linked_parent_marker),):
            with self.subTest(cli_path=bad_path):
                result = run_guard("assert-lab-allowed", "--marker", bad_path)
                self.assertNotEqual(result.returncode, 0)
                self.assertNotIn("Traceback", result.stderr)
                self.assertTrue(result.stderr.strip())
        for env_value in (
            "",
            "relative/window-host.lock",
            f"{self.temp}//window-host.lock",
            f"{self.temp}/../{self.temp.name}/window-host.lock",
            str(linked_parent_marker),
        ):
            with self.subTest(env=env_value):
                result = run_guard(
                    "assert-lab-allowed",
                    env={"CHV_WINDOW_HOST_MARKER": env_value},
                )
                self.assertNotEqual(result.returncode, 0)
                self.assertNotIn("Traceback", result.stderr)
                self.assertTrue(result.stderr.strip())

        # Empty env override is ambiguous and fail-closed; unsetting it keeps
        # the default marker path behavior.
        with mock.patch.dict(
            os.environ, {"CHV_WINDOW_HOST_MARKER": ""}, clear=False
        ):
            with self.assertRaises(GUARD.GuardError):
                GUARD.assert_lab_allowed()
        with mock.patch.dict(os.environ, {}, clear=False):
            os.environ.pop("CHV_WINDOW_HOST_MARKER", None)
            with mock.patch.object(GUARD, "DEFAULT_MARKER", str(self.marker)):
                allowed, message = GUARD.assert_lab_allowed()
                self.assertTrue(allowed)
                self.assertIsNone(message)

    def test_release_swap_after_rename_fails_closed_without_unlinking_wrong_inode(self):
        path, claim = GUARD.create_claim("owner", marker_arg=str(self.marker))
        self.assertEqual(path, str(self.marker))
        original_bytes = self.marker.read_bytes()

        decoy = self.temp / "decoy.json"
        decoy.write_text(json.dumps(dict(claim, owner="swapped-inode")), encoding="utf-8")
        os.chmod(decoy, 0o600)
        decoy_stat = decoy.stat()
        decoy_bytes = decoy.read_bytes()
        hold = self.temp / "held-original"

        real_rename = os.rename
        injected = {"done": False}

        def swapping_rename(src, dst, *args, **kwargs):
            if (
                not injected["done"]
                and src == self.marker.name
                and str(dst).startswith(".window-host-release-")
            ):
                injected["done"] = True
                result = real_rename(src, dst, *args, **kwargs)
                src_dir_fd = kwargs.get("src_dir_fd")
                dst_dir_fd = kwargs.get("dst_dir_fd")
                real_rename(
                    dst,
                    hold.name,
                    src_dir_fd=src_dir_fd,
                    dst_dir_fd=dst_dir_fd,
                )
                real_rename(
                    decoy.name,
                    dst,
                    src_dir_fd=src_dir_fd,
                    dst_dir_fd=dst_dir_fd,
                )
                return result
            return real_rename(src, dst, *args, **kwargs)

        with mock.patch.object(GUARD.os, "rename", side_effect=swapping_rename):
            with self.assertRaisesRegex(
                GUARD.GuardError, "identity changed"
            ):
                GUARD.release_claim(claim["nonce"], marker_arg=str(self.marker))

        self.assertTrue(injected["done"])
        self.assertTrue(self.marker.exists())
        self.assertEqual(self.marker.stat().st_ino, decoy_stat.st_ino)
        self.assertEqual(self.marker.read_bytes(), decoy_bytes)
        self.assertTrue(hold.exists())
        self.assertEqual(hold.read_bytes(), original_bytes)

    def test_cli_claim_release_assert_and_env_override(self):
        env = {"CHV_WINDOW_HOST_MARKER": str(self.marker)}
        claimed = run_guard(
            "claim", "--owner", "cli-owner", "--marker", str(self.marker), "--json"
        )
        self.assertEqual(claimed.returncode, 0, claimed.stderr + claimed.stdout)
        payload = json.loads(claimed.stdout)
        self.assertEqual(payload["marker_path"], str(self.marker))
        self.assertEqual(payload["release_nonce"], payload["nonce"])
        self.assertEqual(payload["schema"], "chv-window-host-claim-v1")
        self.assertEqual(stat.S_IMODE(self.marker.stat().st_mode), 0o600)

        refused_again = run_guard(
            "claim", "--owner", "again", "--marker", str(self.marker)
        )
        self.assertNotEqual(refused_again.returncode, 0)
        self.assertNotIn("Traceback", refused_again.stderr)

        allowed = run_guard("assert-lab-allowed", env=env)
        self.assertNotEqual(allowed.returncode, 0)
        self.assertIn("Stage C window", allowed.stderr)
        self.assertIn("separate host", allowed.stderr)
        self.assertNotIn("Traceback", allowed.stderr)

        alias = run_guard("check-lab", "--marker", str(self.marker))
        self.assertNotEqual(alias.returncode, 0)

        wrong = run_guard(
            "release",
            "--nonce",
            "0" * 32,
            "--marker",
            str(self.marker),
        )
        self.assertNotEqual(wrong.returncode, 0)
        self.assertTrue(self.marker.exists())
        self.assertNotIn("Traceback", wrong.stderr)

        released = run_guard(
            "release",
            "--nonce",
            payload["nonce"],
            "--marker",
            str(self.marker),
        )
        self.assertEqual(released.returncode, 0, released.stderr + released.stdout)
        self.assertIn(str(self.marker), released.stdout)
        self.assertFalse(self.marker.exists())

        allowed_after = run_guard("assert-lab-allowed", env=env)
        self.assertEqual(allowed_after.returncode, 0, allowed_after.stderr)
        self.assertEqual(allowed_after.stdout, "")

        missing_release = run_guard(
            "release", "--nonce", payload["nonce"], "--marker", str(self.marker)
        )
        self.assertNotEqual(missing_release.returncode, 0)
        self.assertNotIn("Traceback", missing_release.stderr)

        empty_owner = run_guard(
            "claim", "--owner", "   ", "--marker", str(self.temp / "empty.lock")
        )
        self.assertNotEqual(empty_owner.returncode, 0)
        self.assertFalse((self.temp / "empty.lock").exists())


class IntegrationWiringTests(unittest.TestCase):
    def test_qual_lib_helper_and_entrypoint_wiring(self):
        lib_text = QUAL_LIB.read_text(encoding="utf-8")
        self.assertIn("qual_refuse_if_window_host()", lib_text)
        self.assertIn(
            'CHV_WINDOW_HOST_MARKER-/run/chv/window-host.lock', lib_text
        )
        self.assertIn("window-host-guard.py", lib_text)
        self.assertIn("assert-lab-allowed", lib_text)
        self.assertIn('--marker "$marker"', lib_text)
        self.assertNotIn('[ -e "$marker" ] || [ -L "$marker" ]', lib_text)
        self.assertIn("refusing to run on host reserved for the Stage C window", lib_text)
        self.assertIn("must use a separate host", lib_text)
        self.assertIn("qual_die", lib_text)

        for entry, later_marker in (
            (QUAL_NIGHTLY, "qual_check_path"),
            (QUAL_DEPLOY, "qual_check_path"),
            (QUAL_PREFLIGHT, "qual_ensure_root_dir"),
        ):
            lines = entry.read_text(encoding="utf-8").splitlines()
            call_lines = [
                index
                for index, line in enumerate(lines, 1)
                if line.strip() == "qual_refuse_if_window_host"
            ]
            self.assertTrue(call_lines, f"{entry} has no marker refusal call")
            anchor_lines = [
                index
                for index, line in enumerate(lines, 1)
                if later_marker in line and not line.lstrip().startswith("#")
            ]
            self.assertTrue(anchor_lines, f"{entry} missing mutation anchor {later_marker}")
            self.assertLess(call_lines[0], anchor_lines[0])

    def test_qual_helper_behaviour_with_temp_marker_and_symlink(self):
        with tempfile.TemporaryDirectory() as temp_dir:
            temp = Path(temp_dir)
            marker = temp / "window-host.lock"
            marker.write_text("{}\n", encoding="utf-8")
            broken = temp / "broken.lock"
            broken.symlink_to(temp / "missing")
            directory = temp / "directory.lock"
            directory.mkdir()
            real_dir = temp / "real-dir"
            real_dir.mkdir()
            link_dir = temp / "link-dir"
            link_dir.symlink_to(real_dir)
            script = (
                'source "$1"\n'
                'qual_die() { printf "DIE:%s\\n" "$*" >&2; exit 1; }\n'
                'CHV_WINDOW_HOST_MARKER="$2" qual_refuse_if_window_host\n'
            )
            cases = (
                ("present", str(marker), True),
                ("dangling-symlink", str(broken), True),
                ("directory", str(directory), True),
                ("absent", str(temp / "absent.lock"), False),
                ("relative", "relative/window-host.lock", True),
                ("double-slash", f"{temp}//window-host.lock", True),
                ("dotdot", f"{temp}/../{temp.name}/window-host.lock", True),
                ("symlink-parent", str(link_dir / "window-host.lock"), True),
                ("empty-env", "", True),
            )
            for name, path, expect_refusal in cases:
                with self.subTest(name=name):
                    result = subprocess.run(
                        ["bash", "-c", script, "_", str(QUAL_LIB), path],
                        capture_output=True,
                        text=True,
                        check=False,
                    )
                    if expect_refusal:
                        self.assertNotEqual(result.returncode, 0)
                        self.assertIn("Stage C window", result.stderr)
                        self.assertIn("separate host", result.stderr)
                        self.assertNotIn("Traceback", result.stderr)
                    else:
                        self.assertEqual(result.returncode, 0, result.stderr)
                        self.assertEqual(result.stderr, "")

    def test_nested_lab_static_marker_wiring_and_forbidden_paths(self):
        text = NESTED_LAB.read_text(encoding="utf-8")
        self.assertIn("CHV_WINDOW_HOST_MARKER", text)
        self.assertIn("/run/chv/window-host.lock", text)
        self.assertIn("def refuse_if_window_host_reserved", text)
        self.assertIn("refusing to run on host reserved for the Stage C window", text)
        self.assertIn("lab/qualification runs must use a separate host", text)
        self.assertIn("O_NOFOLLOW", text)
        # preflight, render, provision, and the shared deprovision/cleanup branch
        self.assertGreaterEqual(text.count("refuse_if_window_host_reserved()"), 4)
        self.assertNotIn("/etc/chv", text)
        self.assertNotIn("/var/lib/chv", text)

    def test_nested_lab_refuses_claimed_host_for_host_commands_only(self):
        with tempfile.TemporaryDirectory() as temp_dir:
            temp = Path(temp_dir)
            marker = temp / "window-host.lock"
            marker.write_text("{}\n", encoding="utf-8")
            env = dict(os.environ)
            env["CHV_WINDOW_HOST_MARKER"] = str(marker)
            lab_root = temp / "lab-never-created"
            common = [
                sys.executable,
                "-B",
                str(NESTED_LAB),
            ]
            cases = [
                (
                    "preflight",
                    [
                        "preflight",
                        "--profile",
                        "3-node",
                        "--lab-root",
                        str(lab_root),
                    ],
                ),
                (
                    "render",
                    [
                        "render",
                        "--profile",
                        "3-node",
                        "--lab-root",
                        str(lab_root),
                        "--lab-key",
                        str(temp / "missing-key"),
                        "--base-image",
                        str(temp / "missing-base"),
                        "--ch-binary",
                        str(temp / "missing-ch"),
                        "--kernel",
                        str(temp / "missing-kernel"),
                        "--initramfs",
                        str(temp / "missing-initrd"),
                    ],
                ),
                (
                    "provision",
                    [
                        "provision",
                        "--profile",
                        "3-node",
                        "--lab-root",
                        str(lab_root),
                        "--lab-key",
                        str(temp / "missing-key"),
                        "--base-image",
                        str(temp / "missing-base"),
                        "--ch-binary",
                        str(temp / "missing-ch"),
                        "--kernel",
                        str(temp / "missing-kernel"),
                        "--initramfs",
                        str(temp / "missing-initrd"),
                    ],
                ),
                ("deprovision", ["deprovision", "--lab-root", str(lab_root)]),
                ("cleanup", ["cleanup", "--lab-root", str(lab_root)]),
            ]
            for name, args in cases:
                with self.subTest(command=name):
                    result = subprocess.run(
                        common + args,
                        capture_output=True,
                        text=True,
                        check=False,
                        env=env,
                    )
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn("Stage C window", result.stderr)
                    self.assertIn("separate host", result.stderr)
                    self.assertIn("nested-lab: error:", result.stderr)
                    self.assertNotIn("Traceback", result.stderr)
                    self.assertFalse(lab_root.exists())

            offline = subprocess.run(
                common + ["topology", "--profile", "3-node"],
                capture_output=True,
                text=True,
                check=False,
                env=env,
            )
            self.assertEqual(offline.returncode, 0, offline.stderr)
            self.assertIn("profile=3-node", offline.stdout)

    def test_nested_lab_marker_edge_entries_and_invalid_paths_fail_closed(self):
        with tempfile.TemporaryDirectory() as temp_dir:
            temp = Path(temp_dir)
            dangling = temp / "dangling.lock"
            dangling.symlink_to(temp / "missing-target")
            directory = temp / "directory.lock"
            directory.mkdir()
            real_dir = temp / "real-dir"
            real_dir.mkdir()
            link_dir = temp / "link-dir"
            link_dir.symlink_to(real_dir)
            invalid_markers = (
                ("dangling-symlink", str(dangling)),
                ("directory", str(directory)),
                ("relative", "relative/window-host.lock"),
                ("double-slash", f"{temp}//window-host.lock"),
                ("dotdot", f"{temp}/../{temp.name}/window-host.lock"),
                ("symlink-parent", str(link_dir / "window-host.lock")),
                ("empty-env", ""),
            )
            lab_root = temp / "lab-never-created"
            base_args = [
                sys.executable,
                "-B",
                str(NESTED_LAB),
                "preflight",
                "--profile",
                "3-node",
                "--lab-root",
                str(lab_root),
                "--ch-binary",
                str(temp / "missing-ch"),
            ]
            for name, marker_value in invalid_markers:
                with self.subTest(case=name):
                    env = dict(os.environ)
                    env["CHV_WINDOW_HOST_MARKER"] = marker_value
                    result = subprocess.run(
                        base_args,
                        capture_output=True,
                        text=True,
                        check=False,
                        env=env,
                    )
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn("Stage C window", result.stderr)
                    self.assertIn("separate host", result.stderr)
                    self.assertIn("nested-lab: error:", result.stderr)
                    self.assertNotIn("Traceback", result.stderr)
                    self.assertFalse(lab_root.exists())
                    if name in ("relative", "double-slash", "dotdot", "symlink-parent", "empty-env"):
                        self.assertIn("invalid marker path", result.stderr)

            absent_env = dict(os.environ)
            absent_env["CHV_WINDOW_HOST_MARKER"] = str(temp / "absent.lock")
            absent = subprocess.run(
                base_args,
                capture_output=True,
                text=True,
                check=False,
                env=absent_env,
            )
            self.assertNotIn("Stage C window", absent.stderr)
            self.assertNotIn("Traceback", absent.stderr)
            self.assertFalse(lab_root.exists())


if __name__ == "__main__":
    unittest.main()
