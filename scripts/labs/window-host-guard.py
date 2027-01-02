#!/usr/bin/env python3
"""Fail-closed Stage C window-host drift guard and host-ownership marker tool.

This script is read-only except for the explicit host-ownership marker
lifecycle (`claim` / `release`). It compares a live (or supplied) observation
of the designated Stage C window host against the reviewed candidate baseline
and refuses lab/qualification runs while the host is reserved by a marker.

Subcommands:
  verify [--baseline FILE] [--observation FILE] [--json]
      Compare every baseline field with an observation. With no
      `--observation`, collect a read-only live observation. Exit 0 only when
      every check matches; exit 1 with DRIFT lines on mismatch; input errors
      fail closed with a nonzero exit and no traceback. `verify` is also the
      default when no subcommand is given.
  observe
      Emit a read-only JSON observation (`chv-window-host-observation-v1`) of
      current host facts to stdout: bounded subprocesses, read-only sqlite URI,
      and null/error fields instead of crashes when commands/files are absent.
      Daemons use `--version`; `chvctl` uses the rich `version` subcommand
      with a refused loopback `--server` override, and only its `chvctl `
      client line is parsed (never a `server:` line).
  claim --owner NAME [--marker PATH] [--baseline FILE] [--json]
      Create the exclusive host-ownership marker (default
      /run/chv/window-host.lock; CHV_WINDOW_HOST_MARKER overrides the default).
      Refuses existing markers, symlinks, and ambiguous paths. Prints the
      marker path and release nonce.
  release --nonce NONCE [--marker PATH] [--json]
      Validate the marker JSON schema, hostname, nonce, regular-file mode
      0600, and inode identity, then atomically rename the marker to a private
      random temporary name under the validated parent directory fd, verify
      the moved entry still matches the opened inode, and unlink only that
      verified entry. Missing, malformed, mismatched, or swapped markers fail
      closed without deleting the wrong inode.
  assert-lab-allowed [--marker PATH]  (alias: check-lab)
      Validate the marker path with the same fd-relative, no-symlink component
      walk as claim/release. Exit 0 when no marker entry exists in a validated
      path; exit nonzero with a refusal message when any lstat entry is
      present (including a directory or dangling symlink) or the path is
      invalid, ambiguous, or crosses a symlinked parent component.

The baseline (default scripts/labs/window-host-rc23-baseline.json) is
schema-checked strictly (no unknown keys). This tool is supporting tooling:
it does not collect qualification evidence, change release status, or run live
tests.
"""

from __future__ import annotations

import argparse
import errno
import hashlib
import hmac
import json
import os
import re
import secrets
import socket
import sqlite3
import stat
import subprocess
import sys
from datetime import datetime, timezone
from pathlib import Path
from urllib.parse import quote

sys.dont_write_bytecode = True

SCRIPT_DIR = Path(__file__).resolve().parent
DEFAULT_BASELINE = SCRIPT_DIR / "window-host-rc23-baseline.json"
DEFAULT_MARKER = "/run/chv/window-host.lock"
MARKER_ENV = "CHV_WINDOW_HOST_MARKER"

BASELINE_SCHEMA = "chv-window-host-baseline-v1"
OBSERVATION_SCHEMA = "chv-window-host-observation-v1"
VERIFY_SCHEMA = "chv-window-host-verify-v1"
CLAIM_SCHEMA = "chv-window-host-claim-v1"

BINARY_NAMES = ("chv-controlplane", "chv-agent", "chv-stord", "chv-nwd", "chvctl")
SERVICE_NAMES = ("chv-controlplane", "chv-agent", "chv-stord", "chv-nwd", "nginx")

DEFAULT_BINARY_DIR = "/usr/bin"
DEFAULT_CLOUD_HYPERVISOR = "/usr/bin/cloud-hypervisor"
DEFAULT_DB_PATH = "/var/lib/chv/controlplane.db"
DEFAULT_FIRMWARE_PATH = "/var/lib/chv/hypervisor-fw"
DEFAULT_KVM_DEVICE = "/dev/kvm"
COMMAND_TIMEOUT = 10

