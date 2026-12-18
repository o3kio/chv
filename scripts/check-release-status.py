#!/usr/bin/env python3
"""Validate and render the CHV release/capability status source of truth.

``docs/release/status.yaml`` is the machine-readable source for the current
stable release, latest candidate and tag commit, frozen release-branch policy,
Stage C window state, support-matrix link, and per-capability tiers. This script parses the
controlled YAML subset used by that file without third-party dependencies,
validates the schema and allowed tiers, and checks (or refreshes) the generated
blocks in the consumer documents listed in the status file.

Usage:
    python3 scripts/check-release-status.py --check [--root PATH]
    python3 scripts/check-release-status.py --write [--root PATH]

``--check`` is the default and exits 1 when a consumer document disagrees with
the status source. ``--write`` refreshes the generated block contents in place.
"""

from __future__ import annotations

import argparse
import datetime as _dt
import json
import pathlib
import posixpath
import re
import sys
from dataclasses import dataclass

ROOT = pathlib.Path(__file__).resolve().parents[1]
STATUS_REL = "docs/release/status.yaml"

SCHEMA_VERSION = 1
ALLOWED_TIERS = (
    "CODE-SUPPORTED",
    "CI-VERIFIED",
    "CONTAINER-VERIFIED",
    "KVM-VERIFIED",
    "MULTI-HOST-VERIFIED",
    "DESIGN-ONLY",
    "UNSUPPORTED",
)
ALLOWED_STAGE_C_STATES = {
    "not-open",
    "open",
    "completed",
    "invalidated",
    "superseded",
    "closed",
}
ALLOWED_KVM_LANE_STATES = {"not-run", "passed", "failed"}
ALLOWED_FRESH_HOST_LANE_STATES = {
    "not-run",
    "passed-locally-at-tag",
    "passed-in-actions",
    "failed",
}
ALLOWED_BLOCK_NAMES = {
    "readme-install-pin",
    "readme-pin-note",
    "readme-status-table",
    "current-status-at-a-glance",
    "current-status-install",
    "deployment-supported-envelope",
    "deployment-current-status",
}
REQUIRED_CONSUMERS = {
    "README.md": {"readme-install-pin", "readme-pin-note", "readme-status-table"},
    "docs/release/current-status.md": {
        "current-status-at-a-glance",
        "current-status-install",
    },
    "docs/DEPLOYMENT-ARCHITECTURE.md": {
        "deployment-supported-envelope",
        "deployment-current-status",
    },
}
MAX_TABLE_CELL_CHARS = 500
BLOCK_SCALAR_HEADERS = {">", ">-", ">+", "|", "|-", "|+"}
LINE_BREAK_CHARS = "\n\r\v\f\x1c\x1d\x1e\x85\u2028\u2029"
SIGNING_TERM_RE = re.compile(
    r"\b(?:sig|sign|signed|signing|signer|signature|signatures|unsigned|"
    r"verify|verified|verification|gpg|cosign)\b",
    re.IGNORECASE,
)

