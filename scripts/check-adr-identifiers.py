#!/usr/bin/env python3
"""Validate globally unique ADR identifiers, index rows, and redirect stubs.

Canonical ADRs live in ``docs/specs/adr/`` and are named ``NNN-slug.md`` with
an H1 of ``# ADR-NNN ...``. Canonical numbers must be unique across every
track; track-qualified identifiers such as ``ADR-001-WebUI`` are not canonical.
Filenames that look like ADRs but do not match ``NNN-slug.md`` are rejected;
unrelated files such as ``README.md`` are ignored.

A legacy identifier may be kept as a redirect stub. A redirect file keeps the
old ``NNN-slug.md`` filename and starts with::

    # Redirect: ADR-NNN-Track -> ADR-MMM

Its metadata region (the preamble after the H1, up to the first H2, excluding
fenced code, indented code, raw HTML blocks, HTML comments, code spans, and
setext heading text) must contain exactly one metadata line::

    Redirect: ADR-NNN-Track -> ADR-MMM

The legacy identifier must be track-qualified, the filename number must match
``NNN``, and ``ADR-MMM`` must name an existing canonical ADR. Redirects must
point directly at canonical ADRs: chains and loops are rejected. The stub body
must also link to the canonical target filename; image embeds (including links
inside their descriptions), links hidden in comments, CDATA, code spans, code
blocks, or raw HTML blocks, and links whose opening bracket is
backslash-escaped do not count.

Every canonical ADR must have a row in the ADR index, whose first cell links
``ADR-NNN`` to that canonical file. Index rows hidden in HTML comments, CDATA,
raw HTML blocks, fenced code, indented code, or code spans are not rendered
rows and do not satisfy the check. When validating the repository's default
ADR directory, the index defaults to ``docs/decisions/README.md``. Use
``--index`` for another tree or ``--no-index`` to disable the check.

Usage:
    python3 scripts/check-adr-identifiers.py [--adr-dir PATH]
                                             [--index PATH | --no-index]

``--adr-dir`` defaults to ``docs/specs/adr`` relative to the repository root
and exists so the guard can be exercised against throwaway trees in tests.
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass, field
import pathlib
import re
import sys
import urllib.parse

ROOT = pathlib.Path(__file__).resolve().parents[1]
DEFAULT_ADR_DIR = pathlib.Path("docs/specs/adr")
DEFAULT_INDEX = pathlib.Path("docs/decisions/README.md")

FILENAME_RE = re.compile(r"^(?P<number>\d{3})-(?P<slug>[a-z0-9-]+)\.md$")
ADR_LOOKING_RE = re.compile(r"^(?:\d|adr(?:$|[-_ .0-9]))", re.IGNORECASE)
CANONICAL_H1_RE = re.compile(r"^#\s+ADR-(?P<number>\d{3})(?P<rest>(?:\s|:).*)?$")
REDIRECT_H1_PREFIX_RE = re.compile(r"^#\s+Redirect\s*:", re.IGNORECASE)
REDIRECT_H1_RE = re.compile(
    r"^#\s+Redirect:\s*ADR-(?P<old>\d{3})-(?P<track>[A-Za-z][A-Za-z0-9]*)"
    r"\s*->\s*ADR-(?P<new>\d{3})\s*$"
)
REDIRECT_RE = re.compile(
    r"^Redirect:\s*ADR-(?P<old>\d{3})-(?P<track>[A-Za-z][A-Za-z0-9]*)"
    r"\s*->\s*ADR-(?P<new>\d{3})\s*$"
)
REDIRECT_PREFIX = "Redirect:"
FENCE_OPEN_RE = re.compile(r"^ {0,3}(?P<fence>`{3,}|~{3,})(?P<info>.*)$")
FENCE_CLOSE_RE = re.compile(r"^ {0,3}(?P<fence>`{3,}|~{3,})[ \t]*$")
BLANK_LINE_RE = re.compile(r"\n[ \t]*(?=\n|$)")
H2_RE = re.compile(r"^##\s+")
BLOCKQUOTE_PREFIX_RE = re.compile(r"^ {0,3}>[ \t]?")
LIST_MARKER_RE = re.compile(
    r"^(?P<lead> {0,3})(?P<marker>[-+*]|\d{1,9}[.)])(?P<space>[ \t]*)(?P<rest>.*)$"
)
THEMATIC_BREAK_RE = re.compile(
    r"^ {0,3}(?:(?:\*[ \t]*){3,}|(?:-[ \t]*){3,}|(?:_[ \t]*){3,})$"
)
ATX_HEADING_RE = re.compile(r"^ {0,3}(?P<level>#{1,6})(?:[ \t]|$)")
INLINE_LINK_RE = re.compile(
    r"\[[^\]]*\]\(\s*(?:<(?P<angle>[^>]+)>|(?P<target>[^)\s]+))"
    r"(?:\s+[^)]*)?\)"
)
INDEX_ROW_RE = re.compile(
    r"^\|\s*\[ADR-(?P<number>\d{3})\]\(\s*"
    r"(?:<(?P<angle>[^>]+)>|(?P<target>[^)\s]+))(?:\s+[^)]*)?\)\s*\|"
)
SETEXT_UNDERLINE_RE = re.compile(r"^ {0,3}(?P<marker>=+|-+)[ \t]*$")
HTML_COMMENT_RE = re.compile(r"^ {0,3}<!--")
HTML_PRE_RE = re.compile(
    r"^ {0,3}<(?:pre|script|style|textarea)(?=[ \t>]|$)", re.IGNORECASE
)
HTML_PI_RE = re.compile(r"^ {0,3}<\?")
HTML_DECL_RE = re.compile(r"^ {0,3}<![A-Za-z]")
HTML_CDATA_RE = re.compile(r"^ {0,3}<!\[CDATA\[")
HTML_BLOCK_TAG_RE = re.compile(
    r"^ {0,3}</?(?:address|article|aside|base|basefont|blockquote|body|caption"
    r"|center|col|colgroup|dd|details|dialog|dir|div|dl|dt|fieldset|figcaption"
    r"|figure|footer|form|frame|frameset|h[1-6]|head|header|hr|html|iframe"
    r"|legend|li|link|main|menu|menuitem|nav|noframes|ol|optgroup|option|p"
    r"|param|search|section|summary|table|tbody|td|tfoot|th|thead|title|tr"
    r"|track|ul)(?=[ \t>]|$|/>)",
    re.IGNORECASE,
)
HTML_COMPLETE_TAG_RE = re.compile(
    r"^ {0,3}(?:"
    r"</[A-Za-z][A-Za-z0-9-]*[ \t]*>"
    r"|<[A-Za-z][A-Za-z0-9-]*"
    r"(?:[ \t]+[A-Za-z_:][A-Za-z0-9_.:-]*"
    r"(?:[ \t]*=[ \t]*(?:[^ \t\n\"'=<>`]+|'[^']*'|\"[^\"]*\"))?"
    r")*"
    r"[ \t]*/?>"
    r")[ \t]*$"
)
HTML_T1_END_RE = re.compile(r"</(?:pre|script|style|textarea)>", re.IGNORECASE)


@dataclass
class BlockInfo:
    """Rendered-block facts needed by the metadata-region check."""

    # Setext heading text is a heading, not a standalone metadata line.
    metadata_hidden_lines: set[int] = field(default_factory=set)
    # First lines of top-level H2 headings (ATX or setext).
    metadata_h2_lines: set[int] = field(default_factory=set)


def display_path(path: pathlib.Path) -> str:
    try:
        return str(path.resolve().relative_to(ROOT))
    except ValueError:
        return str(path)


def blank_span(chars: list[str], start: int, end: int) -> None:
    """Blank a source span while preserving line breaks and column positions."""
    for index in range(start, end):
        if chars[index] != "\n":
            chars[index] = " "


def code_span_end(text: str, start: int) -> int | None:
    """Return the end of the code span opened at ``start``, if it closes.

    Code spans cannot cross a blank line or a fenced-code block boundary.
    """
    index = start
    while index < len(text) and text[index] == "`":
        index += 1
    ticks = index - start

    while index < len(text):
        if text[index] == "\n":
            if BLANK_LINE_RE.match(text, index):
                return None
            line_start = index + 1
            line_end = text.find("\n", line_start)
            if line_end == -1:
                line_end = len(text)
            if FENCE_OPEN_RE.match(text[line_start:line_end]):
                return None
        if text[index] == "`":
            run_end = index
            while run_end < len(text) and text[run_end] == "`":
                run_end += 1
            if run_end - index == ticks:
                return run_end
            index = run_end
            continue
        index += 1
    return None


def advance_column(column: int, text: str) -> int:
    for char in text:
        if char == "\t":
            column += 4 - (column % 4)
        else:
            column += 1
    return column


def consume_indent(
    line: str, start: int, target: int, column: int
) -> tuple[int, int] | None:
    """Consume indentation up to absolute ``target`` columns."""
    index = start
    while index < len(line) and column < target:
        if line[index] == " ":
            column += 1
        elif line[index] == "\t":
            column += 4 - (column % 4)
        else:
            break
        index += 1
    return (index, column) if column >= target else None


def match_existing_containers(
    line: str, stack: list[tuple[str, int | None]]
) -> tuple[list[tuple[str, int | None]], int, int]:
    """Match the open container stack against ``line``."""
    matched: list[tuple[str, int | None]] = []
    position = 0
    column = 0
    for container in stack:
        if container[0] == "quote":
            marker = BLOCKQUOTE_PREFIX_RE.match(line[position:])
            if marker is None:
                break
            position += marker.end()
            column = advance_column(column, marker.group(0))
            matched.append(container)
            continue

        # Blank lines belong to an open list item even without indentation.
        if not line[position:].strip(" \t"):
            column = advance_column(column, line[position:])
            position = len(line)
            matched.append(container)
            continue
        consumed = consume_indent(line, position, container[1] or 0, column)
        if consumed is None:
            break
        position, column = consumed
        matched.append(container)
    return matched, position, column


def parse_containers(
    line: str, stack: list[tuple[str, int | None]]
) -> tuple[list[tuple[str, int | None]], int]:
    """Match open containers and open any new blockquote/list containers."""
    containers, position, column = match_existing_containers(line, stack)
    containers = list(containers)

    while True:
        quote = BLOCKQUOTE_PREFIX_RE.match(line[position:])
        if quote is not None:
            position += quote.end()
            column = advance_column(column, quote.group(0))
            containers.append(("quote", None))
            continue

        # Thematic breaks take precedence over list-marker interpretation.
        if THEMATIC_BREAK_RE.match(line[position:]):
            break
        marker = LIST_MARKER_RE.match(line[position:])
        if marker is None:
            break
        space = marker.group("space")
        rest = marker.group("rest")
        if not space and rest:
            # ``-foo`` is not a list item.
            break

        lead = len(marker.group("lead"))
        marker_end = column + lead + len(marker.group("marker"))
        if not space:
            content_start = position + lead + len(marker.group("marker"))
            content_indent = marker_end + 1
            column = marker_end
        else:
            column = marker_end
            for char in space:
                if char == " ":
                    column += 1
                else:
                    column += 4 - (column % 4)
            width = column - marker_end
            if width <= 4:
                content_start = (
                    position + lead + len(marker.group("marker")) + len(space)
                )
                content_indent = column
            else:
                # More than four spaces after the marker: one space belongs
                # to the marker, the rest is indented content.
                content_start = (
                    position + lead + len(marker.group("marker")) + 1
                )
                content_indent = marker_end + 1
                column = advance_column(marker_end, space[:1])
        position = content_start
        containers.append(("list", content_indent))

    return containers, position


def leading_indent_columns(text: str) -> int:
    column = 0
    for char in text:
        if char == " ":
            column += 1
        elif char == "\t":
            column += 4 - (column % 4)
        else:
            break
    return column


def is_closing_fence(content: str, fence: dict) -> bool:
    closing = FENCE_CLOSE_RE.match(content)
    return bool(
        closing is not None
        and closing.group("fence")[0] == fence["char"]
        and len(closing.group("fence")) >= fence["length"]
    )


def html_block_kind(content: str, paragraph_open: bool) -> str | None:
    """Return the CommonMark HTML block type started by ``content``.

    Types 1-6 may interrupt a paragraph. Type 7 may not, so it is offered
    only when no paragraph is open.
    """
    if HTML_COMMENT_RE.match(content):
        return "t2"
    if HTML_PRE_RE.match(content):
        return "t1"
    if HTML_PI_RE.match(content):
        return "t3"
    if HTML_DECL_RE.match(content):
        return "t4"
    if HTML_CDATA_RE.match(content):
        return "t5"
    if HTML_BLOCK_TAG_RE.match(content):
        return "t6"
    if not paragraph_open and HTML_COMPLETE_TAG_RE.match(content):
        return "t7"
    return None


def html_block_terminated(content: str, kind: str) -> bool:
    """Return true when ``content`` meets the end condition of ``kind``."""
    if kind == "t1":
        return HTML_T1_END_RE.search(content) is not None
    if kind == "t2":
        return "-->" in content
    if kind == "t3":
        return "?>" in content
    if kind == "t4":
        return ">" in content
    if kind == "t5":
        return "]]>" in content
    # Types 6 and 7 end at the following blank line (or end of document).
    return not content.strip(" \t")


def blank_non_rendered_blocks(
    lines: list[str], block_info: BlockInfo | None = None
) -> list[str]:
    """Blank fenced code, indented code, and CommonMark HTML blocks.

    Fenced code and HTML blocks are tracked across lines, including
    blockquote/list container prefixes. Setext underlines are resolved before
    list-marker parsing so they cannot be mistaken for a list item. When
    ``block_info`` is supplied, top-level setext heading text and H2 starts
    are recorded so metadata cannot be hidden in heading text and an H2 ends
    the metadata region.
    """
    rendered = list(lines)
    containers: list[tuple[str, int | None]] = []
    fence: dict | None = None
    html_block: dict | None = None
    paragraph_open = False
    paragraph_lines: list[int] = []
    paragraph_containers: list[tuple[str, int | None]] = []

    for lineno, line in enumerate(lines):
        if fence is not None:
            matched, position, _ = match_existing_containers(line, fence["stack"])
            if len(matched) == len(fence["stack"]):
                rendered[lineno] = " " * len(line)
                if is_closing_fence(line[position:], fence):
                    fence = None
                    containers = list(matched)
                    paragraph_open = False
                    paragraph_lines = []
                    paragraph_containers = []
                continue
            # The container holding the fence ended, so the fence ends too.
            fence = None

        if html_block is not None:
            matched, position, _ = match_existing_containers(
                line, html_block["stack"]
            )
            if len(matched) == len(html_block["stack"]):
                rendered[lineno] = " " * len(line)
                if html_block_terminated(line[position:], html_block["kind"]):
                    html_block = None
                    containers = list(matched)
                    paragraph_open = False
                    paragraph_lines = []
                    paragraph_containers = []
                continue
            # The container holding the block ended, so the block ends too.
            html_block = None

        if paragraph_open and list(containers) == paragraph_containers:
            # Resolve setext underlines before container parsing, which would
            # otherwise read ``-`` as an empty list item. The underline must
            # be in the same container context as the paragraph.
            matched, position, _ = match_existing_containers(line, containers)
            underline = SETEXT_UNDERLINE_RE.match(line[position:])
            if len(matched) == len(containers) and underline is not None:
                # The underline itself renders nothing; blanking it also
                # keeps inline spans from crossing this block boundary.
                rendered[lineno] = " " * len(line)
                if block_info is not None and not containers:
                    block_info.metadata_hidden_lines.update(paragraph_lines)
                    if underline.group("marker")[0] == "-":
                        block_info.metadata_h2_lines.add(min(paragraph_lines))
                paragraph_open = False
                paragraph_lines = []
                paragraph_containers = []
                continue

        containers, position = parse_containers(line, containers)
        content = line[position:]
        if not content.strip(" \t"):
            paragraph_open = False
            paragraph_lines = []
            paragraph_containers = []
            continue

        if leading_indent_columns(content) >= 4:
            if not paragraph_open:
                rendered[lineno] = " " * len(line)
                continue
            # Indented code cannot interrupt a paragraph; this is a
            # continuation line, not a code block.
            paragraph_lines.append(lineno)
            continue

        opening = FENCE_OPEN_RE.match(content)
        if opening is not None:
            marker = opening.group("fence")
            info = opening.group("info")
            if marker[0] == "~" or "`" not in info:
                fence = {
                    "char": marker[0],
                    "length": len(marker),
                    "stack": list(containers),
                }
                rendered[lineno] = " " * len(line)
                paragraph_open = False
                paragraph_lines = []
                paragraph_containers = []
                continue

        heading = ATX_HEADING_RE.match(content)
        if heading is not None:
            if (
                block_info is not None
                and not containers
                and len(heading.group("level")) == 2
            ):
                block_info.metadata_h2_lines.add(lineno)
            paragraph_open = False
            paragraph_lines = []
            paragraph_containers = []
            continue
        if THEMATIC_BREAK_RE.match(content):
            paragraph_open = False
            paragraph_lines = []
            paragraph_containers = []
            continue
        html_kind = html_block_kind(content, paragraph_open)
        if html_kind is not None:
            html_block = {"kind": html_kind, "stack": list(containers)}
            rendered[lineno] = " " * len(line)
            paragraph_open = False
            paragraph_lines = []
            paragraph_containers = []
            # A start line that also meets the end condition closes the block
            # immediately (the block contains just that line).
            if html_block_terminated(content, html_kind):
                html_block = None
            continue

        if not paragraph_open:
            paragraph_containers = list(containers)
            paragraph_lines = [lineno]
        else:
            paragraph_lines.append(lineno)
        paragraph_open = True

    return rendered


def is_escaped(text: str, index: int) -> bool:
    backslashes = 0
    index -= 1
    while index >= 0 and text[index] == "\\":
        backslashes += 1
        index -= 1
    return backslashes % 2 == 1


def matching_bracket(text: str, opening: int) -> int | None:
    """Return the ``]`` matching the ``[`` at ``opening``."""
    depth = 0
    index = opening
    while index < len(text):
        char = text[index]
        if char == "\\":
            index += 2
            continue
        if char == "[":
            depth += 1
        elif char == "]":
            depth -= 1
            if depth == 0:
                return index
        index += 1
    return None


def inline_destination_end(text: str, opening: int) -> int | None:
    """Return the offset just past an inline ``(...)`` destination/title."""
    index = opening + 1
    while index < len(text) and text[index] in " \t":
        index += 1
    if index >= len(text):
        return None

    if text[index] == "<":
        index += 1
        while index < len(text):
            if text[index] == "\\" and index + 1 < len(text):
                index += 2
                continue
            if text[index] == ">":
                break
            if text[index] == "\n":
                return None
            index += 1
        if index >= len(text) or text[index] != ">":
            return None
        index += 1
    else:
        depth = 0
        while index < len(text):
            char = text[index]
            if char == "\\" and index + 1 < len(text):
                index += 2
                continue
            if char == "(":
                depth += 1
                index += 1
                continue
            if char == ")":
                if depth == 0:
                    break
                depth -= 1
                index += 1
                continue
            if char in " \t\n" or char == "<":
                break
            index += 1
        if depth:
            return None

    while index < len(text) and text[index] in " \t":
        index += 1
    if index < len(text) and text[index] == ")":
        return index + 1

    if index < len(text) and text[index] in "\"'(":
        closing = {"\"": "\"", "'": "'", "(": ")"}[text[index]]
        index += 1
        while index < len(text):
            if text[index] == "\\" and index + 1 < len(text):
                index += 2
                continue
            if text[index] == closing:
                break
            index += 1
        if index >= len(text) or text[index] != closing:
            return None
        index += 1
        while index < len(text) and text[index] in " \t":
            index += 1
        if index < len(text) and text[index] == ")":
            return index + 1
    return None


def image_span_end(text: str, bang: int) -> int | None:
    """Return the end of an image span whose ``!`` is at ``bang``."""
    if is_escaped(text, bang) or bang + 1 >= len(text):
        return None
    if text[bang + 1] != "[":
        return None
    closing = matching_bracket(text, bang + 1)
    if closing is None:
        return None

    if closing + 1 < len(text) and text[closing + 1] == "(":
        return inline_destination_end(text, closing + 1)
    if closing + 1 < len(text) and text[closing + 1] == "[":
        # Full/collapsed reference-style image: the description is alt text,
        # not rendered links. Shortcut images cannot contain nested brackets
        # in a valid reference label, so they need no special handling.
        label_end = closing + 2
        while label_end < len(text):
            if text[label_end] == "\\":
                label_end += 2
                continue
            if text[label_end] == "]":
                return label_end + 1
            label_end += 1
    return None


def blank_image_spans(text: str) -> str:
    """Blank image spans so links in alt descriptions are not body links."""
    chars = list(text)
    index = 0
    while index < len(text):
        if text[index] == "!":
            span_end = image_span_end(text, index)
            if (
                span_end is not None
                and BLANK_LINE_RE.search(text, index, span_end) is None
            ):
                # Image descriptions cannot cross a block boundary/blank line.
                blank_span(chars, index, span_end)
                index = span_end
                continue
        index += 1
    return "".join(chars)


def renderable_lines(
    lines: list[str], block_info: BlockInfo | None = None
) -> list[str]:
    """Blank non-rendered Markdown while preserving line/column positions.

    Block handling covers fenced code (including blockquote/list containers),
    indented code, CommonMark HTML blocks, and setext heading structure.
    Inline handling covers HTML comments, CDATA, code spans, and image spans
    (whose descriptions are alt text, not rendered links).
    """
    if not lines:
        return []

    text = "\n".join(blank_non_rendered_blocks(lines, block_info))
    chars = list(text)
    index = 0
    while index < len(text):
        if text.startswith("<!--", index):
            comment_end = text.find("-->", index + 4)
            if comment_end == -1:
                # An unclosed inline comment is literal text. It must not
                # hide the rest of the document.
                index += 4
                continue
            span_end = comment_end + 3
            if BLANK_LINE_RE.search(text, index, span_end) is not None:
                # Inline HTML cannot cross a block boundary/blank line.
                index += 4
                continue
            blank_span(chars, index, span_end)
            index = span_end
            continue

        if text.startswith("<![CDATA[", index):
            # A block-level CDATA (start of line) was already blanked by the
            # block pass; what remains starts mid-paragraph, where an unclosed
            # CDATA renders as literal text, not a raw span.
            cdata_end = text.find("]]>", index + 9)
            if cdata_end == -1:
                index += 9
                continue
            span_end = cdata_end + 3
            if BLANK_LINE_RE.search(text, index, span_end) is not None:
                # Inline CDATA cannot cross a block boundary/blank line.
                index += 9
                continue
            blank_span(chars, index, span_end)
            index = span_end
            continue

        if text[index] == "`":
            run_end = index
            while run_end < len(text) and text[run_end] == "`":
                run_end += 1
            span_end = code_span_end(text, index)
            if span_end is None:
                index = run_end
            else:
                blank_span(chars, index, span_end)
                index = span_end
            continue

        index += 1

    return blank_image_spans("".join(chars)).split("\n")


def iter_metadata_region(
    lines: list[str], block_info: BlockInfo | None = None
):
    """Yield rendered metadata after the H1 and before the first H2 heading.

    Setext heading text is heading content rather than a paragraph metadata
    line, even when it starts with ``Redirect:``. A setext H2 also ends the
    metadata region at the first line of its heading text.
    """
    hidden_lines = block_info.metadata_hidden_lines if block_info else set()
    h2_lines = block_info.metadata_h2_lines if block_info else set()
    for lineno in range(1, len(lines)):
        if lineno in h2_lines or H2_RE.match(lines[lineno]):
            break
        if lineno in hidden_lines:
            continue
        yield lineno, lines[lineno]


def resolve_link_target(source: pathlib.Path, raw_target: str) -> pathlib.Path | None:
    """Resolve a local Markdown link target relative to ``source``."""
    parsed = urllib.parse.urlsplit(raw_target.strip())
    if parsed.scheme or parsed.netloc or not parsed.path:
        return None
    return (source.parent / urllib.parse.unquote(parsed.path)).resolve()


def is_image_link(line: str, link_start: int) -> bool:
    """Return true when the ``[`` at ``link_start`` belongs to ``![alt](...)``."""
    if link_start == 0 or line[link_start - 1] != "!":
        return False
    backslashes = 0
    index = link_start - 2
    while index >= 0 and line[index] == "\\":
        backslashes += 1
        index -= 1
    return backslashes % 2 == 0


def body_links(path: pathlib.Path, lines: list[str]) -> list[pathlib.Path]:
    """Return local non-image link targets in the rendered body of an ADR.

    A link whose opening bracket is backslash-escaped (an odd number of
    backslashes immediately before ``[``) renders as literal text, not a
    link, and does not count.
    """
    targets: list[pathlib.Path] = []
    for line in lines[1:]:
        for match in INLINE_LINK_RE.finditer(line):
            if is_escaped(line, match.start()):
                continue
            if is_image_link(line, match.start()):
                continue
            raw_target = match.group("angle") or match.group("target")
            target = resolve_link_target(path, raw_target)
            if target is not None:
                targets.append(target)
    return targets


def check_index(
    index_path: pathlib.Path, canonical: dict[int, pathlib.Path]
) -> list[str]:
    """Require a first-cell ``ADR-NNN`` row for every canonical ADR."""
    if not index_path.is_file():
        return [f"{display_path(index_path)}: ADR index does not exist"]

    rows: dict[int, list[pathlib.Path]] = {}
    lines = renderable_lines(index_path.read_text(encoding="utf-8").splitlines())
    for line in lines:
        match = INDEX_ROW_RE.match(line)
        if match is None:
            continue
        raw_target = match.group("angle") or match.group("target")
        target = resolve_link_target(index_path, raw_target)
        if target is not None:
            rows.setdefault(int(match.group("number")), []).append(target)

    errors: list[str] = []
    for number, path in sorted(canonical.items()):
        if path.resolve() not in rows.get(number, []):
            errors.append(
                f"{display_path(index_path)}: missing canonical index row for "
                f"ADR-{number:03d} -> {path.name}"
            )
    return errors


def check_adr_dir(
    adr_dir: pathlib.Path, index_path: pathlib.Path | None = None
) -> tuple[list[str], int, int]:
    """Return ``(errors, canonical_count, redirect_count)`` for ``adr_dir``."""
    errors: list[str] = []
    canonical: dict[int, pathlib.Path] = {}
    redirects: dict[str, tuple[pathlib.Path, int]] = {}
    rendered_by_path: dict[pathlib.Path, list[str]] = {}
    numbers_seen: set[int] = set()

    if not adr_dir.is_dir():
        return [f"{display_path(adr_dir)}: ADR directory does not exist"], 0, 0

    for path in sorted(adr_dir.iterdir()):
        if not path.is_file():
            continue
        filename = FILENAME_RE.match(path.name)
        if filename is None:
            if ADR_LOOKING_RE.match(path.name):
                errors.append(
                    f"{display_path(path)}: malformed ADR filename; "
                    "expected NNN-slug.md with a lowercase slug"
                )
            # Unrelated documents (for example README.md) are outside this
            # guard's contract.
            continue

        number = int(filename.group("number"))
        numbers_seen.add(number)
        text = path.read_text(encoding="utf-8")
        lines = text.splitlines()
        block_info = BlockInfo()
        rendered = renderable_lines(lines, block_info)
        rendered_by_path[path] = rendered
        # Classification uses rendered text so comments/code cannot create an
        # H1 or redirect metadata that a Markdown reader would never see.
        h1 = rendered[0] if rendered else ""
        canonical_h1 = CANONICAL_H1_RE.match(h1)

        if canonical_h1 is not None:
            # An H1 makes this a canonical ADR. Body lines that happen to
            # start with "Redirect:" are prose/code, never redirect metadata.
            h1_number = int(canonical_h1.group("number"))
            if h1_number != number:
                errors.append(
                    f"{display_path(path)}: filename number {number:03d} does "
                    f"not match H1 identifier ADR-{h1_number:03d}"
                )
            if number in canonical:
                errors.append(
                    f"{display_path(path)}: duplicate canonical ADR number "
                    f"ADR-{number:03d} (already used by "
                    f"{display_path(canonical[number])})"
                )
            else:
                canonical[number] = path
            continue

        redirect_h1 = REDIRECT_H1_RE.match(h1)
        redirect_h1_like = REDIRECT_H1_PREFIX_RE.match(h1)
        metadata_lines = [
            (lineno, line)
            for lineno, line in iter_metadata_region(rendered, block_info)
            if line.startswith(REDIRECT_PREFIX)
        ]

        if redirect_h1 is None and redirect_h1_like is None and not metadata_lines:
            errors.append(
                f"{display_path(path)}: missing canonical H1 '# ADR-NNN ...' "
                "or valid Redirect metadata"
            )
            continue

        if not metadata_lines:
            errors.append(
                f"{display_path(path)}: redirect stub is missing "
                "'Redirect: ADR-NNN-Track -> ADR-MMM' metadata"
            )
            continue
        if len(metadata_lines) > 1:
            errors.append(
                f"{display_path(path)}: multiple Redirect metadata lines"
            )
        redirect_match = REDIRECT_RE.match(metadata_lines[0][1])
        if redirect_match is None:
            errors.append(
                f"{display_path(path)}: malformed Redirect metadata; "
                "expected 'Redirect: ADR-NNN-Track -> ADR-MMM'"
            )
            continue

        if redirect_h1 is None:
            errors.append(
                f"{display_path(path)}: redirect stub must start with "
                "'# Redirect: ADR-NNN-Track -> ADR-MMM'"
            )
        elif (
            redirect_h1.group("old"),
            redirect_h1.group("track"),
            redirect_h1.group("new"),
        ) != (
            redirect_match.group("old"),
            redirect_match.group("track"),
            redirect_match.group("new"),
        ):
            errors.append(
                f"{display_path(path)}: redirect H1 does not match "
                "its Redirect metadata"
            )

        old_number = int(redirect_match.group("old"))
        track = redirect_match.group("track")
        new_number = int(redirect_match.group("new"))
        if old_number != number:
            errors.append(
                f"{display_path(path)}: filename number {number:03d} does not "
                f"match redirect legacy number {old_number:03d}"
            )
        if new_number == old_number:
            errors.append(
                f"{display_path(path)}: redirect must change the ADR number "
                f"(ADR-{old_number:03d}-{track} -> ADR-{new_number:03d})"
            )
        legacy_id = f"ADR-{old_number:03d}-{track}"
        if legacy_id in redirects:
            errors.append(
                f"{display_path(path)}: duplicate redirect for {legacy_id}"
            )
        else:
            redirects[legacy_id] = (path, new_number)

    for legacy_id, (path, new_number) in sorted(redirects.items()):
        target = canonical.get(new_number)
        if target is None:
            if new_number in numbers_seen:
                reason = "target is not a canonical ADR (redirect chains/loops are forbidden)"
            else:
                reason = "target canonical ADR does not exist"
            errors.append(
                f"{display_path(path)}: {legacy_id} -> ADR-{new_number:03d}: {reason}"
            )
            continue
        if target == path:
            errors.append(f"{display_path(path)}: redirect points to itself")
            continue
        if target.resolve() not in body_links(path, rendered_by_path[path]):
            errors.append(
                f"{display_path(path)}: redirect body must link to canonical "
                f"target {target.name}"
            )

    if index_path is not None:
        errors.extend(check_index(index_path, canonical))

    return errors, len(canonical), len(redirects)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--adr-dir",
        default=str(DEFAULT_ADR_DIR),
        help="ADR directory to validate (default: docs/specs/adr)",
    )
    index_group = parser.add_mutually_exclusive_group()
    index_group.add_argument(
        "--index",
        help=(
            "ADR index to validate (default: docs/decisions/README.md when "
            "--adr-dir is the repository default)"
        ),
    )
    index_group.add_argument(
        "--no-index",
        action="store_true",
        help="skip ADR index completeness checks",
    )
    args = parser.parse_args(argv)

    adr_dir = pathlib.Path(args.adr_dir)
    if not adr_dir.is_absolute():
        adr_dir = ROOT / adr_dir
    adr_dir = adr_dir.resolve()

    index_path = None
    if not args.no_index:
        if args.index is not None:
            index_path = pathlib.Path(args.index)
            if not index_path.is_absolute():
                index_path = ROOT / index_path
        elif adr_dir == (ROOT / DEFAULT_ADR_DIR).resolve():
            index_path = ROOT / DEFAULT_INDEX

    errors, canonical_count, redirect_count = check_adr_dir(adr_dir, index_path)
    for error in errors:
        print(f"check-adr-identifiers: {error}", file=sys.stderr)
    if errors:
        print(
            f"check-adr-identifiers: {len(errors)} error(s) in "
            f"{display_path(adr_dir)}",
            file=sys.stderr,
        )
        return 1

    print(
        f"check-adr-identifiers: OK "
        f"({canonical_count} canonical ADRs, {redirect_count} redirects)"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())