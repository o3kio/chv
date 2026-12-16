"""Immutability guard for shipped database migrations.

sqlx records a checksum for every applied migration and refuses to boot an
existing database when a previously shipped ``.sql`` file changes or
disappears (``MigrateError::VersionMismatch``). New migration files are allowed
once pinned in ``tests/fixtures/immutable-migrations.sha256``; previously
shipped files are protected both by their fixture pins and by comparison with
the base commit when one can be resolved.
"""

import hashlib
import os
import pathlib
import re
import subprocess
import tempfile
import unittest
from unittest import mock

ROOT = pathlib.Path(__file__).resolve().parents[1]
FIXTURE = ROOT / "tests" / "fixtures" / "immutable-migrations.sha256"
SHA256_RE = re.compile(r"^[0-9a-f]{64}$")
MIGRATION_DIRS = (
    "cmd/chv-controlplane/migrations",
    "cmd/chv-controlplane/monitoring-migrations",
    "crates/cellhv-core-store/migrations",
    "crates/chv-nwd-core/migrations",
)


def _in_migration_dir(relative):
    pure = pathlib.PurePosixPath(relative)
    for directory in MIGRATION_DIRS:
        prefix = pathlib.PurePosixPath(directory).parts
        if len(pure.parts) > len(prefix) and pure.parts[: len(prefix)] == prefix:
            return True
    return False


def load_pins(fixture_path):
    fixture_path = pathlib.Path(fixture_path)
    pins = {}
    normalized_paths = {}
    for line_number, raw in enumerate(
        fixture_path.read_text(encoding="utf-8").splitlines(), 1
    ):
        if not raw.strip() or raw.lstrip().startswith("#"):
            continue
        parts = raw.split("  ", 1)
        if len(parts) != 2:
            raise ValueError(f"{fixture_path}:{line_number}: malformed pin line")
        digest, relative = parts
        if not SHA256_RE.fullmatch(digest):
            raise ValueError(
                f"{fixture_path}:{line_number}: invalid SHA-256 digest {digest!r}"
            )
        if not relative or "\\" in relative:
            raise ValueError(
                f"{fixture_path}:{line_number}: invalid pinned path {relative!r}"
            )
        pure = pathlib.PurePosixPath(relative)
        normalized = pure.as_posix()
        if normalized in normalized_paths:
            raise ValueError(
                f"{fixture_path}:{line_number}: duplicate pin for {relative!r} "
                f"(already pinned as {normalized_paths[normalized]!r})"
            )
        if (
            pure.is_absolute()
            or ".." in pure.parts
            or normalized != relative
            or not _in_migration_dir(relative)
        ):
            raise ValueError(
                f"{fixture_path}:{line_number}: invalid pinned path {relative!r}"
            )
        normalized_paths[normalized] = relative
        pins[normalized] = digest
    if not pins:
        raise ValueError(f"{fixture_path}: fixture contains no pinned migrations")
    return pins


def _read_regular_file(root, relative):
    root = pathlib.Path(root)
    path = root / relative
    if path.is_symlink():
        return None, "is a symlink"
    if not path.exists():
        return None, "was deleted or missing"
    if not path.is_file():
        return None, "is not a regular file"
    resolved_root = root.resolve()
    try:
        resolved = path.resolve(strict=True)
    except OSError as exc:
        return None, f"cannot be resolved: {exc}"
    if not resolved.is_relative_to(resolved_root):
        return None, "resolves outside repository root"
    cursor = path
    while cursor != root:
        if cursor.is_symlink():
            return None, "is or traverses a symlink"
        if cursor.parent == cursor:
            break
        cursor = cursor.parent
    try:
        return path.read_bytes(), None
    except OSError as exc:
        return None, f"cannot be read: {exc}"


def resolve_base_ref(root, base_ref=None):
    source = "base_ref"
    if base_ref is None:
        env_ref = os.environ.get("CHV_MIGRATION_BASE_REF", "").strip()
        if env_ref:
            ref = env_ref
            source = "CHV_MIGRATION_BASE_REF"
        else:
            result = subprocess.run(
                ["git", "-C", str(root), "merge-base", "origin/main", "HEAD"],
                capture_output=True,
                text=True,
            )
            if result.returncode == 0 and result.stdout.strip():
                return result.stdout.strip()
            return None
    else:
        ref = str(base_ref).strip()
        if not ref:
            return None
    result = subprocess.run(
        [
            "git",
            "-C",
            str(root),
            "rev-parse",
            "--verify",
            "--quiet",
            f"{ref}^{{commit}}",
        ],
        capture_output=True,
        text=True,
    )
    if result.returncode != 0 or not result.stdout.strip():
        raise ValueError(
            f"{source} {ref!r} cannot be resolved to a git commit in {root}"
        )
    return result.stdout.strip()