HEX40_RE = re.compile(r"^[0-9a-f]{40}$")
HEX_SHORT_RE = re.compile(r"^[0-9a-f]{7,40}$")
SHA256_RE = re.compile(r"^[0-9a-f]{64}$")
BINARY_VERSION_RE = re.compile(
    r"(?:^|\s)(?P<version>[^\s(]+)\s+\(commit (?P<commit>[0-9a-fA-F]+), "
    r"build (?P<build>[^,]+), channel (?P<channel>[^)]+)\)"
)
CHVCTL_CLIENT_VERSION_RE = re.compile(
    r"^chvctl (?P<version>[^\s(]+) \(commit (?P<commit>[0-9a-fA-F]+), "
    r"build (?P<build>[^,]+), channel (?P<channel>[^)]+)\)$"
)
CLOUD_HYPERVISOR_VERSION_RE = re.compile(
    r"cloud-hypervisor(?:\s+static)?\s+(?P<version>v?\d+(?:\.\d+)*\S*)",
    re.IGNORECASE,
)
UTC_TIMESTAMP_RE = re.compile(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z")
CHVCTL_VERSION_PROBE_SERVER = "http://127.0.0.1:1"

OBSERVATION_TOP_KEYS = frozenset(
    {
        "schema",
        "captured_at",
        "binaries",
        "controlplane_migrations",
        "cloud_hypervisor",
        "host",
    }
)
BINARY_ENTRY_KEYS = frozenset({"path", "version", "commit", "build", "channel", "error"})
MIGRATIONS_KEYS = frozenset(
    {"db_path", "count", "max_version", "latest_description", "error"}
)
CLOUD_HYPERVISOR_KEYS = frozenset({"path", "version", "sha256", "error"})
HOST_KEYS = frozenset(
    {"hostname", "kernel", "virt", "kvm_device", "firmware", "services", "error"}
)
KVM_DEVICE_KEYS = frozenset({"path", "type", "major", "minor", "error"})
FIRMWARE_KEYS = frozenset({"path", "size", "sha256", "error"})
SERVICE_KEYS = frozenset({"active", "sub_state", "n_restarts", "error"})

CLAIM_KEYS = frozenset(
    {
        "schema",
        "candidate",
        "tag_commit",
        "owner",
        "claimed_at",
        "hostname",
        "nonce",
    }
)


class GuardError(RuntimeError):
    """Fail-closed input, marker, or collection error."""


_MISSING = object()


def utc_now() -> str:
    return datetime.now(timezone.utc).replace(microsecond=0).strftime("%Y-%m-%dT%H:%M:%SZ")


# ---------------------------------------------------------------------------
# Strict JSON and schema helpers
# ---------------------------------------------------------------------------
def _reject_duplicate_keys(pairs: list[tuple[str, object]]) -> dict:
    result: dict[str, object] = {}
    for key, value in pairs:
        if key in result:
            raise ValueError(f"duplicate object key {key!r}")
        result[key] = value
    return result


def _reject_json_constant(value: str) -> object:
    raise ValueError(f"invalid JSON constant {value!r}")


def load_json_strict(path: str | os.PathLike[str], label: str) -> object:
    try:
        text = Path(path).read_text(encoding="utf-8")
    except OSError as error:
        raise GuardError(f"cannot read {label} {path}: {error}") from error
    try:
        return json.loads(
            text,
            object_pairs_hook=_reject_duplicate_keys,
            parse_constant=_reject_json_constant,
        )
    except ValueError as error:
        raise GuardError(f"malformed {label} JSON {path}: {error}") from error


def _require_object(value: object, label: str) -> dict:
    if not isinstance(value, dict):
        raise GuardError(f"{label} must be a JSON object")
    return value


def _require_exact_keys(
    value: dict,
    required: frozenset[str],
    label: str,
    optional: frozenset[str] = frozenset(),
) -> None:
    keys = set(value)
    missing = sorted(required - keys)
    unknown = sorted(keys - required - optional)
    if missing:
        raise GuardError(f"{label} missing required key(s): {', '.join(missing)}")
    if unknown:
        raise GuardError(f"{label} has unsupported key(s): {', '.join(unknown)}")


def _require_string(value: object, label: str, *, allow_empty: bool = False) -> str:
    if not isinstance(value, str):
        raise GuardError(f"{label} must be a string")
    if not allow_empty and not value.strip():
        raise GuardError(f"{label} must be non-empty")
    return value


def _require_int(value: object, label: str, *, minimum: int = 0) -> int:
    if type(value) is not int:
        raise GuardError(f"{label} must be an integer")
    if value < minimum:
        raise GuardError(f"{label} must be >= {minimum}")
    return value


def _require_sha256(value: object, label: str) -> str:
    text = _require_string(value, label)
    if not SHA256_RE.match(text):
        raise GuardError(f"{label} must be a lowercase 64-character hex sha256")
    return text


def validate_baseline(data: object) -> dict:
    baseline = _require_object(data, "baseline")
    required = frozenset(
        {
            "schema",
            "candidate",
            "tag_commit",
            "tag_commit_short",
            "version",
            "build",
            "channel",
            "binaries",
            "controlplane_migrations",
            "cloud_hypervisor",
            "host",
        }
    )
    _require_exact_keys(
        baseline,
        required,
        "baseline",
        optional=frozenset({"note", "comment"}),
    )
    if baseline.get("schema") != BASELINE_SCHEMA:
        raise GuardError(
            f"baseline schema must be {BASELINE_SCHEMA!r}, got {baseline.get('schema')!r}"
        )
    for annotation_key in ("note", "comment"):
        if annotation_key in baseline:
            _require_string(
                baseline[annotation_key],
                f"baseline.{annotation_key}",
                allow_empty=True,
            )

    candidate = _require_string(baseline["candidate"], "baseline.candidate")
    tag_commit = _require_string(baseline["tag_commit"], "baseline.tag_commit")
    if not HEX40_RE.match(tag_commit):
        raise GuardError("baseline.tag_commit must be a full 40-character lowercase hex commit")
    tag_short = _require_string(baseline["tag_commit_short"], "baseline.tag_commit_short")
    if not HEX_SHORT_RE.match(tag_short) or not tag_commit.startswith(tag_short):
        raise GuardError(
            "baseline.tag_commit_short must be 7-40 lowercase hex characters matching tag_commit"
        )
    version = _require_string(baseline["version"], "baseline.version")
    build = _require_string(baseline["build"], "baseline.build")
    channel = _require_string(baseline["channel"], "baseline.channel")

    binaries = _require_object(baseline["binaries"], "baseline.binaries")
    if set(binaries) != set(BINARY_NAMES):
        raise GuardError(
            "baseline.binaries must contain exactly: " + ", ".join(BINARY_NAMES)
        )
    for name in BINARY_NAMES:
        entry = _require_object(binaries[name], f"baseline.binaries.{name}")
        _require_exact_keys(
            entry,
            frozenset({"version", "commit", "build", "channel"}),
            f"baseline.binaries.{name}",
        )
        entry_version = _require_string(
            entry["version"], f"baseline.binaries.{name}.version"
        )
        entry_commit = _require_string(
            entry["commit"], f"baseline.binaries.{name}.commit"
        )
        entry_build = _require_string(entry["build"], f"baseline.binaries.{name}.build")
        entry_channel = _require_string(
            entry["channel"], f"baseline.binaries.{name}.channel"
        )
        if (entry_version, entry_commit, entry_build, entry_channel) != (
            version,
            tag_short,
            build,
            channel,
        ):
            raise GuardError(
                f"baseline.binaries.{name} does not match the top-level candidate "
                "version/tag_commit_short/build/channel"
            )

    migrations = _require_object(
        baseline["controlplane_migrations"], "baseline.controlplane_migrations"
    )
    _require_exact_keys(
        migrations,
        frozenset({"count", "max_version", "latest_description"}),
        "baseline.controlplane_migrations",
    )
    _require_int(migrations["count"], "baseline.controlplane_migrations.count", minimum=1)
    _require_int(
        migrations["max_version"],
        "baseline.controlplane_migrations.max_version",
        minimum=0,
    )
    _require_string(
        migrations["latest_description"],
        "baseline.controlplane_migrations.latest_description",
    )

    cloud_hypervisor = _require_object(
        baseline["cloud_hypervisor"], "baseline.cloud_hypervisor"
    )
    _require_exact_keys(
        cloud_hypervisor,
        frozenset({"version", "sha256"}),
        "baseline.cloud_hypervisor",
    )
    _require_string(cloud_hypervisor["version"], "baseline.cloud_hypervisor.version")
    _require_sha256(cloud_hypervisor["sha256"], "baseline.cloud_hypervisor.sha256")

    host = _require_object(baseline["host"], "baseline.host")
    _require_exact_keys(
        host,
        frozenset(
            {"hostname", "kernel", "virt", "kvm_device", "firmware", "services"}
        ),
        "baseline.host",
    )
    _require_string(host["hostname"], "baseline.host.hostname")
    _require_string(host["kernel"], "baseline.host.kernel")
    _require_string(host["virt"], "baseline.host.virt")

    kvm_device = _require_object(host["kvm_device"], "baseline.host.kvm_device")
    _require_exact_keys(
        kvm_device,
        frozenset({"type", "major", "minor"}),
        "baseline.host.kvm_device",
    )
    _require_string(kvm_device["type"], "baseline.host.kvm_device.type")
    _require_int(kvm_device["major"], "baseline.host.kvm_device.major", minimum=0)
    _require_int(kvm_device["minor"], "baseline.host.kvm_device.minor", minimum=0)

    firmware = _require_object(host["firmware"], "baseline.host.firmware")
    _require_exact_keys(
        firmware,
        frozenset({"size", "sha256"}),
        "baseline.host.firmware",
    )
    _require_int(firmware["size"], "baseline.host.firmware.size", minimum=1)
    _require_sha256(firmware["sha256"], "baseline.host.firmware.sha256")

    services = _require_object(host["services"], "baseline.host.services")
    if set(services) != set(SERVICE_NAMES):
        raise GuardError(
            "baseline.host.services must contain exactly: " + ", ".join(SERVICE_NAMES)
        )
    for name in SERVICE_NAMES:
        entry = _require_object(services[name], f"baseline.host.services.{name}")
        _require_exact_keys(
            entry,
            frozenset({"active", "sub_state", "n_restarts"}),
            f"baseline.host.services.{name}",
        )
        _require_string(entry["active"], f"baseline.host.services.{name}.active")
        _require_string(entry["sub_state"], f"baseline.host.services.{name}.sub_state")
        _require_int(
            entry["n_restarts"],
            f"baseline.host.services.{name}.n_restarts",
            minimum=0,
        )
    return baseline


def load_baseline(path: str | os.PathLike[str]) -> dict:
    return validate_baseline(load_json_strict(path, "baseline"))


def _require_nullable_string(
    value: object, label: str, *, allow_empty: bool = True
) -> str | None:
    if value is None:
        return None
    if not isinstance(value, str):
        raise GuardError(f"{label} must be a string or null")
    if not allow_empty and not value.strip():
        raise GuardError(f"{label} must be non-empty")
    return value


def _require_nullable_int(value: object, label: str, *, minimum: int = 0) -> int | None:
    if value is None:
        return None
    return _require_int(value, label, minimum=minimum)


def _require_utc_timestamp(value: object, label: str) -> str:
    text = _require_string(value, label)
    if not UTC_TIMESTAMP_RE.fullmatch(text):
        raise GuardError(
            f"{label} must be a UTC timestamp in YYYY-MM-DDTHH:MM:SSZ format, got {text!r}"
        )
    try:
        datetime.strptime(text, "%Y-%m-%dT%H:%M:%SZ")
    except ValueError as error:
        raise GuardError(f"{label} is not a valid UTC timestamp: {text!r}") from error
    return text


def validate_observation(data: object) -> dict:
    observation = _require_object(data, "observation")
    _require_exact_keys(observation, OBSERVATION_TOP_KEYS, "observation")
    if observation["schema"] != OBSERVATION_SCHEMA:
        raise GuardError(
            "observation schema must be "
            f"{OBSERVATION_SCHEMA!r}, got {observation['schema']!r}"
        )
    _require_utc_timestamp(observation["captured_at"], "observation.captured_at")

    binaries = _require_object(observation["binaries"], "observation.binaries")
    unknown_binaries = sorted(set(binaries) - set(BINARY_NAMES))
    if unknown_binaries:
        raise GuardError(
            "observation.binaries has unsupported key(s): "
            + ", ".join(unknown_binaries)
        )
    for name in BINARY_NAMES:
        if name not in binaries:
            # A missing known binary entry is drift, not a schema error; all
            # of its compared fields are reported missing by compare_observation.
            continue
        label = f"observation.binaries.{name}"
        entry = _require_object(binaries[name], label)
        _require_exact_keys(entry, BINARY_ENTRY_KEYS, label)
        _require_string(entry["path"], f"{label}.path")
        for field in ("version", "commit", "build", "channel"):
            _require_nullable_string(entry[field], f"{label}.{field}")
        _require_nullable_string(entry["error"], f"{label}.error")

    migrations = _require_object(
        observation["controlplane_migrations"],
        "observation.controlplane_migrations",
    )
    _require_exact_keys(
        migrations, MIGRATIONS_KEYS, "observation.controlplane_migrations"
    )
    _require_string(
        migrations["db_path"],
        "observation.controlplane_migrations.db_path",
    )
    _require_nullable_int(
        migrations["count"],
        "observation.controlplane_migrations.count",
        minimum=0,
    )
    _require_nullable_int(
        migrations["max_version"],
        "observation.controlplane_migrations.max_version",
        minimum=0,
    )
    _require_nullable_string(
        migrations["latest_description"],
        "observation.controlplane_migrations.latest_description",
    )
    _require_nullable_string(
        migrations["error"],
        "observation.controlplane_migrations.error",
    )

    cloud_hypervisor = _require_object(
        observation["cloud_hypervisor"], "observation.cloud_hypervisor"
    )
    _require_exact_keys(
        cloud_hypervisor, CLOUD_HYPERVISOR_KEYS, "observation.cloud_hypervisor"
    )
    _require_string(
        cloud_hypervisor["path"], "observation.cloud_hypervisor.path"
    )
    _require_nullable_string(
        cloud_hypervisor["version"], "observation.cloud_hypervisor.version"
    )
    _require_nullable_string(
        cloud_hypervisor["sha256"], "observation.cloud_hypervisor.sha256"
    )
    _require_nullable_string(
        cloud_hypervisor["error"], "observation.cloud_hypervisor.error"
    )

    host = _require_object(observation["host"], "observation.host")
    _require_exact_keys(host, HOST_KEYS, "observation.host")
    for field in ("hostname", "kernel", "virt"):
        _require_nullable_string(host[field], f"observation.host.{field}")
    _require_nullable_string(host["error"], "observation.host.error")

    kvm_device = _require_object(
        host["kvm_device"], "observation.host.kvm_device"
    )
    _require_exact_keys(
        kvm_device, KVM_DEVICE_KEYS, "observation.host.kvm_device"
    )
    _require_string(kvm_device["path"], "observation.host.kvm_device.path")
    _require_nullable_string(
        kvm_device["type"], "observation.host.kvm_device.type"
    )
    _require_nullable_int(
        kvm_device["major"], "observation.host.kvm_device.major", minimum=0
    )
    _require_nullable_int(
        kvm_device["minor"], "observation.host.kvm_device.minor", minimum=0
    )
    _require_nullable_string(
        kvm_device["error"], "observation.host.kvm_device.error"
    )

    firmware = _require_object(host["firmware"], "observation.host.firmware")
    _require_exact_keys(
        firmware, FIRMWARE_KEYS, "observation.host.firmware"
    )
    _require_string(firmware["path"], "observation.host.firmware.path")
    _require_nullable_int(
        firmware["size"], "observation.host.firmware.size", minimum=0
    )
    _require_nullable_string(
        firmware["sha256"], "observation.host.firmware.sha256"
    )
    _require_nullable_string(
        firmware["error"], "observation.host.firmware.error"
    )

    services = _require_object(host["services"], "observation.host.services")
    unknown_services = sorted(set(services) - set(SERVICE_NAMES))
    if unknown_services:
        raise GuardError(
            "observation.host.services has unsupported key(s): "
            + ", ".join(unknown_services)
        )
    for name in SERVICE_NAMES:
        if name not in services:
            # Missing known service entry is drift; malformed or unknown
            # entries still fail closed as schema errors.
            continue
        label = f"observation.host.services.{name}"
        entry = _require_object(services[name], label)
        _require_exact_keys(entry, SERVICE_KEYS, label)
        _require_nullable_string(entry["active"], f"{label}.active")
        _require_nullable_string(entry["sub_state"], f"{label}.sub_state")
        _require_nullable_int(
            entry["n_restarts"], f"{label}.n_restarts", minimum=0
        )
        _require_nullable_string(entry["error"], f"{label}.error")
    return observation


# ---------------------------------------------------------------------------
# Read-only host observation
# ---------------------------------------------------------------------------
def default_command_runner(argv: list[str], timeout: float = COMMAND_TIMEOUT) -> dict:
    env = dict(os.environ)
    env.setdefault("LC_ALL", "C")
    try:
        completed = subprocess.run(
            argv,
            capture_output=True,
            text=True,
            timeout=timeout,
            check=False,
            env=env,
        )
        return {
            "argv": list(argv),
            "returncode": completed.returncode,
            "stdout": completed.stdout or "",
            "stderr": completed.stderr or "",
            "error": None,
        }
    except FileNotFoundError as error:
        return {
            "argv": list(argv),
            "returncode": None,
            "stdout": "",
            "stderr": "",
            "error": f"command not found: {error.filename or argv[0]}",
        }
    except subprocess.TimeoutExpired:
        return {
            "argv": list(argv),
            "returncode": None,
            "stdout": "",
            "stderr": "",
            "error": f"command timed out after {timeout}s: {' '.join(argv)}",
        }
    except OSError as error:
        return {
            "argv": list(argv),
            "returncode": None,
            "stdout": "",
            "stderr": "",
            "error": f"command failed: {error}",
        }


def _run_text(
    runner,
    argv: list[str],
    *,
    timeout: float = COMMAND_TIMEOUT,
) -> tuple[str | None, str | None]:
    try:
        result = runner(argv, timeout=timeout)
    except Exception as error:  # noqa: BLE001 - observation must not crash
        return None, f"command runner failed for {argv[0]}: {error}"
    if not isinstance(result, dict):
        return None, f"command runner returned invalid result for {argv[0]}"
    if result.get("error"):
        return None, str(result["error"])
    returncode = result.get("returncode")
    if returncode != 0:
        stderr = str(result.get("stderr") or "").strip()
        detail = f": {stderr[:200]}" if stderr else ""
        return None, f"{' '.join(argv)} exited {returncode}{detail}"
    return str(result.get("stdout") or ""), None


def parse_binary_version(output: str) -> dict:
    for line in output.splitlines():
        match = BINARY_VERSION_RE.search(line.strip())
        if match:
            return {
                "version": match.group("version"),
                "commit": match.group("commit"),
                "build": match.group("build").strip(),
                "channel": match.group("channel").strip(),
            }
    snippet = output.strip().splitlines()[0] if output.strip() else "<empty>"
    raise GuardError(f"unrecognized binary version output: {snippet[:160]}")


def parse_chvctl_version(output: str) -> dict:
    """Parse only the rich client line from ``chvctl version`` output.

    ``chvctl --version`` is clap's short form and does not carry build
    identity. ``chvctl version`` prints the client line first and may then
    print a ``server: ...`` line; server identity must never be mistaken for
    the client build.
    """
    for line in output.splitlines():
        candidate = line.rstrip()
        if not candidate.startswith("chvctl "):
            continue
        match = CHVCTL_CLIENT_VERSION_RE.fullmatch(candidate)
        if match:
            return {
                "version": match.group("version"),
                "commit": match.group("commit"),
                "build": match.group("build").strip(),
                "channel": match.group("channel").strip(),
            }
    snippet = output.strip().splitlines()[0] if output.strip() else "<empty>"
    raise GuardError(
        f"unrecognized chvctl version client output: {snippet[:160]}"
    )


def parse_cloud_hypervisor_version(output: str) -> str:
    match = CLOUD_HYPERVISOR_VERSION_RE.search(output)
    if not match:
        snippet = output.strip().splitlines()[0] if output.strip() else "<empty>"
        raise GuardError(f"unrecognized cloud-hypervisor version output: {snippet[:160]}")
    return match.group("version")


def sha256_file(path: str | os.PathLike[str]) -> str:
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        while True:
            chunk = handle.read(1024 * 1024)
            if not chunk:
                break
            digest.update(chunk)
    return digest.hexdigest()


def collect_migrations(db_path: str | os.PathLike[str]) -> dict:
    path = Path(db_path)
    result: dict[str, object] = {
        "db_path": str(path),
        "count": None,
        "max_version": None,
        "latest_description": None,
        "error": None,
    }
    if not path.exists():
        result["error"] = f"database not found: {path}"
        return result
    uri = f"file:{quote(str(path), safe='/')}?mode=ro"
    conn = None
    try:
        conn = sqlite3.connect(uri, uri=True, timeout=5)
        count_row = conn.execute(
            "SELECT COUNT(*), MAX(version) FROM _sqlx_migrations"
        ).fetchone()
        description_row = conn.execute(
            "SELECT description FROM _sqlx_migrations ORDER BY version DESC LIMIT 1"
        ).fetchone()
        count = int(count_row[0]) if count_row is not None and count_row[0] is not None else None
        max_version = (
            int(count_row[1]) if count_row is not None and count_row[1] is not None else None
        )
        latest = (
            str(description_row[0])
            if description_row is not None and description_row[0] is not None
            else None
        )
        result["count"] = count
        result["max_version"] = max_version
        result["latest_description"] = latest
    except (sqlite3.Error, OSError, ValueError) as error:
        result["error"] = f"cannot read _sqlx_migrations from {path}: {error}"
    finally:
        if conn is not None:
            try:
                conn.close()
            except sqlite3.Error:
                pass
    return result


def _collect_kvm_device(path: str) -> dict:
    entry: dict[str, object] = {
        "path": path,
        "type": None,
        "major": None,
        "minor": None,
        "error": None,
    }
    try:
        info = os.stat(path)
    except OSError as error:
        entry["error"] = f"cannot stat {path}: {error}"
        return entry
    if stat.S_ISCHR(info.st_mode):
        entry["type"] = "char"
    elif stat.S_ISBLK(info.st_mode):
        entry["type"] = "block"
    else:
        entry["type"] = "other"
    entry["major"] = os.major(info.st_rdev)
    entry["minor"] = os.minor(info.st_rdev)
    return entry


def _collect_firmware(path: str) -> dict:
    entry: dict[str, object] = {
        "path": path,
        "size": None,
        "sha256": None,
        "error": None,
    }
    try:
        info = os.stat(path)
    except OSError as error:
        entry["error"] = f"cannot stat {path}: {error}"
        return entry
    entry["size"] = info.st_size
    try:
        entry["sha256"] = sha256_file(path)
    except OSError as error:
        entry["error"] = f"cannot read {path}: {error}"
    return entry


def _collect_service(runner, name: str) -> dict:
    entry: dict[str, object] = {
        "active": None,
        "sub_state": None,
        "n_restarts": None,
        "error": None,
    }
    output, error = _run_text(
        runner,
        [
            "systemctl",
            "show",
            name,
            "--property=ActiveState",
            "--property=SubState",
            "--property=NRestarts",
            "--no-pager",
        ],
    )
    if error is not None or output is None:
        entry["error"] = error or "systemctl returned no output"
        return entry
    props: dict[str, str] = {}
    for line in output.splitlines():
        if "=" in line:
            key, value = line.split("=", 1)
            props[key.strip()] = value.strip()
    active = props.get("ActiveState") or None
    sub_state = props.get("SubState") or None
    restarts_raw = props.get("NRestarts")
    entry["active"] = active
    entry["sub_state"] = sub_state
    if restarts_raw is None:
        entry["error"] = f"systemctl show omitted NRestarts for {name}"
    elif restarts_raw.isdigit():
        entry["n_restarts"] = int(restarts_raw)
    else:
        entry["error"] = f"systemctl show returned non-numeric NRestarts={restarts_raw!r}"
    if active is None or sub_state is None:
        entry["error"] = f"systemctl show omitted ActiveState/SubState for {name}"
    return entry


def collect_observation(
    *,
    runner=None,
    binary_dir: str = DEFAULT_BINARY_DIR,
    cloud_hypervisor_path: str = DEFAULT_CLOUD_HYPERVISOR,
    db_path: str = DEFAULT_DB_PATH,
    firmware_path: str = DEFAULT_FIRMWARE_PATH,
    kvm_device_path: str = DEFAULT_KVM_DEVICE,
) -> dict:
    """Collect read-only host facts. Never mutates files or services."""
    runner = runner or default_command_runner
    captured_at = utc_now()

    binaries: dict[str, dict] = {}
    for name in BINARY_NAMES:
        path = str(Path(binary_dir) / name)
        entry: dict[str, object] = {
            "path": path,
            "version": None,
            "commit": None,
            "build": None,
            "channel": None,
            "error": None,
        }
        if name == "chvctl":
            # `chvctl --version` is clap's short form; the rich client line is
            # printed by `chvctl version`. Point the optional server probe at a
            # refused loopback port so observation does not depend on a running
            # BFF, and keep the subprocess bounded by _run_text's timeout.
            argv = [path, "--server", CHVCTL_VERSION_PROBE_SERVER, "version"]
            parser = parse_chvctl_version
        else:
            argv = [path, "--version"]
            parser = parse_binary_version
        output, error = _run_text(runner, argv)
        if error is not None or output is None:
            entry["error"] = error or "no version output"
        else:
            try:
                entry.update(parser(output))
            except GuardError as parse_error:
                entry["error"] = str(parse_error)
        binaries[name] = entry

    cloud_hypervisor: dict[str, object] = {
        "path": cloud_hypervisor_path,
        "version": None,
        "sha256": None,
        "error": None,
    }
    ch_errors: list[str] = []
    ch_output, ch_error = _run_text(runner, [cloud_hypervisor_path, "--version"])
    if ch_error is not None or ch_output is None:
        ch_errors.append(ch_error or "no cloud-hypervisor version output")
    else:
        try:
            cloud_hypervisor["version"] = parse_cloud_hypervisor_version(ch_output)
        except GuardError as parse_error:
            ch_errors.append(str(parse_error))
    try:
        cloud_hypervisor["sha256"] = sha256_file(cloud_hypervisor_path)
    except OSError as error:
        ch_errors.append(f"cannot read {cloud_hypervisor_path}: {error}")
    if ch_errors:
        cloud_hypervisor["error"] = "; ".join(ch_errors)

    host: dict[str, object] = {
        "hostname": None,
        "kernel": None,
        "virt": None,
        "kvm_device": _collect_kvm_device(kvm_device_path),
        "firmware": _collect_firmware(firmware_path),
        "services": {},
        "error": None,
    }
    host_errors: list[str] = []

    hostname_output, hostname_error = _run_text(runner, ["hostname", "-f"])
    if hostname_error is not None or hostname_output is None:
        host_errors.append(hostname_error or "hostname -f returned no output")
    else:
        hostname = hostname_output.strip().splitlines()[0] if hostname_output.strip() else ""
        host["hostname"] = hostname or None
        if not hostname:
            host_errors.append("hostname -f returned an empty hostname")

    kernel_output, kernel_error = _run_text(runner, ["uname", "-r"])
    if kernel_error is not None or kernel_output is None:
        host_errors.append(kernel_error or "uname -r returned no output")
    else:
        kernel = kernel_output.strip().splitlines()[0] if kernel_output.strip() else ""
        host["kernel"] = kernel or None
        if not kernel:
            host_errors.append("uname -r returned an empty kernel release")

    virt_output, virt_error = _run_text(runner, ["systemd-detect-virt"])
    if virt_error is not None or virt_output is None:
        host_errors.append(virt_error or "systemd-detect-virt returned no output")
    else:
        virt = virt_output.strip().splitlines()[0] if virt_output.strip() else ""
        host["virt"] = virt or None
        if not virt:
            host_errors.append("systemd-detect-virt returned an empty result")

    for name in SERVICE_NAMES:
        host["services"][name] = _collect_service(runner, name)

    if host_errors:
        host["error"] = "; ".join(host_errors)

    return {
        "schema": OBSERVATION_SCHEMA,
        "captured_at": captured_at,
        "binaries": binaries,
        "controlplane_migrations": collect_migrations(db_path),
        "cloud_hypervisor": cloud_hypervisor,
        "host": host,
    }


# ---------------------------------------------------------------------------
# Verification
# ---------------------------------------------------------------------------
def _obs_value(container: object, *keys: str) -> object:
    current = container
    for key in keys:
        if not isinstance(current, dict) or key not in current:
            return _MISSING
        current = current[key]
    return current


def _obs_error(container: object, *keys: str) -> str | None:
    current = container
    for key in keys:
        if not isinstance(current, dict) or key not in current:
            return None
        current = current[key]
    if isinstance(current, dict):
        error = current.get("error")
        if isinstance(error, str) and error != "":
            return error
    return None


def _describe_value(value: object) -> str:
    if value is _MISSING:
        return "<missing>"
    if value is None:
        return "<null>"
    return repr(value)


def _make_check(
    checks: list[dict],
    name: str,
    expected: object,
    actual: object,
    *,
    error: str | None = None,
) -> None:
    error_text = error if isinstance(error, str) and error != "" else None
    ok = (
        actual is not _MISSING
        and actual is not None
        and type(actual) is type(expected)
        and actual == expected
        and error_text is None
    )
    detail = None
    if actual is _MISSING:
        detail = "field missing from observation"
    elif actual is None:
        detail = "value is null"
    if error_text:
        shown_error = error_text.strip() or error_text
        detail = (
            f"{detail}; observation error: {shown_error}"
            if detail
            else f"observation error: {shown_error}"
        )
    checks.append(
        {
            "name": name,
            "ok": bool(ok),
            "expected": expected,
            "actual": None if actual is _MISSING else actual,
            "detail": detail,
        }
    )


def compare_observation(baseline: dict, observation_data: object) -> list[dict]:
    observation = validate_observation(observation_data)
    checks: list[dict] = []

    for name in BINARY_NAMES:
        expected_binary = baseline["binaries"][name]
        observed_binary = _obs_value(observation, "binaries", name)
        binary_error = _obs_error(observation, "binaries", name)
        for field in ("version", "commit", "build", "channel"):
            actual = _obs_value(observed_binary, field)
            _make_check(
                checks,
                f"binaries.{name}.{field}",
                expected_binary[field],
                actual,
                error=binary_error,
            )

    expected_migrations = baseline["controlplane_migrations"]
    migration_error = _obs_error(observation, "controlplane_migrations")
    for field in ("count", "max_version", "latest_description"):
        actual = _obs_value(observation, "controlplane_migrations", field)
        _make_check(
            checks,
            f"controlplane_migrations.{field}",
            expected_migrations[field],
            actual,
            error=migration_error,
        )

    expected_ch = baseline["cloud_hypervisor"]
    ch_error = _obs_error(observation, "cloud_hypervisor")
    for field in ("version", "sha256"):
        actual = _obs_value(observation, "cloud_hypervisor", field)
        _make_check(
            checks,
            f"cloud_hypervisor.{field}",
            expected_ch[field],
            actual,
            error=ch_error,
        )

    expected_host = baseline["host"]
    host_error = _obs_error(observation, "host")
    for field in ("hostname", "kernel", "virt"):
        actual = _obs_value(observation, "host", field)
        _make_check(
            checks,
            f"host.{field}",
            expected_host[field],
            actual,
            error=host_error,
        )

    kvm_error = _obs_error(observation, "host", "kvm_device")
    for field in ("type", "major", "minor"):
        actual = _obs_value(observation, "host", "kvm_device", field)
        _make_check(
            checks,
            f"host.kvm_device.{field}",
            expected_host["kvm_device"][field],
            actual,
            error=kvm_error,
        )

    firmware_error = _obs_error(observation, "host", "firmware")
    for field in ("size", "sha256"):
        actual = _obs_value(observation, "host", "firmware", field)
        _make_check(
            checks,
            f"host.firmware.{field}",
            expected_host["firmware"][field],
            actual,
            error=firmware_error,
        )

    for name in SERVICE_NAMES:
        expected_service = expected_host["services"][name]
        service_error = _obs_error(observation, "host", "services", name)
        for field in ("active", "sub_state", "n_restarts"):
            actual = _obs_value(observation, "host", "services", name, field)
            _make_check(
                checks,
                f"host.services.{name}.{field}",
                expected_service[field],
                actual,
                error=service_error,
            )
    return checks


def format_verify_human(
    checks: list[dict],
    *,
    baseline_path: str,
    observation_source: str,
    captured_at: object,
) -> str:
    lines = [
        "window-host-guard verify",
        f"baseline: {baseline_path}",
        f"observation: {observation_source}"
        + (f" (captured_at={captured_at})" if captured_at else ""),
    ]
    drifts = 0
    for check in checks:
        if check["ok"]:
            lines.append(
                f"OK    {check['name']}: expected={_describe_value(check['expected'])} "
                f"actual={_describe_value(check['actual'])}"
            )
        else:
            drifts += 1
            line = (
                f"DRIFT {check['name']}: expected={_describe_value(check['expected'])} "
                f"actual={_describe_value(check['actual'])}"
            )
            if check.get("detail"):
                line += f" ({check['detail']})"
            lines.append(line)
    if drifts:
        lines.append(
            f"RESULT: DRIFT ({drifts} of {len(checks)} checks failed; host does not match baseline)"
        )
    else:
        lines.append(f"RESULT: OK ({len(checks)} checks passed)")
    return "\n".join(lines)


# ---------------------------------------------------------------------------
# Host ownership marker
# ---------------------------------------------------------------------------
def resolve_marker_path(cli_marker: str | None) -> str:
    if cli_marker is not None:
        return cli_marker
    env_value = os.environ.get(MARKER_ENV)
    if env_value is not None:
        return env_value
    return DEFAULT_MARKER


def validate_marker_path(raw: str) -> tuple[str, list[str]]:
    if not isinstance(raw, str) or not raw:
        raise GuardError("marker path must be a non-empty string")
    if "\x00" in raw:
        raise GuardError("marker path contains a NUL byte")
    if not raw.startswith("/"):
        raise GuardError(f"marker path must be absolute: {raw!r}")
    if raw == "/" or raw.endswith("/"):
        raise GuardError(f"marker path is ambiguous or names a directory: {raw!r}")
    if "//" in raw:
        raise GuardError(f"marker path contains an ambiguous '//': {raw!r}")
    parts = raw[1:].split("/")
    if any(part in ("", ".", "..") for part in parts):
        raise GuardError(f"marker path contains an ambiguous component: {raw!r}")
    return raw, parts


def _walk_marker_parent(
    parts: list[str], *, create: bool, missing_ok: bool
) -> int | None:
    parent_parts = parts[:-1]
    current_fd = os.open("/", os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC)
    try:
        walked = ""
        for component in parent_parts:
            walked += "/" + component
            try:
                next_fd = os.open(
                    component,
                    os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC,
                    dir_fd=current_fd,
                )
            except FileNotFoundError as error:
                if missing_ok:
                    os.close(current_fd)
                    return None
                if not create:
                    raise GuardError(
                        f"marker parent directory does not exist: {walked}"
                    ) from error
                try:
                    os.mkdir(component, 0o755, dir_fd=current_fd)
                except FileExistsError:
                    pass
                except OSError as mkdir_error:
                    raise GuardError(
                        f"cannot create marker parent directory {walked}: {mkdir_error}"
                    ) from mkdir_error
                try:
                    next_fd = os.open(
                        component,
                        os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC,
                        dir_fd=current_fd,
                    )
                except OSError as open_error:
                    raise GuardError(
                        f"refusing marker parent component {walked}: {open_error}"
                    ) from open_error
            except OSError as error:
                if error.errno in (errno.ELOOP, errno.ENOTDIR):
                    raise GuardError(
                        f"refusing marker path component {walked}: "
                        f"not a real directory ({error.strerror or error})"
                    ) from error
                raise GuardError(
                    f"cannot open marker parent component {walked}: {error}"
                ) from error
            os.close(current_fd)
            current_fd = next_fd
        return current_fd
    except Exception:
        try:
            os.close(current_fd)
        except OSError:
            pass
        raise


def _open_parent_dir(raw: str, parts: list[str], *, create: bool) -> tuple[int, str]:
    del raw  # retained in the signature for readable call sites
    parent_fd = _walk_marker_parent(parts, create=create, missing_ok=False)
    assert parent_fd is not None
    return parent_fd, parts[-1]


def _marker_entry_present(raw: str, parts: list[str]) -> bool:
    parent_fd = _walk_marker_parent(parts, create=False, missing_ok=True)
    if parent_fd is None:
        return False
    try:
        try:
            os.lstat(parts[-1], dir_fd=parent_fd)
        except FileNotFoundError:
            return False
        except OSError as error:
            raise GuardError(
                f"cannot inspect host reservation marker {raw}: {error}"
            ) from error
        return True
    finally:
        try:
            os.close(parent_fd)
        except OSError:
            pass

def _effective_hostname() -> str:
    result = default_command_runner(["hostname", "-f"], timeout=5)
    if not result.get("error") and result.get("returncode") == 0:
        value = str(result.get("stdout") or "").strip().splitlines()
        if value and value[0].strip():
            return value[0].strip()
    name = socket.gethostname().strip()
    if name:
        return name
    raise GuardError("cannot determine current hostname")


def create_claim(
    owner: str,
    *,
    baseline_path: str | os.PathLike[str] = DEFAULT_BASELINE,
    marker_arg: str | None = None,
) -> tuple[str, dict]:
    if not isinstance(owner, str) or not owner.strip():
        raise GuardError("--owner is required and must be non-empty")
    owner_value = owner.strip()
    baseline = load_baseline(baseline_path)
    raw, parts = validate_marker_path(resolve_marker_path(marker_arg))
    parent_fd, name = _open_parent_dir(raw, parts, create=True)
    try:
        try:
            os.lstat(name, dir_fd=parent_fd)
        except FileNotFoundError:
            pass
        else:
            raise GuardError(f"refusing to overwrite existing claim marker: {raw}")

        nonce = secrets.token_hex(16)
        claim = {
            "schema": CLAIM_SCHEMA,
            "candidate": baseline["candidate"],
            "tag_commit": baseline["tag_commit"],
            "owner": owner_value,
            "claimed_at": utc_now(),
            "hostname": _effective_hostname(),
            "nonce": nonce,
        }
        flags = (
            os.O_WRONLY
            | os.O_CREAT
            | os.O_EXCL
            | os.O_NOFOLLOW
            | os.O_CLOEXEC
        )
        try:
            fd = os.open(name, flags, 0o600, dir_fd=parent_fd)
        except FileExistsError as error:
            raise GuardError(
                f"refusing to overwrite existing claim marker: {raw}"
            ) from error
        except OSError as error:
            raise GuardError(f"cannot create claim marker {raw}: {error}") from error
        created = False
        try:
            created = True
            os.fchmod(fd, 0o600)
            payload = (
                json.dumps(claim, indent=2, sort_keys=True) + "\n"
            ).encode("utf-8")
            offset = 0
            while offset < len(payload):
                offset += os.write(fd, payload[offset:])
            os.fsync(fd)
        except Exception as error:
            try:
                os.close(fd)
            except OSError:
                pass
            if created:
                try:
                    os.unlink(name, dir_fd=parent_fd)
                except OSError:
                    pass
            if isinstance(error, GuardError):
                raise
            raise GuardError(f"cannot write claim marker {raw}: {error}") from error
        else:
            try:
                os.close(fd)
            except OSError:
                pass
        try:
            os.fsync(parent_fd)
        except OSError:
            pass
        return raw, claim
    finally:
        try:
            os.close(parent_fd)
        except OSError:
            pass


def _choose_release_temp_name(parent_fd: int, raw: str) -> str:
    for _ in range(32):
        candidate = f".window-host-release-{secrets.token_hex(16)}"
        try:
            os.lstat(candidate, dir_fd=parent_fd)
        except FileNotFoundError:
            return candidate
        except OSError as error:
            raise GuardError(
                f"cannot inspect release staging name for {raw}: {error}"
            ) from error
    raise GuardError(f"cannot allocate a private release staging name for {raw}")


def _restore_release_marker(parent_fd: int, name: str, temp_name: str) -> bool:
    """Put a mismatched staged marker back only if the canonical name is free."""
    try:
        os.lstat(name, dir_fd=parent_fd)
    except FileNotFoundError:
        pass
    except OSError:
        return False
    else:
        return False
    try:
        os.rename(
            temp_name,
            name,
            src_dir_fd=parent_fd,
            dst_dir_fd=parent_fd,
        )
    except OSError:
        return False
    return True


def release_claim(
    nonce: str,
    *,
    marker_arg: str | None = None,
) -> str:
    if not isinstance(nonce, str) or not nonce.strip():
        raise GuardError("--nonce is required and must be non-empty")
    supplied_nonce = nonce.strip()
    raw, parts = validate_marker_path(resolve_marker_path(marker_arg))
    parent_fd, name = _open_parent_dir(raw, parts, create=False)
    try:
        try:
            listed = os.lstat(name, dir_fd=parent_fd)
        except FileNotFoundError as error:
            raise GuardError(f"refusing to release missing claim marker: {raw}") from error
        except OSError as error:
            raise GuardError(f"cannot inspect claim marker {raw}: {error}") from error
        if stat.S_ISLNK(listed.st_mode):
            raise GuardError(f"refusing to release symlink claim marker: {raw}")
        if not stat.S_ISREG(listed.st_mode):
            raise GuardError(f"refusing to release non-regular claim marker: {raw}")
        try:
            fd = os.open(
                name,
                os.O_RDONLY | os.O_NOFOLLOW | os.O_CLOEXEC,
                dir_fd=parent_fd,
            )
        except OSError as error:
            raise GuardError(f"cannot open claim marker {raw}: {error}") from error
        try:
            opened = os.fstat(fd)
            if not stat.S_ISREG(opened.st_mode):
                raise GuardError(f"refusing to release non-regular claim marker: {raw}")
            if (opened.st_dev, opened.st_ino) != (listed.st_dev, listed.st_ino):
                raise GuardError(
                    f"refusing to release claim marker whose identity changed: {raw}"
                )
            mode = stat.S_IMODE(opened.st_mode)
            if mode != 0o600:
                raise GuardError(
                    f"refusing to release claim marker {raw}: expected mode 0600, "
                    f"got {mode:04o}"
                )
            if opened.st_size > 65536:
                raise GuardError(f"refusing to release oversized claim marker: {raw}")
            chunks: list[bytes] = []
            total = 0
            while True:
                chunk = os.read(fd, 4096)
                if not chunk:
                    break
                total += len(chunk)
                if total > 65536:
                    raise GuardError(f"refusing to release oversized claim marker: {raw}")
                chunks.append(chunk)
            raw_bytes = b"".join(chunks)
        except Exception:
            try:
                os.close(fd)
            except OSError:
                pass
            raise
        else:
            try:
                os.close(fd)
            except OSError:
                pass

        try:
            claim = json.loads(
                raw_bytes.decode("utf-8"),
                object_pairs_hook=_reject_duplicate_keys,
                parse_constant=_reject_json_constant,
            )
        except (UnicodeDecodeError, ValueError) as error:
            raise GuardError(f"malformed claim marker JSON {raw}: {error}") from error
        if not isinstance(claim, dict):
            raise GuardError(f"malformed claim marker {raw}: expected a JSON object")
        if set(claim) != CLAIM_KEYS:
            raise GuardError(
                f"malformed claim marker {raw}: unsupported or missing keys"
            )
        if claim.get("schema") != CLAIM_SCHEMA:
            raise GuardError(
                f"refusing claim marker {raw}: schema is {claim.get('schema')!r}, "
                f"expected {CLAIM_SCHEMA!r}"
            )
        for key in ("candidate", "tag_commit", "owner", "claimed_at", "hostname", "nonce"):
            if not isinstance(claim.get(key), str) or not claim[key].strip():
                raise GuardError(f"malformed claim marker {raw}: {key} is invalid")
        expected_hostname = _effective_hostname()
        if claim["hostname"] != expected_hostname:
            raise GuardError(
                f"refusing to release claim marker {raw}: marker hostname "
                f"{claim['hostname']!r} does not match current host {expected_hostname!r}"
            )
        if not hmac.compare_digest(claim["nonce"], supplied_nonce):
            raise GuardError(f"refusing to release claim marker {raw}: nonce mismatch")

        try:
            current = os.lstat(name, dir_fd=parent_fd)
        except FileNotFoundError as error:
            raise GuardError(f"claim marker disappeared before release: {raw}") from error
        except OSError as error:
            raise GuardError(f"cannot inspect claim marker before release {raw}: {error}") from error
        if (
            not stat.S_ISREG(current.st_mode)
            or (current.st_dev, current.st_ino) != (opened.st_dev, opened.st_ino)
        ):
            raise GuardError(
                f"refusing to release claim marker whose identity changed: {raw}"
            )

        temp_name = _choose_release_temp_name(parent_fd, raw)
        try:
            os.rename(
                name,
                temp_name,
                src_dir_fd=parent_fd,
                dst_dir_fd=parent_fd,
            )
        except OSError as error:
            raise GuardError(
                f"cannot stage claim marker {raw} for release: {error}"
            ) from error

        try:
            staged = os.lstat(temp_name, dir_fd=parent_fd)
        except OSError as error:
            restored = _restore_release_marker(parent_fd, name, temp_name)
            suffix = "" if restored else f"; staged entry left at {temp_name}"
            raise GuardError(
                f"cannot verify staged claim marker {raw}: {error}{suffix}"
            ) from error
        if (
            not stat.S_ISREG(staged.st_mode)
            or (staged.st_dev, staged.st_ino) != (opened.st_dev, opened.st_ino)
        ):
            restored = _restore_release_marker(parent_fd, name, temp_name)
            suffix = "" if restored else f"; staged entry left at {temp_name}"
            raise GuardError(
                f"refusing to release claim marker whose identity changed: {raw}{suffix}"
            )
        try:
            os.unlink(temp_name, dir_fd=parent_fd)
        except OSError as error:
            restored = _restore_release_marker(parent_fd, name, temp_name)
            suffix = "" if restored else f"; staged entry left at {temp_name}"
            raise GuardError(
                f"cannot remove staged claim marker {raw}: {error}{suffix}"
            ) from error
        try:
            os.fsync(parent_fd)
        except OSError:
            pass
        return raw
    finally:
        try:
            os.close(parent_fd)
        except OSError:
            pass

def assert_lab_allowed(marker_arg: str | None = None) -> tuple[bool, str | None]:
    raw, parts = validate_marker_path(resolve_marker_path(marker_arg))
    if not _marker_entry_present(raw, parts):
        return True, None
    return (
        False,
        f"refusing to run on host reserved for the Stage C window "
        f"(marker present: {raw}); lab/qualification runs must use a separate host",
    )


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------
def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description=__doc__,
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    subparsers = parser.add_subparsers(dest="command", required=True)

    verify_parser = subparsers.add_parser(
        "verify",
        help="verify an observation against the reviewed baseline (default command)",
    )
    verify_parser.add_argument(
        "--baseline",
        type=Path,
        default=DEFAULT_BASELINE,
        help=f"baseline JSON (default: {DEFAULT_BASELINE})",
    )
    verify_parser.add_argument(
        "--observation",
        type=Path,
        default=None,
        help="observation JSON from `observe`; omitted means collect a read-only live observation",
    )
    verify_parser.add_argument("--json", action="store_true", help="emit JSON report")

    subparsers.add_parser(
        "observe",
        help="emit a read-only JSON observation of current host facts to stdout",
    )

    claim_parser = subparsers.add_parser(
        "claim",
        help="create the exclusive host-ownership marker (refuses existing markers)",
    )
    claim_parser.add_argument("--owner", required=True, help="non-empty claim owner")
    claim_parser.add_argument(
        "--baseline",
        type=Path,
        default=DEFAULT_BASELINE,
        help=f"baseline JSON for candidate metadata (default: {DEFAULT_BASELINE})",
    )
    claim_parser.add_argument(
        "--marker",
        default=None,
        help=f"marker path (default: ${MARKER_ENV} or {DEFAULT_MARKER})",
    )
    claim_parser.add_argument("--json", action="store_true", help="emit JSON result")

    release_parser = subparsers.add_parser(
        "release",
        help="release the host-ownership marker after validating schema/host/nonce",
    )
    release_parser.add_argument("--nonce", required=True, help="release nonce from claim")
    release_parser.add_argument(
        "--marker",
        default=None,
        help=f"marker path (default: ${MARKER_ENV} or {DEFAULT_MARKER})",
    )
    release_parser.add_argument("--json", action="store_true", help="emit JSON result")

    allowed_parser = subparsers.add_parser(
        "assert-lab-allowed",
        aliases=["check-lab"],
        help="exit nonzero if the host-ownership marker is present",
    )
    allowed_parser.add_argument(
        "--marker",
        default=None,
        help=f"marker path (default: ${MARKER_ENV} or {DEFAULT_MARKER})",
    )
    return parser


def _normalize_argv(argv: list[str]) -> list[str]:
    if not argv:
        return ["verify"]
    commands = {
        "verify",
        "observe",
        "claim",
        "release",
        "assert-lab-allowed",
        "check-lab",
    }
    if argv[0] in commands or argv[0] in ("-h", "--help"):
        return argv
    return ["verify", *argv]


def main(argv: list[str] | None = None) -> int:
    raw_argv = list(sys.argv[1:] if argv is None else argv)
    parser = _build_parser()
    args = parser.parse_args(_normalize_argv(raw_argv))
    try:
        if args.command == "verify":
            baseline = load_baseline(args.baseline)
            if args.observation is not None:
                observation = load_json_strict(args.observation, "observation")
                observation_source = str(args.observation)
            else:
                observation = collect_observation()
                observation_source = "live read-only observation"
            checks = compare_observation(baseline, observation)
            drifts = [check for check in checks if not check["ok"]]
            if args.json:
                print(
                    json.dumps(
                        {
                            "schema": VERIFY_SCHEMA,
                            "ok": not drifts,
                            "baseline": str(args.baseline),
                            "observation": observation_source,
                            "captured_at": observation.get("captured_at"),
                            "checks_total": len(checks),
                            "drift_count": len(drifts),
                            "checks": checks,
                            "drifts": [
                                {
                                    "name": check["name"],
                                    "expected": check["expected"],
                                    "actual": check["actual"],
                                    "detail": check["detail"],
                                }
                                for check in drifts
                            ],
                        },
                        indent=2,
                        sort_keys=True,
                    )
                )
            else:
                print(
                    format_verify_human(
                        checks,
                        baseline_path=str(args.baseline),
                        observation_source=observation_source,
                        captured_at=observation.get("captured_at"),
                    )
                )
            return 1 if drifts else 0

        if args.command == "observe":
            print(json.dumps(collect_observation(), indent=2, sort_keys=True))
            return 0

        if args.command == "claim":
            marker_path, claim = create_claim(
                args.owner,
                baseline_path=args.baseline,
                marker_arg=args.marker,
            )
            if args.json:
                output = dict(claim)
                output["marker_path"] = marker_path
                output["release_nonce"] = claim["nonce"]
                print(json.dumps(output, indent=2, sort_keys=True))
            else:
                print(f"claim_path={marker_path}")
                print(f"release_nonce={claim['nonce']}")
                print(f"owner={claim['owner']} candidate={claim['candidate']}")
            return 0

        if args.command == "release":
            marker_path = release_claim(args.nonce, marker_arg=args.marker)
            if args.json:
                print(
                    json.dumps(
                        {"released": marker_path, "schema": CLAIM_SCHEMA},
                        indent=2,
                        sort_keys=True,
                    )
                )
            else:
                print(f"released {marker_path}")
            return 0

        if args.command in ("assert-lab-allowed", "check-lab"):
            allowed, message = assert_lab_allowed(args.marker)
            if not allowed:
                print(message, file=sys.stderr)
                return 1
            return 0
    except GuardError as error:
        print(f"window-host-guard: error: {error}", file=sys.stderr)
        return 2
    except Exception as error:  # noqa: BLE001 - fail closed without traceback
        print(f"window-host-guard: error: {error}", file=sys.stderr)
        return 2
    return 2


if __name__ == "__main__":
    raise SystemExit(main())
