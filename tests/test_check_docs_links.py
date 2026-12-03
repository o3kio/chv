"""Unit tests for scripts/check-docs-links.py.

The checker guards repository-relative links and heading anchors in the
install documentation surface. These tests build throwaway Markdown trees so
the real docs never need to change to exercise a failure mode.
"""

import pathlib
import subprocess
import sys
import tempfile
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts" / "check-docs-links.py"


class DocsLinkTests(unittest.TestCase):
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

    def run_checker(self, *paths):
        return subprocess.run(
            [sys.executable, "-B", str(SCRIPT), *map(str, paths)],
            capture_output=True,
            text=True,
        )

    def test_valid_relative_links_and_anchors_pass(self):
        self.write("docs/other.md", "# Target heading\n\nText.\n")
        page = self.write(
            "docs/page.md",
            "\n".join(
                [
                    "# Page",
                    "",
                    "[sibling](other.md#target-heading)",
                    "[top](#page)",
                    "[external](https://example.invalid/x)",
                    "",
                ]
            ),
        )

        result = self.run_checker(page)

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("OK", result.stdout)

    def test_missing_relative_file_fails(self):
        page = self.write("docs/page.md", "# Page\n\n[gone](missing.md)\n")

        result = self.run_checker(page)

        self.assertEqual(result.returncode, 1)
        self.assertIn("link target does not exist", result.stderr)
        self.assertIn("missing.md", result.stderr)

    def test_missing_anchor_fails(self):
        self.write("docs/target.md", "# Present\n")
        page = self.write("docs/page.md", "# Page\n\n[bad](target.md#absent)\n")

        result = self.run_checker(page)

        self.assertEqual(result.returncode, 1)
        self.assertIn("missing anchor #absent", result.stderr)

    def test_duplicate_headings_use_github_suffixes(self):
        target = self.write("docs/target.md", "# Repeat\n\n# Repeat\n")
        page = self.write(
            "docs/page.md",
            "# Page\n\n[first](target.md#repeat)\n[second](target.md#repeat-1)\n",
        )

        result = self.run_checker(page, target)

        self.assertEqual(result.returncode, 0, result.stderr)

    def test_links_inside_code_are_ignored(self):
        page = self.write(
            "docs/page.md",
            "\n".join(
                [
                    "# Page",
                    "",
                    "Inline `[ignored](missing.md)` stays literal.",
                    "",
                    "```markdown",
                    "[also ignored](missing.md)",
                    "```",
                    "",
                ]
            ),
        )

        result = self.run_checker(page)

        self.assertEqual(result.returncode, 0, result.stderr)

    def test_directory_input_is_recursive(self):
        self.write("docs/a/page.md", "# A\n\n[ok](../b/other.md)\n")
        other = self.write("docs/b/other.md", "# Other\n")

        result = self.run_checker(self.dir / "docs")

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("2 files", result.stdout)
        self.assertTrue(other.exists())

    def test_repository_install_docs_are_clean(self):
        result = self.run_checker()

        self.assertEqual(result.returncode, 0, result.stderr)


if __name__ == "__main__":
    unittest.main()