def _base_migration_paths(root, base_commit):
    result = subprocess.run(
        [
            "git",
            "-C",
            str(root),
            "ls-tree",
            "-r",
            "--name-only",
            base_commit,
            "--",
            *MIGRATION_DIRS,
        ],
        capture_output=True,
        text=True,
    )
    if result.returncode != 0:
        raise ValueError(
            f"failed to list migrations at base {base_commit}: "
            f"{result.stderr.strip()}"
        )
    return sorted(
        line for line in result.stdout.splitlines() if line.endswith(".sql")
    )


def _git_show(root, base_commit, relative):
    result = subprocess.run(
        ["git", "-C", str(root), "show", f"{base_commit}:{relative}"],
        capture_output=True,
    )
    if result.returncode != 0:
        raise ValueError(
            f"failed to read {relative} at base {base_commit}: "
            f"{result.stderr.decode(errors='replace').strip()}"
        )
    return result.stdout


def _check_current_completeness(root, pins):
    errors = []
    current = set()
    for directory in MIGRATION_DIRS:
        migration_dir = root / directory
        if not migration_dir.exists():
            continue
        for path in migration_dir.rglob("*.sql"):
            if path.is_file():
                current.add(path.relative_to(root).as_posix())
    for relative in sorted(current):
        if relative not in pins:
            errors.append(
                f"current migration is not pinned in fixture: {relative}"
            )
    return errors


def _check_base_tree(root, base_commit, pins):
    errors = []
    for relative in _base_migration_paths(root, base_commit):
        base_bytes = _git_show(root, base_commit, relative)
        base_digest = hashlib.sha256(base_bytes).hexdigest()

        current_bytes, error = _read_regular_file(root, relative)
        if error:
            errors.append(f"base migration {error}: {relative}")
        elif current_bytes != base_bytes:
            errors.append(
                f"base migration was modified: {relative} "
                f"(differs from base commit {base_commit})"
            )

        pinned = pins.get(relative)
        if pinned is None:
            errors.append(f"base migration is missing from fixture: {relative}")
        elif pinned != base_digest:
            errors.append(
                f"base migration fixture digest does not match base content: "
                f"{relative} (base {base_digest}, fixture {pinned})"
            )
    return errors


def verify(root, fixture_path=FIXTURE, base_ref=None):
    root = pathlib.Path(root)
    pins = load_pins(fixture_path)
    errors = []
    for relative, expected in sorted(pins.items()):
        data, error = _read_regular_file(root, relative)
        if error:
            errors.append(f"pinned migration {error}: {relative}")
            continue
        actual = hashlib.sha256(data).hexdigest()
        if actual != expected:
            errors.append(
                f"pinned migration was modified: {relative} "
                f"(expected {expected}, got {actual})"
            )
    errors.extend(_check_current_completeness(root, pins))
    resolved_base = resolve_base_ref(root, base_ref)
    if resolved_base is not None:
        errors.extend(_check_base_tree(root, resolved_base, pins))
    return errors


