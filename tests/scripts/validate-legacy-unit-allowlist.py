#!/usr/bin/env python3
"""Validate the #1078 legacy-unit allowlist against git history.

The cleanup helper may only delete /etc unit copies whose bytes CHV is known
to have installed. This script rebuilds that corpus from:

  * every historical packaging/systemd/ and docs/examples/systemd/ unit
    (plus the current worktree copies),
  * every standalone file that a historical installer copied into
    /etc/systemd/system (including the old root installer's root-level
    chv-agent.service), and
  * every pre-#334 `cat > /etc/systemd/system/<unit> <<'EOF'` heredoc in
    the historical root install.sh and scripts/install.sh.

It also verifies that tests/fixtures/legacy-units contains exactly one file
per allowlist entry, named <unit>.<sha256>, and (when the repository is not
shallow) sweeps every reachable git blob to distinguish file-history entries
from heredoc-only entries.

Exit status is non-zero on any mismatch. In a shallow clone or an exported
source tree without .git, the history checks are skipped but the fixture /
allowlist consistency check still runs.
"""

import hashlib
import posixpath
import re
import shlex
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
UNITS = tuple(f"chv-{name}.service" for name in ("controlplane", "agent", "stord", "nwd"))
UNIT_SOURCE_DIRS = ("packaging/systemd", "docs/examples/systemd")
INSTALLER_SCRIPT_NAMES = frozenset(
    {"install.sh", "quick-install.sh", "bootstrap.sh"}
)
COPY_COMMAND = re.compile(
    r"(?:^|[;&|]|\bthen\b|\belse\b|\bdo\b)\s*"
    r"(?:command\s+)?(?:cp|install|mv|ln)\s+([^;&|\n]+)",
    re.MULTILINE,
)
HELPER = ROOT / "packaging/scripts/lib/systemd-unit-layout.sh"
FIXTURES = ROOT / "tests/fixtures/legacy-units"


def git(*args, input_text=None):
    return subprocess.run(
        ["git", "-C", str(ROOT), *args],
        input=input_text,
        capture_output=True,
        text=True,
        check=True,
    ).stdout


def sha(data):
    return hashlib.sha256(data).hexdigest()


def allowlist():
    text = HELPER.read_text()
    return set(re.findall(r"^([0-9a-f]{64})  (chv-[a-z]+\.service)$", text, re.M))


def fixture_entries():
    entries = set()
    for path in FIXTURES.glob("chv-*.service.*"):
        unit, sep, digest = path.name.rpartition(".")
        if not sep:
            raise SystemExit(f"bad fixture name: {path.name}")
        actual = sha(path.read_bytes())
        if actual != digest:
            raise SystemExit(f"fixture hash mismatch: {path.name}")
        entries.add((actual, unit))
    return entries


def historical_installer_paths():
    """Find installer-like scripts anywhere in reachable history.

    The old root installer copied standalone unit files from the repository
    root. Restricting discovery to today's installer paths or canonical unit
    directories would miss exactly those shipped bytes.
    """
    paths = set()
    for line in git("rev-list", "--all", "--objects").splitlines():
        parts = line.split(" ", 1)
        if len(parts) != 2:
            continue
        path = parts[1]
        if posixpath.basename(path) in INSTALLER_SCRIPT_NAMES:
            paths.add(path)
    return sorted(paths)


def copy_source_operands(text):
    """Yield source operands from shell copies into /etc/systemd/system.

    This intentionally understands only ordinary cp/install/mv/ln command
    shapes. It is a discovery aid over real history, not a shell parser; the
    resulting bytes are still verified against the frozen allowlist.
    """
    logical = re.sub(r"\\\n", " ", text)
    for match in COPY_COMMAND.finditer(logical):
        try:
            words = shlex.split(match.group(1), comments=True, posix=True)
        except ValueError:
            continue
        operands = []
        skip_next = False
        for word in words:
            if skip_next:
                skip_next = False
                continue
            if word in {
                "-m",
                "--mode",
                "-o",
                "--owner",
                "-g",
                "--group",
                "-t",
                "--target-directory",
                "-S",
                "--suffix",
            }:
                skip_next = True
                continue
            if word.startswith("-"):
                continue
            operands.append(word)
        if len(operands) < 2:
            continue
        target = operands[-1]
        if "/etc/systemd/system" not in target:
            continue
        yield from operands[:-1]


def resolve_copy_source(token, script_path):
    """Resolve a copied source token to possible repository-relative paths."""
    match = re.match(r"^\$\{?([A-Za-z_][A-Za-z0-9_]*)\}?/(.*)$", token)
    if match:
        variable, remainder = match.groups()
        if variable in {"CHV_DIR", "REPO_DIR"}:
            candidates = {posixpath.normpath(remainder)}
        elif variable in {"SCRIPT_DIR", "QUICK_SCRIPT_DIR"}:
            candidates = {
                posixpath.normpath(
                    posixpath.join(posixpath.dirname(script_path), remainder)
                )
            }
        else:
            # Extraction/build directories are not repository paths. Their
            # canonical source directories are already swept separately.
            candidates = {
                posixpath.normpath(remainder)
                for directory in UNIT_SOURCE_DIRS
                if posixpath.normpath(remainder).startswith(f"{directory}/")
            }
    elif "$" in token or "`" in token or token.startswith("/"):
        candidates = set()
    else:
        path = posixpath.normpath(token)
        candidates = {
            path,
            posixpath.normpath(
                posixpath.join(posixpath.dirname(script_path), path)
            ),
        }
    return {
        path
        for path in candidates
        if not path.startswith("../")
        and posixpath.basename(path) in UNITS
    }


