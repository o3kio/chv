"""Unit tests for scripts/release/verify-signatures.sh and its release wiring.

The contract under test: a stable release must never publish without both
expected signature assets, even if CHV_REQUIRE_SIGNING is unset. Release
candidates may degrade gracefully unless the repository variable opts in.
"""

import os
import pathlib
import subprocess
import tempfile
import unittest


ROOT = pathlib.Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts" / "release" / "verify-signatures.sh"
TARBALL = "chv-0.4.0-linux-amd64.tar.gz"


class VerifySignaturesTests(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.dist = pathlib.Path(self._tmp.name) / "dist"
        (self.dist / "packages").mkdir(parents=True)
        self.write(f"{TARBALL}.sha256", "deadbeef  " + TARBALL + "\n")
        self.write("packages/SHA256SUMS", "deadbeef  " + TARBALL + "\n")

    def tearDown(self):
        self._tmp.cleanup()

    # -- helpers ---------------------------------------------------------

    def write(self, relative, contents):
        path = self.dist / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(contents)

    def run_script(self, *args, require=None):
        env = dict(os.environ)
        env.pop("CHV_REQUIRE_SIGNING", None)
        if require is not None:
            env["CHV_REQUIRE_SIGNING"] = require
        return subprocess.run(
            [str(SCRIPT), *args],
            capture_output=True,
            text=True,
            env=env,
        )

    def add_gpg_signatures(self):
        self.write(f"{TARBALL}.sha256.sig", "gpg-sidecar\n")
        self.write("packages/SHA256SUMS.sig", "gpg-packages\n")

    def add_cosign_signatures(self):
        self.write(f"{TARBALL}.sha256.cosign.sig", "cosign-sidecar\n")
        self.write("packages/SHA256SUMS.cosign.sig", "cosign-packages\n")

    # -- stable is always fail-closed ------------------------------------

    def test_stable_without_signatures_fails_even_when_not_required(self):
        result = self.run_script("--channel", "stable", str(self.dist), require="0")
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("incomplete", result.stderr)
        self.assertIn("refusing to publish", result.stderr)

    def test_stable_without_variable_fails(self):
        result = self.run_script("--channel", "stable", str(self.dist))
        self.assertEqual(result.returncode, 1, result.stderr)

    def test_stable_with_only_one_signature_fails(self):
        self.write(f"{TARBALL}.sha256.sig", "gpg-sidecar\n")
        result = self.run_script("--channel", "stable", str(self.dist))
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("packages/SHA256SUMS", result.stderr)

    def test_stable_with_both_gpg_signatures_passes(self):
        self.add_gpg_signatures()
        result = self.run_script("--channel", "stable", str(self.dist))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("Signature set present", result.stdout)

    def test_stable_accepts_cosign_instead_of_gpg(self):
        self.add_cosign_signatures()
        result = self.run_script("--channel", "stable", str(self.dist))
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_zero_byte_signature_is_not_a_signature(self):
        self.add_gpg_signatures()
        self.write(f"{TARBALL}.sha256.sig", "")
        result = self.run_script("--channel", "stable", str(self.dist))
        self.assertEqual(result.returncode, 1, result.stderr)

    def test_zero_byte_gpg_falls_back_to_valid_cosign(self):
        self.add_gpg_signatures()
        self.add_cosign_signatures()
        self.write(f"{TARBALL}.sha256.sig", "")
        result = self.run_script("--channel", "stable", str(self.dist))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(".cosign.sig", result.stdout)

    # -- RC keeps the documented graceful default ------------------------

    def test_rc_without_signatures_passes_by_default(self):
        result = self.run_script("--channel", "rc", str(self.dist))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("Continuing unsigned", result.stderr)

    def test_rc_with_require_signing_fails_closed(self):
        result = self.run_script("--channel", "rc", str(self.dist), require="1")
        self.assertEqual(result.returncode, 1, result.stderr)

    def test_rc_with_require_signing_and_signatures_passes(self):
        self.add_gpg_signatures()
        result = self.run_script("--channel", "rc", str(self.dist), require="1")
        self.assertEqual(result.returncode, 0, result.stderr)

    # -- usage errors ----------------------------------------------------

    def test_missing_arguments_is_usage_error(self):
        result = self.run_script("--channel", "stable")
        self.assertEqual(result.returncode, 2)

    def test_channel_without_value_is_usage_error(self):
        result = self.run_script("--channel")
        self.assertEqual(result.returncode, 2)

    def test_unknown_channel_is_rejected(self):
        result = self.run_script("--channel", "beta", str(self.dist))
        self.assertEqual(result.returncode, 2)

    def test_missing_dist_directory_is_rejected(self):
        result = self.run_script(
            "--channel", "stable", str(self.dist / "does-not-exist")
        )
        self.assertEqual(result.returncode, 2)

    def test_script_is_executable(self):
        self.assertTrue(os.access(SCRIPT, os.X_OK))


class ReleaseSigningWiringTests(unittest.TestCase):
    """The guard only matters if release.yml actually enforces it."""

    def setUp(self):
        self.release = (ROOT / ".github" / "workflows" / "release.yml").read_text()
        self.ci = (ROOT / ".github" / "workflows" / "ci.yml").read_text()

    def test_build_outputs_the_effective_require_signing_value(self):
        self.assertIn(
            "require_signing: ${{ steps.version.outputs.require_signing }}",
            self.release,
        )

    def test_parse_step_forces_stable_to_require_signing(self):
        self.assertIn('if [ "$IS_PRERELEASE" = "false" ]', self.release)
        self.assertIn('REQUIRE_SIGNING="1"', self.release)
        step = self.release.split("name: Parse version", 1)[1].split(
            "name: Checkout matches release tag", 1
        )[0]
        # The repository variable is passed via env, not interpolated into the
        # shell script, so an admin-set value cannot inject shell.
        self.assertIn(
            "CHV_REQUIRE_SIGNING_VAR: ${{ vars.CHV_REQUIRE_SIGNING }}", step
        )
        self.assertNotIn("${{ vars.CHV_REQUIRE_SIGNING }}", step.split("run: |", 1)[1])

    def test_sign_job_uses_the_computed_value_not_the_raw_variable(self):
        sign_job = self.release.split("\n  sign:", 1)[1].split("\n  release:", 1)[0]
        self.assertIn(
            "CHV_REQUIRE_SIGNING: ${{ needs.build.outputs.require_signing }}",
            sign_job,
        )
        self.assertNotIn("vars.CHV_REQUIRE_SIGNING", sign_job)

    def test_release_job_enforces_the_signature_contract(self):
        step = self.release.split("Enforce the signature contract", 1)[1].split(
            "\n      - name:", 1
        )[0]
        self.assertIn("./scripts/release/verify-signatures.sh", step)
        self.assertIn("--channel", step)
        self.assertIn("needs.build.outputs.require_signing", step)
        self.assertNotIn("continue-on-error", step)
        self.assertNotIn("|| true", step)

    def test_ci_runs_these_tests(self):
        self.assertIn("tests/test_release_signing.py", self.ci)


if __name__ == "__main__":
    unittest.main()
