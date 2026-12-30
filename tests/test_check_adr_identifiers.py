"""Unit tests for scripts/check-adr-identifiers.py.

The guard keeps ADR numbers globally unique across the core, designer, and
WebUI tracks while allowing legacy track-qualified identifiers to survive as
redirect stubs. Tests build throwaway ADR directories so the real corpus only
needs to change when an ADR is added or renumbered.
"""

import pathlib
import re
import subprocess
import sys
import tempfile
import unittest

ROOT = pathlib.Path(__file__).resolve().parents[1]
SCRIPT = ROOT / "scripts" / "check-adr-identifiers.py"
ADR_DIR = ROOT / "docs" / "specs" / "adr"

EXPECTED_CANONICAL_FILES = """
001-node-runtime-split.md
002-control-plane-boundary.md
003-node-state-machine.md
004-storage-datapath.md
005-network-service-model.md
006-partition-policy.md
007-upgrade-rollback.md
008-error-handling-patterns.md
009-logging-and-observability.md
010-async-runtime-safety.md
011-single-node-controlplane.md
012-disk-migration-precopy.md
013-network-overlay-vxlan-ebpf.md
014-api-evolution.md
015-layered-ecosystem-compatibility.md
016-evolve-chv-agent-into-cellhv-core.md
017-core-compatibility-invariants.md
018-libvirt-delegation-over-core-api.md
019-stable-core-host-identity-and-nodecache-authority.md
020-per-vm-systemd-supervision-and-exclusivity.md
021-stretched-l2-vxlan-her-wireguard-fabric.md
022-dual-vm-boot-model.md
023-netbox-projection.md
024-netbox-test-doubles-and-demo-gate.md
025-native-monitoring-architecture.md
026-optional-monitor-agent-and-guest-identity.md
027-monitoring-history-alerts-and-export.md
028-volvisor-storage-orchestration.md
029-multi-host-dispatch.md
030-cluster-topology-and-control-plane-availability.md
031-shared-storage-migration-substrate.md
032-cluster-network-vlan-model.md
033-live-migration-shared-storage.md
034-ha-fencing-and-failure-recovery.md
035-rolling-upgrade-and-cluster-compatibility.md
036-backup-and-restore-architecture.md
037-designer-first-class-surface.md
038-designer-svelte-flow.md
039-designer-yaml-source-of-truth.md
040-designer-validation-plan-apply.md
041-designer-separate-desired-vs-live.md
042-designer-no-tosca-engine.md
043-webui-product-principles.md
044-webui-architecture-boundary.md
045-webui-navigation-model.md
046-webui-task-and-state-model.md
047-webui-design-system-direction.md
048-webui-navigation-revised.md
049-storage-class-roadmap.md
050-retire-legacy-authority.md
051-active-passive-control-plane-replication.md
052-live-vm-cpu-memory-hotplug-reservations.md
053-online-volume-and-network-attachment.md
054-virtio-balloon-and-memory-reclaim.md
055-vm-performance-profiles.md
056-migration-memory-stream-tls.md
057-graphical-console-proxy.md
058-console-trust-and-enrollment-hardening.md
""".split()

EXPECTED_REDIRECTS = {
    "ADR-001-Designer": ("ADR-037", "037-designer-first-class-surface.md"),
    "ADR-002-Designer": ("ADR-038", "038-designer-svelte-flow.md"),
    "ADR-003-Designer": ("ADR-039", "039-designer-yaml-source-of-truth.md"),
    "ADR-004-Designer": ("ADR-040", "040-designer-validation-plan-apply.md"),
    "ADR-005-Designer": ("ADR-041", "041-designer-separate-desired-vs-live.md"),
    "ADR-006-Designer": ("ADR-042", "042-designer-no-tosca-engine.md"),
    "ADR-001-WebUI": ("ADR-043", "043-webui-product-principles.md"),
    "ADR-002-WebUI": ("ADR-044", "044-webui-architecture-boundary.md"),
    "ADR-003-WebUI": ("ADR-045", "045-webui-navigation-model.md"),
    "ADR-004-WebUI": ("ADR-046", "046-webui-task-and-state-model.md"),
    "ADR-005-WebUI": ("ADR-047", "047-webui-design-system-direction.md"),
    "ADR-006-WebUI": ("ADR-048", "048-webui-navigation-revised.md"),
}


