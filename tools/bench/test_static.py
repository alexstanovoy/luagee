"""How the macro suites' modules are written out for the ahead-of-time compiler (tools/suites/static.py)."""
from pathlib import Path
import sys
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "suites"))
import static


class StaticTests(unittest.TestCase):
    def test_every_stage_requires_its_own_copies_of_the_files_its_mod_finds(self):
        chunks = [
            ("serpent.lua", "return {}"),
            ("core/lualib/dataloader.lua", "data = {}"),
            ("core/data.lua", "require 'util'\nrequire(\"prototypes/item\")"),
            ("core/lualib/util.lua", "return 1"),
            ("core/prototypes/item.lua", "local g = require(\"__base__/graphics/item\")"),
            ("graphics/item stub", "return {}"),
            ("base/data.lua", "require(\"prototypes.item\") require('__core__/lualib/util')"),
            ("base/prototypes/item.lua", "return 2"),
            ("core/lualib/util.lua", "return 1"),
        ]
        modules, stages = static.factorio_modules(chunks)
        self.assertEqual(stages, ["prelude.core.lualib.dataloader", "core_data.core.data", "base_data.base.data"])
        self.assertEqual(modules, {
            "serpent": "return {}",
            "prelude.core.lualib.dataloader": "data = {}",
            "core_data.core.data": "require(\"core_data.core.lualib.util\")\nrequire(\"core_data.core.prototypes.item\")",
            "core_data.core.lualib.util": "return 1",
            "core_data.core.prototypes.item": "local g = require_stub(\"__base__/graphics/item\")",
            "base_data.base.data": "require(\"base_data.base.prototypes.item\") require(\"base_data.core.lualib.util\")",
            "base_data.base.prototypes.item": "return 2",
            "base_data.core.lualib.util": "return 1",
        })

    def test_a_driver_that_changed_is_refused_and_not_edited_elsewhere(self):
        self.assertEqual(static.edit("one two three", "two", None, "2"), "one 2 three")
        self.assertEqual(static.edit("one two three", "one", "three", ""), "three")
        for text in ("one three", "two two"):
            with self.assertRaisesRegex(ValueError, "expected one place to change"):
                static.edit(text, "two", None, "2")


if __name__ == "__main__":
    unittest.main()