DATE_RE = re.compile(r"^\d{4}-\d{2}-\d{2}$")
TIMESTAMP_RE = re.compile(r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z$")
STABLE_VERSION_RE = re.compile(r"^v\d+\.\d+\.\d+$")
RC_VERSION_RE = re.compile(r"^v\d+\.\d+\.\d+-rc\.\d+$")
COMMIT_RE = re.compile(r"^[0-9a-f]{40}$")
SHORT_COMMIT_RE = re.compile(r"^[0-9a-f]{7,40}$")
RELEASE_BRANCH_RE = re.compile(r"^release/\d+\.\d+$")
SLUG_RE = re.compile(r"^[a-z0-9][a-z0-9-]*$")
BEGIN_RE = re.compile(r"^\s*<!-- BEGIN GENERATED: ([a-z0-9-]+) -->\s*$")
END_RE = re.compile(r"^\s*<!-- END GENERATED: ([a-z0-9-]+) -->\s*$")
GENERATED_MARKER_RE = re.compile(r"<!--\s*(?:BEGIN|END)\s+GENERATED\b")
CANDIDATE_TOKEN_RE = re.compile(
    r"(?<![0-9])v?(\d+\.\d+\.\d+)((?:-|\.|~)rc\.\d+)",
    re.IGNORECASE,
)
INSTALL_DOCS_DIR = "docs/install"
INSTALL_PIN_REQUIRED_DOCS = (
    "docs/install/quickstart.md",
    "docs/install/installer-reference.md",
)
HISTORICAL_SIGNING_CANDIDATE = "0.4.0-rc.10"


class StatusError(Exception):
    """Raised when status.yaml or a consumer document is malformed."""


# ---------------------------------------------------------------------------
# Controlled YAML subset parser (stdlib only)
# ---------------------------------------------------------------------------


def _split_source_lines(text: str) -> tuple[list[str], list[bool]]:
    """Split source text while retaining whether each line had a line break."""
    lines: list[str] = []
    had_break: list[bool] = []
    for chunk in text.splitlines(keepends=True):
        if chunk.endswith("\r\n"):
            lines.append(chunk[:-2])
            had_break.append(True)
        elif chunk and chunk[-1] in LINE_BREAK_CHARS:
            lines.append(chunk[:-1])
            had_break.append(True)
        else:
            lines.append(chunk)
            had_break.append(False)
    return lines, had_break


class _YamlParser:
    """Parser for the mapping/sequence/scalar subset used by status.yaml.

    Supported: indentation-based mappings and sequences, quoted strings,
    plain scalars, booleans, null, integers, comments, and folded/literal
    block scalars (``>``/``|`` with clip or ``-``/``+`` chomping). This is
    intentionally narrower than full YAML so the schema stays reviewable.
    """

    def __init__(self, text: str):
        self.lines, self.line_breaks = _split_source_lines(text)
        self.index = 0

    def parse(self):
        self._skip_ignorable()
        if self.index >= len(self.lines):
            return {}
        indent, content, line_no = self._peek()
        if indent != 0:
            raise StatusError(f"status.yaml:{line_no}: top-level content must not be indented")
        value = self._parse_block(0)
        self._skip_ignorable()
        if self.index < len(self.lines):
            line_no = self.index + 1
            raise StatusError(
                f"status.yaml:{line_no}: unexpected trailing content at indentation "
                f"{self._line_indent(self.lines[self.index])}"
            )
        return value

    @staticmethod
    def _line_indent(line: str) -> int:
        prefix = line[: len(line) - len(line.lstrip(" \t"))]
        if "\t" in prefix:
            raise StatusError("status.yaml: tabs are not allowed for indentation")
        return len(prefix)

    def _skip_ignorable(self) -> None:
        while self.index < len(self.lines):
            line = self.lines[self.index]
            if not line.strip() or line.lstrip().startswith("#"):
                self.index += 1
                continue
            break

    def _peek(self):
        self._skip_ignorable()
        if self.index >= len(self.lines):
            return None
        line = self.lines[self.index]
        try:
            indent = self._line_indent(line)
        except StatusError as exc:
            raise StatusError(f"status.yaml:{self.index + 1}: {exc}") from exc
        return indent, line[indent:], self.index + 1

    def _parse_block(self, indent: int):
        peek = self._peek()
        if peek is None or peek[0] < indent:
            return None
        if peek[0] > indent:
            raise StatusError(
                f"status.yaml:{peek[2]}: unexpected indentation (expected {indent}, got {peek[0]})"
            )
        if peek[1] == "-" or peek[1].startswith("- "):
            return self._parse_sequence(indent)
        return self._parse_mapping(indent)

    def _parse_mapping(self, indent: int) -> dict:
        result: dict = {}
        while True:
            peek = self._peek()
            if peek is None or peek[0] < indent:
                break
            line_indent, content, line_no = peek
            if line_indent > indent:
                raise StatusError(
                    f"status.yaml:{line_no}: unexpected indentation (expected {indent}, got {line_indent})"
                )
            if content == "-" or content.startswith("- "):
                break
            content_no_comment = _strip_inline_comment(content)
            key, rest = _split_key(content_no_comment)
            if key is None:
                raise StatusError(f"status.yaml:{line_no}: expected 'key: value'")
            if not key or any(ch.isspace() for ch in key):
                raise StatusError(f"status.yaml:{line_no}: invalid mapping key {key!r}")
            if key in result:
                raise StatusError(f"status.yaml:{line_no}: duplicate key {key!r}")
            self.index += 1
            rest = rest.strip()
            if rest in BLOCK_SCALAR_HEADERS:
                value = self._parse_block_scalar(indent, rest, line_no)
            elif rest == "":
                nxt = self._peek()
                if nxt is not None and nxt[0] > indent:
                    value = self._parse_block(nxt[0])
                else:
                    value = None
            else:
                value = _parse_scalar(rest, f"status.yaml:{line_no}")
            result[key] = value
        return result

    def _parse_sequence(self, indent: int) -> list:
        result: list = []
        while True:
            peek = self._peek()
            if peek is None or peek[0] < indent:
                break
            line_indent, content, line_no = peek
            if line_indent > indent:
                raise StatusError(
                    f"status.yaml:{line_no}: unexpected indentation (expected {indent}, got {line_indent})"
                )
            if not (content == "-" or content.startswith("- ")):
                break
            after_dash = content[1:]
            spaces = len(after_dash) - len(after_dash.lstrip(" "))
            rest = after_dash.strip()
            self.index += 1

            if rest == "":
                nxt = self._peek()
                if nxt is not None and nxt[0] > indent:
                    value = self._parse_block(nxt[0])
                else:
                    value = None
                result.append(value)
                continue

            rest_no_comment = _strip_inline_comment(rest)
            if rest_no_comment in BLOCK_SCALAR_HEADERS:
                result.append(
                    self._parse_block_scalar(indent, rest_no_comment, line_no)
                )
                continue
            key, key_rest = _split_key(rest_no_comment)
            if key is None:
                result.append(_parse_scalar(rest_no_comment, f"status.yaml:{line_no}"))
                continue

            # Sequence item that is a mapping: `- key: value` with any
            # following mapping keys aligned at key_indent.
            key_indent = indent + 1 + spaces
            item: dict = {}
            if not key or any(ch.isspace() for ch in key):
                raise StatusError(f"status.yaml:{line_no}: invalid mapping key {key!r}")
            key_rest = key_rest.strip()
            if key_rest in BLOCK_SCALAR_HEADERS:
                item_value = self._parse_block_scalar(key_indent, key_rest, line_no)
            elif key_rest == "":
                nxt = self._peek()
                if nxt is not None and nxt[0] > key_indent:
                    item_value = self._parse_block(nxt[0])
                elif nxt is not None and nxt[0] == key_indent:
                    item_value = None
                else:
                    item_value = None
            else:
                item_value = _parse_scalar(key_rest, f"status.yaml:{line_no}")
            item[key] = item_value

            peek_next = self._peek()
            if peek_next is not None and peek_next[0] == key_indent:
                extra = self._parse_mapping(key_indent)
                for extra_key, extra_value in extra.items():
                    if extra_key in item:
                        raise StatusError(
                            f"status.yaml:{line_no}: duplicate key {extra_key!r} in sequence item"
                        )
                    item[extra_key] = extra_value
            result.append(item)
        return result

    def _parse_block_scalar(self, parent_indent: int, header: str, line_no: int) -> str:
        style = header[0]
        chomp = header[1:]
        raw_entries: list[tuple[str, bool]] = []
        while self.index < len(self.lines):
            raw = self.lines[self.index]
            had_break = self.line_breaks[self.index]
            if not raw.strip():
                raw_entries.append((raw, had_break))
                self.index += 1
                continue
            try:
                indent = self._line_indent(raw)
            except StatusError as exc:
                raise StatusError(f"status.yaml:{self.index + 1}: {exc}") from exc
            if indent <= parent_indent:
                break
            raw_entries.append((raw, had_break))
            self.index += 1

        nonblank_indents: list[int] = []
        for raw, _had_break in raw_entries:
            if raw.strip():
                try:
                    nonblank_indents.append(self._line_indent(raw))
                except StatusError as exc:
                    raise StatusError(
                        f"status.yaml:{line_no}: {exc}"
                    ) from exc
        block_indent = min(nonblank_indents) if nonblank_indents else None
        lines: list[str] = []
        for raw, _had_break in raw_entries:
            if block_indent is None:
                lines.append("")
            elif raw.strip() == "":
                lines.append(raw[block_indent:] if len(raw) > block_indent else "")
            else:
                lines.append(raw[block_indent:])
        last_had_break = raw_entries[-1][1] if raw_entries else False

        if style == ">":
            base = _fold_block_lines(lines, last_had_break)
        else:
            base = "\n".join(lines)
            if lines and last_had_break:
                base += "\n"
        return _apply_block_chomp(base, chomp)


def _is_more_indented_line(line: str) -> bool:
    return bool(line) and line[0] in " \t"


def _fold_block_lines(lines: list[str], last_had_break: bool) -> str:
    if not lines:
        return ""
    nonempty = [(idx, line) for idx, line in enumerate(lines) if line != ""]
    if not nonempty:
        breaks = (len(lines) - 1) + (1 if last_had_break else 0)
        return "\n" * breaks
    first_idx, first_line = nonempty[0]
    parts = ["\n" * first_idx, first_line]
    prev_idx, prev_line = first_idx, first_line
    for idx, line in nonempty[1:]:
        gap = idx - prev_idx - 1
        if _is_more_indented_line(prev_line) or _is_more_indented_line(line):
            sep = "\n" * (gap + 1)
        elif gap == 0:
            sep = " "
        else:
            sep = "\n" * gap
        parts.append(sep)
        parts.append(line)
        prev_idx, prev_line = idx, line
    trailing_empty = len(lines) - 1 - prev_idx
    trailing_breaks = trailing_empty + (1 if last_had_break else 0)
    parts.append("\n" * trailing_breaks)
    return "".join(parts)


def _apply_block_chomp(base: str, chomp: str) -> str:
    if chomp == "+":
        return base
    stripped = base.rstrip("\n")
    if chomp == "-":
        return stripped
    if len(stripped) != len(base) and stripped:
        return stripped + "\n"
    return stripped


def _quote_starts(text: str, idx: int) -> bool:
    """True when a quote at idx starts a quoted scalar node.

    In YAML a quote is only structural at the start of a scalar, not when it
    appears inside a plain scalar after whitespace (for example
    ``key: say "hi # there"``).
    """
    if idx == 0:
        return True
    j = idx - 1
    while j >= 0 and text[j] in " \t":
        j -= 1
    if j < 0:
        return True
    if text[j] == ":" and j + 1 < len(text) and text[j + 1] in " \t":
        return True
    if (
        text[j] == "-"
        and not text[:j].strip()
        and j + 1 < len(text)
        and text[j + 1] in " \t"
    ):
        return True
    return False


def _strip_inline_comment(text: str) -> str:
    in_single = False
    in_double = False
    escaped = False
    i = 0
    n = len(text)
    while i < n:
        char = text[i]
        if in_double:
            if escaped:
                escaped = False
            elif char == "\\":
                escaped = True
            elif char == '"':
                in_double = False
            i += 1
            continue
        if in_single:
            if char == "'":
                if i + 1 < n and text[i + 1] == "'":
                    i += 2
                    continue
                in_single = False
            i += 1
            continue
        if char == '"' and _quote_starts(text, i):
            in_double = True
        elif char == "'" and _quote_starts(text, i):
            in_single = True
        elif char == "#" and (i == 0 or text[i - 1].isspace()):
            return text[:i].rstrip()
        i += 1
    return text.rstrip()


def _split_key(content: str):
    in_single = False
    in_double = False
    escaped = False
    i = 0
    n = len(content)
    while i < n:
        char = content[i]
        if in_double:
            if escaped:
                escaped = False
            elif char == "\\":
                escaped = True
            elif char == '"':
                in_double = False
            i += 1
            continue
        if in_single:
            if char == "'":
                if i + 1 < n and content[i + 1] == "'":
                    i += 2
                    continue
                in_single = False
            i += 1
            continue
        if char == '"' and _quote_starts(content, i):
            in_double = True
        elif char == "'" and _quote_starts(content, i):
            in_single = True
        elif char == ":" and (i + 1 == n or content[i + 1].isspace()):
            return content[:i].strip(), content[i + 1 :]
        i += 1
    return None, None

def _parse_scalar(raw: str, where: str):
    raw = raw.strip()
    if raw == "":
        return ""
    if raw.startswith('"'):
        try:
            value = json.loads(raw)
        except json.JSONDecodeError as exc:
            raise StatusError(f"{where}: invalid double-quoted string: {exc}") from exc
        if not isinstance(value, str):
            raise StatusError(f"{where}: expected a string")
        return value
    if raw.startswith("'"):
        if len(raw) < 2:
            raise StatusError(f"{where}: unterminated single-quoted string")
        out: list[str] = []
        i = 1
        while i < len(raw):
            char = raw[i]
            if char == "'":
                if i + 1 < len(raw) and raw[i + 1] == "'":
                    out.append("'")
                    i += 2
                    continue
                if i != len(raw) - 1:
                    raise StatusError(f"{where}: unexpected text after single-quoted string")
                return "".join(out)
            out.append(char)
            i += 1
        raise StatusError(f"{where}: unterminated single-quoted string")
    if raw == "true":
        return True
    if raw == "false":
        return False
    if raw in ("null", "~"):
        return None
    if re.fullmatch(r"-?\d+", raw):
        return int(raw)
    return raw


def parse_yaml(text: str):
    return _YamlParser(text).parse()


# ---------------------------------------------------------------------------
# Schema validation
# ---------------------------------------------------------------------------


def _fail(where: str, message: str):
    raise StatusError(f"{where}: {message}")


def _require_map(value, where: str, required: set[str], optional: set[str] | None = None) -> dict:
    if not isinstance(value, dict):
        _fail(where, "expected a mapping")
    optional = optional or set()
    keys = set(value)
    missing = required - keys
    extra = keys - required - optional
    if missing:
        _fail(where, f"missing key(s): {', '.join(sorted(missing))}")
    if extra:
        _fail(where, f"unknown key(s): {', '.join(sorted(extra))}")
    return value


def _require_str(value, where: str, *, nonempty: bool = True) -> str:
    if not isinstance(value, str):
        _fail(where, "expected a string")
    if nonempty and not value.strip():
        _fail(where, "must not be empty")
    return value


def _require_bool(value, where: str) -> bool:
    if not isinstance(value, bool):
        _fail(where, "expected true or false")
    return value


def _require_int(value, where: str) -> int:
    if not isinstance(value, int) or isinstance(value, bool):
        _fail(where, "expected an integer")
    return value


def _require_list(value, where: str) -> list:
    if not isinstance(value, list):
        _fail(where, "expected a list")
    return value


def _validate_date(value, where: str) -> str:
    text = _require_str(value, where)
    if not DATE_RE.fullmatch(text):
        _fail(where, f"expected YYYY-MM-DD, got {text!r}")
    try:
        _dt.date.fromisoformat(text)
    except ValueError as exc:
        _fail(where, f"invalid date {text!r}: {exc}")
    return text


def _validate_timestamp(value, where: str) -> str:
    text = _require_str(value, where)
    if not TIMESTAMP_RE.fullmatch(text):
        _fail(where, f"expected YYYY-MM-DDTHH:MM:SSZ, got {text!r}")
    try:
        _dt.datetime.strptime(text, "%Y-%m-%dT%H:%M:%SZ")
    except ValueError as exc:
        _fail(where, f"invalid timestamp {text!r}: {exc}")
    return text


def _validate_version(value, where: str, *, rc: bool) -> str:
    text = _require_str(value, where)
    pattern = RC_VERSION_RE if rc else STABLE_VERSION_RE
    if not pattern.fullmatch(text):
        kind = "release candidate (vX.Y.Z-rc.N)" if rc else "stable (vX.Y.Z)"
        _fail(where, f"expected a {kind} version, got {text!r}")
    return text


def _validate_no_table_break(
    value: str, where: str, max_len: int | None = None, *, table: bool = True
) -> None:
    if any(char in value for char in LINE_BREAK_CHARS):
        _fail(where, "must be a single line")
    if table and "|" in value:
        _fail(where, "must not contain a raw '|' (breaks Markdown tables)")
    if (
        GENERATED_MARKER_RE.search(value)
        or BEGIN_RE.match(value)
        or END_RE.match(value)
    ):
        _fail(where, "must not contain generated-block marker syntax")
    if max_len is not None and len(value) > max_len:
        _fail(where, f"is {len(value)} chars; maximum is {max_len} (keep §7 cells short)")


def _validate_repo_relative_path(value, where: str) -> str:
    path = _require_str(value, where)
    _validate_no_table_break(path, where)
    if "\\" in path:
        _fail(
            where,
            f"must be repository-relative using POSIX '/' separators, got {path!r}",
        )
    if (
        path.startswith("/")
        or re.match(r"^[A-Za-z]:", path)
        or pathlib.PurePosixPath(path).is_absolute()
    ):
        _fail(where, f"must be repository-relative, got {path!r}")
    if ".." in pathlib.PurePosixPath(path).parts:
        _fail(where, f"must be repository-relative without '..', got {path!r}")
    if path == ".":
        _fail(where, "must name a repository file, not '.'")
    return path


def load_status(status_path: pathlib.Path, root: pathlib.Path) -> dict:
    if not status_path.is_file():
        raise StatusError(f"status source not found: {status_path}")
    try:
        data = parse_yaml(status_path.read_text(encoding="utf-8"))
    except StatusError:
        raise
    validate_status(data, root)
    return data


def validate_status(data: dict, root: pathlib.Path) -> None:
    where = "status.yaml"
    if not isinstance(data, dict):
        _fail(where, "top-level value must be a mapping")
    _require_map(
        data,
        where,
        {
            "schema",
            "last_updated",
            "consumers",
            "release",
            "frozen_release_branch",
            "stage_c_window",
            "support_matrix",
            "tier_legend",
            "capabilities",
            "readme_status",
        },
    )

    schema = _require_int(data["schema"], "status.yaml.schema")
    if schema != SCHEMA_VERSION:
        _fail("status.yaml.schema", f"unsupported schema {schema} (expected {SCHEMA_VERSION})")
    _validate_date(data["last_updated"], "status.yaml.last_updated")

    # Consumers must list exactly the documents this checker owns, and every
    # path/block must exist. This doubles as the machine-readable list of
    # documents that consume the status source.
    consumers = _require_list(data["consumers"], "status.yaml.consumers")
    if not consumers:
        _fail("status.yaml.consumers", "must list at least one consumer")
    seen_paths: dict[str, set[str]] = {}
    for idx, item in enumerate(consumers):
        cwhere = f"status.yaml.consumers[{idx}]"
        _require_map(item, cwhere, {"path", "blocks"})
        path = _validate_repo_relative_path(item["path"], f"{cwhere}.path")
        if path in seen_paths:
            _fail(f"{cwhere}.path", f"duplicate consumer {path!r}")
        blocks = _require_list(item["blocks"], f"{cwhere}.blocks")
        if not blocks:
            _fail(f"{cwhere}.blocks", "must list at least one generated block")
        block_names: set[str] = set()
        for bidx, block in enumerate(blocks):
            name = _require_str(block, f"{cwhere}.blocks[{bidx}]")
            if name not in ALLOWED_BLOCK_NAMES:
                _fail(f"{cwhere}.blocks[{bidx}]", f"unknown generated block {name!r}")
            if name in block_names:
                _fail(f"{cwhere}.blocks[{bidx}]", f"duplicate generated block {name!r}")
            block_names.add(name)
        seen_paths[path] = block_names
        if not (root / path).is_file():
            _fail(f"{cwhere}.path", f"consumer file does not exist: {path}")
    expected_paths = set(REQUIRED_CONSUMERS)
    if set(seen_paths) != expected_paths:
        missing = expected_paths - set(seen_paths)
        extra = set(seen_paths) - expected_paths
        details = []
        if missing:
            details.append(f"missing consumers: {', '.join(sorted(missing))}")
        if extra:
            details.append(f"unexpected consumers: {', '.join(sorted(extra))}")
        _fail("status.yaml.consumers", "; ".join(details))
    for path, required_blocks in REQUIRED_CONSUMERS.items():
        if seen_paths[path] != required_blocks:
            missing = required_blocks - seen_paths[path]
            extra = seen_paths[path] - required_blocks
            _fail(
                "status.yaml.consumers",
                f"blocks for {path} mismatch: missing={sorted(missing)} extra={sorted(extra)}",
            )

    release = _require_map(data["release"], "status.yaml.release", {"stable", "candidate", "stable_target"})
    stable = _require_map(
        release["stable"],
        "status.yaml.release.stable",
        {"version", "released_on", "latest_url", "install_note"},
    )
    stable_version = _validate_version(stable["version"], "release.stable.version", rc=False)
    _validate_date(stable["released_on"], "release.stable.released_on")
    latest_url = _require_str(stable["latest_url"], "release.stable.latest_url")
    _validate_no_table_break(latest_url, "release.stable.latest_url")
    if not latest_url.startswith("https://"):
        _fail("release.stable.latest_url", "expected an https:// URL")
    install_note = _require_str(stable["install_note"], "release.stable.install_note")
    _validate_no_table_break(install_note, "release.stable.install_note")

    candidate = _require_map(
        release["candidate"],
        "status.yaml.release.candidate",
        {
            "version",
            "published_at",
            "published_date",
            "tag_commit",
            "tag_commit_short",
            "release_url",
            "prerelease",
            "superseded_as_stable_base",
            "supersede_note",
            "install_caveat",
            "qualification",
        },
    )
    candidate_version = _validate_version(candidate["version"], "release.candidate.version", rc=True)
    published_at = _validate_timestamp(candidate["published_at"], "release.candidate.published_at")
    published_date = _validate_date(candidate["published_date"], "release.candidate.published_date")
    if not published_at.startswith(published_date + "T"):
        _fail("release.candidate.published_date", "must match the date prefix of published_at")
    tag_commit = _require_str(candidate["tag_commit"], "release.candidate.tag_commit")
    if not COMMIT_RE.fullmatch(tag_commit):
        _fail("release.candidate.tag_commit", "expected a full 40-character lowercase commit hash")
    tag_short = _require_str(candidate["tag_commit_short"], "release.candidate.tag_commit_short")
    if not SHORT_COMMIT_RE.fullmatch(tag_short) or not tag_commit.startswith(tag_short):
        _fail("release.candidate.tag_commit_short", "must be a 7+ char prefix of tag_commit")
    release_url = _require_str(candidate["release_url"], "release.candidate.release_url")
    _validate_no_table_break(release_url, "release.candidate.release_url")
    if not release_url.startswith("https://") or not release_url.endswith(f"/tag/{candidate_version}"):
        _fail("release.candidate.release_url", f"must end with /tag/{candidate_version}")
    _require_bool(candidate["prerelease"], "release.candidate.prerelease")
    _require_bool(candidate["superseded_as_stable_base"], "release.candidate.superseded_as_stable_base")
    supersede_note = _require_str(
        candidate["supersede_note"], "release.candidate.supersede_note"
    )
    _validate_no_table_break(
        supersede_note,
        "release.candidate.supersede_note",
        MAX_TABLE_CELL_CHARS,
    )
    install_caveat = _require_str(
        candidate["install_caveat"], "release.candidate.install_caveat"
    )
    _validate_no_table_break(
        install_caveat,
        "release.candidate.install_caveat",
        MAX_TABLE_CELL_CHARS,
    )
    qualification = _require_map(
        candidate["qualification"],
        "status.yaml.release.candidate.qualification",
        {"qualified", "exact_tag_real_kvm_6_of_6", "fresh_host_4_of_4"},
    )
    qualified = _require_bool(qualification["qualified"], "candidate.qualification.qualified")
    kvm_lane = _require_str(
        qualification["exact_tag_real_kvm_6_of_6"],
        "candidate.qualification.exact_tag_real_kvm_6_of_6",
    )
    if kvm_lane not in ALLOWED_KVM_LANE_STATES:
        _fail(
            "candidate.qualification.exact_tag_real_kvm_6_of_6",
            f"expected one of {sorted(ALLOWED_KVM_LANE_STATES)}, got {kvm_lane!r}",
        )
    fresh_lane = _require_str(
        qualification["fresh_host_4_of_4"],
        "candidate.qualification.fresh_host_4_of_4",
    )
    if fresh_lane not in ALLOWED_FRESH_HOST_LANE_STATES:
        _fail(
            "candidate.qualification.fresh_host_4_of_4",
            f"expected one of {sorted(ALLOWED_FRESH_HOST_LANE_STATES)}, got {fresh_lane!r}",
        )

    target = _require_map(
        release["stable_target"],
        "status.yaml.release.stable_target",
        {"version", "tagged", "next_candidate", "next_candidate_cut", "requirements"},
    )
    target_version = _validate_version(target["version"], "release.stable_target.version", rc=False)
    if target_version == stable_version:
        _fail("release.stable_target.version", "must differ from the current stable version")
    tagged = _require_bool(target["tagged"], "release.stable_target.tagged")
    next_candidate = _validate_version(
        target["next_candidate"], "release.stable_target.next_candidate", rc=True
    )
    next_cut = _require_bool(target["next_candidate_cut"], "release.stable_target.next_candidate_cut")
    requirements = _require_str(
        target["requirements"], "release.stable_target.requirements"
    )
    _validate_no_table_break(
        requirements,
        "release.stable_target.requirements",
        MAX_TABLE_CELL_CHARS,
    )
    if not next_cut and next_candidate == candidate_version:
        _fail(
            "release.stable_target.next_candidate",
            "must name the next uncut candidate when next_candidate_cut is false",
        )
    if tagged and not qualified:
        _fail("release.stable_target.tagged", "cannot be true while candidate qualification.qualified is false")

    frozen = _require_map(
        data["frozen_release_branch"],
        "status.yaml.frozen_release_branch",
        {"name", "cut", "cut_from", "note"},
    )
    frozen_name = _require_str(
        frozen["name"], "status.yaml.frozen_release_branch.name"
    )
    _validate_no_table_break(
        frozen_name, "frozen_release_branch.name", MAX_TABLE_CELL_CHARS
    )
    if not RELEASE_BRANCH_RE.fullmatch(frozen_name):
        _fail(
            "frozen_release_branch.name",
            f"expected release/<major>.<minor>, got {frozen_name!r}",
        )
    target_parts = target_version.removeprefix("v").split(".")
    expected_branch = f"release/{target_parts[0]}.{target_parts[1]}"
    if frozen_name != expected_branch:
        _fail(
            "frozen_release_branch.name",
            f"must match release.stable_target.version ({target_version!r} -> "
            f"{expected_branch!r}), got {frozen_name!r}",
        )
    _require_bool(frozen["cut"], "status.yaml.frozen_release_branch.cut")
    frozen_cut_from = _require_str(
        frozen["cut_from"], "status.yaml.frozen_release_branch.cut_from"
    )
    _validate_no_table_break(
        frozen_cut_from, "frozen_release_branch.cut_from", MAX_TABLE_CELL_CHARS
    )
    frozen_note = _require_str(
        frozen["note"], "status.yaml.frozen_release_branch.note"
    )
    _validate_no_table_break(
        frozen_note, "frozen_release_branch.note", MAX_TABLE_CELL_CHARS
    )

    stage = _require_map(
        data["stage_c_window"],
        "status.yaml.stage_c_window",
        {"candidate", "state", "opened_at", "ended_on", "reason", "next"},
    )
    stage_candidate = _validate_version(stage["candidate"], "stage_c_window.candidate", rc=True)
    stage_state = _require_str(stage["state"], "stage_c_window.state")
    if stage_state not in ALLOWED_STAGE_C_STATES:
        _fail(
            "stage_c_window.state",
            f"expected one of {sorted(ALLOWED_STAGE_C_STATES)}, got {stage_state!r}",
        )
    # A not-open window has no opening/closing facts: both fields must use the
    # explicit "PENDING" sentinel, never a fabricated or stale real timestamp.
    # An open window carries its real opening timestamp but has no closing date
    # yet, so ended_on must remain "PENDING". Terminal states carry both real
    # facts and reject the sentinel in either field.
    if stage_state == "not-open":
        if stage["opened_at"] != "PENDING":
            _fail(
                "stage_c_window.opened_at",
                "must be 'PENDING' when state is 'not-open'",
            )
        if stage["ended_on"] != "PENDING":
            _fail(
                "stage_c_window.ended_on",
                "must be 'PENDING' when state is 'not-open'",
            )
        stage_opened = "PENDING"
        stage_ended = "PENDING"
    elif stage_state == "open":
        if stage["opened_at"] == "PENDING":
            _fail(
                "stage_c_window.opened_at",
                "PENDING is only valid when state is 'not-open'",
            )
        stage_opened = _validate_timestamp(
            stage["opened_at"], "stage_c_window.opened_at"
        )
        if stage["ended_on"] != "PENDING":
            _fail(
                "stage_c_window.ended_on",
                "must be 'PENDING' when state is 'open'",
            )
        stage_ended = "PENDING"
    else:
        if stage["opened_at"] == "PENDING":
            _fail(
                "stage_c_window.opened_at",
                "PENDING is only valid when state is 'not-open'",
            )
        if stage["ended_on"] == "PENDING":
            _fail(
                "stage_c_window.ended_on",
                "PENDING is only valid when state is 'not-open' or 'open'",
            )
        stage_opened = _validate_timestamp(
            stage["opened_at"], "stage_c_window.opened_at"
        )
        stage_ended = _validate_date(stage["ended_on"], "stage_c_window.ended_on")
    stage_reason = _require_str(stage["reason"], "stage_c_window.reason")
    _validate_no_table_break(
        stage_reason, "stage_c_window.reason", MAX_TABLE_CELL_CHARS
    )
    stage_next = _require_str(stage["next"], "stage_c_window.next")
    _validate_no_table_break(
        stage_next, "stage_c_window.next", MAX_TABLE_CELL_CHARS
    )
    if stage_candidate != candidate_version:
        _fail("stage_c_window.candidate", "must match release.candidate.version")
    if stage_state in {"completed", "invalidated", "superseded", "closed"} and not stage_ended:
        _fail("stage_c_window.ended_on", f"required when state is {stage_state!r}")
    if qualified and stage_state != "completed":
        _fail("candidate.qualification.qualified", "true requires the Stage C window state to be completed")

    matrix = _require_map(
        data["support_matrix"],
        "status.yaml.support_matrix",
        {"current", "historical"},
    )
    current_matrix = _require_map(
        matrix["current"],
        "status.yaml.support_matrix.current",
        {
            "path",
            "title",
            "published_on",
            "covers_candidate",
            "covers_latest_candidate",
            "is_qualification",
            "note",
        },
    )
    current_path = _validate_repo_relative_path(
        current_matrix["path"], "support_matrix.current.path"
    )
    if not (root / current_path).is_file():
        _fail("support_matrix.current.path", f"file does not exist: {current_path}")
    current_title = _require_str(
        current_matrix["title"], "support_matrix.current.title"
    )
    _validate_no_table_break(
        current_title, "support_matrix.current.title", MAX_TABLE_CELL_CHARS
    )
    _validate_date(current_matrix["published_on"], "support_matrix.current.published_on")
    covers_candidate = _validate_version(
        current_matrix["covers_candidate"], "support_matrix.current.covers_candidate", rc=True
    )
    covers_latest = _require_bool(
        current_matrix["covers_latest_candidate"], "support_matrix.current.covers_latest_candidate"
    )
    if covers_latest != (covers_candidate == candidate_version):
        _fail(
            "support_matrix.current.covers_latest_candidate",
            "must match whether covers_candidate equals release.candidate.version",
        )
    _require_bool(current_matrix["is_qualification"], "support_matrix.current.is_qualification")
    current_note = _require_str(current_matrix["note"], "support_matrix.current.note")
    _validate_no_table_break(
        current_note, "support_matrix.current.note", MAX_TABLE_CELL_CHARS
    )
    historical = _require_list(matrix["historical"], "status.yaml.support_matrix.historical")
    seen_historical: set[str] = set()
    for idx, item in enumerate(historical):
        hwhere = f"status.yaml.support_matrix.historical[{idx}]"
        _require_map(item, hwhere, {"path", "title", "note"})
        path = _validate_repo_relative_path(item["path"], f"{hwhere}.path")
        if path in seen_historical or path == current_path:
            _fail(f"{hwhere}.path", f"duplicate support-matrix path {path!r}")
        seen_historical.add(path)
        if not (root / path).is_file():
            _fail(f"{hwhere}.path", f"file does not exist: {path}")
        title = _require_str(item["title"], f"{hwhere}.title")
        _validate_no_table_break(title, f"{hwhere}.title", MAX_TABLE_CELL_CHARS)
        note = _require_str(item["note"], f"{hwhere}.note")
        _validate_no_table_break(note, f"{hwhere}.note", MAX_TABLE_CELL_CHARS)

    legend = _require_map(data["tier_legend"], "status.yaml.tier_legend", set(ALLOWED_TIERS))
    for tier in ALLOWED_TIERS:
        entry = _require_map(
            legend[tier], f"status.yaml.tier_legend.{tier}", {"label", "meaning"}
        )
        label = _require_str(entry["label"], f"tier_legend.{tier}.label")
        _validate_no_table_break(
            label, f"tier_legend.{tier}.label", MAX_TABLE_CELL_CHARS
        )
        if not (label.startswith("[") and label.endswith("]")):
            _fail(f"tier_legend.{tier}.label", "expected a bracketed label like [KVM-VERIFIED]")
        meaning = _require_str(entry["meaning"], f"tier_legend.{tier}.meaning")
        _validate_no_table_break(meaning, f"tier_legend.{tier}.meaning")

    capabilities = _require_list(data["capabilities"], "status.yaml.capabilities")
    if not capabilities:
        _fail("status.yaml.capabilities", "must list at least one capability")
    seen_ids: set[str] = set()
    seen_dimensions: set[str] = set()
    for idx, cap in enumerate(capabilities):
        cwhere = f"status.yaml.capabilities[{idx}]"
        _require_map(cap, cwhere, {"id", "dimension", "tier", "statement", "source"})
        cap_id = _require_str(cap["id"], f"{cwhere}.id")
        if not SLUG_RE.fullmatch(cap_id):
            _fail(f"{cwhere}.id", f"expected a lowercase slug, got {cap_id!r}")
        if cap_id in seen_ids:
            _fail(f"{cwhere}.id", f"duplicate capability id {cap_id!r}")
        seen_ids.add(cap_id)
        dimension = _require_str(cap["dimension"], f"{cwhere}.dimension")
        _validate_no_table_break(
            dimension, f"{cwhere}.dimension", MAX_TABLE_CELL_CHARS
        )
        if dimension in seen_dimensions:
            _fail(f"{cwhere}.dimension", f"duplicate dimension {dimension!r}")
        seen_dimensions.add(dimension)
        tier = _require_str(cap["tier"], f"{cwhere}.tier")
        if tier not in ALLOWED_TIERS:
            _fail(
                f"{cwhere}.tier",
                f"unknown tier {tier!r}; expected one of {', '.join(ALLOWED_TIERS)}",
            )
        statement = _require_str(cap["statement"], f"{cwhere}.statement")
        _validate_no_table_break(statement, f"{cwhere}.statement", MAX_TABLE_CELL_CHARS)
        source = _require_str(cap["source"], f"{cwhere}.source")
        _validate_no_table_break(source, f"{cwhere}.source", MAX_TABLE_CELL_CHARS)

    readme_status = _require_map(
        data["readme_status"],
        "status.yaml.readme_status",
        {"deployment", "hypervisor", "networking", "unsupported"},
    )
    for key, value in readme_status.items():
        text = _require_str(value, f"status.yaml.readme_status.{key}")
        _validate_no_table_break(
            text, f"status.yaml.readme_status.{key}", MAX_TABLE_CELL_CHARS
        )


# ---------------------------------------------------------------------------
# Rendering
# ---------------------------------------------------------------------------


def _rel_link(consumer_path: str, target_path: str, label: str) -> str:
    start = posixpath.dirname(consumer_path) or "."
    rel = posixpath.relpath(target_path, start)
    return f"[{label}]({rel})"


def _candidate_state_bits(data: dict) -> str:
    candidate = data["release"]["candidate"]
    stage = data["stage_c_window"]
    bits: list[str] = []
    if not candidate["qualification"]["qualified"]:
        bits.append("not qualified")
    if candidate["superseded_as_stable_base"]:
        bits.append("superseded as the stable base")
    state_map = {
        "not-open": "Stage C not open",
        "open": "Stage C open",
        "completed": "Stage C completed",
        "invalidated": "Stage C invalidated",
        "superseded": "Stage C superseded",
        "closed": "Stage C closed",
    }
    bits.append(state_map[stage["state"]])
    return ", ".join(bits)


def _support_matrix_link(data: dict, consumer_path: str, *, support_word: bool) -> str:
    matrix = data["support_matrix"]["current"]
    label = f"{matrix['title']} support matrix" if support_word else matrix["title"]
    return _rel_link(consumer_path, matrix["path"], label)


def _historical_matrix_sentence(data: dict, consumer_path: str) -> str:
    parts: list[str] = []
    for item in data["support_matrix"]["historical"]:
        link = _rel_link(consumer_path, item["path"], f"{item['title']} matrix")
        parts.append(f"The {link} remains the historical record for {item['title']}.")
    return " ".join(parts)


def _render_readme_install_pin(data: dict, consumer_path: str) -> str:
    version = data["release"]["candidate"]["version"].removeprefix("v")
    return "\n".join(
        [
            "```bash",
            "curl -fsSL https://raw.githubusercontent.com/o3kio/chv/main/scripts/install.sh \\",
            f"  | sudo INSTALL_CHV_VERSION={version} bash -s",
            "```",
        ]
    )


def _render_readme_pin_note(data: dict, consumer_path: str) -> str:
    stable = data["release"]["stable"]
    candidate = data["release"]["candidate"]
    target = data["release"]["stable_target"]
    bits = _candidate_state_bits(data)
    status_link = _rel_link(consumer_path, "docs/release/current-status.md", "current release status")
    next_phrase = (
        f"`{target['next_candidate']}` has not been cut."
        if not target["next_candidate_cut"]
        else f"`{target['next_candidate']}` is cut."
    )
    return "\n".join(
        [
            "**Why pin the version?** The pin avoids depending on whatever",
            "`releases/latest` currently resolves to. "
            f"`{stable['version']}` is the last stable release",
            f"documented in the {status_link}, but",
            f"{stable['install_note']}.",
            f"`{candidate['version']}` is the latest **published** candidate "
            f"({candidate['published_date']}), but it is",
            f"**{bits}**. Pin it only when you need the latest",
            f"published artifact. {candidate['install_caveat']} {next_phrase}",
            "Check the status page before changing the pin.",
        ]
    )


def _render_support_matrix_readme(data: dict, consumer_path: str) -> str:
    matrix = data["support_matrix"]["current"]
    link = _support_matrix_link(data, consumer_path, support_word=True)
    return (
        f"**{link}** — the current artifact-specific matrix. "
        f"{matrix['note']} None is a qualification."
    )


def _render_readme_status_table(data: dict, consumer_path: str) -> str:
    stable = data["release"]["stable"]
    candidate = data["release"]["candidate"]
    target = data["release"]["stable_target"]
    readme = data["readme_status"]
    bits = _candidate_state_bits(data)
    tagged = "tagged" if target["tagged"] else "not tagged"
    next_cut = "cut" if target["next_candidate_cut"] else "not cut"
    status_row = (
        f"**Technical Preview.** Latest published candidate: `{candidate['version']}` "
        f"(published {candidate['published_date']}; **{bits}**). Last stable release "
        f"documented: `{stable['version']}`. Stable `{target['version']}` is {tagged} "
        f"and `{target['next_candidate']}` is {next_cut}."
    )
    rows = [
        "| Dimension | Current state |",
        "|---|---|",
        f"| Status | {status_row} |",
        f"| Deployment | {readme['deployment']} |",
        f"| Hypervisor | {readme['hypervisor']} |",
        f"| Networking | {readme['networking']} |",
        f"| Unsupported / not claimed | {readme['unsupported']} |",
        f"| Support matrix | {_render_support_matrix_readme(data, consumer_path)} |",
    ]
    return "\n".join(rows)


def _render_candidate_qualified_row(data: dict) -> str:
    candidate = data["release"]["candidate"]
    stage = data["stage_c_window"]
    qualification = candidate["qualification"]
    if qualification["qualified"]:
        return f"**Yes.** Qualification is recorded for `{candidate['version']}`."
    kvm_map = {
        "not-run": "the exact-tag real-KVM 6/6 lane has **not run**",
        "passed": "the exact-tag real-KVM 6/6 lane passed",
        "failed": "the exact-tag real-KVM 6/6 lane failed",
    }
    fresh_map = {
        "not-run": "the fresh-host 4/4 lane has **not run**",
        "passed-locally-at-tag": "the fresh-host 4/4 lane passed **locally at the tag**, not in GitHub Actions",
        "passed-in-actions": "the fresh-host 4/4 lane passed in GitHub Actions",
        "failed": "the fresh-host 4/4 lane failed",
    }
    state_map = {
        "not-open": "not open",
        "open": "open",
        "completed": "completed",
        "invalidated": "invalidated",
        "superseded": "superseded",
        "closed": "closed",
    }
    return (
        f"**No.** {candidate['version']} is cut and published, but "
        f"{kvm_map[qualification['exact_tag_real_kvm_6_of_6']]} and "
        f"{fresh_map[qualification['fresh_host_4_of_4']]}. The "
        f"{stage['candidate']} Stage C window is {state_map[stage['state']]}. "
        "No qualification is claimed."
    )


def _render_frozen_release_branch_row(data: dict) -> str:
    frozen = data["frozen_release_branch"]
    if frozen["cut"]:
        state = "**Cut.**"
        plan = (
            f"Policy (#1046) adopted: `{frozen['name']}` was cut from "
            f"the {frozen['cut_from']}."
        )
    else:
        state = "**Not cut yet.**"
        plan = (
            f"Policy (#1046) adopted: `{frozen['name']}` will be cut from "
            f"the {frozen['cut_from']}."
        )
    return f"| Frozen release branch | {state} {plan} {frozen['note']} |"


def _render_current_status_matrix_row(data: dict, consumer_path: str) -> str:
    matrix = data["support_matrix"]["current"]
    link = _support_matrix_link(data, consumer_path, support_word=False)
    historical = _historical_matrix_sentence(data, consumer_path)
    return (
        f"**{link}** ({matrix['published_on']}). {matrix['note']} "
        f"{historical} None is a qualification."
    )


def _render_current_status_stage_row(data: dict) -> str:
    stage = data["stage_c_window"]
    if stage["state"] == "not-open":
        # No window has opened: never render the schema-required publication
        # timestamp after the word "opened" (it is not a window-opening fact).
        return (
            f"{stage['candidate']}: **not open**; no Stage C window has opened. "
            f"{stage['reason']} {stage['next']}"
        )
    if stage["state"] == "open":
        state_display = "open"
    else:
        state_display = f"{stage['state']} on {stage['ended_on']}"
    return (
        f"{stage['candidate']}: opened {stage['opened_at']}; "
        f"**{state_display}**. {stage['reason']} {stage['next']}"
    )


def _render_current_status_at_a_glance(data: dict, consumer_path: str) -> str:
    stable = data["release"]["stable"]
    candidate = data["release"]["candidate"]
    target = data["release"]["stable_target"]
    pre = "It is a GitHub pre-release" if candidate["prerelease"] else "It is a GitHub release"
    superseded = ""
    if candidate["superseded_as_stable_base"]:
        superseded = (
            f" **{candidate['version']} is superseded as the stable base** "
            f"{candidate['supersede_note']};"
        )
    next_phrase = (
        f" `{target['next_candidate']}` is not cut yet."
        if not target["next_candidate_cut"]
        else f" `{target['next_candidate']}` is cut."
    )
    candidate_row = (
        f"**{candidate['version']}**, published {candidate['published_at']} at tag commit "
        f"`{candidate['tag_commit']}` ([release]({candidate['release_url']})). {pre}; "
        f"`releases/latest` still resolves to `{stable['version']}`.{superseded}{next_phrase}"
    )
    target_state = "Tagged" if target["tagged"] else "Not tagged"
    rows = [
        "| Item | Current state |",
        "|---|---|",
        f"| Current stable | **{stable['version']}**, served by "
        f"[`releases/latest`]({stable['latest_url']}). |",
        f"| Latest published candidate | {candidate_row} |",
        f"| Candidate qualified? | {_render_candidate_qualified_row(data)} |",
        _render_frozen_release_branch_row(data),
        f"| Current support matrix | {_render_current_status_matrix_row(data, consumer_path)} |",
        f"| Stage C window | {_render_current_status_stage_row(data)} |",
        f"| Stable `{target['version']}` | **{target_state}.** It requires "
        f"{target['requirements']}. |",
    ]
    return "\n".join(rows)


def _render_current_status_install(data: dict, consumer_path: str) -> str:
    version = data["release"]["candidate"]["version"].removeprefix("v")
    return "\n".join(
        [
            "```bash",
            "# Installer path, pinned to the candidate.",
            "curl -fsSL https://raw.githubusercontent.com/o3kio/chv/main/scripts/install.sh \\",
            f"  | sudo INSTALL_CHV_VERSION={version} bash -s",
            "```",
            "",
            "```bash",
            "# Lab path ([CONTAINER-VERIFIED]), pinned to the candidate.",
            "curl -fsSL https://raw.githubusercontent.com/o3kio/chv/main/scripts/quick-install.sh \\",
            f"  | sudo bash -s -- --version {version}",
            "```",
        ]
    )


def _render_current_envelope_paragraph(data: dict, consumer_path: str, lead: str) -> str:
    candidate = data["release"]["candidate"]
    target = data["release"]["stable_target"]
    stage = data["stage_c_window"]
    matrix = data["support_matrix"]["current"]
    bits = _candidate_state_bits(data)
    status_link = _rel_link(consumer_path, "docs/release/current-status.md", "release status")
    history_link = _rel_link(consumer_path, "docs/release/history.md", "release history")
    status_yaml_link = _rel_link(consumer_path, "docs/release/status.yaml", "`status.yaml`")
    matrix_link = _rel_link(consumer_path, matrix["path"], f"**{matrix['title']}**")
    qualification_phrase = (
        "**Yes.** A qualified candidate is recorded."
        if candidate["qualification"]["qualified"]
        else "**No current candidate is qualified.**"
    )
    matrix_qualification = (
        "It is a qualification." if matrix["is_qualification"] else "It is not a qualification."
    )
    tagged = "tagged" if target["tagged"] else "not tagged"
    next_cut = "cut" if target["next_candidate_cut"] else "not cut"
    return (
        f"**{lead}** (generated from {status_yaml_link}): {qualification_phrase} "
        f"The latest published candidate is `{candidate['version']}` "
        f"(published {candidate['published_date']}); it is {bits}. "
        f"The current support matrix is {matrix_link} ({matrix['published_on']}). "
        f"{matrix['note']} {matrix_qualification} "
        f"Stable target `{target['version']}` is {tagged}; "
        f"`{target['next_candidate']}` is {next_cut}. "
        f"The Stage C window for `{stage['candidate']}` is **{stage['state']}**. "
        f"{stage['reason']} See {status_link}, {history_link}, and {status_yaml_link}."
    )


def _render_deployment_supported_envelope(data: dict, consumer_path: str) -> str:
    capabilities = data["capabilities"]
    legend = data["tier_legend"]
    lines = [
        "| Dimension | Tier | Supported statement | Source |",
        "|---|---|---|---|",
    ]
    for cap in capabilities:
        label = legend[cap["tier"]]["label"]
        lines.append(
            f"| {cap['dimension']} | {label} | {cap['statement']} | {cap['source']} |"
        )
    lines.append("")
    lines.append(
        _render_current_envelope_paragraph(
            data, consumer_path, "Current release status"
        )
    )
    return "\n".join(lines)


def _render_deployment_current_status(data: dict, consumer_path: str) -> str:
    return _render_current_envelope_paragraph(
        data, consumer_path, "Current release boundary"
    )


def render_block(name: str, data: dict, consumer_path: str) -> str:
    renderers = {
        "readme-install-pin": _render_readme_install_pin,
        "readme-pin-note": _render_readme_pin_note,
        "readme-status-table": _render_readme_status_table,
        "current-status-at-a-glance": _render_current_status_at_a_glance,
        "current-status-install": _render_current_status_install,
        "deployment-supported-envelope": _render_deployment_supported_envelope,
        "deployment-current-status": _render_deployment_current_status,
    }
    try:
        renderer = renderers[name]
    except KeyError as exc:
        raise StatusError(f"unknown generated block {name!r}") from exc
    rendered = renderer(data, consumer_path)
    _validate_rendered_block(name, consumer_path, rendered)
    return rendered


def _validate_rendered_block(name: str, consumer_path: str, rendered: str) -> None:
    for idx, line in enumerate(rendered.split("\n"), 1):
        if (
            GENERATED_MARKER_RE.search(line)
            or BEGIN_RE.match(line)
            or END_RE.match(line)
        ):
            raise StatusError(
                f"{consumer_path}: generated block {name!r} line {idx} "
                "would contain a generated-block marker (check status.yaml for "
                "newline or marker injection)"
            )


# ---------------------------------------------------------------------------
# Consumer document checking and rewriting
# ---------------------------------------------------------------------------


@dataclass
class GeneratedBlock:
    name: str
    begin_line: int
    end_line: int
    content: list[str]


def extract_blocks(path: pathlib.Path) -> list[GeneratedBlock]:
    text = path.read_text(encoding="utf-8")
    lines = text.splitlines()
    blocks: list[GeneratedBlock] = []
    open_name: str | None = None
    begin_line = 0
    content: list[str] = []
    for line_no, line in enumerate(lines, 1):
        begin = BEGIN_RE.match(line)
        end = END_RE.match(line)
        if begin:
            if open_name is not None:
                raise StatusError(
                    f"{path}:{line_no}: nested BEGIN GENERATED {begin.group(1)!r} "
                    f"inside {open_name!r}"
                )
            open_name = begin.group(1)
            begin_line = line_no
            content = []
            continue
        if end:
            if open_name is None:
                raise StatusError(f"{path}:{line_no}: END GENERATED without BEGIN")
            if end.group(1) != open_name:
                raise StatusError(
                    f"{path}:{line_no}: END GENERATED {end.group(1)!r} does not match "
                    f"BEGIN {open_name!r}"
                )
            blocks.append(GeneratedBlock(open_name, begin_line, line_no, content))
            open_name = None
            content = []
            continue
        if open_name is not None:
            content.append(line)
    if open_name is not None:
        raise StatusError(f"{path}:{begin_line}: BEGIN GENERATED {open_name!r} is not closed")
    return blocks


def _expected_consumers(data: dict) -> dict[str, set[str]]:
    return {item["path"]: set(item["blocks"]) for item in data["consumers"]}


def check_consumers(data: dict, root: pathlib.Path) -> list[str]:
    problems: list[str] = []
    for consumer_path, expected_blocks in _expected_consumers(data).items():
        path = root / consumer_path
        try:
            blocks = extract_blocks(path)
        except StatusError as exc:
            problems.append(str(exc))
            continue
        seen: set[str] = set()
        for block in blocks:
            if block.name in seen:
                problems.append(f"{consumer_path}:{block.begin_line}: duplicate generated block {block.name!r}")
                continue
            seen.add(block.name)
            if block.name not in expected_blocks:
                problems.append(
                    f"{consumer_path}:{block.begin_line}: generated block {block.name!r} is not listed for this consumer in status.yaml"
                )
                continue
            try:
                expected = render_block(block.name, data, consumer_path)
            except StatusError as exc:
                problems.append(str(exc))
                continue
            expected_lines = expected.split("\n")
            actual_lines = block.content
            if actual_lines != expected_lines:
                mismatch_line = None
                for idx in range(max(len(actual_lines), len(expected_lines))):
                    actual = actual_lines[idx] if idx < len(actual_lines) else "<missing>"
                    exp = expected_lines[idx] if idx < len(expected_lines) else "<missing>"
                    if actual != exp:
                        mismatch_line = (idx + 1, exp, actual)
                        break
                detail = ""
                if mismatch_line is not None:
                    inner_line, exp, actual = mismatch_line
                    detail = (
                        f" at block line {inner_line}: expected {exp!r}, found {actual!r}"
                    )
                problems.append(
                    f"{consumer_path}:{block.begin_line}: generated block {block.name!r} "
                    f"is out of date with docs/release/status.yaml{detail}; "
                    "run `python3 -B scripts/check-release-status.py --write`"
                )
        missing = expected_blocks - seen
        for name in sorted(missing):
            problems.append(
                f"{consumer_path}: missing generated block {name!r} "
                "(add the BEGIN/END GENERATED markers)"
            )
    problems.extend(check_install_pins(data, root))
    return problems


def _normalize_candidate_token(token: str) -> str:
    token = token[1:] if token[:1] in ("v", "V") else token
    # Keep the numeric release prefix and normalize .rc.N/~rc.N to -rc.N.
    match = re.fullmatch(
        r"(\d+\.\d+\.\d+)(?:-|\.|~)(rc\.\d+)",
        token,
        re.IGNORECASE,
    )
    if match is None:
        return token
    return f"{match.group(1)}-{match.group(2).lower()}"


def _is_historical_signing_reference(line: str, normalized: str) -> bool:
    if normalized != HISTORICAL_SIGNING_CANDIDATE:
        return False
    return SIGNING_TERM_RE.search(line) is not None


def check_install_pins(data: dict, root: pathlib.Path) -> list[str]:
    """Check that install-doc candidate pins/examples match status.yaml.

    Install docs carry human quickstart/package examples rather than generated
    blocks, so this guards against stale candidate pins drifting away from the
    single status source.
    """
    install_dir = root / INSTALL_DOCS_DIR
    if not install_dir.is_dir():
        return []
    files = sorted(install_dir.glob("*.md"))
    if not files:
        return []
    candidate_version = data["release"]["candidate"]["version"]
    candidate = candidate_version.removeprefix("v")
    problems: list[str] = []
    files_with_candidate: set[str] = set()
    for path in files:
        rel = path.relative_to(root).as_posix()
        try:
            lines = path.read_text(encoding="utf-8").splitlines()
        except OSError as exc:
            problems.append(f"{rel}: could not read install doc: {exc}")
            continue
        for line_no, line in enumerate(lines, 1):
            for match in CANDIDATE_TOKEN_RE.finditer(line):
                raw = match.group(0)
                normalized = _normalize_candidate_token(raw)
                if _is_historical_signing_reference(line, normalized):
                    continue
                if normalized == candidate:
                    files_with_candidate.add(rel)
                    continue
                problems.append(
                    f"{rel}:{line_no}: candidate pin/example {raw!r} disagrees "
                    f"with docs/release/status.yaml candidate {candidate_version!r} "
                    f"(expected {candidate!r})"
                )
    for rel in INSTALL_PIN_REQUIRED_DOCS:
        path = root / rel
        if path.is_file() and rel not in files_with_candidate:
            problems.append(
                f"{rel}: no pin/example references the current candidate "
                f"{candidate_version!r} from docs/release/status.yaml"
            )
    return problems


def rewrite_consumers(data: dict, root: pathlib.Path) -> int:
    # Validate source and rendered output for every consumer before touching
    # any file, so a later failure cannot leave earlier docs half-updated.
    validate_status(data, root)
    pending: list[tuple[pathlib.Path, str]] = []
    updated = 0
    for consumer_path, expected_blocks in _expected_consumers(data).items():
        path = root / consumer_path
        blocks = extract_blocks(path)
        seen: set[str] = set()
        for block in blocks:
            if block.name in seen:
                raise StatusError(
                    f"{consumer_path}:{block.begin_line}: duplicate generated block {block.name!r}"
                )
            seen.add(block.name)
            if block.name not in expected_blocks:
                raise StatusError(
                    f"{consumer_path}:{block.begin_line}: generated block {block.name!r} is not listed for this consumer in status.yaml"
                )
        missing = expected_blocks - seen
        if missing:
            raise StatusError(
                f"{consumer_path}: missing generated block(s) {', '.join(sorted(missing))}; "
                "add the BEGIN/END GENERATED markers first"
            )
        original = path.read_text(encoding="utf-8")
        lines = original.splitlines()
        trailing_newline = original.endswith("\n")
        for block in sorted(blocks, key=lambda b: b.begin_line, reverse=True):
            expected = render_block(block.name, data, consumer_path)
            begin_marker = lines[block.begin_line - 1]
            end_marker = lines[block.end_line - 1]
            replacement = [begin_marker, *expected.split("\n"), end_marker]
            lines[block.begin_line - 1 : block.end_line] = replacement
            updated += 1
        new_text = "\n".join(lines)
        if trailing_newline:
            new_text += "\n"
        pending.append((path, new_text))
    for path, new_text in pending:
        path.write_text(new_text, encoding="utf-8")
    return updated


def find_root_status(root: pathlib.Path) -> pathlib.Path:
    return root / STATUS_REL


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description=(
            "Check or refresh generated release-status blocks against "
            "docs/release/status.yaml (stdlib only)."
        )
    )
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument(
        "--check",
        action="store_true",
        help="verify generated blocks match status.yaml (default)",
    )
    mode.add_argument(
        "--write",
        action="store_true",
        help="rewrite generated blocks in the listed consumer documents",
    )
    parser.add_argument(
        "--root",
        type=pathlib.Path,
        default=ROOT,
        help="repository root (default: this checkout; used by tests)",
    )
    args = parser.parse_args(argv)
    root = args.root.resolve()
    try:
        data = load_status(find_root_status(root), root)
        if args.write:
            count = rewrite_consumers(data, root)
            print(
                f"check-release-status: wrote {count} generated block(s) across "
                f"{len(data['consumers'])} consumer document(s)"
            )
            return 0
        problems = check_consumers(data, root)
    except StatusError as exc:
        print(f"check-release-status: {exc}", file=sys.stderr)
        return 1
    if problems:
        for problem in problems:
            print(f"check-release-status: {problem}", file=sys.stderr)
        return 1
    blocks = sum(len(item["blocks"]) for item in data["consumers"])
    print(
        f"check-release-status: OK ({blocks} generated blocks, "
        f"{len(data['capabilities'])} capabilities)"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
