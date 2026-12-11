"""Guard the tonic/prost build scripts against stale cached codegen.

`prost-build` deliberately emits no ``cargo:rerun-if-changed`` directives:
all compiled protos live outside the generated crate's package root, so a
cached build script is never re-run when only a ``.proto`` changes. With a
persistent target directory (the self-hosted KVM qualification runner keeps
one under ``CHV_QUAL_ROOT``) that serves code generated from an older
protocol and fails the dependent crate with "no field ..." errors. Run 48893657116
hit exactly that after the E03 proto change.

Every ``gen/rust/*/build.rs`` must therefore keep its compiled protos in a
``protos`` array and emit one rerun directive per entry before compiling.
"""

import re
import sys
import unittest
from pathlib import Path

sys.dont_write_bytecode = True

ROOT = Path(__file__).resolve().parents[1]


class ProtoBuildRerunTests(unittest.TestCase):
    def build_scripts(self):
        scripts = sorted((ROOT / "gen" / "rust").glob("*/build.rs"))
        self.assertTrue(scripts, "no generated-API build scripts found")
        return scripts

    def test_every_compiled_proto_has_a_rerun_directive(self):
        checked = 0
        for script in self.build_scripts():
            text = script.read_text(encoding="utf-8")
            relative = script.relative_to(ROOT)

            # A generated crate need not compile protos itself.
            if "compile_protos" not in text:
                continue
            checked += 1

            protos_block = re.search(r"let protos = \[(.*?)\];", text, re.S)
            self.assertIsNotNone(
                protos_block,
                f"{relative}: compiled protos must be collected in a `protos` array",
            )
            compiled = re.findall(r'proto_dir\.join\("([^"]+\.proto)"\)', text)
            self.assertTrue(compiled, f"{relative}: no compiled protos found")
            for proto in compiled:
                self.assertIn(
                    f'"{proto}"',
                    protos_block.group(1),
                    f"{relative}: {proto} is compiled but not in the `protos` array",
                )

            self.assertIn(
                "for proto in &protos {",
                text,
                f"{relative}: missing the rerun loop over `protos`",
            )
            self.assertIn(
                "cargo:rerun-if-changed={}",
                text,
                f"{relative}: missing cargo:rerun-if-changed output",
            )
            self.assertIn(
                "compile_protos(&protos",
                text,
                f"{relative}: compile_protos must consume the tracked `protos` array",
            )

        self.assertGreater(checked, 0, "no build script compiled any protos")


if __name__ == "__main__":
    unittest.main()