def copied_file_history(installer_paths):
    """Return unit bytes copied by each historical installer version."""
    entries = set()
    for installer in installer_paths:
        commits = git("log", "--all", "--format=%H", "--", installer).split()
        for commit in commits:
            result = subprocess.run(
                ["git", "-C", str(ROOT), "show", f"{commit}:{installer}"],
                capture_output=True,
                check=False,
            )
            if result.returncode != 0:
                continue
            text = result.stdout.decode(errors="replace")
            for token in copy_source_operands(text):
                for source in resolve_copy_source(token, installer):
                    source_result = subprocess.run(
                        [
                            "git",
                            "-C",
                            str(ROOT),
                            "show",
                            f"{commit}:{source}",
                        ],
                        capture_output=True,
                        check=False,
                    )
                    if source_result.returncode == 0 and source_result.stdout:
                        unit = posixpath.basename(source)
                        entries.add((sha(source_result.stdout), unit))
    return entries


def history_entries():
    """Return (file_history, embedded) as sets of (unit, sha256)."""
    file_history = set()
    for directory in UNIT_SOURCE_DIRS:
        for unit in UNITS:
            path = f"{directory}/{unit}"
            commits = git("log", "--all", "--format=%H", "--", path).split()
            for commit in commits:
                data = subprocess.run(
                    ["git", "-C", str(ROOT), "show", f"{commit}:{path}"],
                    capture_output=True,
                    check=False,
                ).stdout
                if data:
                    file_history.add((sha(data), unit))
            data = (ROOT / path).read_bytes()
            file_history.add((sha(data), unit))

    installer_paths = historical_installer_paths()
    file_history |= copied_file_history(installer_paths)

    embedded = set()
    for installer in installer_paths:
        commits = git("log", "--all", "--format=%H", "--", installer).split()
        for commit in commits:
            result = subprocess.run(
                ["git", "-C", str(ROOT), "show", f"{commit}:{installer}"],
                capture_output=True,
                check=False,
            )
            if result.returncode != 0:
                continue
            text = result.stdout
            for unit in UNITS:
                marker = f"cat > /etc/systemd/system/{unit} <<'EOF'\n".encode()
                offset = 0
                while True:
                    start = text.find(marker, offset)
                    if start < 0:
                        break
                    start += len(marker)
                    end = text.find(b"\nEOF\n", start)
                    if end < 0:
                        break
                    embedded.add((sha(text[start : end + 1]), unit))
                    offset = end + len(b"\nEOF\n")
    return file_history, embedded


def all_blob_hashes():
    """SHA-256 of every blob reachable from --all (path-independent)."""
    listing = git("rev-list", "--all", "--objects")
    checked = subprocess.run(
        [
            "git",
            "-C",
            str(ROOT),
            "cat-file",
            "--batch-check=%(objectname) %(objecttype) %(rest)",
        ],
        input=listing,
        capture_output=True,
        text=True,
        check=True,
    ).stdout
    blob_shas = []
    for line in checked.splitlines():
        parts = line.split(" ", 2)
        if len(parts) >= 2 and parts[1] == "blob":
            blob_shas.append(parts[0])
    proc = subprocess.Popen(
        ["git", "-C", str(ROOT), "cat-file", "--batch"],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
    )
    out, _ = proc.communicate(("\n".join(blob_shas) + "\n").encode(), timeout=300)
    hashes = set()
    offset = 0
    for _ in blob_shas:
        newline = out.index(b"\n", offset)
        header = out[offset:newline].decode().split()
        size = int(header[2])
        start = newline + 1
        hashes.add(sha(out[start : start + size]))
        offset = start + size + 1
    return hashes


def main():
    expected = allowlist()
    fixtures = fixture_entries()
    if fixtures != expected:
        missing = sorted(expected - fixtures)
        extra = sorted(fixtures - expected)
        raise SystemExit(
            f"fixture/allowlist mismatch: missing={missing[:5]} extra={extra[:5]}"
        )
    print(f"ok: {len(expected)} allowlist entries have matching fixtures")

    if not (ROOT / ".git").exists():
        print("skip: no .git directory; history validation unavailable")
        return 0
    shallow = git("rev-parse", "--is-shallow-repository").strip() == "true"
    if shallow:
        print("skip: shallow clone; full-history validation unavailable")
        return 0

    file_history, embedded = history_entries()
    union = file_history | embedded
    if union != expected:
        missing = sorted(expected - union)
        extra = sorted(union - expected)
        raise SystemExit(
            f"history/allowlist mismatch: missing={missing[:5]} extra={extra[:5]}"
        )
    print(
        f"ok: allowlist matches full history "
        f"({len(file_history)} file-history, {len(embedded)} embedded, "
        f"{len(union)} total)"
    )

    blobs = all_blob_hashes()
    file_blobs = {entry for entry in expected if entry[0] in blobs}
    embedded_only = expected - file_blobs
    print(
        f"ok: {len(file_blobs)} entries are file-history blobs; "
        f"{len(embedded_only)} are embedded-heredoc-only"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())