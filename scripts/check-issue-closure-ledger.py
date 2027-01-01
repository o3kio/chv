#!/usr/bin/env python3
"""Validate the open issue closure ledger.

``docs/governance/ISSUE_CLOSURE_LEDGER.md`` is the living list of open issues
with one disposition, next action, and closure condition per issue. This
checker is stdlib-only and offline. It validates:

- the ledger snapshot line (count, date, and baseline commit);
- the disposition vocabulary table matches the allowed disposition set;
- the open issue table has the required columns and one row per snapshot issue;
- issue links are unique, well-formed GitHub issue links with matching numbers;
- every row has a valid disposition and non-empty truth, action, and condition.

Usage:
    python3 scripts/check-issue-closure-ledger.py [--ledger PATH]
"""

from __future__ import annotations

import argparse
import datetime
import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parents[1]
DEFAULT_LEDGER = "docs/governance/ISSUE_CLOSURE_LEDGER.md"

ALLOWED_DISPOSITIONS = (
    "close-after-verification",
    "decision-needed",
    "qualification-lane",
    "tracker",
    "deferred",
)

REQUIRED_COLUMNS = (
    "Issue",
    "Disposition",
    "Current truth / blocker",
    "Next action",
    "Closure condition",
)

VOCABULARY_COLUMNS = ("Disposition", "Meaning")

SNAPSHOT_RE = re.compile(
    r"\*\*Ledger snapshot:\*\*\s+(\d+)\s+open issues checked against GitHub on\s+"
    r"(\d{4}-\d{2}-\d{2})\s+at\s+baseline\s+`origin/main@([0-9a-f]{7,40})`"
)
ISSUE_LINK_RE = re.compile(
    r"^\[#([1-9][0-9]*)\]\(https://github\.com/o3kio/chv/issues/([1-9][0-9]*)\)$"
)
DISPOSITION_RE = re.compile(r"^`([a-z0-9-]+)`$")
SEPARATOR_CELL_RE = re.compile(r"^:?-{3,}:?$")


class LedgerError(Exception):
    """Raised when the ledger does not meet its contract."""


def split_table_row(line: str) -> list[str] | None:
    """Split a Markdown table row, honoring escaped pipes inside cells."""
    stripped = line.strip()
    if not stripped.startswith("|"):
        return None
    body = stripped[1:]
    if body.endswith("|"):
        body = body[:-1]

    cells: list[str] = []
    current: list[str] = []
    index = 0
    while index < len(body):
        char = body[index]
        if char == "\\" and index + 1 < len(body) and body[index + 1] == "|":
            current.append("|")
            index += 2
            continue
        if char == "|":
            cells.append("".join(current).strip())
            current = []
            index += 1
            continue
        current.append(char)
        index += 1
    cells.append("".join(current).strip())
    return cells


def is_separator_row(cells: list[str]) -> bool:
    return bool(cells) and all(SEPARATOR_CELL_RE.match(cell) for cell in cells)


def iter_tables(text: str):
    """Yield ``(header, rows, first_line_number)`` for each Markdown table."""
    lines = text.splitlines()
    index = 0
    while index < len(lines):
        header = split_table_row(lines[index])
        if header is None or index + 1 >= len(lines):
            index += 1
            continue
        separator = split_table_row(lines[index + 1])
        if separator is None or len(separator) != len(header):
            index += 1
            continue
        if not is_separator_row(separator):
            index += 1
            continue

        rows: list[tuple[int, list[str]]] = []
        row_index = index + 2
        while row_index < len(lines):
            cells = split_table_row(lines[row_index])
            if cells is None:
                break
            rows.append((row_index + 1, cells))
            row_index += 1
        yield header, rows, index + 1
        index = row_index


def require_table(tables, expected_header: tuple[str, ...], label: str):
    matches = [
        (rows, line_number)
        for header, rows, line_number in tables
        if tuple(header) == expected_header
    ]
    if not matches:
        raise LedgerError(
            f"missing {label} table with columns: {', '.join(expected_header)}"
        )
    if len(matches) > 1:
        raise LedgerError(f"found multiple {label} tables")
    return matches[0]


