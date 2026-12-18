"""Unit tests for scripts/check-release-status.py.

The checker validates docs/release/status.yaml (a controlled stdlib-only YAML
subset) and verifies the generated status blocks in the consumer documents.
Tests build throwaway repositories so failure modes can be exercised without
touching the real docs.
"""

import importlib.util
import pathlib
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts" / "check-release-status.py"
STATUS = ROOT / "docs" / "release" / "status.yaml"

SPEC = importlib.util.spec_from_file_location("check_release_status", SCRIPT)
checker = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = checker
SPEC.loader.exec_module(checker)

CONSUMER_BLOCKS = {
    "README.md": (
        "readme-install-pin",
        "readme-pin-note",
        "readme-status-table",
    ),
    "docs/release/current-status.md": (
        "current-status-at-a-glance",
        "current-status-install",
    ),
    "docs/DEPLOYMENT-ARCHITECTURE.md": (
        "deployment-supported-envelope",
        "deployment-current-status",
    ),
}


def markers(name):
    return (
        f"<!-- BEGIN GENERATED: {name} -->\n"
        f"<!-- END GENERATED: {name} -->\n"
    )


class ReleaseStatusTests(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.dir = pathlib.Path(self._tmp.name)

    def tearDown(self):
        self._tmp.cleanup()

    def write(self, relative, contents):
        path = self.dir / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(contents, encoding="utf-8")
        return path

    def make_repo(self, status_text=None):
        if status_text is None:
            status_text = STATUS.read_text(encoding="utf-8")
        self.write("docs/release/status.yaml", status_text)
        data = checker.parse_yaml(status_text)
        for relative, content in {
            "README.md": "# README\n\n"
            + "\n".join(markers(name) for name in CONSUMER_BLOCKS["README.md"]),
            "docs/release/current-status.md": "# Status\n\n"
            + "\n".join(
                markers(name)
                for name in CONSUMER_BLOCKS["docs/release/current-status.md"]
            ),
            "docs/DEPLOYMENT-ARCHITECTURE.md": "# Deployment\n\n"
            + "\n".join(
                markers(name)
                for name in CONSUMER_BLOCKS["docs/DEPLOYMENT-ARCHITECTURE.md"]
            ),
        }.items():
            self.write(relative, content)
        matrix_paths = {data["support_matrix"]["current"]["path"]}
        matrix_paths.update(
            item["path"] for item in data["support_matrix"]["historical"]
        )
        for matrix_path in matrix_paths:
            if not (self.dir / matrix_path).exists():
                self.write(matrix_path, "# Matrix\n")
        install_src = ROOT / "docs" / "install"
        if install_src.is_dir():
            shutil.copytree(
                install_src,
                self.dir / "docs" / "install",
                dirs_exist_ok=True,
            )
        return data

    def run_checker(self, *args):
        return subprocess.run(
            [sys.executable, "-B", str(SCRIPT), *args],
            capture_output=True,
            text=True,
        )

    def run_module(self, *args):
        return subprocess.run(
            [
                sys.executable,
                "-B",
                "-c",
                (
                    "import importlib.util, sys; "
                    f"spec=importlib.util.spec_from_file_location('crs', {str(SCRIPT)!r}); "
                    "m=importlib.util.module_from_spec(spec); sys.modules['crs']=m; "
                    "spec.loader.exec_module(m); "
                    "raise SystemExit(m.main(sys.argv[1:]))"
                ),
                *args,
            ],
            capture_output=True,
            text=True,
        )

    def valid_data(self):
        return checker.load_status(STATUS, ROOT)

    def test_repository_status_check_passes(self):
        result = self.run_checker("--check", "--root", str(ROOT))

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("check-release-status: OK", result.stdout)
        self.assertIn("7 generated blocks", result.stdout)
        self.assertIn("13 capabilities", result.stdout)

    def test_repository_source_preserves_current_truth(self):
        data = self.valid_data()
        release = data["release"]

        self.assertEqual(release["stable"]["version"], "v0.3.0")
        self.assertEqual(release["candidate"]["version"], "v0.4.0-rc.23")
        self.assertEqual(
            release["candidate"]["published_at"], "2026-12-18T00:12:11Z"
        )
        self.assertEqual(
            release["candidate"]["tag_commit"],
            "e057da25953f80c39783d9d1cd93594e56cc7300",
        )
        self.assertFalse(release["candidate"]["qualification"]["qualified"])
        self.assertEqual(
            release["candidate"]["qualification"]["exact_tag_real_kvm_6_of_6"],
            "passed",
        )
        self.assertEqual(
            release["candidate"]["qualification"]["fresh_host_4_of_4"],
            "passed-in-actions",
        )
        self.assertFalse(release["candidate"]["superseded_as_stable_base"])
        self.assertEqual(data["last_updated"], "2026-12-18")
        self.assertEqual(data["stage_c_window"]["state"], "open")
        self.assertEqual(
            data["stage_c_window"]["opened_at"], "2026-12-18T15:00:19Z"
        )
        self.assertEqual(data["stage_c_window"]["ended_on"], "PENDING")
        frozen = data["frozen_release_branch"]
        self.assertEqual(frozen["name"], "release/0.4")
        self.assertTrue(frozen["cut"])
        self.assertIn("prepared", frozen["cut_from"])
        self.assertIn("v0.4.0-rc.20", frozen["cut_from"])
        self.assertIn("check-rc-drift", frozen["note"])
        self.assertIn("exact-tag lanes", frozen["note"])
        self.assertIn("support matrix target `release/0.4`", frozen["note"])
        self.assertIn("cluster-1.0 / E-epic", frozen["note"])
        self.assertIn("without invalidating the Stage C window", frozen["note"])
        self.assertIn("window-restart decision", frozen["note"])
        self.assertEqual(release["stable_target"]["version"], "v0.4.0")
        self.assertFalse(release["stable_target"]["tagged"])
        self.assertEqual(release["stable_target"]["next_candidate"], "v0.4.0-rc.24")
        self.assertFalse(release["stable_target"]["next_candidate_cut"])
        matrix = data["support_matrix"]["current"]
        self.assertEqual(matrix["path"], "docs/release/v0.4.0-rc.23-support-matrix.md")
        self.assertEqual(matrix["covers_candidate"], "v0.4.0-rc.23")
        self.assertTrue(matrix["covers_latest_candidate"])
        self.assertFalse(matrix["is_qualification"])
        self.assertIn("rc.20 and rc.21 are blocked", matrix["note"])
        self.assertIn("opened its Stage C window", matrix["note"])
        storage = next(
            cap for cap in data["capabilities"] if cap["id"] == "storage-profiles"
        )
        self.assertIn("Proposed — 2026-12-15", storage["statement"])
        self.assertIn("proposed-unratified", storage["statement"])
        tiers = {cap["id"]: cap["tier"] for cap in data["capabilities"]}
        self.assertEqual(tiers["migration"], "KVM-VERIFIED")
        self.assertEqual(tiers["multi-host"], "CODE-SUPPORTED")
        self.assertEqual(tiers["volvisor"], "DESIGN-ONLY")
        self.assertEqual(tiers["backup-restore"], "UNSUPPORTED")

    def test_not_open_stage_row_does_not_claim_a_window_opened(self):
        data = self.valid_data()
        data["stage_c_window"]["state"] = "not-open"
        data["stage_c_window"]["opened_at"] = "PENDING"
        data["stage_c_window"]["ended_on"] = "PENDING"
        checker.validate_status(data, ROOT)

        row = checker._render_current_status_stage_row(data)

        self.assertIn("**not open**", row)
        self.assertIn("no Stage C window has opened", row)
        self.assertNotIn("opened 2026-", row)
        self.assertNotIn("opened PENDING", row)

        data = self.valid_data()
        data["stage_c_window"]["state"] = "open"
        data["stage_c_window"]["opened_at"] = "PENDING"
        with self.assertRaisesRegex(checker.StatusError, "opened_at"):
            checker.validate_status(data, ROOT)

    def test_open_stage_row_renders_opening_timestamp_without_end_date(self):
        data = self.valid_data()
        data["stage_c_window"]["state"] = "open"
        data["stage_c_window"]["opened_at"] = "2026-12-17T16:57:58Z"
        data["stage_c_window"]["ended_on"] = "PENDING"
        checker.validate_status(data, ROOT)

        row = checker._render_current_status_stage_row(data)

        self.assertIn("opened 2026-12-17T16:57:58Z", row)
        self.assertIn("**open**", row)
        self.assertNotIn("on PENDING", row)

    def test_not_open_stage_window_rejects_real_opening_or_closing_facts(self):
        data = self.valid_data()
        data["stage_c_window"]["state"] = "not-open"
        data["stage_c_window"]["opened_at"] = "2026-12-17T16:57:58Z"
        data["stage_c_window"]["ended_on"] = "PENDING"
        with self.assertRaisesRegex(checker.StatusError, "opened_at.*PENDING"):
            checker.validate_status(data, ROOT)

        data = self.valid_data()
        data["stage_c_window"]["state"] = "not-open"
        data["stage_c_window"]["opened_at"] = "PENDING"
        data["stage_c_window"]["ended_on"] = "2026-12-17"
        with self.assertRaisesRegex(checker.StatusError, "ended_on.*PENDING"):
            checker.validate_status(data, ROOT)

    def test_open_stage_window_requires_pending_end_date(self):
        data = self.valid_data()
        data["stage_c_window"]["state"] = "open"
        data["stage_c_window"]["opened_at"] = "2026-12-17T16:57:58Z"
        data["stage_c_window"]["ended_on"] = "2026-12-17"
        with self.assertRaisesRegex(
            checker.StatusError, "ended_on.*PENDING.*open"
        ):
            checker.validate_status(data, ROOT)

    def test_terminal_stage_window_rejects_pending_sentinel(self):
        data = self.valid_data()
        data["stage_c_window"]["state"] = "closed"
        data["stage_c_window"]["opened_at"] = "2026-12-17T16:57:58Z"
        with self.assertRaisesRegex(checker.StatusError, "ended_on.*PENDING"):
            checker.validate_status(data, ROOT)

        data = self.valid_data()
        data["stage_c_window"]["state"] = "closed"
        data["stage_c_window"]["opened_at"] = "PENDING"
        data["stage_c_window"]["ended_on"] = "2026-12-18"
        with self.assertRaisesRegex(checker.StatusError, "opened_at.*PENDING"):
            checker.validate_status(data, ROOT)

        data = self.valid_data()
        data["stage_c_window"]["state"] = "completed"
        data["stage_c_window"]["opened_at"] = "2026-12-17T16:57:58Z"
        data["stage_c_window"]["ended_on"] = "2026-12-18"
        checker.validate_status(data, ROOT)

    def test_yaml_subset_parser_handles_blocks_comments_and_scalars(self):
        parsed = checker.parse_yaml(
            """
# comment
schema: 1
flag: true
missing: null
negative: -2
quoted: "a: b # not a comment"
single: 'it''s fine'
folded: >-
  one line
  continues

  second paragraph
literal: |
  keep
    indentation
items:
  - id: first
    nested:
      key: value
  - simple
"""
        )

        self.assertEqual(parsed["schema"], 1)
        self.assertIs(parsed["flag"], True)
        self.assertIsNone(parsed["missing"])
        self.assertEqual(parsed["negative"], -2)
        self.assertEqual(parsed["quoted"], "a: b # not a comment")
        self.assertEqual(parsed["single"], "it's fine")
        self.assertEqual(parsed["folded"], "one line continues\nsecond paragraph")
        self.assertEqual(parsed["literal"], "keep\n  indentation\n")
        self.assertEqual(parsed["items"][0]["id"], "first")
        self.assertEqual(parsed["items"][0]["nested"], {"key": "value"})
        self.assertEqual(parsed["items"][1], "simple")

    def test_yaml_parser_handles_plain_apostrophes_and_quoted_sequences(self):
        parsed = checker.parse_yaml(
            r"""
plain: it's # trailing comment
hash: value#not-a-comment
double: "a \"quoted\" # value" # comment
single: 'it''s # not a comment' # comment
items:
  - 'it''s: fine' # comment
  - "a: b" # comment
  - plain # comment
quoted_key: 'x: y'
escaped: "a\"b # c" # real
"""
        )

        self.assertEqual(parsed["plain"], "it's")
        self.assertEqual(parsed["hash"], "value#not-a-comment")
        self.assertEqual(parsed["double"], 'a "quoted" # value')
        self.assertEqual(parsed["single"], "it's # not a comment")
        self.assertEqual(parsed["items"], ["it's: fine", "a: b", "plain"])
        self.assertEqual(parsed["quoted_key"], "x: y")
        self.assertEqual(parsed["escaped"], 'a"b # c')

    def test_yaml_parser_block_scalar_chomping(self):
        self.assertEqual(checker.parse_yaml("k: |\n  a\n  b\n")["k"], "a\nb\n")
        self.assertEqual(checker.parse_yaml("k: |-\n  a\n  b\n\n")["k"], "a\nb")
        self.assertEqual(
            checker.parse_yaml("k: |+\n  a\n  b\n\n")["k"], "a\nb\n\n"
        )
        self.assertEqual(checker.parse_yaml("k: >\n  a\n  b\n")["k"], "a b\n")
        self.assertEqual(checker.parse_yaml("k: >-\n  a\n  b\n\n")["k"], "a b")
        self.assertEqual(
            checker.parse_yaml("k: >+\n  a\n  b\n\n")["k"], "a b\n\n"
        )
        self.assertEqual(
            checker.parse_yaml("k: >-\n  a\n  b\n\n  c\n")["k"], "a b\nc"
        )

    def test_yaml_parser_folded_scalar_indentation_and_trailing_spaces(self):
        parsed = checker.parse_yaml(
            "folded: >\n"
            "  a\n"
            "    b\n"
            "  c\n"
            "spaces: >\n"
            "  a  \n"
            "  b  \n"
        )

        self.assertEqual(parsed["folded"], "a\n  b\nc\n")
        self.assertEqual(parsed["spaces"], "a   b  \n")

    def test_yaml_parser_sequence_block_scalars(self):
        parsed = checker.parse_yaml(
            "items:\n"
            "  - >-\n"
            "    a\n"
            "  - |\n"
            "    b\n"
            "    c\n"
        )

        self.assertEqual(parsed["items"], ["a", "b\nc\n"])

    def test_yaml_parser_clip_chomping_requires_source_line_break(self):
        self.assertEqual(checker.parse_yaml("k: |\n  a")["k"], "a")
        self.assertEqual(checker.parse_yaml("k: |\n  a\n")["k"], "a\n")
        self.assertEqual(checker.parse_yaml("k: |+\n  a")["k"], "a")
        self.assertEqual(checker.parse_yaml("k: >\n  a")["k"], "a")

    def test_yaml_parser_plain_scalar_embedded_quotes_and_comments(self):
        self.assertEqual(
            checker.parse_yaml('k: say "hi # there"\n')["k"], 'say "hi'
        )
        self.assertEqual(
            checker.parse_yaml("k: say 'hi # there'\n")["k"], "say 'hi"
        )
        self.assertEqual(
            checker.parse_yaml('k: say "hi#there" # comment\n')["k"],
            'say "hi#there"',
        )

    def test_yaml_parser_rejects_bad_single_quotes(self):
        with self.assertRaisesRegex(checker.StatusError, "unterminated"):
            checker.parse_yaml("k: 'unterminated\n")
        with self.assertRaisesRegex(checker.StatusError, "unexpected text"):
            checker.parse_yaml("k: 'a' trailing\n")

    def test_yaml_parser_rejects_duplicate_keys_and_tabs(self):
        with self.assertRaisesRegex(checker.StatusError, "duplicate key"):
            checker.parse_yaml("a: 1\na: 2\n")
        with self.assertRaisesRegex(checker.StatusError, "tabs are not allowed"):
            checker.parse_yaml("a:\n\tb: 1\n")

    def test_validation_rejects_unknown_tier(self):
        data = self.valid_data()
        data["capabilities"][0]["tier"] = "BATTLE-TESTED"

        with self.assertRaisesRegex(checker.StatusError, "unknown tier"):
            checker.validate_status(data, ROOT)

    @staticmethod
    def set_field(data, dotted, value):
        parts = dotted.split(".")
        target = data
        for part in parts[:-1]:
            if isinstance(target, list):
                target = target[int(part)]
            else:
                target = target[part]
        last = parts[-1]
        if isinstance(target, list):
            target[int(last)] = value
        else:
            target[last] = value

    def test_validation_rejects_long_or_piped_table_cells(self):
        data = self.valid_data()
        data["capabilities"][0]["statement"] = "x" * (
            checker.MAX_TABLE_CELL_CHARS + 1
        )
        with self.assertRaisesRegex(checker.StatusError, "maximum is 500"):
            checker.validate_status(data, ROOT)

        data = self.valid_data()
        data["capabilities"][0]["statement"] = "left | right"
        with self.assertRaisesRegex(checker.StatusError, "raw '\\|'"):
            checker.validate_status(data, ROOT)

    def test_validation_rejects_injection_in_every_inline_field(self):
        marker = "<!-- BEGIN GENERATED: readme-install-pin -->"
        cases = [
            ("release.stable.install_note", "line one\nline two", "single line"),
            ("release.stable.install_note", "left | right", "raw '\\|'"),
            ("release.candidate.supersede_note", marker, "generated-block marker"),
            ("release.candidate.install_caveat", "line one\nline two", "single line"),
            ("release.stable_target.requirements", "left | right", "raw '\\|'"),
            ("frozen_release_branch.name", "release/0.4 | x", "raw '\\|'"),
            (
                "frozen_release_branch.cut_from",
                "line one\nline two",
                "single line",
            ),
            ("frozen_release_branch.note", marker, "generated-block marker"),
            ("stage_c_window.reason", "line one\nline two", "single line"),
            ("stage_c_window.next", marker, "generated-block marker"),
            ("support_matrix.current.title", "left | right", "raw '\\|'"),
            ("support_matrix.current.note", "line one\nline two", "single line"),
            ("support_matrix.historical.0.title", "left | right", "raw '\\|'"),
            ("support_matrix.historical.0.note", marker, "generated-block marker"),
            ("capabilities.0.dimension", "left | right", "raw '\\|'"),
            ("capabilities.0.statement", marker, "generated-block marker"),
            ("capabilities.0.source", "line one\nline two", "single line"),
            ("tier_legend.CODE-SUPPORTED.label", "left | right", "raw '\\|'"),
            ("tier_legend.CODE-SUPPORTED.meaning", "line one\nline two", "single line"),
            ("readme_status.deployment", marker, "generated-block marker"),
            ("readme_status.networking", "line one\nline two", "single line"),
        ]
        for dotted, value, pattern in cases:
            with self.subTest(field=dotted, value=value):
                data = self.valid_data()
                self.set_field(data, dotted, value)
                with self.assertRaisesRegex(checker.StatusError, pattern):
                    checker.validate_status(data, ROOT)

    def test_validation_rejects_all_line_boundary_characters(self):
        for char in "\n\r\v\f\x1c\x1d\x1e\x85\u2028\u2029":
            with self.subTest(char=repr(char)):
                data = self.valid_data()
                data["readme_status"]["deployment"] = f"before{char}after"
                with self.assertRaisesRegex(checker.StatusError, "single line"):
                    checker.validate_status(data, ROOT)

    def test_rendered_output_rejects_marker_injection(self):
        data = self.valid_data()
        data["readme_status"]["deployment"] = (
            "ok\n<!-- BEGIN GENERATED: readme-install-pin -->"
        )
        with self.assertRaisesRegex(
            checker.StatusError, "would contain a generated-block marker"
        ):
            checker.render_block("readme-status-table", data, "README.md")

        data = self.valid_data()
        data["readme_status"]["deployment"] = (
            "ok <!-- END GENERATED: readme-install-pin -->"
        )
        with self.assertRaisesRegex(
            checker.StatusError, "would contain a generated-block marker"
        ):
            checker.render_block("readme-status-table", data, "README.md")

    def test_validation_keeps_stage_c_and_tag_claims_consistent(self):
        data = self.valid_data()
        data["release"]["candidate"]["qualification"]["qualified"] = True
        with self.assertRaisesRegex(checker.StatusError, "Stage C window"):
            checker.validate_status(data, ROOT)

        data = self.valid_data()
        data["release"]["stable_target"]["tagged"] = True
        with self.assertRaisesRegex(checker.StatusError, "cannot be true"):
            checker.validate_status(data, ROOT)

        data = self.valid_data()
        data["support_matrix"]["current"]["covers_latest_candidate"] = False
        with self.assertRaisesRegex(checker.StatusError, "covers_latest_candidate"):
            checker.validate_status(data, ROOT)

    def test_validation_requires_and_checks_frozen_release_branch(self):
        data = self.valid_data()
        del data["frozen_release_branch"]
        with self.assertRaisesRegex(
            checker.StatusError, "missing key\\(s\\): frozen_release_branch"
        ):
            checker.validate_status(data, ROOT)

        data = self.valid_data()
        del data["frozen_release_branch"]["note"]
        with self.assertRaisesRegex(checker.StatusError, "missing key\\(s\\): note"):
            checker.validate_status(data, ROOT)

        data = self.valid_data()
        data["frozen_release_branch"]["name"] = "release/v0.4"
        with self.assertRaisesRegex(
            checker.StatusError, "expected release/<major>.<minor>"
        ):
            checker.validate_status(data, ROOT)

        data = self.valid_data()
        data["frozen_release_branch"]["name"] = "release/0.5"
        with self.assertRaisesRegex(
            checker.StatusError, "must match release.stable_target.version"
        ):
            checker.validate_status(data, ROOT)

        data = self.valid_data()
        data["frozen_release_branch"]["cut"] = "no"
        with self.assertRaisesRegex(checker.StatusError, "expected true or false"):
            checker.validate_status(data, ROOT)

        data = self.valid_data()
        data["frozen_release_branch"]["cut_from"] = "line one\nline two"
        with self.assertRaisesRegex(checker.StatusError, "single line"):
            checker.validate_status(data, ROOT)

        data = self.valid_data()
        data["frozen_release_branch"]["note"] = "x" * (
            checker.MAX_TABLE_CELL_CHARS + 1
        )
        with self.assertRaisesRegex(checker.StatusError, "maximum is 500"):
            checker.validate_status(data, ROOT)

    def test_validation_rejects_consumer_and_matrix_mismatches(self):
        data = self.valid_data()
        data["consumers"] = [
            item for item in data["consumers"] if item["path"] != "README.md"
        ]
        with self.assertRaisesRegex(checker.StatusError, "missing consumers"):
            checker.validate_status(data, ROOT)

        data = self.valid_data()
        data["release"]["candidate"]["tag_commit_short"] = "deadbeef"
        with self.assertRaisesRegex(checker.StatusError, "prefix of tag_commit"):
            checker.validate_status(data, ROOT)

        data = self.valid_data()
        data["support_matrix"]["current"]["path"] = "docs/release/missing.md"
        with self.assertRaisesRegex(checker.StatusError, "does not exist"):
            checker.validate_status(data, ROOT)

    def test_validation_rejects_path_traversal(self):
        cases = [
            ("support_matrix.current.path", "../outside.md"),
            ("support_matrix.current.path", "/tmp/outside.md"),
            ("support_matrix.current.path", "C:/outside.md"),
            ("support_matrix.current.path", "docs\\releases\\matrix.md"),
            (
                "support_matrix.historical.0.path",
                "docs/release/../release/v0.4.0-rc.8-support-matrix.md",
            ),
            ("consumers.0.path", "../README.md"),
        ]
        for dotted, value in cases:
            with self.subTest(field=dotted, value=value):
                data = self.valid_data()
                self.set_field(data, dotted, value)
                with self.assertRaisesRegex(
                    checker.StatusError, "repository-relative"
                ):
                    checker.validate_status(data, ROOT)

    def test_write_then_check_renders_expected_facts(self):
        self.make_repo()

        write = self.run_checker("--write", "--root", str(self.dir))
        self.assertEqual(write.returncode, 0, write.stderr)
        self.assertIn("wrote 7 generated block(s)", write.stdout)

        check = self.run_checker("--check", "--root", str(self.dir))
        self.assertEqual(check.returncode, 0, check.stderr)

        readme = (self.dir / "README.md").read_text(encoding="utf-8")
        self.assertIn("sudo INSTALL_CHV_VERSION=0.4.0-rc.23 bash -s", readme)
        self.assertNotIn("INSTALL_CHV_VERSION=v0.4.0-rc.23", readme)
        self.assertIn("v0.4.0-rc.23 support matrix", readme)
        self.assertIn("rc.20 and rc.21 are blocked", readme)

        status_page = (self.dir / "docs/release/current-status.md").read_text(
            encoding="utf-8"
        )
        self.assertIn("e057da25953f80c39783d9d1cd93594e56cc7300", status_page)
        self.assertIn("--version 0.4.0-rc.23", status_page)
        self.assertNotIn("--version v0.4.0-rc.23", status_page)
        self.assertIn("opened 2026-12-18T15:00:19Z", status_page)
        self.assertIn("**open**", status_page)
        self.assertIn(
            "| Frozen release branch | **Cut.** Policy (#1046) adopted: "
            "`release/0.4` was cut from the prepared `v0.4.0-rc.20` "
            "candidate commit `6ed50f1b`; rc.21 tag commit `6e65a14b` "
            "adds only #1098 and release documentation, and rc.22 tag commit "
            "`a353b5ea` adds the #1096/#1095 corrective backports and corrected "
            "changelog, while rc.23 tag commit `e057da25` adds #1104 and the "
            "#1100 qualification-harness corrections via #1105 plus the "
            "corrected changelog",
            status_page,
        )
        status_lines = status_page.splitlines()
        ordered_rows = [
            "| Candidate qualified? |",
            "| Frozen release branch |",
            "| Current support matrix |",
        ]
        positions = [
            next(
                idx
                for idx, line in enumerate(status_lines)
                if line.startswith(row_prefix)
            )
            for row_prefix in ordered_rows
        ]
        self.assertEqual(positions, sorted(positions))

        deployment = (
            self.dir / "docs/DEPLOYMENT-ARCHITECTURE.md"
        ).read_text(encoding="utf-8")
        self.assertIn("| Multi-host | [CODE-SUPPORTED, UNQUALIFIED] |", deployment)
        self.assertIn("| Volvisor | [DESIGN-ONLY] |", deployment)
        self.assertIn("No current candidate is qualified", deployment)
        self.assertIn("release/history.md", deployment)

    def test_check_fails_when_consumer_disagrees_with_source(self):
        self.make_repo()
        self.assertEqual(
            self.run_checker("--write", "--root", str(self.dir)).returncode, 0
        )
        readme_path = self.dir / "README.md"
        readme = readme_path.read_text(encoding="utf-8")
        readme_path.write_text(
            readme.replace("Last stable release documented: `v0.3.0`", "v0.2.0"),
            encoding="utf-8",
        )

        result = self.run_checker("--check", "--root", str(self.dir))

        self.assertEqual(result.returncode, 1)
        self.assertIn("is out of date with docs/release/status.yaml", result.stderr)
        self.assertIn("--write", result.stderr)

    def test_check_fails_for_drift_in_every_consumer_document(self):
        cases = [
            (
                "README.md",
                "Last stable release documented: `v0.3.0`",
                "Last stable release documented: `v0.2.0`",
                "readme-status-table",
            ),
            (
                "docs/release/current-status.md",
                "**No.** v0.4.0-rc.23 is cut and published",
                "**Yes.** v0.4.0-rc.23 is cut and published",
                "current-status-at-a-glance",
            ),
            (
                "docs/DEPLOYMENT-ARCHITECTURE.md",
                "| Volvisor | [DESIGN-ONLY] |",
                "| Volvisor | [CODE-SUPPORTED, UNQUALIFIED] |",
                "deployment-supported-envelope",
            ),
        ]
        for relative, old, new, block in cases:
            with self.subTest(consumer=relative):
                self.make_repo()
                self.assertEqual(
                    self.run_checker("--write", "--root", str(self.dir)).returncode,
                    0,
                )
                path = self.dir / relative
                contents = path.read_text(encoding="utf-8")
                self.assertIn(old, contents)
                path.write_text(contents.replace(old, new, 1), encoding="utf-8")

                result = self.run_checker("--check", "--root", str(self.dir))

                self.assertEqual(result.returncode, 1)
                self.assertIn(
                    f"generated block {block!r} is out of date", result.stderr
                )

    def test_check_fails_after_source_change_until_rewrite(self):
        self.make_repo()
        self.assertEqual(
            self.run_checker("--write", "--root", str(self.dir)).returncode, 0
        )
        status_path = self.dir / "docs/release/status.yaml"
        status_text = status_path.read_text(encoding="utf-8")
        status_path.write_text(
            status_text.replace(
                "it predates the binary-served Web UI and the proxy-only nginx TLS edge shape",
                "it predates the binary-served Web UI",
            ),
            encoding="utf-8",
        )

        stale = self.run_checker("--check", "--root", str(self.dir))
        self.assertEqual(stale.returncode, 1)
        self.assertIn("readme-pin-note", stale.stderr)

        rewrite = self.run_checker("--write", "--root", str(self.dir))
        self.assertEqual(rewrite.returncode, 0, rewrite.stderr)
        fresh = self.run_checker("--check", "--root", str(self.dir))
        self.assertEqual(fresh.returncode, 0, fresh.stderr)

    def test_missing_unlisted_duplicate_and_malformed_markers_fail(self):
        self.make_repo()
        readme_path = self.dir / "README.md"
        original = readme_path.read_text(encoding="utf-8")
        readme_path.write_text(
            original.replace(markers("readme-install-pin"), ""),
            encoding="utf-8",
        )
        result = self.run_checker("--check", "--root", str(self.dir))
        self.assertEqual(result.returncode, 1)
        self.assertIn("missing generated block 'readme-install-pin'", result.stderr)

        readme_path.write_text(
            original.replace(
                "<!-- END GENERATED: readme-status-table -->\n", "", 1
            ),
            encoding="utf-8",
        )
        result = self.run_checker("--check", "--root", str(self.dir))
        self.assertEqual(result.returncode, 1)
        self.assertIn("is not closed", result.stderr)

        readme_path.write_text(
            original.replace(
                markers("readme-install-pin"),
                markers("readme-install-pin") + markers("readme-install-pin"),
            ),
            encoding="utf-8",
        )
        result = self.run_checker("--check", "--root", str(self.dir))
        self.assertEqual(result.returncode, 1)
        self.assertIn("duplicate generated block 'readme-install-pin'", result.stderr)

        readme_path.write_text(
            original.replace(
                "<!-- BEGIN GENERATED: readme-install-pin -->",
                "<!-- BEGIN GENERATED: deployment-current-status -->",
            ),
            encoding="utf-8",
        )
        result = self.run_checker("--check", "--root", str(self.dir))
        self.assertEqual(result.returncode, 1)
        self.assertIn("does not match BEGIN", result.stderr)

        unlisted_path = self.dir / "docs/release/current-status.md"
        unlisted_path.write_text(
            unlisted_path.read_text(encoding="utf-8")
            + markers("deployment-current-status"),
            encoding="utf-8",
        )
        result = self.run_checker("--check", "--root", str(self.dir))
        self.assertEqual(result.returncode, 1)
        self.assertIn("not listed for this consumer", result.stderr)

    def test_write_requires_markers_to_be_present(self):
        self.make_repo()
        readme_path = self.dir / "README.md"
        readme_path.write_text("# No markers\n", encoding="utf-8")

        result = self.run_checker("--write", "--root", str(self.dir))

        self.assertEqual(result.returncode, 1)
        self.assertIn("missing generated block", result.stderr)

    def test_write_is_atomic_when_a_later_consumer_fails(self):
        self.make_repo()
        self.assertEqual(
            self.run_checker("--write", "--root", str(self.dir)).returncode, 0
        )
        readme_path = self.dir / "README.md"
        readme_before = readme_path.read_text(encoding="utf-8")

        status_path = self.dir / "docs/release/status.yaml"
        status_text = status_path.read_text(encoding="utf-8")
        status_path.write_text(
            status_text.replace("proxy-only nginx shape", "nginx shape"),
            encoding="utf-8",
        )
        second_path = self.dir / "docs/release/current-status.md"
        second_text = second_path.read_text(encoding="utf-8")
        second_path.write_text(
            second_text.replace(
                "<!-- BEGIN GENERATED: current-status-install -->\n", ""
            ).replace(
                "<!-- END GENERATED: current-status-install -->\n", ""
            ),
            encoding="utf-8",
        )

        result = self.run_checker("--write", "--root", str(self.dir))

        self.assertEqual(result.returncode, 1)
        self.assertIn("missing generated block", result.stderr)
        self.assertEqual(readme_path.read_text(encoding="utf-8"), readme_before)

    def test_write_validates_rendered_source_before_writing(self):
        self.make_repo()
        self.assertEqual(
            self.run_checker("--write", "--root", str(self.dir)).returncode, 0
        )
        readme_path = self.dir / "README.md"
        readme_before = readme_path.read_text(encoding="utf-8")
        data = checker.load_status(
            self.dir / "docs/release/status.yaml", self.dir
        )
        data["readme_status"]["deployment"] = "new\nvalue"

        with self.assertRaisesRegex(checker.StatusError, "single line"):
            checker.rewrite_consumers(data, self.dir)
        self.assertEqual(readme_path.read_text(encoding="utf-8"), readme_before)

    def test_write_and_check_reject_json_escaped_u2028_before_writing(self):
        self.make_repo()
        self.assertEqual(
            self.run_checker("--write", "--root", str(self.dir)).returncode, 0
        )
        readme_path = self.dir / "README.md"
        readme_before = readme_path.read_text(encoding="utf-8")
        status_path = self.dir / "docs/release/status.yaml"
        status_text = status_path.read_text(encoding="utf-8")
        old = 'latest_url: "https://github.com/o3kio/chv/releases/latest"'
        new = 'latest_url: "https://github.com/o3kio/chv/releases/latest\\u2028x"'
        self.assertIn(old, status_text)
        status_path.write_text(
            status_text.replace(old, new, 1), encoding="utf-8"
        )

        for flag in ("--write", "--check"):
            with self.subTest(flag=flag):
                result = self.run_checker(flag, "--root", str(self.dir))
                self.assertEqual(result.returncode, 1)
                self.assertIn("must be a single line", result.stderr)
                self.assertEqual(
                    readme_path.read_text(encoding="utf-8"), readme_before
                )

    def test_install_doc_pin_drift_is_detected(self):
        self.make_repo()
        self.assertEqual(
            self.run_checker("--write", "--root", str(self.dir)).returncode, 0
        )
        clean = self.run_checker("--check", "--root", str(self.dir))
        self.assertEqual(clean.returncode, 0, clean.stderr)

        for relative in (
            "docs/install/quickstart.md",
            "docs/install/installer-reference.md",
            "docs/install/upgrade.md",
            "docs/install/channels.md",
            "docs/install/troubleshooting.md",
            "docs/install/from-github-release.md",
        ):
            with self.subTest(doc=relative):
                self.make_repo()
                self.assertEqual(
                    self.run_checker("--write", "--root", str(self.dir)).returncode,
                    0,
                )
                path = self.dir / relative
                contents = path.read_text(encoding="utf-8")
                self.assertIn("0.4.0-rc.23", contents)
                path.write_text(
                    contents.replace("0.4.0-rc.23", "0.4.0-rc.12", 1),
                    encoding="utf-8",
                )

                result = self.run_checker("--check", "--root", str(self.dir))

                self.assertEqual(result.returncode, 1)
                self.assertIn(f"{relative}:", result.stderr)
                self.assertIn("disagrees", result.stderr)

    def test_install_doc_missing_current_pin_is_detected(self):
        for relative in (
            "docs/install/quickstart.md",
            "docs/install/installer-reference.md",
        ):
            with self.subTest(doc=relative):
                self.make_repo()
                self.assertEqual(
                    self.run_checker("--write", "--root", str(self.dir)).returncode,
                    0,
                )
                path = self.dir / relative
                path.write_text(
                    path.read_text(encoding="utf-8").replace("rc.23", "rc.N"),
                    encoding="utf-8",
                )

                result = self.run_checker("--check", "--root", str(self.dir))

                self.assertEqual(result.returncode, 1)
                self.assertIn(f"{relative}: no pin/example references", result.stderr)

    def test_install_doc_handles_other_rc_token_spellings(self):
        self.make_repo()
        self.assertEqual(
            self.run_checker("--write", "--root", str(self.dir)).returncode, 0
        )
        path = self.dir / "docs/install/upgrade.md"
        original = path.read_text(encoding="utf-8")
        for stale in ("0.4.0.rc.12", "0.4.0~rc.12"):
            with self.subTest(stale=stale):
                path.write_text(
                    original + f"\nLegacy example: `{stale}`\n",
                    encoding="utf-8",
                )
                result = self.run_checker("--check", "--root", str(self.dir))
                self.assertEqual(result.returncode, 1)
                self.assertIn(stale, result.stderr)

    def test_install_doc_historical_signing_reference_is_allowed(self):
        self.make_repo()
        self.assertEqual(
            self.run_checker("--write", "--root", str(self.dir)).returncode, 0
        )
        path = self.dir / "docs/install/upgrade.md"
        path.write_text(
            path.read_text(encoding="utf-8")
            + "\nSignatures are published from `v0.4.0-rc.10` onward.\n",
            encoding="utf-8",
        )
        result = self.run_checker("--check", "--root", str(self.dir))
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_all_repository_historical_signing_references_are_allowed(self):
        data = self.valid_data()
        self.assertEqual(checker.check_install_pins(data, ROOT), [])
        found = 0
        for path in sorted((ROOT / "docs" / "install").glob("*.md")):
            for line_no, line in enumerate(
                path.read_text(encoding="utf-8").splitlines(), 1
            ):
                if "v0.4.0-rc.10" in line:
                    found += 1
                    self.assertTrue(
                        checker._is_historical_signing_reference(
                            line, "0.4.0-rc.10"
                        ),
                        f"{path.relative_to(ROOT)}:{line_no}",
                    )
        self.assertGreater(found, 0)
        self.assertFalse(
            checker._is_historical_signing_reference(
                "Design pins v0.4.0-rc.10", "0.4.0-rc.10"
            )
        )
        self.assertTrue(
            checker._is_historical_signing_reference(
                "Signature published for v0.4.0-rc.10", "0.4.0-rc.10"
            )
        )

    def test_install_doc_non_signing_rc10_and_uppercase_stale_pins_fail(self):
        cases = [
            ("Design pins v0.4.0-rc.10", "v0.4.0-rc.10"),
            ("Legacy pin v0.4.0-RC.12", "v0.4.0-RC.12"),
            ("Legacy asset 0.4.0.RC.12", "0.4.0.RC.12"),
        ]
        for line, token in cases:
            with self.subTest(line=line):
                self.make_repo()
                self.assertEqual(
                    self.run_checker("--write", "--root", str(self.dir)).returncode,
                    0,
                )
                path = self.dir / "docs/install/upgrade.md"
                path.write_text(
                    path.read_text(encoding="utf-8") + f"\n{line}\n",
                    encoding="utf-8",
                )
                result = self.run_checker("--check", "--root", str(self.dir))
                self.assertEqual(result.returncode, 1)
                self.assertIn(token, result.stderr)
                self.assertIn("disagrees", result.stderr)

    def test_install_doc_accepts_case_insensitive_current_pin(self):
        self.make_repo()
        self.assertEqual(
            self.run_checker("--write", "--root", str(self.dir)).returncode, 0
        )
        path = self.dir / "docs/install/upgrade.md"
        path.write_text(
            path.read_text(encoding="utf-8")
            + "\nCurrent pin: V0.4.0-RC.23\n",
            encoding="utf-8",
        )
        result = self.run_checker("--check", "--root", str(self.dir))
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_cli_reports_invalid_status_source(self):
        text = STATUS.read_text(encoding="utf-8").replace(
            "schema: 1", "schema: 2", 1
        )
        self.write("docs/release/status.yaml", text)

        result = self.run_module("--check", "--root", str(self.dir))

        self.assertEqual(result.returncode, 1)
        self.assertIn("unsupported schema 2", result.stderr)

    def test_default_mode_is_check(self):
        self.make_repo()
        result = self.run_checker("--root", str(self.dir))
        self.assertEqual(result.returncode, 1)
        self.assertIn("is out of date", result.stderr)


if __name__ == "__main__":
    unittest.main()
