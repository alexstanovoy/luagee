"""Stage the macro suites for an ahead-of-time compiler: every chunk is a module that `require` names by a constant.

The Factorio and FAF drivers rewrite their modules before they load them, and Factorio's finds them by the mod that asks.
Here the modules are written out as the drivers load them, each stage's apart, and only then compared; Teal's driver no
longer checks that Lua accepts what it printed. The outputs, and so their pins, stay the same for every engine, but for
the ends of lines that `print` adds where the drivers write.
"""

import re
import subprocess
import tempfile
from pathlib import Path

DRIVERS = Path(__file__).resolve().parent
# Runs a driver as it is, and keeps the text of every chunk it loads, in order.
RECORDER = """
local out, driver = table.remove(arg, 1), table.remove(arg, 1)
local loadstring, open, count = loadstring, io.open, 0
function _G.loadstring(source, name)
    count = count + 1
    local file = assert(open(("%s/%04d %s"):format(out, count, name:sub(2):gsub("/", "%%")), "wb"))
    file:write(source)
    file:close()
    return loadstring(source, name)
end
assert(loadfile(driver))(unpack(arg))
"""
# The driver's stages after its prelude, and the mod each looks in first.
STAGES = {"core/data.lua": "core", "base/data.lua": "base", "base/data-updates.lua": "base", "base/data-final-fixes.lua": "base"}
FACTORIO = [
    ("local root = assert(", "-- 1. Load pinned serpent.lua", """local stubs = {}

-- A picture or a simulation the data only names.
function require_stub(name)
    local stub = stubs[name]
    if not stub then
        stub = name:find("graphics/", 1, true)
            and { width = 64, height = 64, shift = {0, 0}, line_length = 8, frames = 64 } or {}
        stubs[name] = stub
    end
    return stub
end

"""),
    ("assert(loadstring(assert(read_file(serpent_path)), \"@serpent.lua\"))()", None, "require(\"serpent\")"),
    ("require(\"prototype-hierarchy\")", None, "require(\"prelude.core.lualib.prototype-hierarchy\")"),
    ("local stages = {", "-- Canonicalize `data.raw.technology", "{stages}\n"),
    ("local file_count, stub_count = 0, 0", "local function format_canonical_number", ""),
    ("        io.stdout:write(table.concat(out_buf))\n        out_buf", None, "        print(table.concat(out_buf))\n        out_buf"),
    ("then\n    io.stdout:write(table.concat(out_buf))\nend", None, "then\n    print(table.concat(out_buf))\nend"),
]
FAF = [
    ("local root = assert(", "-- LuaJIT 2.1 exposes", ""),
    ("local function read_file(path)", "-- 1. Install identical Moho prelude.", ""),
    ("local modules = {", "-- 3. Execute the exact same simulation workload.", "{stages}\n"),
    ("io.stderr:write(string.format(\"unmodified=%d shimmed=%d\\n\", unmodified, shimmed))\n", None, ""),
    ("io.stdout:write(table.concat(out_buf))", None, "print(table.concat(out_buf))"),
]
TEAL = [
    ("run.lua", "      check(loadstring(output, \"@generated/\" .. name .. \".lua\"))\n", ""),
    ("tl.lua", "load(code .. \"\\nreturn \" .. name, name, \"t\", env.sandbox)", "nil, \"macros load Lua at run time\""),
]


def edit(text, old, until, new):
    """Replace one place of a driver: `old`, or everything from it to just before `until`."""
    if text.count(old) != 1:
        raise ValueError(f"expected one place to change, found {text.count(old)}: {old!r}")
    start = text.index(old)
    end = start + len(old) if until is None else text.index(until, start)
    return text[:start] + new + text[end:]


def record(driver, inputs, luajit):
    """A driver's output, and the name and text of each chunk it loads."""
    with tempfile.TemporaryDirectory() as directory:
        recorder = Path(directory) / "record.lua"
        recorder.write_text(RECORDER, encoding="ascii")
        out = Path(directory) / "chunks"
        out.mkdir()
        command = [*luajit, str(recorder), str(out), str(driver), *map(str, inputs)]
        stdout = subprocess.run(command, capture_output=True, check=True, timeout=600).stdout
        chunks = [(path.name.split(" ", 1)[1].replace("%", "/"), path.read_text(encoding="utf-8")) for path in sorted(out.iterdir())]
    return stdout, chunks


def module(folder, chunk):
    """The name `require` has for a chunk's file."""
    return ".".join([*folder, *chunk.removesuffix(".lua").split("/")])


def factorio_modules(chunks):
    """Each chunk's module and text, with every `require` naming the file its stage finds; and the stages' own chunks."""
    stages, stage, mod = [], "prelude", "core"
    found = []
    for chunk, text in chunks:
        if chunk in STAGES:
            stage, mod = chunk.removesuffix(".lua").replace("/", "_"), STAGES[chunk]
        if chunk in STAGES or chunk == "core/lualib/dataloader.lua":
            stages.append(module([stage], chunk))
        if chunk.endswith(".lua"):  # Anything else is a stub's.
            found.append((stage, mod, chunk, text))
    files = {(stage, chunk) for stage, _, chunk, _ in found}
    modules = {}
    for stage, mod, chunk, text in found:
        def named(match):
            path = match[3].replace(".", "/")
            asked = re.fullmatch(r"__([a-z]+)__/(.+)", path)
            places = [f"{asked[1]}/{asked[2]}"] if asked else [f"{mod}/{path}", f"core/lualib/{path}", f"core/{path}"]
            file = next((place for place in places if (stage, f"{place}.lua") in files), None)
            if file:
                return f"require(\"{module([stage], file)}\")"
            # What is neither is part of a text.
            return f"require_stub(\"{path}\")" if re.search("(^|/)(graphics|menu-simulations)/", path) else match[0]

        text = re.sub(r"""\brequire\s*(\(\s*)?(["'])([^"']+)\2(?(1)\s*\))""", named, text)
        folder = [] if chunk == "serpent.lua" else [stage]
        modules[module(folder, chunk)] = text.replace("require(path)", "require_stub(path)")
    return modules, stages


def stage(name, inputs, destination, luajit):
    """Write a suite's modules and its driver, `run.lua`, to an empty folder; what the original driver prints."""
    driver = DRIVERS / f"{name}_ref.lua"
    stdout, chunks = record(driver, inputs, luajit)
    if name == "factorio":
        (modules, stages), edits = factorio_modules(chunks), FACTORIO
    else:
        modules, edits = {module([], chunk): text for chunk, text in chunks}, FAF
        stages = list(modules)
    for path, text in modules.items():
        target = destination / f"{path.replace('.', '/')}.lua"
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(text, encoding="utf-8")
    text = driver.read_text(encoding="ascii")
    calls = "".join(f"require(\"{path}\")\n" for path in stages)
    for old, until, new in edits:
        text = edit(text, old, until, new.replace("{stages}", calls))
    (destination / "run.lua").write_text(text, encoding="ascii")
    return stdout


def edit_teal(folder):
    """Leave out what only a run-time compiler could do: loading the printed Lua, and macros."""
    for file, old, new in TEAL:
        path = folder / file
        path.write_text(edit(path.read_text(encoding="utf-8"), old, None, new), encoding="utf-8")
