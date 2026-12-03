"""Unit tests for scripts/check-rc-drift.sh.

The script enforces the documented stable gate: between the final release
candidate and HEAD, only docs/ and CHANGELOG.md may differ. These tests build
throwaway git repositories so the real tag topology never matters.
"""

import os
import pathlib
import re
import subprocess
import tempfile
import unittest


ROOT = pathlib.Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts" / "check-rc-drift.sh"


class RcDriftTests(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.repo = pathlib.Path(self._tmp.name)
        self.git("init", "-q", "-b", "main")
        self.git("config", "user.email", "rc-drift@example.invalid")
        self.git("config", "user.name", "RC Drift Test")
        self.git("config", "commit.gpgsign", "false")
        self.git("config", "tag.gpgsign", "false")
        self.write("README.md", "initial\n")
        self.commit("initial")

    def tearDown(self):
        self._tmp.cleanup()

    # -- helpers ---------------------------------------------------------

    def git(self, *args):
        return subprocess.run(
            ["git", "-C", str(self.repo), *args],
            check=True,
            capture_output=True,
            text=True,
        )

    def write(self, relative, contents):
        path = self.repo / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(contents)

    def commit(self, message):
        self.git("add", "-A")
        self.git("commit", "-q", "-m", message)

    def tag(self, name):
        self.git("tag", name)

    def run_script(self, *args, summary=None):
        env = dict(os.environ)
        env.pop("GITHUB_STEP_SUMMARY", None)
        if summary is not None:
            env["GITHUB_STEP_SUMMARY"] = str(summary)
        return subprocess.run(
            [str(SCRIPT), "--repo", str(self.repo), *args],
            capture_output=True,
            text=True,
            env=env,
        )

    # -- tests -----------------------------------------------------------

    def test_docs_only_delta_passes_strict(self):
        self.tag("v0.4.0-rc.1")
        self.write("docs/note.md", "docs only\n")
        self.commit("docs only")
        result = self.run_script("--strict")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("OK", result.stdout)

    def test_changelog_is_allowlisted(self):
        self.tag("v0.4.0-rc.1")
        self.write("CHANGELOG.md", "entry\n")
        self.commit("changelog entry")
        result = self.run_script("--strict")
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_product_change_fails_strict(self):
        self.tag("v0.4.0-rc.1")
        self.write("crates/chv-core/src/lib.rs", "fn main() {}\n")
        self.commit("product change")
        result = self.run_script("--strict")
        self.assertEqual(result.returncode, 1)
        self.assertIn("crates/chv-core/src/lib.rs", result.stderr)
        self.assertIn("non-documentation", result.stderr)

    def test_product_change_is_advisory_without_strict(self):
        self.tag("v0.4.0-rc.1")
        self.write("scripts/release.sh", "#!/bin/sh\n")
        self.commit("release engineering change")
        result = self.run_script()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("advisory mode", result.stderr)

    def test_extra_allow_regex(self):
        self.tag("v0.4.0-rc.1")
        self.write("ui/package.json", "{}\n")
        self.commit("allowed ui file")
        result = self.run_script("--strict", "--allow", r"^ui/package\.json$")
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_extra_allow_matches_whole_paths_only(self):
        # `--allow docs` must not allowlist `crates/docs.rs` (substring match).
        self.tag("v0.4.0-rc.1")
        self.write("crates/docs.rs", "fn docs() {}\n")
        self.commit("product file with docs in the name")
        result = self.run_script("--strict", "--allow", "docs")
        self.assertEqual(result.returncode, 1)
        self.assertIn("crates/docs.rs", result.stderr)

    def test_empty_allow_regex_is_rejected(self):
        # `--allow "$VAR"` with VAR unset is the realistic way to get here.
        # The value is wrapped as ^(...)$, so an empty one would match nothing
        # rather than everything; the error exists to fail early and clearly.
        self.tag("v0.4.0-rc.1")
        self.write("crates/product.rs", "product\n")
        self.commit("product change")
        result = self.run_script("--strict", "--allow", "")
        self.assertEqual(result.returncode, 2, result.stdout)
        self.assertIn("non-empty", result.stderr)

    def test_extra_allow_with_escaped_dollar(self):
        # A path ending in '$' needs `\$` in the regex; stripping the trailing
        # '$' there would leave a dangling backslash and an uncompilable regex.
        self.tag("v0.4.0-rc.1")
        self.write("weird$", "x\n")
        self.commit("file ending in a dollar sign")
        result = self.run_script("--strict", "--allow", r"weird\$")
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_no_rc_tag_skips(self):
        self.write("crates/x.rs", "x\n")
        self.commit("product change without an RC tag")
        result = self.run_script("--strict")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("no release-candidate tag found", result.stdout)

    def test_base_prefix_picks_highest_rc(self):
        self.tag("v0.4.0-rc.1")
        self.write("src/product.rs", "product\n")
        self.commit("product included in rc.2")
        self.tag("v0.4.0-rc.2")
        self.write("docs/after.md", "docs\n")
        self.commit("docs after rc.2")
        result = self.run_script("--base-prefix", "v0.4.0", "--strict")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("v0.4.0-rc.2", result.stdout)

    def test_base_prefix_orders_rc_numbers_numerically(self):
        # rc.10 must win over rc.9; a lexicographic sort would pick rc.9 and
        # report rc.10's product changes as drift.
        self.tag("v0.4.0-rc.9")
        self.write("crates/product.rs", "product\n")
        self.commit("product included in rc.10")
        self.tag("v0.4.0-rc.10")
        self.write("docs/after.md", "docs\n")
        self.commit("docs after rc.10")
        result = self.run_script("--base-prefix", "v0.4.0", "--strict")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("v0.4.0-rc.10", result.stdout)

    def test_deleted_product_file_is_drift(self):
        self.write("crates/product.rs", "product\n")
        self.commit("product file")
        self.tag("v0.4.0-rc.1")
        self.git("rm", "-q", "crates/product.rs")
        self.commit("delete product code")
        result = self.run_script("--strict")
        self.assertEqual(result.returncode, 1)
        self.assertIn("crates/product.rs", result.stderr)

    def test_base_not_on_the_head_lineage_still_reports_drift(self):
        # Two-dot comparison: an RC cut on an unmerged side branch contains
        # product code the stable tree lacks. A merge-base (three-dot) diff
        # would hide that and pass.
        self.write("crates/base.rs", "base\n")
        self.commit("shared base")
        self.git("checkout", "-q", "-b", "rc-branch")
        self.write("crates/only-in-rc.rs", "rc\n")
        self.commit("product only on the rc branch")
        self.tag("v0.4.0-rc.1")
        self.git("checkout", "-q", "main")
        self.write("docs/stable.md", "docs\n")
        self.commit("docs-only stable prep")
        result = self.run_script(
            "--base", "v0.4.0-rc.1", "--head", "main", "--strict"
        )
        self.assertEqual(result.returncode, 1)
        self.assertIn("crates/only-in-rc.rs", result.stderr)

    def test_default_base_ignores_stable_tags(self):
        self.tag("v0.4.0-rc.1")
        self.write("crates/product.rs", "product\n")
        self.commit("product after rc.1")
        self.tag("v0.4.0")
        self.write("docs/after.md", "docs\n")
        self.commit("docs after the stable tag")
        result = self.run_script("--strict")
        self.assertEqual(result.returncode, 1)
        self.assertIn("v0.4.0-rc.1", result.stdout)

    def test_annotated_head_tag_is_peeled_for_display(self):
        self.tag("v0.4.0-rc.1")
        self.write("docs/note.md", "docs\n")
        self.commit("docs only")
        self.git("tag", "-a", "v0.4.0", "-m", "stable")
        head = self.git("rev-parse", "--short", "HEAD").stdout.strip()
        result = self.run_script("--head", "v0.4.0", "--strict")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(f"v0.4.0 ({head})", result.stdout)

    def test_repo_without_git_is_repository_error(self):
        with tempfile.TemporaryDirectory() as plain:
            result = subprocess.run(
                [str(SCRIPT), "--repo", plain, "--strict"],
                capture_output=True,
                text=True,
                env={**os.environ, "GITHUB_STEP_SUMMARY": ""},
            )
        self.assertEqual(result.returncode, 2)
        self.assertIn("not a git checkout", result.stderr)

    def test_non_ascii_docs_path_is_allowlisted(self):
        # git C-quotes non-ASCII paths by default, which would look like drift.
        self.tag("v0.4.0-rc.1")
        self.write("docs/café.md", "docs\n")
        self.commit("non-ascii docs path")
        result = self.run_script("--strict")
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_replace_refs_cannot_hide_drift(self):
        # `git replace` rewrites history for diffing; the gate must see the
        # real objects or a local pre-tag check could pass on a false tree.
        self.tag("v0.4.0-rc.1")
        self.write("crates/product.rs", "product\n")
        self.commit("product change")
        head = self.git("rev-parse", "HEAD").stdout.strip()
        self.git("replace", head, "v0.4.0-rc.1")
        result = self.run_script("--strict")
        self.assertEqual(result.returncode, 1)
        self.assertIn("crates/product.rs", result.stderr)

    def test_missing_base_is_repository_error(self):
        result = self.run_script("--base", "v9.9.9-rc.9", "--strict")
        self.assertEqual(result.returncode, 2)
        self.assertIn("cannot resolve RC tag", result.stderr)

    def test_base_and_base_prefix_are_mutually_exclusive(self):
        result = self.run_script(
            "--base", "v0.4.0-rc.1", "--base-prefix", "v0.4.0"
        )
        self.assertEqual(result.returncode, 2)
        self.assertIn("mutually exclusive", result.stderr)

    def test_help_exits_zero(self):
        result = self.run_script("--help")
        self.assertEqual(result.returncode, 0)
        self.assertIn("Usage", result.stdout)

    def test_require_base_errors_without_an_rc(self):
        self.write("crates/x.rs", "x\n")
        self.commit("product change without an RC tag")
        result = self.run_script(
            "--base-prefix", "v0.4.0", "--require-base", "--strict"
        )
        self.assertEqual(result.returncode, 2)
        self.assertIn("no release-candidate tag found", result.stderr)

    def test_require_base_passes_when_an_rc_exists(self):
        self.tag("v0.4.0-rc.1")
        self.write("docs/after.md", "docs\n")
        self.commit("docs after rc.1")
        result = self.run_script(
            "--base-prefix", "v0.4.0", "--require-base", "--strict"
        )
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_product_renamed_into_docs_is_still_drift(self):
        # Rename detection must not hide product code moved under docs/.
        self.write("crates/chv-core/src/lib.rs", "fn main() {}\n")
        self.write("docs/keep.md", "keep\n")
        self.commit("product file")
        self.tag("v0.4.0-rc.1")
        self.git("mv", "crates/chv-core/src/lib.rs", "docs/lib.rs")
        self.commit("move product code under docs")
        result = self.run_script("--strict")
        self.assertEqual(result.returncode, 1)
        self.assertIn("crates/chv-core/src/lib.rs", result.stderr)

    def test_step_summary_lists_drift(self):
        self.tag("v0.4.0-rc.1")
        self.write("cmd/chv-agent/src/main.rs", "fn main() {}\n")
        self.commit("product change")
        summary = self.repo / "summary.md"
        result = self.run_script("--strict", summary=summary)
        self.assertEqual(result.returncode, 1)
        text = summary.read_text()
        self.assertIn("## RC drift check", text)
        self.assertIn("Offending paths", text)
        self.assertIn("cmd/chv-agent/src/main.rs", text)


class RcDriftWiringTests(unittest.TestCase):
    """The gate only matters if the release workflow actually runs it."""

    def setUp(self):
        self.release = (ROOT / ".github" / "workflows" / "release.yml").read_text()
        self.ci = (ROOT / ".github" / "workflows" / "ci.yml").read_text()

    def test_release_workflow_runs_the_gate_strictly(self):
        step = self.release.split("Final-RC drift gate", 1)[1].split(
            "\n      - name:", 1
        )[0]
        self.assertIn("./scripts/check-rc-drift.sh", step)
        self.assertIn("--require-base", step)
        # A drift failure must fail the job, not warn.
        self.assertNotIn("continue-on-error", step)
        self.assertNotIn("|| true", step)
        self.assertIn("steps.version.outputs.should_release == 'true'", step)
        # Stable tags only: an RC must not be compared against itself.
        self.assertIn("steps.version.outputs.is_prerelease == 'false'", step)
        self.assertTrue(step.rstrip().endswith("--strict"))
        # A tree without the gate (pre-gate tag, or the gate deleted in the
        # stable-prep commit) must fail, never skip silently.
        self.assertIn("[ ! -f ./scripts/check-rc-drift.sh ]", step)
        self.assertIn("check-rc-drift.sh in its tree", step)
        self.assertIn("exit 1", step)

    def test_release_checkout_has_full_history(self):
        # The gate resolves the highest rc.N tag and diffs against it.
        build_job = re.split(r"(?m)^  build:\s*$", self.release, 1)[1]
        build_job = re.split(r"(?m)^  package:", build_job, 1)[0]
        self.assertIn("fetch-depth: 0", build_job)

    def test_release_and_ci_check_out_the_tag_under_test(self):
        # workflow_dispatch could otherwise check out (and publish) a branch.
        build_job = re.split(r"(?m)^  build:\s*$", self.release, 1)[1]
        build_job = re.split(r"(?m)^  package:", build_job, 1)[0]
        self.assertIn("ref: ${{ inputs.version || github.ref }}", build_job)
        self.assertIn("Checkout matches release tag", build_job)
        # Every checkout site, not just one: the called quality workflow must
        # gate the same tree, and sign/release/publish must package the same
        # one. Counts pin per-site coverage against a later edit.
        self.assertEqual(
            self.release.count("ref: ${{ inputs.version || github.ref }}"), 8
        )
        # 7 checkout sites plus the `ci:` call input; a new checkout must add
        # a ref: or this count goes stale.
        self.assertEqual(
            self.release.count("uses: actions/checkout@"), 7, "add a ref: per checkout"
        )
        # CI has 8 checkout sites after the Documentation links job.
        self.assertEqual(self.ci.count("ref: ${{ inputs.ref || github.ref }}"), 8)
        self.assertEqual(
            self.ci.count("uses: actions/checkout@"), 8, "add a ref: per checkout"
        )

    def test_workflow_yaml_has_no_duplicate_keys(self):
        # `yaml.safe_load` silently keeps the last duplicate key (a duplicated
        # `with:` block once hid a checkout `ref:`), so check explicitly.
        try:
            import yaml
        except ImportError:
            # Losing this guard silently would defeat the point; CI installs
            # PyYAML in the step that runs this file, so a miss there is a
            # failure, not a skip.
            if os.environ.get("CI"):
                raise AssertionError(
                    "PyYAML is required to verify workflow files have no "
                    "duplicate keys"
                ) from None
            self.skipTest("PyYAML not installed")

        class UniqueKeyLoader(yaml.SafeLoader):
            pass

        def construct_mapping(loader, node, deep=False):
            seen = set()
            for key_node, _ in node.value:
                key = loader.construct_object(key_node, deep=deep)
                if key in seen:
                    raise AssertionError(
                        f"duplicate key {key!r} at line {key_node.start_mark.line + 1}"
                    )
                seen.add(key)
            return yaml.SafeLoader.construct_mapping(loader, node, deep=deep)

        UniqueKeyLoader.add_constructor(
            yaml.resolver.BaseResolver.DEFAULT_MAPPING_TAG, construct_mapping
        )
        workflows = (ROOT / ".github" / "workflows").glob("*.yml")
        for path in workflows:
            with self.subTest(workflow=path.name):
                yaml.load(path.read_text(), Loader=UniqueKeyLoader)

    def test_ci_runs_the_script_unit_tests(self):
        step = self.ci.split("Release guard script tests", 1)[1].split(
            "\n      - name:", 1
        )[0]
        self.assertIn("tests/test_check_rc_drift.py", step)
        # Guard against an emptied module reporting "Ran 0 tests ... OK".
        self.assertIn("Ran [1-9]", step)

    def test_make_target_matches_the_release_invocation(self):
        # A local run that silently skips (no rc tag) would be a false pass.
        makefile = (ROOT / "Makefile").read_text()
        target = makefile.split("check-rc-drift:", 1)[1].split("\n\n", 1)[0]
        self.assertIn("check-rc-drift.sh", target)
        self.assertIn("--base-prefix", target)
        self.assertIn("--require-base", target)
        self.assertIn("--strict", target)


if __name__ == "__main__":
    unittest.main()