class AdrIdentifierTests(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory()
        self.dir = pathlib.Path(self._tmp.name)

    def tearDown(self):
        self._tmp.cleanup()

    def write(self, name, contents):
        path = self.dir / name
        path.write_text(contents, encoding="utf-8")
        return path

    def write_index(self, rows):
        lines = ["| ADR | Title |", "|-----|-------|"]
        for number, filename in rows:
            lines.append(f"| [ADR-{number:03d}]({filename}) | Title |")
        return self.write("index.md", "\n".join(lines) + "\n")

    def run_checker(self, adr_dir=None, index=None):
        target = self.dir if adr_dir is None else adr_dir
        command = [
            sys.executable,
            "-B",
            str(SCRIPT),
            "--adr-dir",
            str(target),
        ]
        if index is None:
            command.append("--no-index")
        else:
            command.extend(["--index", str(index)])
        return subprocess.run(command, capture_output=True, text=True)

    def test_unique_canonical_adrs_pass(self):
        self.write("001-node-runtime-split.md", "# ADR-001 — Node Runtime Split\n")
        self.write(
            "037-designer-first-class-surface.md",
            "# ADR-037 — Designer First-Class Surface\n",
        )
        self.write("043-webui-product-principles.md", "# ADR-043 — WebUI Principles\n")

        result = self.run_checker()

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("3 canonical ADRs", result.stdout)

    def test_duplicate_canonical_number_fails(self):
        self.write("001-node-runtime-split.md", "# ADR-001 — Node Runtime Split\n")
        self.write(
            "001-designer-first-class-surface.md",
            "# ADR-001 — Designer First-Class Surface\n",
        )

        result = self.run_checker()

        self.assertEqual(result.returncode, 1)
        self.assertIn("duplicate canonical ADR number", result.stderr)

    def test_filename_and_h1_must_agree(self):
        self.write("037-designer-first-class-surface.md", "# ADR-038 — Wrong Number\n")

        result = self.run_checker()

        self.assertEqual(result.returncode, 1)
        self.assertIn("does not match H1 identifier", result.stderr)

    def test_track_qualified_canonical_id_is_rejected(self):
        self.write(
            "037-designer-first-class-surface.md",
            "# ADR-037-Designer First-Class Surface\n",
        )

        result = self.run_checker()

        self.assertEqual(result.returncode, 1)
        self.assertIn("missing canonical H1", result.stderr)

    def test_non_adr_files_are_ignored(self):
        self.write("001-node-runtime-split.md", "# ADR-001 — Node Runtime Split\n")
        self.write("README.md", "# Local notes\n")
        self.write("index.md", "not an ADR\n")

        result = self.run_checker()

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("1 canonical ADRs", result.stdout)

    def test_custom_adr_dir_skips_repository_index_by_default(self):
        self.write("001-node-runtime-split.md", "# ADR-001 — Node Runtime Split\n")

        result = subprocess.run(
            [
                sys.executable,
                "-B",
                str(SCRIPT),
                "--adr-dir",
                str(self.dir),
            ],
            capture_output=True,
            text=True,
        )

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("1 canonical ADRs", result.stdout)

    def test_malformed_adr_looking_filenames_fail(self):
        self.write("001-node-runtime-split.md", "# ADR-001 — Node Runtime Split\n")
        malformed = [
            "001-Node-Runtime.md",
            "001_node-runtime.md",
            "001-node_runtime.md",
            "001-node-runtime-split.MD",
            "0001-node-runtime.md",
            "12-node-runtime.md",
            "ADR-001-node-runtime.md",
            "adr-001-node-runtime.md",
        ]
        for name in malformed:
            with self.subTest(name=name):
                path = self.write(name, "# ADR-001 — Malformed\n")
                result = self.run_checker()
                self.assertEqual(result.returncode, 1)
                self.assertIn("malformed ADR filename", result.stderr)
                path.unlink()

    def test_canonical_body_redirect_lines_are_not_metadata(self):
        self.write(
            "001-node-runtime-split.md",
            "\n".join(
                [
                    "# ADR-001 — Node Runtime Split",
                    "",
                    "Redirect: ADR-001-Designer -> ADR-037",
                    "",
                    "```text",
                    "Redirect: ADR-002-Designer -> ADR-038",
                    "```",
                    "",
                ]
            ),
        )

        result = self.run_checker()

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("1 canonical ADRs, 0 redirects", result.stdout)

    def test_index_rows_cover_all_canonical_adrs_pass(self):
        self.write("001-node-runtime-split.md", "# ADR-001 — Node Runtime Split\n")
        self.write(
            "037-designer-first-class-surface.md",
            "# ADR-037 — Designer First-Class Surface\n",
        )
        index = self.write_index(
            [
                (1, "001-node-runtime-split.md"),
                (37, "037-designer-first-class-surface.md"),
            ]
        )

        result = self.run_checker(index=index)

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("2 canonical ADRs", result.stdout)

    def test_missing_canonical_index_row_fails(self):
        self.write("001-node-runtime-split.md", "# ADR-001 — Node Runtime Split\n")
        self.write(
            "037-designer-first-class-surface.md",
            "# ADR-037 — Designer First-Class Surface\n",
        )
        index = self.write_index([(1, "001-node-runtime-split.md")])

        result = self.run_checker(index=index)

        self.assertEqual(result.returncode, 1)
        self.assertIn("missing canonical index row for ADR-037", result.stderr)

    def test_canonical_index_row_must_link_to_canonical_file(self):
        self.write("001-node-runtime-split.md", "# ADR-001 — Node Runtime Split\n")
        index = self.write_index([(1, "001-some-other-file.md")])

        result = self.run_checker(index=index)

        self.assertEqual(result.returncode, 1)
        self.assertIn("missing canonical index row for ADR-001", result.stderr)

    def test_redirect_table_does_not_replace_canonical_index_row(self):
        self.write(
            "037-designer-first-class-surface.md",
            "# ADR-037 — Designer First-Class Surface\n",
        )
        self.write(
            "001-designer-first-class-surface.md",
            "\n".join(
                [
                    "# Redirect: ADR-001-Designer -> ADR-037",
                    "",
                    "Redirect: ADR-001-Designer -> ADR-037",
                    "",
                    "[ADR-037](037-designer-first-class-surface.md)",
                    "",
                ]
            ),
        )
        index = self.write(
            "index.md",
            "\n".join(
                [
                    "| Legacy identifier | Canonical identifier |",
                    "|-------------------|----------------------|",
                    "| `ADR-001-Designer` | [ADR-037](037-designer-first-class-surface.md) |",
                    "",
                ]
            ),
        )

        result = self.run_checker(index=index)

        self.assertEqual(result.returncode, 1)
        self.assertIn("missing canonical index row for ADR-037", result.stderr)

    def test_missing_index_file_fails(self):
        self.write("001-node-runtime-split.md", "# ADR-001 — Node Runtime Split\n")

        result = self.run_checker(index=self.dir / "missing-index.md")

        self.assertEqual(result.returncode, 1)
        self.assertIn("ADR index does not exist", result.stderr)

    def test_redirect_may_share_number_with_core_canonical(self):
        self.write("001-node-runtime-split.md", "# ADR-001 — Node Runtime Split\n")
        self.write(
            "037-designer-first-class-surface.md",
            "# ADR-037 — Designer First-Class Surface\n",
        )
        self.write(
            "001-designer-first-class-surface.md",
            "\n".join(
                [
                    "# Redirect: ADR-001-Designer -> ADR-037",
                    "",
                    "Redirect: ADR-001-Designer -> ADR-037",
                    "",
                    "The decision is unchanged; see "
                    "[ADR-037](037-designer-first-class-surface.md).",
                    "",
                ]
            ),
        )

        result = self.run_checker()

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("2 canonical ADRs, 1 redirects", result.stdout)

    def test_redirect_requires_track_qualified_legacy_id(self):
        self.write(
            "037-designer-first-class-surface.md",
            "# ADR-037 — Designer First-Class Surface\n",
        )
        self.write(
            "001-designer-first-class-surface.md",
            "\n".join(
                [
                    "# Redirect: ADR-001 -> ADR-037",
                    "",
                    "Redirect: ADR-001 -> ADR-037",
                    "",
                ]
            ),
        )

        result = self.run_checker()

        self.assertEqual(result.returncode, 1)
        self.assertIn("malformed Redirect metadata", result.stderr)

    def test_redirect_h1_must_match_metadata(self):
        self.write(
            "037-designer-first-class-surface.md",
            "# ADR-037 — Designer First-Class Surface\n",
        )
        self.write(
            "001-designer-first-class-surface.md",
            "\n".join(
                [
                    "# Redirect: ADR-001-Designer -> ADR-038",
                    "",
                    "Redirect: ADR-001-Designer -> ADR-037",
                    "",
                ]
            ),
        )

        result = self.run_checker()

        self.assertEqual(result.returncode, 1)
        self.assertIn("redirect H1 does not match", result.stderr)

    def test_redirect_target_must_exist(self):
        self.write(
            "001-designer-first-class-surface.md",
            "\n".join(
                [
                    "# Redirect: ADR-001-Designer -> ADR-037",
                    "",
                    "Redirect: ADR-001-Designer -> ADR-037",
                    "",
                ]
            ),
        )

        result = self.run_checker()

        self.assertEqual(result.returncode, 1)
        self.assertIn("target canonical ADR does not exist", result.stderr)

    def test_redirect_body_link_must_match_canonical_target(self):
        self.write(
            "037-designer-first-class-surface.md",
            "# ADR-037 — Designer First-Class Surface\n",
        )
        self.write(
            "038-designer-svelte-flow.md",
            "# ADR-038 — Designer Svelte Flow\n",
        )
        self.write(
            "001-designer-first-class-surface.md",
            "\n".join(
                [
                    "# Redirect: ADR-001-Designer -> ADR-037",
                    "",
                    "Redirect: ADR-001-Designer -> ADR-037",
                    "",
                    "[ADR-038](038-designer-svelte-flow.md)",
                    "",
                ]
            ),
        )

        result = self.run_checker()

        self.assertEqual(result.returncode, 1)
        self.assertIn(
            "redirect body must link to canonical target "
            "037-designer-first-class-surface.md",
            result.stderr,
        )

    def test_redirect_body_link_is_required(self):
        self.write(
            "037-designer-first-class-surface.md",
            "# ADR-037 — Designer First-Class Surface\n",
        )
        self.write(
            "001-designer-first-class-surface.md",
            "\n".join(
                [
                    "# Redirect: ADR-001-Designer -> ADR-037",
                    "",
                    "Redirect: ADR-001-Designer -> ADR-037",
                    "",
                    "The decision moved.",
                    "",
                ]
            ),
        )

        result = self.run_checker()

        self.assertEqual(result.returncode, 1)
        self.assertIn("redirect body must link to canonical target", result.stderr)

    def test_redirect_metadata_ignores_fenced_code(self):
        self.write(
            "037-designer-first-class-surface.md",
            "# ADR-037 — Designer First-Class Surface\n",
        )
        self.write(
            "001-designer-first-class-surface.md",
            "\n".join(
                [
                    "# Redirect: ADR-001-Designer -> ADR-037",
                    "",
                    "Redirect: ADR-001-Designer -> ADR-037",
                    "",
                    "```text",
                    "Redirect: ADR-001-Designer -> ADR-038",
                    "```",
                    "",
                    "[ADR-037](037-designer-first-class-surface.md)",
                    "",
                ]
            ),
        )

        result = self.run_checker()

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("1 canonical ADRs, 1 redirects", result.stdout)

    def test_redirect_metadata_ignores_html_comments(self):
        self.write(
            "037-designer-first-class-surface.md",
            "# ADR-037 — Designer First-Class Surface\n",
        )
        hidden_metadata = [
            "<!-- Redirect: ADR-001-Designer -> ADR-037 -->",
            "<!--\nRedirect: ADR-001-Designer -> ADR-037\n-->",
        ]
        for hidden in hidden_metadata:
            with self.subTest(hidden=hidden):
                self.write(
                    "001-designer-first-class-surface.md",
                    "\n".join(
                        [
                            "# Redirect: ADR-001-Designer -> ADR-037",
                            "",
                            hidden,
                            "",
                            "[ADR-037](037-designer-first-class-surface.md)",
                            "",
                        ]
                    ),
                )

                result = self.run_checker()

                self.assertEqual(result.returncode, 1)
                self.assertIn("redirect stub is missing", result.stderr)

    def test_redirect_metadata_ignores_inline_code(self):
        self.write(
            "037-designer-first-class-surface.md",
            "# ADR-037 — Designer First-Class Surface\n",
        )
        self.write(
            "001-designer-first-class-surface.md",
            "\n".join(
                [
                    "# Redirect: ADR-001-Designer -> ADR-037",
                    "",
                    "`Redirect: ADR-001-Designer -> ADR-037`",
                    "",
                    "[ADR-037](037-designer-first-class-surface.md)",
                    "",
                ]
            ),
        )

        result = self.run_checker()

        self.assertEqual(result.returncode, 1)
        self.assertIn("redirect stub is missing", result.stderr)

    def test_redirect_body_link_rejects_image_syntax(self):
        self.write(
            "037-designer-first-class-surface.md",
            "# ADR-037 — Designer First-Class Surface\n",
        )
        self.write(
            "001-designer-first-class-surface.md",
            "\n".join(
                [
                    "# Redirect: ADR-001-Designer -> ADR-037",
                    "",
                    "Redirect: ADR-001-Designer -> ADR-037",
                    "",
                    "![ADR-037](037-designer-first-class-surface.md)",
                    "",
                ]
            ),
        )

        result = self.run_checker()

        self.assertEqual(result.returncode, 1)
        self.assertIn("redirect body must link to canonical target", result.stderr)

    def test_redirect_body_link_ignores_html_comments_and_code_spans(self):
        self.write(
            "037-designer-first-class-surface.md",
            "# ADR-037 — Designer First-Class Surface\n",
        )
        hidden_links = [
            "<!-- [ADR-037](037-designer-first-class-surface.md) -->",
            "<!--\n[ADR-037](037-designer-first-class-surface.md)\n-->",
            "`[ADR-037](037-designer-first-class-surface.md)`",
        ]
        for hidden in hidden_links:
            with self.subTest(hidden=hidden):
                self.write(
                    "001-designer-first-class-surface.md",
                    "\n".join(
                        [
                            "# Redirect: ADR-001-Designer -> ADR-037",
                            "",
                            "Redirect: ADR-001-Designer -> ADR-037",
                            "",
                            hidden,
                            "",
                        ]
                    ),
                )

                result = self.run_checker()

                self.assertEqual(result.returncode, 1)
                self.assertIn(
                    "redirect body must link to canonical target", result.stderr
                )

    def write_redirect_with_body(self, body_lines):
        self.write(
            "037-designer-first-class-surface.md",
            "# ADR-037 — Designer First-Class Surface\n",
        )
        self.write(
            "001-designer-first-class-surface.md",
            "\n".join(
                [
                    "# Redirect: ADR-001-Designer -> ADR-037",
                    "",
                    "Redirect: ADR-001-Designer -> ADR-037",
                    "",
                    *body_lines,
                    "",
                ]
            ),
        )

    def test_redirect_body_link_ignores_container_fences(self):
        variants = {
            "blockquoted tilde fence": [
                "> ~~~md",
                "> [ADR-037](037-designer-first-class-surface.md)",
                "> ~~~",
            ],
            "blockquoted backtick fence": [
                "> ```md",
                "> [ADR-037](037-designer-first-class-surface.md)",
                "> ```",
            ],
            "listed fence": [
                "- ~~~md",
                "  [ADR-037](037-designer-first-class-surface.md)",
                "  ~~~",
            ],
            "ordered list fence": [
                "1. ~~~md",
                "   [ADR-037](037-designer-first-class-surface.md)",
                "   ~~~",
            ],
            "blockquoted fence with leading spaces": [
                "   > ~~~md",
                "   > [ADR-037](037-designer-first-class-surface.md)",
                "   > ~~~",
            ],
            "list with four-column content indent": [
                "-   ```md",
                "    [ADR-037](037-designer-first-class-surface.md)",
                "    ```",
            ],
            "nested blockquote/list fence": [
                "> - ~~~md",
                ">   [ADR-037](037-designer-first-class-surface.md)",
                ">   ~~~",
            ],
            "nested list/blockquote fence": [
                "- > ~~~md",
                "  > [ADR-037](037-designer-first-class-surface.md)",
                "  > ~~~",
            ],
        }
        for name, body in variants.items():
            with self.subTest(name=name):
                self.write_redirect_with_body(body)

                result = self.run_checker()

                self.assertEqual(result.returncode, 1)
                self.assertIn(
                    "redirect body must link to canonical target", result.stderr
                )

    def test_redirect_body_link_ignores_indented_code(self):
        variants = {
            "four spaces": ["    [ADR-037](037-designer-first-class-surface.md)"],
            "tab": ["\t[ADR-037](037-designer-first-class-surface.md)"],
            "blockquoted": [
                ">     [ADR-037](037-designer-first-class-surface.md)"
            ],
            "list content": [
                "- item",
                "",
                "      [ADR-037](037-designer-first-class-surface.md)",
            ],
            "list marker with five following spaces": [
                "-     [ADR-037](037-designer-first-class-surface.md)"
            ],
        }
        for name, body in variants.items():
            with self.subTest(name=name):
                self.write_redirect_with_body(body)

                result = self.run_checker()

                self.assertEqual(result.returncode, 1)
                self.assertIn(
                    "redirect body must link to canonical target", result.stderr
                )

    def test_redirect_body_link_ignores_image_description_links(self):
        variants = {
            "inline image": (
                "![diagram [x] [ADR-037](037-designer-first-class-surface.md)]"
                "(image.png)"
            ),
            "image title": (
                "![diagram [x] [ADR-037](037-designer-first-class-surface.md)]"
                '(image.png "title")'
            ),
            "angle destination": (
                "![diagram [x] [ADR-037](037-designer-first-class-surface.md)]"
                "(<image.png>)"
            ),
            "balanced parentheses": (
                "![diagram [x] [ADR-037](037-designer-first-class-surface.md)]"
                "(image(1).png)"
            ),
            "reference image": (
                "![diagram [x] [ADR-037](037-designer-first-class-surface.md)][ref]"
            ),
            "nested image": (
                "![diagram ![icon](icon.png) "
                "[ADR-037](037-designer-first-class-surface.md)](image.png)"
            ),
        }
        for name, body in variants.items():
            with self.subTest(name=name):
                self.write_redirect_with_body([body])

                result = self.run_checker()

                self.assertEqual(result.returncode, 1)
                self.assertIn(
                    "redirect body must link to canonical target", result.stderr
                )

    def test_image_span_does_not_cross_blank_line(self):
        self.write_redirect_with_body(
            [
                "![diagram",
                "",
                "[ADR-037](037-designer-first-class-surface.md)",
                "](image.png)",
            ]
        )

        result = self.run_checker()

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("1 canonical ADRs, 1 redirects", result.stdout)

    def test_inline_comments_do_not_cross_blank_lines(self):
        variants = {
            "unclosed comment": [
                "before <!-- literal text",
                "",
                "[ADR-037](037-designer-first-class-surface.md)",
            ],
            "closed after blank": [
                "before <!--",
                "",
                "[ADR-037](037-designer-first-class-surface.md)",
                "-->",
            ],
        }
        for name, body in variants.items():
            with self.subTest(name=name):
                self.write_redirect_with_body(body)

                result = self.run_checker()

                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn("1 canonical ADRs, 1 redirects", result.stdout)

    def test_inline_cdata_does_not_cross_blank_lines(self):
        variants = {
            "same block": (
                [
                    "before <![CDATA[",
                    "[ADR-037](037-designer-first-class-surface.md)",
                    "]]> after",
                ],
                1,
            ),
            "cross blank": (
                [
                    "before <![CDATA[",
                    "",
                    "[ADR-037](037-designer-first-class-surface.md)",
                    "]]> after",
                ],
                0,
            ),
        }
        for name, (body, expected_returncode) in variants.items():
            with self.subTest(name=name):
                self.write_redirect_with_body(body)

                result = self.run_checker()

                self.assertEqual(
                    result.returncode, expected_returncode, result.stderr
                )
                if expected_returncode == 0:
                    self.assertIn("1 canonical ADRs, 1 redirects", result.stdout)
                else:
                    self.assertIn(
                        "redirect body must link to canonical target", result.stderr
                    )

    def test_redirect_body_link_ignores_html_blocks(self):
        variants = {
            "div block": [
                "<div>",
                "[ADR-037](037-designer-first-class-surface.md)",
                "</div>",
            ],
            "p block": [
                "<p>",
                "[ADR-037](037-designer-first-class-surface.md)",
                "</p>",
            ],
            "script block": [
                "<script>",
                "[ADR-037](037-designer-first-class-surface.md)",
                "</script>",
            ],
            "meta tag": [
                "<meta>",
                "[ADR-037](037-designer-first-class-surface.md)",
            ],
            "processing instruction": [
                "<?php",
                "[ADR-037](037-designer-first-class-surface.md)",
                "?>",
            ],
            "decl without end marker": [
                "<!ENTITY x",
                "[ADR-037](037-designer-first-class-surface.md)",
                ">",
            ],
            "cdata block": [
                "<![CDATA[",
                "[ADR-037](037-designer-first-class-surface.md)",
                "]]>",
            ],
            "one-line div": [
                "<div>[ADR-037](037-designer-first-class-surface.md)</div>",
            ],
            "closing tag block": [
                "</pre>",
                "[ADR-037](037-designer-first-class-surface.md)",
            ],
        }
        for name, body in variants.items():
            with self.subTest(name=name):
                self.write_redirect_with_body(body)

                result = self.run_checker()

                self.assertEqual(result.returncode, 1)
                self.assertIn(
                    "redirect body must link to canonical target", result.stderr
                )

    def test_redirect_metadata_ignores_html_blocks(self):
        self.write(
            "037-designer-first-class-surface.md",
            "# ADR-037 — Designer First-Class Surface\n",
        )
        variants = {
            "div block": [
                "<div>",
                "Redirect: ADR-001-Designer -> ADR-037",
                "</div>",
            ],
            "pre block": [
                "<pre>",
                "Redirect: ADR-001-Designer -> ADR-037",
                "</pre>",
            ],
            "processing instruction": [
                "<?render",
                "Redirect: ADR-001-Designer -> ADR-037",
                "?>",
            ],
            "declaration": [
                "<!ENTITY example",
                "Redirect: ADR-001-Designer -> ADR-037",
                ">",
            ],
            "CDATA": [
                "<![CDATA[",
                "Redirect: ADR-001-Designer -> ADR-037",
                "]]>",
            ],
            "generic complete tag": [
                "<span>",
                "Redirect: ADR-001-Designer -> ADR-037",
                "</span>",
            ],
            "div closing tag does not end block": [
                "<div>",
                "</div>",
                "Redirect: ADR-001-Designer -> ADR-037",
            ],
        }
        for name, block in variants.items():
            with self.subTest(name=name):
                self.write(
                    "001-designer-first-class-surface.md",
                    "\n".join(
                        [
                            "# Redirect: ADR-001-Designer -> ADR-037",
                            "",
                            *block,
                            "",
                            "[ADR-037](037-designer-first-class-surface.md)",
                            "",
                        ]
                    ),
                )

                result = self.run_checker()

                self.assertEqual(result.returncode, 1)
                self.assertIn("redirect stub is missing", result.stderr)

    def test_metadata_after_closed_html_blocks_counts(self):
        self.write(
            "037-designer-first-class-surface.md",
            "# ADR-037 — Designer First-Class Surface\n",
        )
        variants = {
            "pre closes immediately": [
                "<pre>",
                "raw",
                "</pre>",
                "Redirect: ADR-001-Designer -> ADR-037",
            ],
            "div ends at blank line": [
                "<div>",
                "raw",
                "</div>",
                "",
                "Redirect: ADR-001-Designer -> ADR-037",
            ],
            "generic tag ends at blank line": [
                "<span>",
                "raw",
                "</span>",
                "",
                "Redirect: ADR-001-Designer -> ADR-037",
            ],
        }
        for name, block in variants.items():
            with self.subTest(name=name):
                self.write(
                    "001-designer-first-class-surface.md",
                    "\n".join(
                        [
                            "# Redirect: ADR-001-Designer -> ADR-037",
                            "",
                            *block,
                            "",
                            "[ADR-037](037-designer-first-class-surface.md)",
                            "",
                        ]
                    ),
                )

                result = self.run_checker()

                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn("1 canonical ADRs, 1 redirects", result.stdout)

    def test_canonical_h1_inside_html_block_is_ignored(self):
        self.write(
            "001-node-runtime-split.md",
            "\n".join(
                [
                    "<div>",
                    "# ADR-001 — Hidden Canonical",
                    "</div>",
                    "",
                ]
            ),
        )

        result = self.run_checker()

        self.assertEqual(result.returncode, 1)
        self.assertIn("missing canonical H1", result.stderr)

    def test_redirect_metadata_ignores_setext_heading_text(self):
        self.write(
            "037-designer-first-class-surface.md",
            "# ADR-037 — Designer First-Class Surface\n",
        )
        variants = {
            "equals underline": [
                "Redirect: ADR-001-Designer -> ADR-037",
                "===",
            ],
            "dash underline": [
                "Redirect: ADR-001-Designer -> ADR-037",
                "---",
            ],
            "multiline heading": [
                "Redirect: ADR-001-Designer -> ADR-037",
                "continued",
                "=====",
            ],
        }
        for name, heading in variants.items():
            with self.subTest(name=name):
                self.write(
                    "001-designer-first-class-surface.md",
                    "\n".join(
                        [
                            "# Redirect: ADR-001-Designer -> ADR-037",
                            "",
                            *heading,
                            "",
                            "[ADR-037](037-designer-first-class-surface.md)",
                            "",
                        ]
                    ),
                )

                result = self.run_checker()

                self.assertEqual(result.returncode, 1)
                self.assertIn("redirect stub is missing", result.stderr)

    def test_redirect_metadata_stops_at_setext_h2(self):
        self.write(
            "037-designer-first-class-surface.md",
            "# ADR-037 — Designer First-Class Surface\n",
        )
        self.write(
            "001-designer-first-class-surface.md",
            "\n".join(
                [
                    "# Redirect: ADR-001-Designer -> ADR-037",
                    "",
                    "Section",
                    "---",
                    "Redirect: ADR-001-Designer -> ADR-037",
                    "",
                    "[ADR-037](037-designer-first-class-surface.md)",
                    "",
                ]
            ),
        )

        result = self.run_checker()

        self.assertEqual(result.returncode, 1)
        self.assertIn("redirect stub is missing", result.stderr)

    def test_setext_h1_and_thematic_break_do_not_end_metadata(self):
        self.write(
            "037-designer-first-class-surface.md",
            "# ADR-037 — Designer First-Class Surface\n",
        )
        variants = {
            "setext h1": [
                "Redirect: ADR-001-Designer -> ADR-037",
                "",
                "Overview",
                "===",
            ],
            "thematic break": [
                "Redirect: ADR-001-Designer -> ADR-037",
                "",
                "---",
            ],
        }
        for name, block in variants.items():
            with self.subTest(name=name):
                self.write(
                    "001-designer-first-class-surface.md",
                    "\n".join(
                        [
                            "# Redirect: ADR-001-Designer -> ADR-037",
                            "",
                            *block,
                            "",
                            "[ADR-037](037-designer-first-class-surface.md)",
                            "",
                        ]
                    ),
                )

                result = self.run_checker()

                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn("1 canonical ADRs, 1 redirects", result.stdout)

    def test_redirect_body_link_ignores_setext_underline_code(self):
        variants = {
            "equals underline": [
                "moved",
                "=====",
                "    [ADR-037](037-designer-first-class-surface.md)",
            ],
            "single equals": [
                "moved",
                "=",
                "    [ADR-037](037-designer-first-class-surface.md)",
            ],
            "single dash underline": [
                "moved",
                "-",
                "    [ADR-037](037-designer-first-class-surface.md)",
            ],
            "dash underline with trailing space": [
                "moved",
                "- ",
                "    [ADR-037](037-designer-first-class-surface.md)",
            ],
            "blockquoted underline": [
                "> moved",
                "> =====",
                "    [ADR-037](037-designer-first-class-surface.md)",
            ],
        }
        for name, body in variants.items():
            with self.subTest(name=name):
                self.write_redirect_with_body(body)

                result = self.run_checker()

                self.assertEqual(result.returncode, 1)
                self.assertIn(
                    "redirect body must link to canonical target", result.stderr
                )

    def test_redirect_body_link_ignores_escaped_brackets(self):
        variants = {
            "single backslash": r"\[ADR-037](037-designer-first-class-surface.md).",
            "three backslashes": (
                r"\\\[ADR-037](037-designer-first-class-surface.md)."
            ),
            "inline prose": (
                r"The decision is now "
                r"\[ADR-037](037-designer-first-class-surface.md)."
            ),
        }
        for name, body in variants.items():
            with self.subTest(name=name):
                self.write_redirect_with_body([body])

                result = self.run_checker()

                self.assertEqual(result.returncode, 1)
                self.assertIn(
                    "redirect body must link to canonical target", result.stderr
                )

    def test_even_backslashes_leave_real_body_link(self):
        self.write_redirect_with_body(
            [r"\\[ADR-037](037-designer-first-class-surface.md)"]
        )

        result = self.run_checker()

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("1 canonical ADRs, 1 redirects", result.stdout)

    def test_links_around_closed_html_blocks_still_count(self):
        self.write_redirect_with_body(
            [
                "<pre>",
                "old wording",
                "</pre>",
                "",
                "The decision moved to",
                "[ADR-037](037-designer-first-class-surface.md)",
            ]
        )

        result = self.run_checker()

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("1 canonical ADRs, 1 redirects", result.stdout)

    def test_escaped_image_marker_leaves_real_link(self):
        self.write_redirect_with_body(
            [r"\![ADR-037](037-designer-first-class-surface.md)"]
        )

        result = self.run_checker()

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("1 canonical ADRs, 1 redirects", result.stdout)

    def test_image_followed_by_real_link_passes(self):
        self.write_redirect_with_body(
            [
                "![diagram [x]](image.png) "
                "[ADR-037](037-designer-first-class-surface.md)"
            ]
        )

        result = self.run_checker()

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("1 canonical ADRs, 1 redirects", result.stdout)

    def test_legitimate_links_in_containers_pass(self):
        self.write_redirect_with_body(
            [
                "- [ADR-037](037-designer-first-class-surface.md)",
                "",
                "> [ADR-037](037-designer-first-class-surface.md)",
            ]
        )

        result = self.run_checker()

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("1 canonical ADRs, 1 redirects", result.stdout)

    def test_indented_paragraph_continuation_link_counts(self):
        self.write_redirect_with_body(
            [
                "The decision moved to",
                "    [ADR-037](037-designer-first-class-surface.md)",
            ]
        )

        result = self.run_checker()

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("1 canonical ADRs, 1 redirects", result.stdout)

    def test_legitimate_body_link_with_inline_code_passes(self):
        self.write(
            "037-designer-first-class-surface.md",
            "# ADR-037 — Designer First-Class Surface\n",
        )
        self.write(
            "001-designer-first-class-surface.md",
            "\n".join(
                [
                    "# Redirect: ADR-001-Designer -> ADR-037",
                    "",
                    "Redirect: ADR-001-Designer -> ADR-037",
                    "",
                    "The decision moved to [ADR-037](037-designer-first-class-surface.md);",
                    "the old `001-designer-first-class-surface.md` name is retained.",
                    "",
                ]
            ),
        )

        result = self.run_checker()

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("1 canonical ADRs, 1 redirects", result.stdout)

    def test_index_ignores_commented_fenced_and_code_span_rows(self):
        self.write("001-node-runtime-split.md", "# ADR-001 — Node Runtime Split\n")
        hidden_rows = {
            "html comment": (
                "<!-- | [ADR-001](001-node-runtime-split.md) | hidden | -->"
            ),
            "multiline comment": (
                "<!--\n| [ADR-001](001-node-runtime-split.md) | hidden |\n-->"
            ),
            "fenced code": (
                "```md\n| [ADR-001](001-node-runtime-split.md) | hidden |\n```"
            ),
            "code span": "`| [ADR-001](001-node-runtime-split.md) | hidden |`",
            "escaped opening bracket": (
                r"| \[ADR-001](001-node-runtime-split.md) | hidden |"
            ),
        }
        for name, hidden in hidden_rows.items():
            with self.subTest(name=name):
                index = self.write(
                    "index.md",
                    "\n".join(
                        [
                            "| ADR | Title |",
                            "|-----|-------|",
                            hidden,
                            "",
                        ]
                    ),
                )

                result = self.run_checker(index=index)

                self.assertEqual(result.returncode, 1)
                self.assertIn(
                    "missing canonical index row for ADR-001", result.stderr
                )

    def test_index_ignores_html_block_and_setext_code_rows(self):
        self.write("001-node-runtime-split.md", "# ADR-001 — Node Runtime Split\n")
        hidden_rows = {
            "div block": "\n".join(
                [
                    "<div>",
                    "| [ADR-001](001-node-runtime-split.md) | hidden |",
                    "</div>",
                ]
            ),
            "setext underline then indented code": "\n".join(
                [
                    "Footnote",
                    "=====",
                    "    | [ADR-001](001-node-runtime-split.md) | hidden |",
                ]
            ),
        }
        for name, hidden in hidden_rows.items():
            with self.subTest(name=name):
                index = self.write(
                    "index.md",
                    "\n".join(
                        [
                            "| ADR | Title |",
                            "|-----|-------|",
                            hidden,
                            "",
                        ]
                    ),
                )

                result = self.run_checker(index=index)

                self.assertEqual(result.returncode, 1)
                self.assertIn(
                    "missing canonical index row for ADR-001", result.stderr
                )

    def test_index_row_with_inline_code_title_counts(self):
        self.write("001-node-runtime-split.md", "# ADR-001 — Node Runtime Split\n")
        index = self.write(
            "index.md",
            "\n".join(
                [
                    "| ADR | Title | Status |",
                    "|-----|-------|--------|",
                    "| [ADR-001](001-node-runtime-split.md) | Node | `Accepted` |",
                    "",
                ]
            ),
        )

        result = self.run_checker(index=index)

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("1 canonical ADRs", result.stdout)

    def test_redirect_chain_is_rejected(self):
        self.write(
            "001-designer-first-class-surface.md",
            "\n".join(
                [
                    "# Redirect: ADR-001-Designer -> ADR-037",
                    "",
                    "Redirect: ADR-001-Designer -> ADR-037",
                    "",
                ]
            ),
        )
        self.write(
            "037-designer-first-class-surface.md",
            "\n".join(
                [
                    "# Redirect: ADR-037-Designer -> ADR-042",
                    "",
                    "Redirect: ADR-037-Designer -> ADR-042",
                    "",
                ]
            ),
        )
        self.write("042-designer-no-tosca-engine.md", "# ADR-042 — No TOSCA\n")

        result = self.run_checker()

        self.assertEqual(result.returncode, 1)
        self.assertIn("redirect chains/loops are forbidden", result.stderr)

    def test_self_redirect_is_rejected(self):
        self.write(
            "037-designer-first-class-surface.md",
            "\n".join(
                [
                    "# Redirect: ADR-037-Designer -> ADR-037",
                    "",
                    "Redirect: ADR-037-Designer -> ADR-037",
                    "",
                ]
            ),
        )

        result = self.run_checker()

        self.assertEqual(result.returncode, 1)
        self.assertIn("must change the ADR number", result.stderr)

    def test_duplicate_redirect_identifier_fails(self):
        self.write("037-designer-first-class-surface.md", "# ADR-037 — Designer\n")
        self.write("043-webui-product-principles.md", "# ADR-043 — WebUI\n")
        stub = "\n".join(
            [
                "# Redirect: ADR-001-Designer -> ADR-037",
                "",
                "Redirect: ADR-001-Designer -> ADR-037",
                "",
            ]
        )
        self.write("001-designer-first-class-surface.md", stub)
        self.write("001-designer-other.md", stub)

        result = self.run_checker()

        self.assertEqual(result.returncode, 1)
        self.assertIn("duplicate redirect", result.stderr)

    def test_repository_adrs_are_valid(self):
        result = subprocess.run(
            [sys.executable, "-B", str(SCRIPT)],
            capture_output=True,
            text=True,
        )

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(
            "check-adr-identifiers: OK (58 canonical ADRs, 12 redirects)",
            result.stdout,
        )

        canonical = {}
        redirects = {}
        for path in ADR_DIR.glob("*.md"):
            lines = path.read_text(encoding="utf-8").splitlines()
            h1 = lines[0] if lines else ""

            canonical_h1 = re.match(r"# ADR-(\d{3})(?=\s|:|$)", h1)
            if canonical_h1 is not None:
                canonical[int(canonical_h1.group(1))] = path.name
                continue

            redirect_h1 = re.match(
                r"# Redirect: (ADR-\d{3}-[A-Za-z][A-Za-z0-9]*) -> "
                r"(ADR-\d{3})\s*$",
                h1,
            )
            if redirect_h1 is None:
                continue
            legacy_id, target_id = redirect_h1.groups()
            metadata = [
                line for line in lines[1:] if line.startswith("Redirect:")
            ]
            self.assertEqual(
                metadata,
                [f"Redirect: {legacy_id} -> {target_id}"],
                f"{path}: redirect metadata",
            )
            links = []
            for line in lines[1:]:
                for match in re.finditer(r"\[[^\]]*\]\(([^)]+)\)", line):
                    raw_target = match.group(1).split("#", 1)[0]
                    if not raw_target or "://" in raw_target:
                        continue
                    links.append((path.parent / raw_target).resolve().name)
            redirects[legacy_id] = (target_id, tuple(sorted(links)))

        expected_canonical = {
            int(filename[:3]): filename for filename in EXPECTED_CANONICAL_FILES
        }
        self.assertEqual(canonical, expected_canonical)
        self.assertEqual(len(canonical), 58)

        expected_redirects = {
            legacy_id: (target_id, (filename,))
            for legacy_id, (target_id, filename) in EXPECTED_REDIRECTS.items()
        }
        self.assertEqual(redirects, expected_redirects)
        self.assertEqual(len(redirects), 12)


if __name__ == "__main__":
    unittest.main()