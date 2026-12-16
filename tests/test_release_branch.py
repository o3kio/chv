"""Tests for the frozen-release-branch policy (#1046).

Covers scripts/release/check-release-branch.sh and cut-release-branch.sh, the
release-branch targeting added to scripts/check-rc-drift.sh, and the workflow /
documentation wiring that keeps RC and stable tags on release/<major>.<minor>
instead of main. Every git fixture is a throwaway repository.
"""

import os
import pathlib
import re
import subprocess
import tempfile
import unittest


ROOT = pathlib.Path(__file__).resolve().parents[1]
CHECK_BRANCH = ROOT / "scripts" / "release" / "check-release-branch.sh"
CUT_BRANCH = ROOT / "scripts" / "release" / "cut-release-branch.sh"
DRIFT = ROOT / "scripts" / "check-rc-drift.sh"


class ReleaseBranchFixture(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.repo = pathlib.Path(self._tmp.name) / "repo"
        self.repo.mkdir()
        self.git("init", "-q", "-b", "main")
        self.git("config", "user.email", "release-branch@example.invalid")
        self.git("config", "user.name", "Release Branch Test")
        self.git("config", "commit.gpgsign", "false")
        self.git("config", "tag.gpgsign", "false")
        self.write("VERSION", "0.4.0\n")
        self.write("README.md", "initial\n")
        self.commit("initial")

    def tearDown(self):
        self._tmp.cleanup()

    def git(self, *args, repo=None):
        return subprocess.run(
            ["git", "-C", str(repo or self.repo), *args],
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

    def run_helper(self, script, *args):
        if script == CHECK_BRANCH:
            # `name` needs no repository; `check` takes --repo after the
            # subcommand.
            if args and args[0] == "name":
                command = [str(script), *args]
            else:
                command = [str(script), args[0], "--repo", str(self.repo), *args[1:]]
        else:
            command = [str(script), "--repo", str(self.repo), *args]
        return subprocess.run(command, capture_output=True, text=True)

    def run_drift(self, *args):
        env = dict(os.environ)
        env.pop("GITHUB_STEP_SUMMARY", None)
        return subprocess.run(
            [str(DRIFT), "--repo", str(self.repo), *args],
            capture_output=True,
            text=True,
            env=env,
        )


class CheckReleaseBranchTests(ReleaseBranchFixture):
    def test_name_derives_release_major_minor(self):
        cases = {
            "v0.4.0": "release/0.4",
            "v0.4.0-rc.20": "release/0.4",
            "0.4.0": "release/0.4",
            "0.4.0-rc.1": "release/0.4",
            "v1.12.3": "release/1.12",
        }
        for value, expected in cases.items():
            with self.subTest(value=value):
                result = self.run_helper(CHECK_BRANCH, "name", value)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stdout.strip(), expected)

    def test_name_rejects_partial_or_malformed_versions(self):
        for value in ("v0.4", "v0.4.0foo", "nope", "release/0.4"):
            with self.subTest(value=value):
                result = self.run_helper(CHECK_BRANCH, "name", value)
                self.assertEqual(result.returncode, 2)
                self.assertIn("cannot derive release branch", result.stderr)

    def test_check_passes_for_head_on_local_release_branch(self):
        self.git("switch", "-q", "-c", "release/0.4")
        self.write("docs/release-note.md", "candidate\n")
        self.commit("candidate commit")
        result = self.run_helper(
            CHECK_BRANCH,
            "check",
            "--version",
            "v0.4.0-rc.20",
            "--head",
            "HEAD",
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("release/0.4", result.stdout)
        self.assertIn("contained", result.stdout)

    def test_check_accepts_remote_tracking_release_branch(self):
        self.git("switch", "-q", "-c", "release/0.4")
        commit = self.git("rev-parse", "HEAD").stdout.strip()
        self.git("switch", "-q", "main")
        self.git("update-ref", "refs/remotes/origin/release/0.4", commit)
        self.git("branch", "-D", "release/0.4")
        result = self.run_helper(
            CHECK_BRANCH,
            "check",
            "--version",
            "v0.4.0-rc.20",
            "--head",
            commit,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("refs/remotes/origin/release/0.4", result.stdout)

    def test_explicit_remote_prefers_remote_tracking_over_local(self):
        initial = self.git("rev-parse", "HEAD").stdout.strip()
        self.write("docs/candidate.md", "candidate\n")
        self.commit("candidate commit")
        candidate = self.git("rev-parse", "HEAD").stdout.strip()
        # Local branch is fresh and contains the candidate; remote-tracking is
        # stale at the initial commit.
        self.git("branch", "release/0.4", candidate)
        self.git("update-ref", "refs/remotes/origin/release/0.4", initial)
        local = self.run_helper(
            CHECK_BRANCH,
            "check",
            "--version",
            "v0.4.0-rc.20",
            "--head",
            candidate,
        )
        self.assertEqual(local.returncode, 0, local.stderr)
        self.assertIn("refs/heads/release/0.4", local.stdout)
        remote = self.run_helper(
            CHECK_BRANCH,
            "check",
            "--version",
            "v0.4.0-rc.20",
            "--head",
            candidate,
            "--remote",
            "origin",
        )
        self.assertEqual(remote.returncode, 1)
        self.assertIn("refs/remotes/origin/release/0.4", remote.stderr)
        self.assertNotIn("refs/heads/release/0.4", remote.stderr)

    def test_explicit_remote_uses_fresh_remote_tracking_over_stale_local(self):
        initial = self.git("rev-parse", "HEAD").stdout.strip()
        # Local branch is stale at initial; remote-tracking is refreshed to
        # include the candidate commit.
        self.git("branch", "release/0.4", initial)
        self.write("docs/candidate.md", "candidate\n")
        self.commit("candidate commit")
        candidate = self.git("rev-parse", "HEAD").stdout.strip()
        self.git("update-ref", "refs/remotes/origin/release/0.4", candidate)
        local = self.run_helper(
            CHECK_BRANCH,
            "check",
            "--version",
            "v0.4.0-rc.20",
            "--head",
            candidate,
        )
        self.assertEqual(local.returncode, 1)
        self.assertIn("refs/heads/release/0.4", local.stderr)
        remote = self.run_helper(
            CHECK_BRANCH,
            "check",
            "--version",
            "v0.4.0-rc.20",
            "--head",
            candidate,
            "--remote",
            "origin",
        )
        self.assertEqual(remote.returncode, 0, remote.stderr)
        self.assertIn("refs/remotes/origin/release/0.4", remote.stdout)

    def test_check_rejects_head_not_contained_in_release_branch(self):
        self.git("branch", "release/0.4")
        self.git("switch", "-q", "main")
        self.write("crates/chv-core/src/lib.rs", "fn main() {}\n")
        self.commit("product work on main")
        result = self.run_helper(
            CHECK_BRANCH,
            "check",
            "--version",
            "v0.4.0-rc.20",
            "--head",
            "main",
        )
        self.assertEqual(result.returncode, 1)
        self.assertIn("not contained in release branch release/0.4", result.stderr)
        self.assertIn("not a release source", result.stderr)

    def test_check_missing_release_branch_is_repository_error(self):
        result = self.run_helper(
            CHECK_BRANCH,
            "check",
            "--version",
            "v0.4.0-rc.20",
            "--head",
            "HEAD",
        )
        self.assertEqual(result.returncode, 2)
        self.assertIn("release branch 'release/0.4' not found", result.stderr)
        self.assertIn("cut-release-branch.sh", result.stderr)

    def test_check_rejects_mismatched_explicit_branch(self):
        self.git("branch", "release/0.4")
        result = self.run_helper(
            CHECK_BRANCH,
            "check",
            "--version",
            "v0.5.0-rc.1",
            "--head",
            "HEAD",
            "--branch",
            "release/0.4",
        )
        self.assertEqual(result.returncode, 2)
        self.assertIn("does not match version", result.stderr)


class CutReleaseBranchTests(ReleaseBranchFixture):
    def test_dry_run_reports_without_creating_branch(self):
        result = self.run_helper(CUT_BRANCH, "--from", "HEAD", "--dry-run")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("would create release/0.4", result.stdout)
        self.assertNotEqual(
            subprocess.run(
                ["git", "-C", str(self.repo), "show-ref", "--verify", "--quiet",
                 "refs/heads/release/0.4"],
                check=False,
            ).returncode,
            0,
        )

    def test_creates_branch_at_candidate_and_refuses_to_move_it(self):
        candidate = self.git("rev-parse", "HEAD").stdout.strip()
        result = self.run_helper(CUT_BRANCH, "--from", candidate)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("created release/0.4", result.stdout)
        self.assertEqual(
            self.git("rev-parse", "release/0.4").stdout.strip(), candidate
        )
        # Re-running at the same commit is idempotent.
        same = self.run_helper(CUT_BRANCH, "--from", candidate)
        self.assertEqual(same.returncode, 0, same.stderr)
        self.assertIn("already exists", same.stdout)
        # A different candidate must not move an existing frozen branch.
        self.write("docs/later.md", "later\n")
        self.commit("later commit")
        moved = self.run_helper(CUT_BRANCH, "--from", "HEAD")
        self.assertEqual(moved.returncode, 1)
        self.assertIn("refusing to move it", moved.stderr)
        self.assertEqual(
            self.git("rev-parse", "release/0.4").stdout.strip(), candidate
        )

    def test_push_publishes_branch_to_remote(self):
        remote = pathlib.Path(self._tmp.name) / "remote.git"
        self.git("init", "--bare", "-q", str(remote), repo=self.repo)
        self.git("remote", "add", "origin", str(remote))
        candidate = self.git("rev-parse", "HEAD").stdout.strip()
        result = self.run_helper(
            CUT_BRANCH, "--from", candidate, "--push", "--remote", "origin"
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("pushed release/0.4", result.stdout)
        self.assertEqual(
            self.git(
                "rev-parse", "refs/heads/release/0.4", repo=remote
            ).stdout.strip(),
            candidate,
        )

    def test_refuses_to_move_pre_existing_remote_branch_without_local_branch(self):
        remote = pathlib.Path(self._tmp.name) / "remote.git"
        self.git("init", "--bare", "-q", str(remote), repo=self.repo)
        self.git("remote", "add", "origin", str(remote))
        initial = self.git("rev-parse", "HEAD").stdout.strip()
        # The remote already has the release branch at the initial commit,
        # while this clone has no local release/0.4 branch.
        self.git("push", "-q", "origin", f"{initial}:refs/heads/release/0.4")
        self.write("docs/later.md", "later candidate\n")
        self.commit("later candidate")
        later = self.git("rev-parse", "HEAD").stdout.strip()
        for extra in ((), ("--dry-run",), ("--push",)):
            with self.subTest(extra=extra or ("no-options",)):
                result = self.run_helper(CUT_BRANCH, "--from", later, *extra)
                self.assertEqual(result.returncode, 1, result.stdout)
                self.assertIn(
                    "remote branch 'origin/release/0.4' already exists",
                    result.stderr,
                )
                self.assertIn("refusing to move", result.stderr)
                self.assertEqual(
                    self.git(
                        "rev-parse", "refs/heads/release/0.4", repo=remote
                    ).stdout.strip(),
                    initial,
                )
                local_ref = subprocess.run(
                    [
                        "git",
                        "-C",
                        str(self.repo),
                        "show-ref",
                        "--verify",
                        "--quiet",
                        "refs/heads/release/0.4",
                    ],
                    check=False,
                )
                self.assertNotEqual(
                    local_ref.returncode,
                    0,
                    "must not create a diverged local release branch",
                )

    def test_pre_existing_remote_branch_at_same_commit_is_idempotent(self):
        remote = pathlib.Path(self._tmp.name) / "remote.git"
        self.git("init", "--bare", "-q", str(remote), repo=self.repo)
        self.git("remote", "add", "origin", str(remote))
        initial = self.git("rev-parse", "HEAD").stdout.strip()
        self.git("push", "-q", "origin", f"{initial}:refs/heads/release/0.4")
        result = self.run_helper(
            CUT_BRANCH, "--from", initial, "--push", "--remote", "origin"
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("matching existing remote origin/release/0.4", result.stdout)
        self.assertEqual(
            self.git("rev-parse", "refs/heads/release/0.4").stdout.strip(),
            initial,
        )
        self.assertEqual(
            self.git(
                "rev-parse", "refs/heads/release/0.4", repo=remote
            ).stdout.strip(),
            initial,
        )

    def test_refuses_local_branch_diverged_from_remote_branch(self):
        remote = pathlib.Path(self._tmp.name) / "remote.git"
        self.git("init", "--bare", "-q", str(remote), repo=self.repo)
        self.git("remote", "add", "origin", str(remote))
        initial = self.git("rev-parse", "HEAD").stdout.strip()
        self.git("branch", "release/0.4", initial)
        self.git("push", "-q", "origin", f"{initial}:refs/heads/release/0.4")
        self.write("docs/later.md", "later candidate\n")
        self.commit("later candidate")
        later = self.git("rev-parse", "HEAD").stdout.strip()
        self.git("push", "-q", "origin", f"{later}:refs/heads/release/0.4")
        result = self.run_helper(
            CUT_BRANCH, "--from", later, "--push", "--remote", "origin"
        )
        self.assertEqual(result.returncode, 1)
        self.assertIn("local branch 'release/0.4' is at", result.stderr)
        self.assertIn("remote 'origin/release/0.4' is at", result.stderr)
        self.assertEqual(
            self.git("rev-parse", "refs/heads/release/0.4").stdout.strip(),
            initial,
        )
        self.assertEqual(
            self.git(
                "rev-parse", "refs/heads/release/0.4", repo=remote
            ).stdout.strip(),
            later,
        )

    def test_refuses_branch_not_matching_version(self):
        result = self.run_helper(
            CUT_BRANCH, "--from", "HEAD", "--branch", "release/0.5"
        )
        self.assertEqual(result.returncode, 2)
        self.assertIn("does not match VERSION", result.stderr)


class DriftReleaseBranchTests(ReleaseBranchFixture):
    def _release_branch_with_rc_and_docs(self):
        initial = self.git("rev-parse", "HEAD").stdout.strip()
        self.git("branch", "release/0.4", initial)
        self.git("switch", "-q", "release/0.4")
        self.write("crates/chv-core/src/lib.rs", "fn release() {}\n")
        self.commit("product candidate")
        self.tag("v0.4.0-rc.1")
        self.write("docs/stable.md", "docs-only stable prep\n")
        self.commit("docs-only stable prep")

    def test_drift_require_release_branch_passes_on_docs_only_delta(self):
        self._release_branch_with_rc_and_docs()
        result = self.run_drift(
            "--base-prefix",
            "v0.4.0",
            "--require-release-branch",
            "--require-base",
            "--strict",
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("release branch: release/0.4", result.stdout)
        self.assertIn("OK", result.stdout)

    def test_drift_explicit_release_branch_passes(self):
        self._release_branch_with_rc_and_docs()
        result = self.run_drift(
            "--base",
            "v0.4.0-rc.1",
            "--release-branch",
            "release/0.4",
            "--strict",
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("release branch: release/0.4", result.stdout)

    def test_drift_rejects_head_outside_release_branch(self):
        self._release_branch_with_rc_and_docs()
        self.git("switch", "-q", "main")
        self.write("docs/from-main.md", "main is not a release source\n")
        self.commit("main commit")
        result = self.run_drift(
            "--base-prefix",
            "v0.4.0",
            "--release-branch",
            "release/0.4",
            "--require-base",
            "--strict",
        )
        self.assertEqual(result.returncode, 1)
        self.assertIn("not contained in release branch release/0.4", result.stderr)

    def test_drift_rejects_rc_base_outside_release_branch(self):
        initial = self.git("rev-parse", "HEAD").stdout.strip()
        self.git("branch", "release/0.4", initial)
        self.git("switch", "-q", "release/0.4")
        self.write("docs/release.md", "release branch\n")
        self.commit("release docs")
        self.tag("v0.4.0-rc.1")
        self.git("switch", "-q", "main")
        self.write("crates/chv-core/src/lib.rs", "fn main_only() {}\n")
        self.commit("product tag on main")
        self.tag("v0.4.0-rc.2")
        result = self.run_drift(
            "--base-prefix",
            "v0.4.0",
            "--require-release-branch",
            "--require-base",
            "--strict",
        )
        self.assertEqual(result.returncode, 1)
        self.assertIn("v0.4.0-rc.2", result.stderr)
        self.assertIn("not contained in release branch release/0.4", result.stderr)

    def test_drift_requires_release_branch_to_exist(self):
        self.tag("v0.4.0-rc.1")
        self.write("docs/after.md", "docs\n")
        self.commit("docs only")
        result = self.run_drift(
            "--base-prefix",
            "v0.4.0",
            "--require-release-branch",
            "--require-base",
            "--strict",
        )
        self.assertEqual(result.returncode, 2)
        self.assertIn("release branch 'release/0.4' not found", result.stderr)


class ReleaseBranchWiringTests(unittest.TestCase):
    def setUp(self):
        self.release = (ROOT / ".github" / "workflows" / "release.yml").read_text()
        self.fresh = (
            ROOT / ".github" / "workflows" / "fresh-host-qualification.yml"
        ).read_text()
        self.nightly = (
            ROOT / ".github" / "workflows" / "nightly-kvm-qualification.yml"
        ).read_text()
        self.ci = (ROOT / ".github" / "workflows" / "ci.yml").read_text()
        self.makefile = (ROOT / "Makefile").read_text()
        self.pipeline = (ROOT / "docs" / "release" / "PIPELINE.md").read_text()
        self.process = (
            ROOT / "docs" / "release" / "release-process.md"
        ).read_text()
        self.field_plan = (
            ROOT / "docs" / "plans" / "2026-11-05-v0.4.0-field-qualification.md"
        ).read_text()

    def test_scripts_are_executable(self):
        for path in (CHECK_BRANCH, CUT_BRANCH, DRIFT):
            with self.subTest(script=path.name):
                self.assertTrue(os.access(path, os.X_OK))

    def test_release_workflow_verifies_tag_is_on_frozen_release_branch(self):
        build_job = re.split(r"(?m)^  build:\s*$", self.release, 1)[1]
        build_job = re.split(r"(?m)^  package:", build_job, 1)[0]
        self.assertIn("Verify release tag is on frozen release branch", build_job)
        step = build_job.split(
            "Verify release tag is on frozen release branch", 1
        )[1].split("\n      - name:", 1)[0]
        self.assertIn("steps.version.outputs.should_release == 'true'", step)
        self.assertIn("[ ! -x ./scripts/release/check-release-branch.sh ]", step)
        self.assertIn("exit 1", step)
        self.assertIn(
            './scripts/release/check-release-branch.sh check', step
        )
        self.assertIn('--version "${VERSION}"', step)
        self.assertIn('--head "${VERSION}"', step)
        self.assertIn("RELEASE_BRANCH=${release_branch}", step)
        self.assertIn("refs/heads/${release_branch}:refs/remotes/origin/${release_branch}", step)
        self.assertIn("+refs/heads/${release_branch}:refs/remotes/origin/${release_branch}", step)
        self.assertIn("--remote origin", step)
        self.assertNotIn("if ! git rev-parse", step)
        self.assertNotIn("continue-on-error", step)

    def test_release_drift_gate_targets_same_release_branch(self):
        step = self.release.split("Final-RC drift gate", 1)[1].split(
            "\n      - name:", 1
        )[0]
        self.assertIn("--release-branch \"${RELEASE_BRANCH}\"", step)
        self.assertIn("RELEASE_BRANCH is unset", step)
        self.assertIn("--base-prefix \"v${PKG_VERSION}\"", step)
        self.assertIn("--head \"${VERSION}\"", step)
        self.assertIn("--require-base", step)
        self.assertTrue(step.rstrip().endswith("--strict"))
        self.assertNotIn("continue-on-error", step)
        self.assertNotIn("|| true", step)

    def test_release_workflow_keeps_tag_checkout_and_has_no_main_git_target(self):
        # The supply-chain boundary stays: every checkout still pins the tag
        # being released, and nothing checks out main explicitly.
        self.assertIn("ref: ${{ inputs.version || github.ref }}", self.release)
        for forbidden in (
            "refs/heads/main",
            "git checkout main",
            "git switch main",
            "typically main",
        ):
            with self.subTest(forbidden=forbidden):
                self.assertNotIn(forbidden, self.release)

    def test_qualification_workflows_validate_exact_tag_release_branch(self):
        self.assertIn(
            "Verify qualification tag is on frozen release branch", self.fresh
        )
        self.assertIn(
            "if: startsWith(github.ref, 'refs/tags/v')", self.fresh
        )
        self.assertIn("check-release-branch.sh check", self.fresh)
        # Nightly has two jobs (chaos + full), so both need the guard.
        self.assertEqual(
            self.nightly.count(
                "Verify qualification tag is on frozen release branch"
            ),
            2,
        )
        self.assertEqual(
            self.nightly.count(
                "if: startsWith(github.ref, 'refs/tags/v')"
            ),
            2,
        )
        # Scheduled main runs are not tag dispatches and remain unblocked.
        self.assertIn("github.event_name == 'schedule'", self.nightly)
        # Both workflows refresh the release branch every tag run and pass
        # --remote so the helper prefers the refreshed remote-tracking ref
        # over stale local state on persistent self-hosted runners.
        for name, text, expected in (
            ("fresh-host", self.fresh, 1),
            ("nightly", self.nightly, 2),
        ):
            with self.subTest(workflow=name):
                self.assertEqual(text.count("git fetch --no-tags origin"), expected)
                self.assertEqual(
                    text.count(
                        '"+refs/heads/${release_branch}:refs/remotes/origin/${release_branch}"'
                    ),
                    expected,
                )
                self.assertEqual(text.count("--remote origin"), expected)
                self.assertNotIn("if ! git rev-parse", text)

    def test_make_targets_target_the_release_branch(self):
        branch_target = self.makefile.split("release-branch-check:", 1)[1].split(
            "\n\n", 1
        )[0]
        self.assertIn("scripts/release/check-release-branch.sh check", branch_target)
        drift_target = self.makefile.split("check-rc-drift:", 1)[1].split(
            "\n\n", 1
        )[0]
        self.assertIn("--require-release-branch", drift_target)
        self.assertIn("--require-base", drift_target)
        self.assertIn("--strict", drift_target)

    def test_docs_document_frozen_branch_policy_and_window_classes(self):
        for name, text in (
            ("PIPELINE.md", self.pipeline),
            ("release-process.md", self.process),
        ):
            with self.subTest(doc=name):
                self.assertIn("## Frozen release branches", text)
                self.assertIn("release/<major>.<minor>", text)
                self.assertIn("release/0.4", text)
                self.assertIn("backport", text.lower())
                self.assertIn("Window restart", text)
                self.assertIn("data loss", text.lower())
                self.assertIn("lifecycle authority", text.lower())
                self.assertIn("installer / packaging cosmetic", text.lower())
                self.assertIn("docs / support matrix / changelog", text.lower())
                self.assertIn("Exact-tag lanes", text)
                self.assertIn("support matrix", text.lower())
                self.assertIn("docs-only", text.lower())
                self.assertIn("#1046", text)
                # Pre-policy exact-tag dispatches run their old unguarded
                # workflow; only policy tags carry the fail-closed guard.
                self.assertIn("Pre-policy tags", text)
                self.assertIn("unguarded", text)
                self.assertIn("not rewritten", text)
                self.assertIn("release.yml", text)
                self.assertNotIn(
                    "qualification workflows verify a tag dispatch is contained "
                    "in the release branch and fail closed otherwise",
                    text,
                )

    def test_stale_stable_prep_branch_and_merge_wording_is_gone(self):
        drift = DRIFT.read_text()
        self.assertNotIn("stable-prep branch", drift)
        self.assertIn("frozen release branch", drift)
        self.assertNotIn("merge the stable-prep docs back to `main`", self.field_plan)
        self.assertNotIn("stable-prep docs are merged back to `main`", self.field_plan)
        self.assertIn("never merge the release branch wholesale", self.field_plan)
        for name, text in (
            ("PIPELINE.md", self.pipeline),
            ("release-process.md", self.process),
        ):
            with self.subTest(doc=name):
                self.assertIn("never merge the release branch wholesale", text)

    def test_ci_runs_the_release_branch_tests(self):
        step = self.ci.split("Release guard script tests", 1)[1].split(
            "\n      - name:", 1
        )[0]
        self.assertIn("tests/test_release_branch.py", step)
        self.assertIn("tests/test_check_rc_drift.py", step)
        self.assertIn("Ran [1-9]", step)


if __name__ == "__main__":
    unittest.main()
