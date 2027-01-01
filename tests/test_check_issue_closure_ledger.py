"""Unit tests for scripts/check-issue-closure-ledger.py.

The checker validates docs/governance/ISSUE_CLOSURE_LEDGER.md: the snapshot
count/date/baseline line, the disposition vocabulary table, and the open issue
ledger rows. Tests build throwaway ledgers so failure modes can be exercised
without touching the real document.
"""

import importlib.util
import pathlib
import subprocess
import sys
import tempfile
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts" / "check-issue-closure-ledger.py"
LEDGER = ROOT / "docs" / "governance" / "ISSUE_CLOSURE_LEDGER.md"

SPEC = importlib.util.spec_from_file_location("check_issue_closure_ledger", SCRIPT)
checker = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = checker
SPEC.loader.exec_module(checker)

VOCABULARY = """\
| Disposition | Meaning |
|---|---|
| `close-after-verification` | Ready for one bounded verification. |
| `decision-needed` | Maintainer decision is next. |
| `qualification-lane` | Run the named qualification lane. |
| `tracker` | Tracking umbrella. |
| `deferred` | Deferred with revisit trigger. |
"""

HEADER = """\
# Open issue closure ledger

**Ledger snapshot:** {count} open issues checked against GitHub on 2027-01-01 at
baseline `origin/main@2e593c41` (merge of PR `#1423`).

## Disposition vocabulary

{vocabulary}

## Open issue ledger

| Issue | Disposition | Current truth / blocker | Next action | Closure condition |
|---|---|---|---|---|
"""


def issue_row(number, disposition="qualification-lane", condition="Evidence is merged."):
    return (
        f"| [#{number}](https://github.com/o3kio/chv/issues/{number}) "
        f"| `{disposition}` | Current state. | Run the next step. | {condition} |"
    )


def make_ledger(rows, count=None, vocabulary=VOCABULARY):
    if count is None:
        count = len(rows)
    return HEADER.format(count=count, vocabulary=vocabulary) + "\n".join(rows) + "\n"


class IssueClosureLedgerTests(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.dir = pathlib.Path(self._tmp.name)

    def tearDown(self):
        self._tmp.cleanup()

    def run_checker(self, *args):
        return subprocess.run(
            [sys.executable, "-B", str(SCRIPT), *args],
            capture_output=True,
            text=True,
        )

    def check_text(self, text):
        return checker.check_ledger(text)

    def test_real_ledger_passes(self):
        result = self.run_checker()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("issue-closure-ledger: OK (", result.stdout)

    def test_minimal_ledger_passes_and_counts(self):
        count, counts = self.check_text(
            make_ledger(
                [
                    issue_row(1396, "close-after-verification"),
                    issue_row(1246, "qualification-lane"),
                ]
            )
        )
        self.assertEqual(count, 2)
        self.assertEqual(counts["close-after-verification"], 1)
        self.assertEqual(counts["qualification-lane"], 1)

    def test_cli_reports_success_for_valid_file(self):
        ledger = self.dir / "ledger.md"
        ledger.write_text(make_ledger([issue_row(1)]), encoding="utf-8")
        result = self.run_checker("--ledger", str(ledger))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("1 open issues", result.stdout)

    def test_snapshot_count_mismatch_fails(self):
        ledger = self.dir / "ledger.md"
        ledger.write_text(make_ledger([issue_row(1)], count=2), encoding="utf-8")
        result = self.run_checker("--ledger", str(ledger))
        self.assertEqual(result.returncode, 1)
        self.assertIn("snapshot declares 2 open issues", result.stderr)

    def test_duplicate_issue_fails(self):
        with self.assertRaisesRegex(checker.LedgerError, "duplicate ledger row"):
            self.check_text(make_ledger([issue_row(1), issue_row(1)]))

    def test_unknown_disposition_fails(self):
        with self.assertRaisesRegex(checker.LedgerError, "unknown disposition"):
            self.check_text(make_ledger([issue_row(1, "mystery")]))

    def test_disposition_requires_backticks(self):
        row = (
            "| [#1](https://github.com/o3kio/chv/issues/1) | qualification-lane "
            "| Current state. | Run the next step. | Done. |"
        )
        with self.assertRaisesRegex(checker.LedgerError, "Disposition must be"):
            self.check_text(make_ledger([row]))

    def test_mismatched_issue_link_fails(self):
        row = (
            "| [#1](https://github.com/o3kio/chv/issues/2) | `deferred` "
            "| Current state. | Run the next step. | Done. |"
        )
        with self.assertRaisesRegex(checker.LedgerError, "does not match URL number"):
            self.check_text(make_ledger([row]))

    def test_non_issue_link_fails(self):
        row = (
            "| #1 | `deferred` | Current state. | Run the next step. | Done. |"
        )
        with self.assertRaisesRegex(checker.LedgerError, "Issue must be"):
            self.check_text(make_ledger([row]))

    def test_unescaped_pipe_fails_column_check(self):
        row = issue_row(1, condition="Evidence is merged | reviewed.")
        with self.assertRaisesRegex(checker.LedgerError, "must have 5 columns"):
            self.check_text(make_ledger([row]))

    def test_escaped_pipe_is_accepted_in_cell(self):
        count, _ = self.check_text(
            make_ledger([issue_row(1, condition="Evidence is merged \\| reviewed.")])
        )
        self.assertEqual(count, 1)

    def test_empty_closure_condition_fails(self):
        with self.assertRaisesRegex(checker.LedgerError, "Closure condition .* is empty"):
            self.check_text(make_ledger([issue_row(1, condition="")]))

    def test_missing_snapshot_line_fails(self):
        text = make_ledger([issue_row(1)]).replace("**Ledger snapshot:**", "Snapshot:")
        with self.assertRaisesRegex(checker.LedgerError, "Ledger snapshot"):
            self.check_text(text)

    def test_malformed_snapshot_date_fails(self):
        text = make_ledger([issue_row(1)]).replace("2027-01-01", "2027-13-99")
        with self.assertRaisesRegex(checker.LedgerError, "invalid snapshot date"):
            self.check_text(text)

    def test_missing_vocabulary_disposition_fails(self):
        vocabulary = """\
| Disposition | Meaning |
|---|---|
| `close-after-verification` | Ready for one bounded verification. |
| `decision-needed` | Maintainer decision is next. |
| `qualification-lane` | Run the named qualification lane. |
| `tracker` | Tracking umbrella. |
"""
        with self.assertRaisesRegex(checker.LedgerError, "vocabulary table is missing"):
            self.check_text(make_ledger([issue_row(1)], vocabulary=vocabulary))

    def test_unknown_vocabulary_disposition_fails(self):
        vocabulary = VOCABULARY + "| `mystery` | Unknown bucket. |\n"
        with self.assertRaisesRegex(checker.LedgerError, "unknown dispositions"):
            self.check_text(make_ledger([issue_row(1)], vocabulary=vocabulary))

    def test_missing_ledger_table_fails(self):
        text = make_ledger([issue_row(1)]).split("## Open issue ledger")[0]
        with self.assertRaisesRegex(checker.LedgerError, "missing open issue ledger table"):
            self.check_text(text)


if __name__ == "__main__":
    unittest.main()