def check_ledger(text: str) -> tuple[int, dict[str, int]]:
    snapshots = SNAPSHOT_RE.findall(text)
    if len(snapshots) != 1:
        raise LedgerError(
            "expected exactly one '**Ledger snapshot:** <N> open issues checked "
            "against GitHub on <YYYY-MM-DD> at baseline `origin/main@<sha>`' line"
        )
    snapshot_count_text, snapshot_date_text, _ = snapshots[0]
    try:
        datetime.date.fromisoformat(snapshot_date_text)
    except ValueError as error:
        raise LedgerError(
            f"invalid snapshot date {snapshot_date_text!r}; use YYYY-MM-DD"
        ) from error
    snapshot_count = int(snapshot_count_text)

    tables = list(iter_tables(text))

    vocabulary_rows, _ = require_table(tables, VOCABULARY_COLUMNS, "disposition vocabulary")
    vocabulary: set[str] = set()
    for line_number, cells in vocabulary_rows:
        if len(cells) != len(VOCABULARY_COLUMNS):
            raise LedgerError(
                f"line {line_number}: disposition vocabulary row must have "
                f"{len(VOCABULARY_COLUMNS)} columns"
            )
        match = DISPOSITION_RE.match(cells[0])
        if not match:
            raise LedgerError(
                f"line {line_number}: disposition must be a single backticked "
                "lowercase token"
            )
        disposition = match.group(1)
        if disposition in vocabulary:
            raise LedgerError(
                f"line {line_number}: duplicate vocabulary disposition {disposition!r}"
            )
        if cells[1] == "":
            raise LedgerError(
                f"line {line_number}: vocabulary meaning for {disposition!r} is empty"
            )
        vocabulary.add(disposition)

    allowed = set(ALLOWED_DISPOSITIONS)
    missing_vocabulary = sorted(allowed - vocabulary)
    extra_vocabulary = sorted(vocabulary - allowed)
    if missing_vocabulary:
        raise LedgerError(
            "vocabulary table is missing dispositions: " + ", ".join(missing_vocabulary)
        )
    if extra_vocabulary:
        raise LedgerError(
            "vocabulary table has unknown dispositions: " + ", ".join(extra_vocabulary)
        )

    ledger_rows, _ = require_table(tables, REQUIRED_COLUMNS, "open issue ledger")
    seen: set[int] = set()
    counts = {disposition: 0 for disposition in ALLOWED_DISPOSITIONS}

    for line_number, cells in ledger_rows:
        if len(cells) != len(REQUIRED_COLUMNS):
            raise LedgerError(
                f"line {line_number}: ledger row must have {len(REQUIRED_COLUMNS)} "
                "columns; escape any literal pipe characters"
            )
        issue_cell, disposition_cell, truth_cell, action_cell, condition_cell = cells

        issue_match = ISSUE_LINK_RE.match(issue_cell)
        if not issue_match:
            raise LedgerError(
                f"line {line_number}: Issue must be "
                "'[#<n>](https://github.com/o3kio/chv/issues/<n>)'"
            )
        linked_number, url_number = issue_match.groups()
        if linked_number != url_number:
            raise LedgerError(
                f"line {line_number}: issue link text #{linked_number} does not "
                f"match URL number {url_number}"
            )
        issue_number = int(linked_number)
        if issue_number in seen:
            raise LedgerError(
                f"line {line_number}: duplicate ledger row for issue #{issue_number}"
            )
        seen.add(issue_number)

        disposition_match = DISPOSITION_RE.match(disposition_cell)
        if not disposition_match:
            raise LedgerError(
                f"line {line_number}: Disposition must be one backticked token "
                f"from: {', '.join(ALLOWED_DISPOSITIONS)}"
            )
        disposition = disposition_match.group(1)
        if disposition not in allowed:
            raise LedgerError(
                f"line {line_number}: unknown disposition {disposition!r}; allowed: "
                + ", ".join(ALLOWED_DISPOSITIONS)
            )
        counts[disposition] += 1

        for column, value in (
            ("Current truth / blocker", truth_cell),
            ("Next action", action_cell),
            ("Closure condition", condition_cell),
        ):
            if value == "":
                raise LedgerError(
                    f"line {line_number}: {column} for issue #{issue_number} is empty"
                )

    if len(ledger_rows) != snapshot_count:
        raise LedgerError(
            f"snapshot declares {snapshot_count} open issues, but the ledger has "
            f"{len(ledger_rows)} rows; update both together"
        )

    return snapshot_count, counts


def resolve_ledger(path_text: str) -> pathlib.Path:
    path = pathlib.Path(path_text)
    if path.is_absolute():
        return path
    return ROOT / path


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--ledger",
        default=DEFAULT_LEDGER,
        help=f"ledger path relative to the repository root (default: {DEFAULT_LEDGER})",
    )
    args = parser.parse_args(argv)
    ledger_path = resolve_ledger(args.ledger)
    try:
        text = ledger_path.read_text(encoding="utf-8")
        count, counts = check_ledger(text)
    except FileNotFoundError:
        print(f"issue-closure-ledger: ledger not found: {ledger_path}", file=sys.stderr)
        return 1
    except LedgerError as error:
        print(f"issue-closure-ledger: {error}", file=sys.stderr)
        return 1

    summary = ", ".join(
        f"{disposition}={counts[disposition]}"
        for disposition in ALLOWED_DISPOSITIONS
    )
    print(f"issue-closure-ledger: OK ({count} open issues: {summary})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
