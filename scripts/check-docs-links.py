#!/usr/bin/env python3
"""Check repository-relative Markdown links and heading anchors.

By default this validates the install documentation surface. External URLs are
not fetched; only files and anchors in this checkout are checked. Exits 1 when
a link target or fragment is broken.

Usage:
    python3 scripts/check-docs-links.py [PATH ...]

PATH may be a Markdown file or a directory (searched recursively for *.md).
Relative PATHs are resolved from the repository root.
"""

from __future__ import annotations

import argparse
import pathlib
import re
import sys
from urllib.parse import unquote

ROOT = pathlib.Path(__file__).resolve().parents[1]

DEFAULT_TARGETS = (
    "README.md",
    "docs/install",
    "docs/DEPLOYMENT.md",
    "docs/PACKAGING.md",
    "docs/release/current-status.md",
    "docs/assets/readme/PROVENANCE.md",
)

LINK_RE = re.compile(r"!?\[[^\]]*\]\(([^)]*)\)")
INLINE_CODE_RE = re.compile(r"(`+)(?:(?!\1).)*?\1")
ATX_HEADING_RE = re.compile(r"^(#{1,6})\s+(.*?)\s*#*\s*$")
FENCE_RE = re.compile(r"^\s*(`{3,}|~{3,})")
SCHEME_RE = re.compile(r"^[A-Za-z][A-Za-z0-9+.-]*:")


def slugify(text: str) -> str:
    """Approximate GitHub's heading slug for in-repo anchors."""
    text = re.sub(r"<[^>]+>", "", text)
    text = re.sub(r"!\[([^\]]*)\]\([^)]*\)", r"\1", text)
    text = re.sub(r"\[([^\]]*)\]\([^)]*\)", r"\1", text)
    text = text.replace("`", "")
    text = text.lower()
    text = re.sub(r"[^\w\s-]", "", text, flags=re.UNICODE)
    # GitHub replaces each whitespace character individually; it does not
    # collapse runs, so "Operations & Troubleshooting" keeps two hyphens.
    return re.sub(r"\s", "-", text.strip())


def collect_anchors(text: str) -> set[str]:
    """Return the heading anchors GitHub would generate for ``text``."""
    anchors: set[str] = set()
    counts: dict[str, int] = {}
    fence: str | None = None
    lines = text.splitlines()

    for index, line in enumerate(lines):
        fence_match = FENCE_RE.match(line)
        if fence_match:
            marker = fence_match.group(1)[0]
            if fence is None:
                fence = marker
            elif fence == marker:
                fence = None
            continue
        if fence is not None:
            continue

        heading = None
        atx = ATX_HEADING_RE.match(line)
        if atx:
            heading = atx.group(2)
        elif line.strip() and index + 1 < len(lines):
            underline = lines[index + 1].strip()
            if underline and set(underline) <= {"="}:
                heading = line.strip()
            elif underline and set(underline) <= {"-"}:
                heading = line.strip()
        if heading is None:
            continue

        base = slugify(heading)
        occurrence = counts.get(base, 0)
        counts[base] = occurrence + 1
        anchors.add(base if occurrence == 0 else f"{base}-{occurrence}")

    return anchors


def parse_target(raw: str) -> str | None:
    raw = raw.strip()
    if not raw:
        return None
    if raw.startswith("<") and ">" in raw:
        return raw[1 : raw.index(">")]
    return raw.split()[0]


def iter_links(text: str):
    """Yield ``(line_number, target)`` for links outside code."""
    fence: str | None = None
    for line_number, line in enumerate(text.splitlines(), 1):
        fence_match = FENCE_RE.match(line)
        if fence_match:
            marker = fence_match.group(1)[0]
            if fence is None:
                fence = marker
            elif fence == marker:
                fence = None
            continue
        if fence is not None:
            continue

        stripped = INLINE_CODE_RE.sub("", line)
        for match in LINK_RE.finditer(stripped):
            target = parse_target(match.group(1))
            if target is not None:
                yield line_number, target


def markdown_files(targets: list[pathlib.Path]) -> list[pathlib.Path]:
    files: list[pathlib.Path] = []
    for target in targets:
        path = target if target.is_absolute() else ROOT / target
        if path.is_dir():
            files.extend(sorted(path.rglob("*.md")))
        elif path.suffix.lower() == ".md":
            files.append(path)
        else:
            print(f"check-docs-links: not a Markdown file or directory: {target}", file=sys.stderr)
    return files


def display_path(path: pathlib.Path) -> str:
    try:
        return str(path.resolve().relative_to(ROOT))
    except ValueError:
        return str(path)


def check_file(path: pathlib.Path) -> list[str]:
    problems: list[str] = []
    text = path.read_text(encoding="utf-8")
    anchor_cache: dict[pathlib.Path, set[str]] = {path.resolve(): collect_anchors(text)}
    label = display_path(path)

    for line_number, target in iter_links(text):
        if target.startswith(("#", "//")) or SCHEME_RE.match(target):
            continue

        target_path, _, fragment = target.partition("#")
        target_path = unquote(target_path)
        fragment = unquote(fragment)

        if target_path:
            resolved = (path.parent / target_path).resolve()
            if not resolved.exists():
                problems.append(
                    f"{label}:{line_number}: link target does not exist: {target}"
                )
                continue
        else:
            resolved = path.resolve()

        if fragment and resolved.suffix.lower() == ".md" and resolved.is_file():
            if resolved not in anchor_cache:
                anchor_cache[resolved] = collect_anchors(
                    resolved.read_text(encoding="utf-8")
                )
            if fragment not in anchor_cache[resolved]:
                problems.append(
                    f"{label}:{line_number}: missing anchor #{fragment} in "
                    f"{display_path(resolved)}"
                )

    return problems


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "paths",
        nargs="*",
        help="Markdown file or directory; defaults to the install docs surface",
    )
    args = parser.parse_args(argv)

    targets = [pathlib.Path(p) for p in args.paths] or [
        pathlib.Path(p) for p in DEFAULT_TARGETS
    ]
    files = markdown_files(targets)
    if not files:
        print("check-docs-links: no Markdown files matched", file=sys.stderr)
        return 1

    problems: list[str] = []
    for path in files:
        problems.extend(check_file(path))

    for problem in problems:
        print(problem, file=sys.stderr)
    if problems:
        print(
            f"check-docs-links: {len(problems)} broken link(s) in {len(files)} file(s)",
            file=sys.stderr,
        )
        return 1

    print(f"check-docs-links: OK ({len(files)} files)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