class ImmutableMigrationTests(unittest.TestCase):
    PINNED = "cmd/chv-controlplane/migrations/0001_initial.sql"

    def run_git(self, root, *args):
        return subprocess.run(
            ["git", "-C", str(root), *args],
            check=True,
            capture_output=True,
            text=True,
        )

    def make_base_repo(self, root):
        files = {
            "cmd/chv-controlplane/migrations/0001_initial.sql": b"-- one\n",
            "cmd/chv-controlplane/migrations/0002_second.sql": b"-- two\n",
        }
        for relative, data in files.items():
            path = root / relative
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(data)
        self.run_git(root, "init", "-q")
        self.run_git(root, "add", *files)
        self.run_git(
            root,
            "-c",
            "user.name=Migration Test",
            "-c",
            "user.email=migration-test@example.invalid",
            "commit",
            "-q",
            "-m",
            "base",
        )
        base = self.run_git(root, "rev-parse", "HEAD").stdout.strip()
        return base, files

    def write_fixture(self, root, files):
        fixture = root / "immutable-migrations.sha256"
        lines = [
            f"{hashlib.sha256(data).hexdigest()}  {relative}"
            for relative, data in sorted(files.items())
        ]
        fixture.write_text("\n".join(lines) + "\n", encoding="utf-8")
        return fixture

    def current_files(self, root, relatives):
        return {
            relative: (root / relative).read_bytes() for relative in relatives
        }

    def stage_pinned_file(self, root):
        source = ROOT / self.PINNED
        data = source.read_bytes()
        target = root / self.PINNED
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(data)
        fixture = self.write_fixture(root, {self.PINNED: data})
        return target, fixture

    def test_repository_migrations_match_pins(self):
        self.assertEqual(verify(ROOT, FIXTURE), [])

    def test_edited_pinned_migration_fails(self):
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            target, fixture = self.stage_pinned_file(root)
            with mock.patch.dict(os.environ, {"CHV_MIGRATION_BASE_REF": ""}):
                self.assertEqual(verify(root, fixture), [])

                target.write_bytes(target.read_bytes() + b"\n-- comment edit\n")

                errors = verify(root, fixture)
            self.assertEqual(len(errors), 1)
            self.assertIn("modified", errors[0])
            self.assertIn(self.PINNED, errors[0])

    def test_deleted_pinned_migration_fails(self):
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            target, fixture = self.stage_pinned_file(root)
            target.unlink()
            with mock.patch.dict(os.environ, {"CHV_MIGRATION_BASE_REF": ""}):
                errors = verify(root, fixture)
            self.assertEqual(len(errors), 1)
            self.assertIn("deleted or missing", errors[0])
            self.assertIn(self.PINNED, errors[0])

    def test_new_unpinned_migration_file_is_rejected(self):
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            _, fixture = self.stage_pinned_file(root)
            new_migration = (
                root / "cmd/chv-controlplane/migrations/9999_new_feature.sql"
            )
            new_migration.write_text("-- new migration\n", encoding="utf-8")
            with mock.patch.dict(os.environ, {"CHV_MIGRATION_BASE_REF": ""}):
                errors = verify(root, fixture)
            self.assertTrue(
                any("not pinned in fixture" in error for error in errors), errors
            )
            self.assertTrue(
                any("9999_new_feature.sql" in error for error in errors), errors
            )

    def test_new_pinned_migration_file_is_allowed(self):
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            _, _ = self.stage_pinned_file(root)
            new_relative = (
                "cmd/chv-controlplane/migrations/9999_new_feature.sql"
            )
            new_data = b"-- new migration\n"
            (root / new_relative).write_bytes(new_data)
            fixture = self.write_fixture(
                root,
                {
                    self.PINNED: (root / self.PINNED).read_bytes(),
                    new_relative: new_data,
                },
            )
            with mock.patch.dict(os.environ, {"CHV_MIGRATION_BASE_REF": ""}):
                self.assertEqual(verify(root, fixture), [])

    def test_base_migration_edit_with_updated_fixture_is_rejected(self):
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            base, files = self.make_base_repo(root)
            edited = "cmd/chv-controlplane/migrations/0001_initial.sql"
            (root / edited).write_bytes(b"-- one\n-- edited\n")
            fixture = self.write_fixture(
                root, self.current_files(root, files)
            )
            errors = verify(root, fixture, base_ref=base)
            self.assertTrue(
                any("base migration was modified" in error for error in errors),
                errors,
            )
            self.assertTrue(
                any(
                    "does not match base content" in error for error in errors
                ),
                errors,
            )

    def test_base_migration_deletion_with_fixture_line_removed_is_rejected(self):
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            base, files = self.make_base_repo(root)
            deleted = "cmd/chv-controlplane/migrations/0002_second.sql"
            (root / deleted).unlink()
            remaining = [
                relative for relative in files if relative != deleted
            ]
            fixture = self.write_fixture(
                root, self.current_files(root, remaining)
            )
            errors = verify(root, fixture, base_ref=base)
            self.assertTrue(
                any(
                    "base migration was deleted or missing" in error
                    for error in errors
                ),
                errors,
            )
            self.assertTrue(
                any(
                    "base migration is missing from fixture" in error
                    for error in errors
                ),
                errors,
            )

    def test_base_migration_omitted_from_fixture_is_rejected(self):
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            base, files = self.make_base_repo(root)
            omitted = "cmd/chv-controlplane/migrations/0002_second.sql"
            fixture = self.write_fixture(
                root, {self.PINNED: files[self.PINNED]}
            )
            errors = verify(root, fixture, base_ref=base)
            self.assertTrue(
                any(
                    "base migration is missing from fixture" in error
                    and omitted in error
                    for error in errors
                ),
                errors,
            )
            self.assertTrue(
                any(
                    "current migration is not pinned in fixture" in error
                    and omitted in error
                    for error in errors
                ),
                errors,
            )

    def test_base_migration_rename_with_new_pin_is_rejected(self):
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            base, files = self.make_base_repo(root)
            old = "cmd/chv-controlplane/migrations/0002_second.sql"
            new = "cmd/chv-controlplane/migrations/0003_renamed.sql"
            (root / old).rename(root / new)
            fixture = self.write_fixture(
                root,
                {
                    self.PINNED: files[self.PINNED],
                    new: files[old],
                },
            )
            errors = verify(root, fixture, base_ref=base)
            self.assertTrue(
                any(
                    old in error and "deleted or missing" in error
                    for error in errors
                ),
                errors,
            )

    def test_env_base_ref_that_cannot_be_resolved_fails_clearly(self):
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            self.make_base_repo(root)
            fixture = self.write_fixture(
                root,
                self.current_files(
                    root,
                    [
                        "cmd/chv-controlplane/migrations/0001_initial.sql",
                        "cmd/chv-controlplane/migrations/0002_second.sql",
                    ],
                ),
            )
            with mock.patch.dict(
                os.environ, {"CHV_MIGRATION_BASE_REF": "deadbeef" * 5}
            ):
                with self.assertRaisesRegex(
                    ValueError, "CHV_MIGRATION_BASE_REF"
                ) as caught:
                    verify(root, fixture)
            self.assertIn("cannot be resolved", str(caught.exception))

    def test_pinned_symlink_is_rejected(self):
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            target_real = root / "real.sql"
            target_real.write_bytes(b"-- target\n")
            target = root / self.PINNED
            target.parent.mkdir(parents=True, exist_ok=True)
            target.symlink_to(target_real)
            fixture = self.write_fixture(root, {self.PINNED: b"-- target\n"})
            with mock.patch.dict(os.environ, {"CHV_MIGRATION_BASE_REF": ""}):
                errors = verify(root, fixture)
            self.assertTrue(
                any("symlink" in error for error in errors), errors
            )

    def _write_raw_fixture(self, root, text):
        fixture = root / "pins.sha256"
        fixture.write_text(text, encoding="utf-8")
        return fixture

    def test_malformed_fixture_line_is_rejected(self):
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            fixture = self._write_raw_fixture(
                root, f"{'a' * 64} {self.PINNED}\n"
            )
            with self.assertRaisesRegex(ValueError, "malformed pin line"):
                load_pins(fixture)

    def test_invalid_digest_is_rejected(self):
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            for digest in ("not-a-digest", "A" * 64, "a" * 63):
                with self.subTest(digest=digest):
                    fixture = self._write_raw_fixture(
                        root, f"{digest}  {self.PINNED}\n"
                    )
                    with self.assertRaisesRegex(
                        ValueError, "invalid SHA-256 digest"
                    ):
                        load_pins(fixture)

    def test_duplicate_paths_including_normalized_forms_are_rejected(self):
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            digest = "a" * 64
            variants = {
                "exact duplicate": (
                    f"{digest}  {self.PINNED}\n"
                    f"{digest}  {self.PINNED}\n"
                ),
                "normalized duplicate": (
                    f"{digest}  {self.PINNED}\n"
                    f"{digest}  cmd/chv-controlplane/migrations/"
                    "./0001_initial.sql\n"
                ),
            }
            for name, text in variants.items():
                with self.subTest(case=name):
                    fixture = self._write_raw_fixture(root, text)
                    with self.assertRaisesRegex(ValueError, "duplicate pin"):
                        load_pins(fixture)

    def test_invalid_pinned_paths_are_rejected(self):
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            digest = "a" * 64
            invalid_paths = {
                "traversal": (
                    "cmd/chv-controlplane/migrations/../escape.sql"
                ),
                "absolute": (
                    "/cmd/chv-controlplane/migrations/0001_initial.sql"
                ),
                "outside migration dir": "docs/0001_initial.sql",
                "non-normalized": (
                    "cmd/chv-controlplane/migrations/./0001_initial.sql"
                ),
                "double slash": (
                    "cmd/chv-controlplane/migrations//0001_initial.sql"
                ),
                "backslash": (
                    "cmd\\chv-controlplane\\migrations\\0001_initial.sql"
                ),
            }
            for name, relative in invalid_paths.items():
                with self.subTest(case=name):
                    fixture = self._write_raw_fixture(
                        root, f"{digest}  {relative}\n"
                    )
                    with self.assertRaisesRegex(
                        ValueError, "invalid pinned path"
                    ):
                        load_pins(fixture)


if __name__ == "__main__":
    unittest.main()
