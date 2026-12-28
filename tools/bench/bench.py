#!/usr/bin/env python3
"""Run checked release workloads or compare two benchmark JSON reports."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass, field, replace
from datetime import datetime, timezone
import hashlib
import json
import math
import os
from pathlib import Path
import platform
import re
import selectors
import shlex
import shutil
import signal
import stat
import statistics
import subprocess
import sys
import tempfile
import time

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
# Import the repository's staging and pin checks even under python -I.
sys.path.insert(0, str(HERE.parent / "suites"))
import static
import wave2

REF = ROOT / "temp/ref"
ENGINES_DIR = ROOT / "temp/engines"
SUITES = ROOT / "temp/suites"
ENGINES = ("luagee", "luajit-interp", "luajit-jit", "lua51")
# The ahead-of-time compiler, without and with fuel: every workload is an executable of its own.
AOT_ENGINES = ("luagee-aot", "luagee-aot-fuel")
# The same after a chunk the compiler knows nothing of: one that changes nothing the program uses, and one that replaces
# a function every program calls. What each runs stands before a program's first line, on that line.
LOADED = {
    "luagee-aot-idle": "local sum = 0 for i = 1, 10 do sum = sum + i end return sum",
    "luagee-aot-broken": "local old = print print = function(...) return old(...) end",
}
OPEN_ENGINES = (*LOADED, *(f"{engine}-fuel" for engine in LOADED))
COMPILED_ENGINES = (*AOT_ENGINES, *OPEN_ENGINES)
MATRIX_ENGINES = (
    "luagee",
    "luajit-jit",
    "luajit-interp",
    "lua51",
    "luau",
    "luau-sandbox",
    "moo",
    "moo-sandbox",
    "luars",
    "luars-sandbox",
    "remedy-lua",
    "dellingr",
    "omnilua-51",
    "omnilua-sandbox",
    "rilua",
    "moonseed",
    "piccolo",
    "zenroom",
    "zenroom-capped",
    "lunita",
    "rustia",
    "slew",
)
JITS = ENGINES[1:3]
HASH_SEEDS = ("17", "104729")
MICRO_EXCLUDED_DIRS = ("host", "latency", "awfy", "luau", "engines")
VERSION = 2
FUEL_LIMIT = 1 << 40
MEMORY_LIMIT = 512 << 20
OUTPUT_LIMIT = 32 << 20
SHA256 = re.compile(r"[0-9a-f]{64}")
EXTENSIONS = {
    "bit_mixer.lua": ("luagee", *JITS, *COMPILED_ENGINES),
    "buffer_protocol.lua": ("luagee", *JITS, *COMPILED_ENGINES),
    "string_buffer.lua": ("luagee", *JITS, *COMPILED_ENGINES),
    "table_reuse.lua": ("luagee", *JITS, *COMPILED_ENGINES),
    "table_shape.lua": ("luagee", *COMPILED_ENGINES),
    "utf8_scan.lua": ("luagee", *COMPILED_ENGINES),
}
# Calls the Factorio data stage never gets to: serpent's own loader of what it wrote.
AOT_UNREACHED = {"factorio": ("serpent:140", "serpent:141")}


def sha256(data):
    return hashlib.sha256(data).hexdigest()


def file_sha256(path):
    digest = hashlib.sha256()
    with path.open("rb") as source:
        for block in iter(lambda: source.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def git(root, *arguments):
    return subprocess.check_output(["git", "-C", str(root), *arguments], timeout=10)


def source_provenance(root):
    untracked = {}
    total = 0
    paths = git(root, "ls-files", "--others", "--exclude-standard", "-z").split(b"\0")
    if len(paths) > 10001:
        raise ValueError("source provenance exceeds 10000 untracked files")
    for name in filter(None, paths):
        relative = os.fsdecode(name)
        path = root / relative
        metadata = path.lstat()
        if stat.S_ISLNK(metadata.st_mode):
            digest = sha256(os.fsencode(os.readlink(path)))
            kind = "symlink"
        elif stat.S_ISREG(metadata.st_mode):
            total += metadata.st_size
            if total > 128 << 20:
                raise ValueError("source provenance exceeds 128 MiB of untracked content")
            digest = file_sha256(path)
            kind = "file"
        else:
            raise ValueError(f"source provenance requires a regular file or symlink: {relative}")
        untracked[relative] = {"kind": kind, "sha256": digest}
    return {
        "revision": git(root, "rev-parse", "HEAD").decode().strip(),
        "tree": git(root, "rev-parse", "HEAD^{tree}").decode().strip(),
        "status": git(root, "status", "--porcelain", "--untracked-files=all").decode(),
        "diff_sha256": sha256(git(root, "diff", "--binary", "HEAD")),
        "untracked": untracked,
    }


@dataclass(frozen=True)
class Output:
    sha256: str
    exact: bytes | None = None
    stderr: bytes = b""
    fuel: bool = False
    summary: tuple[str, str, dict[str, str]] | None = None
    raw_sha256: tuple[str, ...] = ()

    @classmethod
    def adjacent(cls, path, fuel=False):
        expected = path.with_suffix(".out").read_bytes()
        return cls(sha256(expected), exact=expected, fuel=fuel)

    def check(self, stdout, stderr):
        fuel = None
        if self.fuel and self.summary is None:
            match = re.fullmatch(rb"fuel=([0-9]+)\n", stderr)
            if not match:
                raise ValueError(f"expected fuel on stderr, got {stderr[:400]!r}")
            fuel = int(match[1])
        elif stderr != self.stderr:
            raise ValueError(f"process failed (unexpected stderr): {stderr[:400]!r}")
        if self.summary:
            prefix, digest_field, pins = self.summary
            line = stdout.decode("ascii")
            if not line.startswith(prefix) or not re.fullmatch(
                    r"(?: [a-z][a-z0-9_]*=[0-9a-f]+)+\n", line[len(prefix):]):
                raise ValueError(f"invalid suite summary: {line[:400]!r}")
            pairs = [item.split("=", 1) for item in line[len(prefix):].split()]
            fields = dict(pairs)
            if len(fields) != len(pairs):
                raise ValueError("duplicate fields in suite summary")
            for key, value in pins.items():
                if fields.get(key) != value:
                    raise ValueError(f"output mismatch for {key}: expected {value}, got {fields.get(key)}")
            if self.fuel:
                if not re.fullmatch(r"[0-9]+", fields.get("fuel", "")):
                    raise ValueError("missing or invalid fuel in suite summary")
                fuel = int(fields["fuel"])
            digest = fields.get(digest_field)
        else:
            if self.exact is not None and stdout != self.exact:
                raise ValueError(f"output mismatch: expected {self.exact[:160]!r}, got {stdout[:160]!r}")
            digest = wave2.transcript_sha256(stdout, self.raw_sha256)
        if digest != self.sha256:
            raise ValueError(f"output SHA-256 mismatch: expected {self.sha256}, got {digest}")
        return digest, fuel


@dataclass(frozen=True)
class Invocation:
    command: list[str]
    output: Output
    env: dict[str, str] = field(default_factory=dict)
    cwd: Path = ROOT


@dataclass
class Workload:
    suite: str
    sha256: str
    invocations: dict[str, Invocation] = field(default_factory=dict)


def assignments(values):
    found = {}
    for value in values:
        name, separator, path = value.partition("=")
        if not separator or not name or name in found:
            raise ValueError(f"expected a unique NAME=PATH, got {value!r}")
        found[name] = Path(path).resolve()
    return found


def executable(command):
    path = shutil.which(str(command))
    if path is None:
        raise ValueError(f"executable not found: {command}")
    return str(Path(path).absolute())


def c_compiler():
    return shlex.split(os.environ.get("CC") or "cc")


def prepare_command(command):
    print("+", shlex.join(map(str, command)), file=sys.stderr, flush=True)
    subprocess.run(command, cwd=ROOT, stdout=sys.stderr, check=True)


def references(args):
    luajit = REF / "luajit/src/luajit"
    lua51 = REF / "lua-5.1.5/src/lua"
    selected = args.engines or ENGINES
    if args.fetch and any(name in ("luajit-interp", "luajit-jit", "lua51") for name in selected):
        prepare_command([ROOT / "tools/ref/build.sh"])
    return {
        "luajit-interp": [os.environ.get("LUAJIT") or str(luajit), "-joff"],
        "luajit-jit": [os.environ.get("LUAJIT") or str(luajit), "-jon"],
        "lua51": [os.environ.get("PUC_LUA") or str(lua51)],
        "luau": [str(ENGINES_DIR / "luau_runner")],
        "luau-sandbox": [str(ENGINES_DIR / "luau_runner"), "--sandbox"],
        "moo": [str(ENGINES_DIR / "moo_runner")],
        "moo-sandbox": [str(ENGINES_DIR / "moo_runner"), "--sandbox"],
        "luars": [str(ENGINES_DIR / "luars_runner")],
        "luars-sandbox": [str(ENGINES_DIR / "luars_runner"), "--sandbox"],
        "remedy-lua": [str(ENGINES_DIR / "remedy_lua_runner")],
        "dellingr": [str(ENGINES_DIR / "dellingr_runner")],
        "omnilua-51": [str(ENGINES_DIR / "omnilua_runner"), "--51"],
        "omnilua-sandbox": [str(ENGINES_DIR / "omnilua_runner"), "--sandbox"],
        "rilua": [str(ENGINES_DIR / "rilua_runner")],
        "moonseed": [str(ENGINES_DIR / "moonseed_runner")],
        "piccolo": [str(ENGINES_DIR / "piccolo_runner")],
        "zenroom": [str(ENGINES_DIR / "zenroom_runner")],
        "zenroom-capped": [str(ENGINES_DIR / "zenroom_runner"), "--capped"],
        "lunita": [str(ENGINES_DIR / "lunita_runner")],
        "rustia": [str(ENGINES_DIR / "rustia_runner")],
        "slew": [str(ENGINES_DIR / "slew_runner")],
    }


def engines_and_build(args, target, skipped):
    if args.candidate:
        sources = assignments(args.source)
        commands = {name: [str(path)] for name, path in assignments(args.candidate).items()}
        if sources.keys() != commands.keys():
            raise ValueError("each candidate needs one --source NAME=REPO")
    else:
        refs = references(args)
        selected = args.engines or ENGINES
        commands = {}
        for engine in selected:
            if engine == "luagee":
                commands[engine] = [str(target / "release/examples/lua")]
            elif engine in COMPILED_ENGINES:
                commands[engine] = [str(target / "release/luagee-aot"), *(["--fuel"] if engine.endswith("-fuel") else [])]
            elif shutil.which(refs[engine][0]):
                commands[engine] = [executable(refs[engine][0]), *refs[engine][1:]]
            elif args.engines is not None:
                raise ValueError(f"{engine} unavailable; run tools/ref/build.sh or use --fetch")
            else:
                skipped.append({"engine": engine, "reason": "pinned reference unavailable; use --fetch"})
        sources = {engine: ROOT for engine in ("luagee", *COMPILED_ENGINES) if engine in commands}
        if any(engine in commands for engine in COMPILED_ENGINES) and not args.no_build:
            prepare_command(["cargo", "build", "--release", "--locked", "--offline",
                             "--target-dir", target, "-p", "luagee_aot"])
        if "luagee" in commands and not args.no_build:
            examples = []
            if args.suite in ("micro", "macro", "all", "awfy", "luau", "luau-micro", "luau-all") or args.wasm:
                examples.extend(["--example", "lua"])
            if args.suite in ("host", "all"):
                examples.extend(["--example", "bench_host", "--example", "bench_mlua"])
            if args.suite in ("macro", "all"):
                examples.extend(["--example", "factorio_suite", "--example", "faf_suite",
                                 "--example", "corpus", "--example", "bevy_suite", "--example", "kividb_suite"])
            packages = ["-p", "luagee"]
            if args.suite in ("host", "macro", "all"):
                packages.extend(["-p", "luagee_mlua"])
            prepare_command(["cargo", "build", "--release", "--locked", "--offline",
                             "--target-dir", target, *packages, *examples])
    if args.wasm:
        commands["luagee_wasm"] = shlex.split(args.wasm)
        sources["luagee_wasm"] = ROOT
    return commands, sources


def micro_workloads(args, commands, skipped):
    folder = args.kernels.resolve()
    scripts = sorted(script for script in folder.rglob("*.lua")
                     if folder != HERE or script.relative_to(HERE).parts[0] not in MICRO_EXCLUDED_DIRS)
    if not scripts:
        raise ValueError("no kernels found")
    for script in scripts:
        name = script.relative_to(folder).as_posix()
        supported = EXTENSIONS.get(name) if folder == HERE else None
        workload = Workload("micro", file_sha256(script))
        for engine, command in commands.items():
            if supported is not None and engine in (*ENGINES, *COMPILED_ENGINES) and engine not in supported:
                skipped.append({"workload": name, "engine": engine, "reason": "required stdlib extensions unavailable"})
                continue
            fuel = engine == "luagee" and not args.candidate
            if any("{}" in part for part in command):
                stem = Path(name).with_suffix("").as_posix()
                invocation = [part.replace("{}", stem) for part in command]
            else:
                invocation = [*command, str(script)]
            workload.invocations[engine] = Invocation(
                invocation, Output.adjacent(script, fuel=fuel), {"LUAGEE_BENCH_STATS": "1"} if fuel else {})
        yield name, workload


def host_workloads(args, target, commands, skipped, scratch):
    host = HERE / "host"
    release = target / "release"
    capi = release / "libluagee_capi.a"
    jit = REF / "luajit/src"
    lua = REF / "lua-5.1.5/src"
    # Compile C against each library's headers and statically link all three.
    definitions = [
        (("luagee",), ROOT / "crates/luagee_capi/include", capi, "-DBENCH_LUAGEE"),
        (JITS, jit, jit / "libluajit.a", "-DBENCH_LUAJIT"),
        (("lua51",), lua, lua / "liblua.a", None),
    ]
    if "luagee" in commands and not args.no_build:
        prepare_command(["cargo", "build", "--release", "--locked", "--offline",
                         "--target-dir", target, "-p", "luagee_capi"])
    source = host / "capi.c"
    workload = Workload("host", file_sha256(source))
    for group, include, library, define in definitions:
        active = [engine for engine in group if engine in commands]
        if not active:
            continue
        if not library.is_file():
            raise ValueError(f"missing C API library {library}; build release artifacts or use --fetch for references")
        path = scratch / group[0]
        prepare_command([*c_compiler(), "-std=c11", "-O3", "-Wall", "-Wextra", "-Werror",
                         *([define] if define else []), "-I", include, source, library,
                         "-lm", "-ldl", "-lpthread", "-o", path])
        for engine in active:
            flags = [engine.removeprefix("luajit-")] if engine in JITS else []
            workload.invocations[engine] = Invocation(
                [str(path), *flags], Output.adjacent(source, fuel=engine == "luagee"))
    yield "host/capi", workload

    if "luagee" not in commands:
        for name in ("rust_callback", "rust_objects"):
            skipped.append({"workload": f"host/{name}", "reason": "requires luagee"})
        return
    for name in ("rust_callback", "rust_objects"):
        source = host / f"{name}.lua"
        output = Output.adjacent(source, fuel=True)
        yield f"host/{name}", Workload("host", file_sha256(source), {
            "luagee": Invocation([str(release / "examples/bench_host"), str(source)], output),
            "luagee_mlua": Invocation([str(release / "examples/bench_mlua"), str(source)], output),
        })


def input_digest(paths):
    """Fingerprint ordered file trees without binding the digest to checkout paths."""
    digest = hashlib.sha256()
    for path in paths:
        files = sorted(f for f in path.rglob("*") if f.is_file()) if path.is_dir() else [path]
        for source in files:
            name = source.relative_to(path).as_posix() if path.is_dir() else path.name
            digest.update(f"{file_sha256(source)}  {name}\n".encode())
        digest.update(b"\0")
    return digest.hexdigest()


# The external suites share the canonical digest pins in docs/determinism.md.
FACTORIO_SORTED = "356f3c80936ae75f2fcfbf179be72ed41a17c14e81e42f4aaf81adbc3480cf54"
FAF_SORTED = "0527512eeec90578aeacc8b22342d4863b37e3781ef79417d531094faf101914"
KIVIDB_SHA = "15ae776c7501b8cf9ea8b901932724ecbcd0db4263ea8f9379a8ee6cb466fb41"
BEVY_SHA = "225028a2d3b0b239ddb94513e4a2735d341b5cafe74a4224627883e233fb1bbe"
VALKEY_SHA = "becb40db6d5803cb53210c016b0623210f1488ca975e6862386fa1ce14cc5923"


def macro_workloads(args, target, commands, skipped, scratch):
    examples = target / "release/examples"
    drivers = ROOT / "tools/suites"
    native = "luagee" in commands
    factorio = SUITES / "factorio-data"
    serpent = SUITES / "serpent/serpent.lua"
    faf = SUITES / "faf"
    kividb = SUITES / "kividb"
    external = [
        ("factorio", [factorio, serpent], (factorio / "core/data.lua", factorio / "base/data.lua", serpent),
         FACTORIO_SORTED, {"raw_pairs_sha256": "6d17fe850ff604e0330f088e7d05fa2bfb773a5308a1d9de428cd73a98c10b3c",
                          "categories": "224", "prototypes": "2855"},
         "factorio_suite", b"categories=224 prototypes=2855 files=138 stubs=322\n"),
        ("faf", [faf], (faf / "lua/system/class.lua",), FAF_SORTED,
         {"raw_pairs_sha256": "039422df9b60670505aad7e8ae9e30b1bc14e494edbab9f5adf2e0da86920435",
          "ephemeron_sha256": "de8b2b07e00483fa810519f4d550ac5ac898796bc66c05003d5281f952751c90",
          "unmodified": "4", "shimmed": "6"},
         "faf_suite", b"unmodified=4 shimmed=6\n"),
        ("kividb", [kividb], (kividb / "tests/luascripting.rs", kividb / "tests/parallel_scripts.rs"), KIVIDB_SHA,
         {}, "kividb_suite", None),
    ]
    for name, inputs, sentinels, digest, pins, example, ref_stderr in external:
        key = f"macro/{name}"
        refs = [engine for engine in JITS if engine in commands] if ref_stderr is not None else []
        if not native and not refs:
            skipped.append({"workload": key, "reason": "requires a supported engine"})
            continue
        if args.fetch:
            prepare_command([drivers / f"fetch_{name}.sh"])
        if not all(path.is_file() for path in sentinels):
            skipped.append({"workload": key, "reason": "pinned inputs unavailable; use --fetch"})
            continue
        reference = drivers / f"{name}_ref.lua"
        workload = Workload("macro", input_digest([*inputs, reference] if ref_stderr is not None else inputs))
        arguments = list(map(str, inputs))
        if native:
            field = "sorted_sha256" if ref_stderr is not None else "transcript_sha256"
            check = Output(digest, fuel=True, summary=("native:", field, {**pins, field: digest}))
            flags = ["--bench"] if name in ("kividb", "faf") else []
            workload.invocations["luagee"] = Invocation([str(examples / example), *flags, *arguments], check)
        for engine in refs:
            workload.invocations[engine] = Invocation(
                [*commands[engine], str(reference), *arguments], Output(digest, stderr=ref_stderr))
        yield key, workload

    if native:
        valkey = ROOT / "crates/luagee/tests/suites"
        bevy = ROOT / "crates/luagee_mlua/tests/suites/bevy_mod_scripting"
        yield "macro/valkey", Workload(
            "macro", input_digest([valkey / "valkey-scripting", valkey / "skips.txt"]),
            {"luagee": Invocation([str(examples / "corpus"), "valkey-bench"], Output(VALKEY_SHA, fuel=True))})
        yield "macro/bevy_mod_scripting", Workload(
            "macro", input_digest([bevy]),
            {"luagee": Invocation([str(examples / "bevy_suite"), "--bench"],
                                   Output(BEVY_SHA, fuel=True, summary=("bevy:", "sha256", {"sha256": BEVY_SHA})))})
    else:
        for name in ("valkey", "bevy_mod_scripting"):
            skipped.append({"workload": f"macro/{name}", "reason": "requires luagee"})

    if any(engine in commands for engine in COMPILED_ENGINES):
        yield from static_workloads(commands, skipped, scratch)
    yield from wave2_workloads(args, commands, skipped, scratch)


def static_workloads(commands, skipped, scratch):
    """Factorio and FAF with their modules written out, the same files for every engine: see tools/suites/static.py."""
    luajit = [str(REF / "luajit/src/luajit")]
    suites = [("factorio", [SUITES / "factorio-data", SUITES / "serpent/serpent.lua"], FACTORIO_SORTED),
              ("faf", [SUITES / "faf"], FAF_SORTED)]
    for name, inputs, digest in suites:
        if not all(path.exists() for path in (*inputs, Path(luajit[0]))):
            skipped.append({"workload": f"macro/{name}_static", "reason": "pinned inputs unavailable; use --fetch"})
            continue
        folder = scratch / f"{name}_static"
        folder.mkdir()
        original = static.stage(name, inputs, folder, luajit)
        if sha256(original) != digest:
            raise ValueError(f"{name}: the original driver's output does not match its pin")
        workload = Workload("macro", input_digest([folder]))
        # The staged driver prints lines where the original writes: the first run on LuaJIT must tell the same.
        stdout, stderr = wave2.run_script([*luajit, "run.lua"], folder, {**benchmark_environment(), **wave2.LUA_PATHS}, 600)
        wave2.check(f"{name} static driver stderr", stderr, b"")
        wave2.check(f"{name} static driver", stdout.replace(b"\n", b""), original.replace(b"\n", b""))
        for engine, command in commands.items():
            if engine in ("luagee", *JITS, *COMPILED_ENGINES):
                fuel = engine == "luagee"
                env = {**wave2.LUA_PATHS, **({"LUAGEE_BENCH_STATS": "1"} if fuel else {})}
                unreached = [flag for place in AOT_UNREACHED.get(name, ()) for flag in ("--unreached", place)]
                flags = unreached if engine in COMPILED_ENGINES else []
                workload.invocations[engine] = Invocation(
                    [*command, *flags, str(folder / "run.lua")], Output(sha256(stdout), exact=stdout, fuel=fuel), env, folder)
        yield f"macro/{name}_static", workload


def wave2_workloads(args, commands, skipped, scratch):
    for name in wave2.MACRO_SUITES:
        pin = wave2.PINS[name]
        variants = [(name, "run.lua", pin["stdout_sha256"])]
        if name == "libdeflate":
            variants = [(f"{name}_{mode}", f"{mode}.lua", pin[f"{mode}_sha256"])
                        for mode in ("compress", "decompress")]
        compiled = [engine for engine in COMPILED_ENGINES if engine in commands]
        if compiled and name == "fennel":
            skipped.extend({"workload": f"macro/{name}", "engine": engine, "reason": "compiles Lua it makes at run time"}
                           for engine in compiled)
            compiled = []
        supported = {engine: command for engine, command in commands.items()
                     if engine in ("luagee", *JITS, *compiled) or (engine == "lua51" and pin.get("lua51"))}
        if not supported:
            for variant, _, _ in variants:
                skipped.append({"workload": f"macro/{variant}", "reason": "requires a supported engine"})
            continue
        folder = scratch / name
        if not wave2.stage_suite(name, folder, args.fetch):
            for variant, _, _ in variants:
                skipped.append({"workload": f"macro/{variant}", "reason": "pinned inputs unavailable; use --fetch"})
            continue

        if compiled and name == "teal":
            static.edit_teal(folder)
        if name == "libdeflate":
            # Validate the full byte transcript and build exact output fixtures before sampling.
            command = next(command for engine, command in supported.items() if engine not in COMPILED_ENGINES)
            env = {**benchmark_environment(), **wave2.LUA_PATHS}
            stdout, stderr = wave2.run_script([*command, str(folder / "run.lua")], folder, env, args.timeout)
            wave2.check("LibDeflate verification stderr", stderr, b"")
            wave2.write_libdeflate_streams(folder, stdout)
        inputs = input_digest([folder])
        for variant, script, digest in variants:
            workload = Workload("macro", inputs)
            key = f"macro/{variant}"
            if "lua51" in commands and "lua51" not in supported:
                skipped.append({"workload": key, "engine": "lua51", "reason": "requires LuaJIT stdlib extensions"})
            for engine, command in supported.items():
                env = dict(wave2.LUA_PATHS)
                fuel = engine == "luagee"
                if fuel:
                    env["LUAGEE_BENCH_STATS"] = "1"
                expected = pin.get("lua51_sha256", digest) if engine == "lua51" else digest
                # Compiled programs print what the interpreter prints.
                output = Output(expected, fuel=fuel, raw_sha256=wave2.raw_pins(name, "luagee" if engine in compiled else engine))
                workload.invocations[engine] = Invocation([*command, str(folder / script)], output, env, folder)
            yield key, workload


def suite_scripts(suite_name, folder, pattern, commands, args):
    scripts = sorted(script for script in folder.rglob(pattern) if script.name != "bench_support.lua")
    if not scripts:
        raise ValueError(f"no {suite_name} workloads found in {folder}")
    for script in scripts:
        rel = script.relative_to(folder).as_posix()
        name = f"{suite_name}/{rel}"
        if getattr(args, "filter", None) and not re.search(args.filter, name):
            continue
        workload = Workload(suite_name, file_sha256(script))
        lua_path = f"{script.parent.resolve()}/?.lua;;"
        for engine, command in commands.items():
            fuel = engine == "luagee" and not args.candidate
            env = {"LUA_PATH": lua_path}
            if fuel:
                env["LUAGEE_BENCH_STATS"] = "1"
            workload.invocations[engine] = Invocation(
                [*command, str(script)], Output.adjacent(script, fuel=fuel), env, script.parent.resolve()
            )
        yield name, workload


def awfy_workloads(args, commands):
    yield from suite_scripts("awfy", HERE / "awfy", "run_*.lua", commands, args)


def luau_workloads(args, commands, include_tests=True, include_micro=False):
    base = HERE / "luau"
    if include_tests:
        for sub in ("tests", "gc"):
            if (base / sub).is_dir():
                for _, workload in suite_scripts("luau", base / sub, "*.lua", commands, args):
                    script = Path(next(iter(workload.invocations.values())).command[-1])
                    yield f"luau/{script.relative_to(base).as_posix()}", workload
    if include_micro and (base / "micro_tests").is_dir():
        for _, workload in suite_scripts("luau-micro", base / "micro_tests", "*.lua", commands, args):
            script = Path(next(iter(workload.invocations.values())).command[-1])
            yield f"luau/{script.relative_to(base).as_posix()}", workload


def after_loaded_code(engine, command, folder):
    """The command, with a copy of the script that first loads and runs what the engine is named after."""
    chunk = LOADED.get(engine.removesuffix("-fuel"))
    if chunk is None:
        return command
    at = next(i for i, part in enumerate(command) if part.endswith(".lua"))
    script = Path(command[at])
    folder.mkdir(parents=True, exist_ok=True)
    # The compiler would find out what a constant says. Some programs have an `assert` of their own.
    before = f'loadstring("{chunk} --" .. tostring(1))() '
    (folder / script.name).write_bytes(before.encode() + script.read_bytes())
    return [*command[:at], "--path", str(script.resolve().parent), str(folder / script.name), *command[at + 1:]]


def compile_programs(workloads, folder):
    """Turn each invocation of the ahead-of-time compiler into one of the executable it makes, several at once."""
    jobs = [(name, engine) for name, workload in workloads.items() for engine in workload.invocations if engine in COMPILED_ENGINES]
    if not jobs:
        return
    folder.mkdir(parents=True, exist_ok=True)
    print(f"[aot] compiling {len(jobs)} programs...", file=sys.stderr, flush=True)

    def compiled(job):
        name, engine = job
        invocation = workloads[name].invocations[engine]
        output = folder / re.sub("[^a-z0-9]+", "_", f"{name}_{engine}".lower())
        command = after_loaded_code(engine, invocation.command, output.with_suffix(".lua"))
        command = [command[0], "-o", str(output), *command[1:]]
        started = time.perf_counter()
        result = subprocess.run(command, cwd=invocation.cwd, capture_output=True, text=True)
        if result.returncode:
            raise ValueError(f"{name}: {engine}: {result.stderr[:2000]}")
        # What the build kept for the next one is of no use here.
        shutil.rmtree(output.with_suffix(".aot"), ignore_errors=True)
        return replace(invocation, command=[str(output)]), time.perf_counter() - started

    # A build uses several processors by itself.
    with ThreadPoolExecutor(max_workers=max(1, (os.cpu_count() or 1) // 4)) as pool:
        for (name, engine), (invocation, seconds) in zip(jobs, pool.map(compiled, jobs)):
            workloads[name].invocations[engine] = invocation
            print(f"[aot] {name}: {engine}: {seconds:.1f} s", file=sys.stderr, flush=True)


def _line_from_stderr(stderr_text, script_path=None):
    """Extract the Lua source line referenced by '<file>:<line>:' in stderr, if readable."""
    match = re.search(r"@?([A-Za-z0-9_./-]+\.lua):(\d+):", stderr_text)
    if not match:
        return None
    raw_file, lineno = match.group(1), int(match.group(2))
    candidates = [Path(raw_file)]
    if script_path is not None:
        sp = Path(script_path)
        candidates.extend([sp.parent / raw_file, sp.parent / Path(raw_file).name, sp])
    for cand in candidates:
        if cand.is_file():
            try:
                lines = cand.read_text(errors="replace").splitlines()
                if 1 <= lineno <= len(lines):
                    return lines[lineno - 1]
            except OSError:
                continue
    return None


def _classify_source_line(line):
    if re.search(r"\bassert\s*\(", line):
        return "missing `assert` in stdlib"
    if re.search(r"\b(?:pcall|xpcall)\s*\(", line):
        return "missing `pcall`/`xpcall` in stdlib"
    if re.search(r"\bmath\.pow\s*\(", line):
        return "missing `math.pow` (removed in Lua 5.3/5.4)"
    if re.search(r"(?<!\.)\bunpack\s*\(", line):
        return "missing global `unpack` (Lua 5.2+/5.4 uses `table.unpack`)"
    if re.search(r"\bgetfenv\s*\(", line):
        return "missing `getfenv` (Lua 5.2+/5.4 dialect)"
    if re.search(r"\bstring\.rep\s*\(", line):
        return "missing `string.rep` in stdlib"
    if re.search(r"\bstring\.format\s*\(", line):
        return "missing `string.format` in stdlib"
    if re.search(r"\bstring\.(?:gsub|find|match|gmatch)\s*\(", line):
        return "missing `string` pattern library function"
    if re.search(r"\bcoroutine\.", line):
        return "missing `coroutine` library"
    if re.search(r"\btable\.(?:insert|remove|sort|concat)\s*\(", line):
        return "missing `table` library function"
    if re.search(r"(?<!\.)\bload\s*\(", line):
        return "missing `load` in stdlib"
    return None


def classify_na_reason(stderr_text, script_path=None, engine=None):
    """Classify genuine dialect / missing-stdlib errors as explicit n/a reasons; return None for bugs/verification failures."""
    text = stderr_text.strip()
    lower = text.lower()
    # Explicit verification / assertion failures are correctness failures, never n/a!
    for fail_marker in (
        "failed verification", "incorrect results", "benchmark failed", "bad checksum",
        "checksum mismatch", "bad result", "wrong number of iterations", "test failed",
        "assertion failed", "error: bad result", "wrong early hash", "wrong checksum",
        "sha-1 empty string failed",
    ):
        if fail_marker in lower:
            return None
    if "module 'bit' not found" in lower or "attempt to index global 'bit'" in lower:
        return "missing `bit`/`bit32` library (Lua 5.1)"
    if "bit53.lua" in lower and ("invalid character '&'" in lower or "unexpected symbol" in lower or "syntax" in lower):
        return "no Lua 5.3 bitwise operators or `bit`/`bit32` library"
    if "hashindextable-53.lua" in lower or "mandelbrot-fn-53.lua" in lower:
        if any(k in lower for k in ("invalid character", "unexpected symbol", "syntax", "expected")):
            return "no Lua 5.3 bitwise operators"
    if "long strings are not supported" in lower:
        return "long string literals `[[...]]` unsupported in parser"
    if "has more than 200 local variables" in lower:
        return "exceeds Lua 5.1 200-local-variable limit"
    if "bad argument #1 to 'load' (function expected" in lower:
        return "Lua 5.1 `load` requires reader function (no string `load`)"
    if (
        ("to 'rep'" in lower or "to 'string.rep'" in lower)
        and "number has no integer representation" in lower
    ) or "expected integer string.rep count" in lower:
        return "Lua 5.3/5.4 strict integer `string.rep` rejects float count"
    if "global 'unpack'" in lower:
        return "missing global `unpack` (Lua 5.2+/5.4 uses `table.unpack`)"
    if "field 'pow'" in lower:
        return "missing `math.pow` (removed in Lua 5.3/5.4)"
    if "global 'assert'" in lower or ("attempt to call a nil value" in lower and "assert" in lower):
        return "missing `assert` in stdlib"
    if "global 'getfenv'" in lower or ("attempt to call" in lower and "getfenv" in lower):
        return "missing `getfenv` (Lua 5.2+/5.4 dialect)"
    if "global 'pcall'" in lower or "global 'xpcall'" in lower or ("attempt to call" in lower and ("pcall" in lower or "xpcall" in lower)):
        return "missing `pcall`/`xpcall` in stdlib"
    if "global 'coroutine'" in lower or ("attempt to index" in lower and "coroutine" in lower):
        return "missing `coroutine` library"
    if "field 'gsub'" in lower or "field 'find'" in lower or "field 'gmatch'" in lower or "field 'match'" in lower:
        return "missing `string` pattern library function"
    if "global 'load'" in lower or ("attempt to call" in lower and "load" in lower):
        return "missing `load` in sandboxed stdlib"
    if "global 'rawget'" in lower or "global '_g'" in lower:
        return "missing `_G`/`rawget` in stdlib"
    # Inspect the failing Lua source line when the engine reports file:line without naming the global/field.
    if "attempt to call a nil value" in lower or "attempt to index a nil value" in lower:
        line = _line_from_stderr(text, script_path)
        if line is not None:
            reason = _classify_source_line(line)
            if reason is not None:
                return reason
    # Engines whose error messages omit file:line (moonseed, lunita, piccolo).
    if script_path is not None:
        sp = Path(script_path)
        src = sp.read_text(errors="replace") if sp.is_file() else ""
        if "luaerror(argument)" in lower and sp.name == "test_GC_hashtable_Keyval.lua":
            return "Lua 5.3/5.4 strict integer `string.rep` rejects float count"
        if "expected table, found nil" in lower and "rawget(_G" in src and engine in ("piccolo", "lunita"):
            return "missing `_G` global table in stdlib"
        if any(m in lower for m in ("luaerror(badcall)", "could not call a nil value", "expected function, found nil")):
            if re.search(r"\bgetfenv\s*\(", src):
                return "missing `getfenv` (Lua 5.2+/5.4 dialect)"
            if re.search(r"\bmath\.pow\s*\(", src) and "math.pow or" not in src:
                return "missing `math.pow` (removed in Lua 5.3/5.4)"
            if re.search(r"(?<!\.)\bunpack\s*\(", src) and "table.unpack" not in src:
                return "missing global `unpack` (Lua 5.2+/5.4 uses `table.unpack`)"
            if re.search(r"\bcoroutine\.wrap\s*\(", src) and engine in ("lunita", "piccolo", "dellingr"):
                return "missing `coroutine.wrap` in stdlib"
            if engine == "piccolo":
                missing_in_piccolo = (
                    ("string.format", r"\bstring\.format\b"),
                    ("string.rep", r"\bstring\.rep\b"),
                    ("string.gsub", r"\bstring\.gsub\b"),
                    ("string.find", r"\bstring\.find\b"),
                    ("string.match", r"\bstring\.match\b"),
                    ("string.gmatch", r"\bstring\.gmatch\b"),
                    ("table.insert", r"\btable\.insert\b"),
                    ("table.remove", r"\btable\.remove\b"),
                    ("table.sort", r"\btable\.sort\b"),
                    ("table.concat", r"\btable\.concat\b"),
                    ("load", r"(?<!\.)\bload\s*\("),
                )
                found = [label for label, pat in missing_in_piccolo if re.search(pat, src)]
                if found:
                    return f"missing stdlib in piccolo ({', '.join(found[:3])})"
    return None


def run_raw(invocation, timeout, env):
    """Execute invocation once without checking output, returning (rc, stdout, stderr, elapsed)."""
    started = time.perf_counter()
    deadline = started + timeout
    with subprocess.Popen(invocation.command, cwd=invocation.cwd, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                          env={**env, **invocation.env}, stdin=subprocess.DEVNULL,
                          start_new_session=True) as process:
        try:
            stdout, stderr = read_output(process, deadline)
            process.wait(timeout=max(0.001, deadline - time.perf_counter()))
        except BaseException:
            try:
                os.killpg(process.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            process.wait()
            raise
    return process.returncode, bytes(stdout), bytes(stderr), time.perf_counter() - started


def read_output(process, deadline):
    buffers = [bytearray(), bytearray()]
    with selectors.DefaultSelector() as selector:
        selector.register(process.stdout, selectors.EVENT_READ, 0)
        selector.register(process.stderr, selectors.EVENT_READ, 1)
        while selector.get_map():
            remaining = deadline - time.perf_counter()
            if remaining <= 0:
                raise ValueError("process deadline exceeded")
            for key, _ in selector.select(remaining):
                data = os.read(key.fd, 65536)
                if not data:
                    selector.unregister(key.fileobj)
                    continue
                buffer = buffers[key.data]
                limit = OUTPUT_LIMIT if key.data == 0 else 1 << 20
                if len(buffer) + len(data) > limit:
                    raise ValueError("output exceeds limit")
                buffer.extend(data)
    return buffers


def benchmark_environment():
    env = dict(os.environ, LUA_FUEL=str(FUEL_LIMIT), LUA_MEMORY=str(MEMORY_LIMIT),
               LC_ALL="C", TZ="UTC", RUST_TEST_THREADS="1")
    # Ignore user startup code, module search overrides and debug stress settings.
    for key in ("LUA_INIT", "LUA_PATH", "LUA_CPATH", "LUA_UPVALUES", "LUA_GC_STRESS", "LUAGEE_BENCH_STATS",
                "LUA_HASH_SEED", "FENNEL_PATH", "FENNEL_MACRO_PATH", "FENNEL_DEBUG"):
        env.pop(key, None)
    return env


def run(invocation, timeout, env, sampler):
    command = invocation.command
    with tempfile.TemporaryFile() as stats:
        descriptors = ()
        if sampler:
            descriptors = (stats.fileno(),)
            command = [str(sampler), str(stats.fileno()), *command]
        started = time.perf_counter()
        deadline = started + timeout
        with subprocess.Popen(command, cwd=invocation.cwd, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                              env={**env, **invocation.env}, stdin=subprocess.DEVNULL,
                              start_new_session=True, pass_fds=descriptors) as process:
            try:
                stdout, stderr = read_output(process, deadline)
                process.wait(timeout=max(0.001, deadline - time.perf_counter()))
            except BaseException:
                try:
                    os.killpg(process.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                process.wait()
                raise
        elapsed = time.perf_counter() - started
        if process.returncode:
            raise ValueError(f"process failed ({process.returncode}): {bytes(stderr[:400])!r}")
        peak = None
        if sampler:
            stats.seek(0)
            nanos, rss = map(int, stats.read().split())
            elapsed = nanos / 1e9
            peak = rss * (1 if sys.platform == "darwin" else 1024)
    digest, fuel = invocation.output.check(bytes(stdout), bytes(stderr))
    return {"seconds": elapsed, "stdout_sha256": digest, "fuel": fuel, "peak_mem": peak}


def build_sampler(scratch):
    if sys.platform not in ("linux", "darwin"):
        return None
    sampler = scratch / "sample"
    prepare_command([*c_compiler(), "-std=c11", "-O2", "-Wall", "-Wextra", "-Werror",
                     HERE / "sample.c", "-o", sampler])
    return sampler

def ratios(summaries):
    pairs = [("luagee", "lua51"), ("luagee", "luajit-interp"), ("luagee", "luajit-jit"),
             ("luagee_mlua", "luagee")]
    seen = set(pairs)
    for engines in summaries.values():
        for ours in ("luagee", *COMPILED_ENGINES):
            for engine in engines if ours in engines else ():
                if engine not in (ours, "luagee_mlua", *COMPILED_ENGINES) and (ours, engine) not in seen:
                    pairs.append((ours, engine))
                    seen.add((ours, engine))
    by_workload = {}
    series = {}
    for kernel, engines in summaries.items():
        row = {}
        for numerator, denominator in pairs:
            if numerator in engines and denominator in engines:
                name = f"{numerator} / {denominator}"
                ratio = engines[numerator]["median_seconds"] / engines[denominator]["median_seconds"]
                row[name] = ratio
                series.setdefault(name, []).append(ratio)
        if row:
            by_workload[kernel] = row
    return by_workload, {name: {"ratio": statistics.geometric_mean(values), "workloads": len(values)}
                         for name, values in series.items()}


def summarize(samples, workloads):
    grouped = {}
    for sample in samples:
        if not sample["warmup"]:
            grouped.setdefault((sample["kernel"], sample["interpreter"]), []).append(sample)
    summaries = {}
    for (name, engine), group in grouped.items():
        values = [sample["seconds"] for sample in group]
        median = statistics.median(values)
        p25, p75 = statistics.quantiles(values, n=4, method="inclusive")[::2] if len(values) > 1 else (median, median)
        peaks = [sample["peak_mem"] for sample in group if sample["peak_mem"] is not None]
        fuel = group[0]["fuel"]
        summaries.setdefault(name, {})[engine] = {
            "runs": len(values), "median_seconds": median, "iqr_seconds": p75 - p25,
            "min_seconds": min(values), "max_seconds": max(values), "fuel": fuel,
            "mfuel_per_second": fuel / (median * 1e6) if fuel is not None else None,
            "peak_mem": max(peaks) if peaks else None, "stdout_sha256": group[0]["stdout_sha256"],
        }
    return summaries


def cpu_model():
    info = Path("/proc/cpuinfo")
    if info.is_file():
        match = re.search(r"^model name\s*:\s*(.+)$", info.read_text(), re.MULTILINE)
        if match:
            return match[1]
    return platform.processor() or platform.machine()


def pin_cpu(cpu):
    if not hasattr(os, "sched_getaffinity"):
        if cpu is not None:
            raise ValueError("--cpu requires CPU affinity support")
        return None
    allowed = os.sched_getaffinity(0)
    chosen = min(allowed) if cpu is None else cpu
    if chosen not in allowed:
        raise ValueError(f"CPU {chosen} outside available CPU affinity {sorted(allowed)}")
    os.sched_setaffinity(0, {chosen})
    return sorted(os.sched_getaffinity(0))


def collect_provenance(workloads, commands, sources):
    source_records = {path: source_provenance(path) for path in set(sources.values()) | {ROOT}}
    binaries = {}

    def record(command):
        path = executable(command[0])
        if path not in binaries:
            binaries[path] = file_sha256(Path(path))
        return {"command": [path, *command[1:]], "binary_sha256": binaries[path]}

    invocations = {name: {engine: record(inv.command) for engine, inv in workload.invocations.items()}
                   for name, workload in workloads.items()}
    interpreters = {}
    for engine, command in commands.items():
        workloads_for_engine = [row[engine] for row in invocations.values() if engine in row]
        if workloads_for_engine:
            representative = record(command) if shutil.which(command[0]) else workloads_for_engine[0]
            interpreters[engine] = {**representative, "source": source_records.get(sources.get(engine))}
    facade = next((row["luagee_mlua"] for row in invocations.values() if "luagee_mlua" in row), None)
    if facade is not None:
        interpreters["luagee_mlua"] = {**facade, "source": source_records[ROOT]}
    return source_records[ROOT], interpreters, invocations


def check_luagee_hash_seeds(workloads, env, timeout):
    """Run luagee twice with distinct hash seeds per workload and verify byte-identical output and fuel."""
    records = {}
    for name, workload in workloads.items():
        if "luagee" not in workload.invocations:
            continue
        inv = workload.invocations["luagee"]
        outputs = []
        fuels = []
        for seed in HASH_SEEDS:
            rc, stdout, stderr, _ = run_raw(inv, timeout, {**env, "LUA_HASH_SEED": seed})
            if rc != 0:
                raise ValueError(f"{name}: luagee (hash_seed={seed}) failed ({rc}): {stderr[:400]!r}")
            digest, fuel = inv.output.check(stdout, stderr)
            outputs.append((stdout, digest))
            fuels.append(fuel)
        if outputs[0][0] != outputs[1][0]:
            raise ValueError(
                f"{name}: luagee hash-seed nondeterminism: seed {HASH_SEEDS[0]}={outputs[0][1]} != seed {HASH_SEEDS[1]}={outputs[1][1]}"
            )
        if fuels[0] != fuels[1]:
            raise ValueError(
                f"{name}: luagee hash-seed fuel mismatch: seed {HASH_SEEDS[0]}={fuels[0]} != seed {HASH_SEEDS[1]}={fuels[1]}"
            )
        records[name] = {"seeds": list(HASH_SEEDS), "stdout_sha256": outputs[0][1], "fuel": fuels[0], "identical": True}
    return records


def preflight_matrix(workloads, env, timeout, skipped, failures):
    """Verify every (workload, engine) once; separate genuine n/a skips and correctness failures before timing."""
    luagee_outputs = {}
    for name, workload in workloads.items():
        if "luagee" in workload.invocations:
            inv = workload.invocations["luagee"]
            rc, stdout, stderr, _ = run_raw(inv, timeout, env)
            if rc != 0:
                raise ValueError(f"{name}: luagee preflight failed ({rc}): {stderr[:400]!r}")
            inv.output.check(stdout, stderr)
            luagee_outputs[name] = stdout
        active = {}
        for engine, inv in workload.invocations.items():
            if engine == "luagee":
                active[engine] = inv
                continue
            try:
                rc, stdout, stderr, _ = run_raw(inv, timeout, env)
            except ValueError as error:
                failures.append({"workload": name, "engine": engine, "kind": "timeout", "error": str(error)})
                continue
            if rc != 0:
                err_text = stderr.decode("utf-8", errors="replace").strip()
                out_text = stdout.decode("utf-8", errors="replace").strip()
                script_path = Path(inv.command[-1]) if inv.command else None
                reason = classify_na_reason(err_text, script_path=script_path, engine=engine)
                if reason is not None:
                    skipped.append({"workload": name, "engine": engine, "reason": reason,
                                    "stderr": err_text[:240]})
                else:
                    failures.append({
                        "workload": name, "engine": engine, "kind": "verification_or_runtime",
                        "returncode": rc, "stderr": err_text[:400], "stdout": out_text[:400],
                    })
                continue
            expected_bytes = luagee_outputs.get(name, inv.output.exact)
            try:
                inv.output.check(stdout, stderr)
            except ValueError as error:
                failures.append({
                    "workload": name, "engine": engine, "kind": "output_mismatch",
                    "error": str(error),
                    "expected": (expected_bytes or b"").decode("utf-8", errors="replace")[:400],
                    "got": stdout.decode("utf-8", errors="replace")[:400],
                })
                continue
            if expected_bytes is not None and stdout != expected_bytes:
                failures.append({
                    "workload": name, "engine": engine, "kind": "output_mismatch_vs_luagee",
                    "expected": expected_bytes.decode("utf-8", errors="replace")[:400],
                    "got": stdout.decode("utf-8", errors="replace")[:400],
                })
                continue
            active[engine] = inv
        workload.invocations = active


def measure(args, scratch):
    target = Path(os.environ.get("CARGO_TARGET_DIR") or ROOT / "target").resolve()
    skipped = []
    failures = []
    commands, sources = engines_and_build(args, target, skipped)
    selected = {}
    if args.suite in ("micro", "all"):
        selected.update(micro_workloads(args, commands, skipped))
    if args.suite in ("host", "all"):
        selected.update(host_workloads(args, target, commands, skipped, scratch))
    if args.suite in ("macro", "all"):
        selected.update(macro_workloads(args, target, commands, skipped, scratch))
    if args.suite == "awfy":
        selected.update(awfy_workloads(args, commands))
    if args.suite == "luau":
        selected.update(luau_workloads(args, commands, include_tests=True, include_micro=False))
    if args.suite == "luau-micro":
        selected.update(luau_workloads(args, commands, include_tests=False, include_micro=True))
    if args.suite == "luau-all":
        selected.update(luau_workloads(args, commands, include_tests=True, include_micro=True))
    workloads = {name: workload for name, workload in selected.items() if workload.invocations}
    if not workloads:
        raise ValueError("no available workloads for the selected suite and engines")
    compile_programs(workloads, target / "aot-bench")
    source, interpreters, invocations = collect_provenance(workloads, commands, sources)
    sampler = build_sampler(scratch)
    compiler = subprocess.check_output(["rustc", "-vV"], text=True, timeout=10)
    compiler_c = None
    if sampler or "host/capi" in workloads:
        compiler_c = subprocess.check_output([*c_compiler(), "--version"], text=True, timeout=10)
    model = cpu_model()
    affinity = pin_cpu(args.cpu)
    env = benchmark_environment()
    hash_seed_checks = {}
    if args.check_hash_seeds:
        print(f"[hash-seeds] checking {len(workloads)} workloads on luagee...", file=sys.stderr, flush=True)
        hash_seed_checks = check_luagee_hash_seeds(workloads, env, args.timeout)
    if args.allow_engine_failures:
        print(f"[preflight] verifying {len(workloads)} workloads x {len(commands)} engines...", file=sys.stderr, flush=True)
        preflight_matrix(workloads, env, args.timeout, skipped, failures)
        print(f"[preflight] done: skipped={len(skipped)} failures={len(failures)}", file=sys.stderr, flush=True)
    settings = {
        "suite": args.suite, "engines": list(commands), "fuel": FUEL_LIMIT, "memory_bytes": MEMORY_LIMIT,
        "runs": args.runs, "warmups": args.warmups, "timeout_seconds": args.timeout,
        "peak_mem_unit": "bytes", "peak_mem_metric": "process max RSS",
    }
    timestamp = datetime.now(timezone.utc).isoformat()
    samples = []
    known_fuel = {}
    failed_pairs = set()
    total_rounds = args.warmups + args.runs
    for round_number in range(total_rounds):
        phase = "warmup" if round_number < args.warmups else "measured"
        print(f"[round {round_number + 1}/{total_rounds} ({phase})]", file=sys.stderr, flush=True)
        for kernel, workload in workloads.items():
            order = [e for e in workload.invocations if (kernel, e) not in failed_pairs]
            if round_number % 2:
                order.reverse()
            for engine in order:
                try:
                    sample = run(workload.invocations[engine], args.timeout, env, sampler)
                    previous = known_fuel.setdefault((kernel, engine), sample["fuel"])
                    if previous != sample["fuel"]:
                        raise ValueError(f"fuel mismatch across samples: {previous} != {sample['fuel']}")
                except (OSError, ValueError, KeyError, subprocess.SubprocessError) as error:
                    if args.allow_engine_failures and engine != "luagee":
                        failed_pairs.add((kernel, engine))
                        failures.append({
                            "workload": kernel, "engine": engine, "kind": "nondeterminism_or_runtime",
                            "round": round_number, "error": str(error),
                        })
                        samples = [s for s in samples if not (s["kernel"] == kernel and s["interpreter"] == engine)]
                        continue
                    raise ValueError(f"{kernel}: {engine}: {error}") from error
                samples.append({"round": round_number, "warmup": round_number < args.warmups,
                                "kernel": kernel, "interpreter": engine, "output_checked": True, **sample})
    summaries = summarize(samples, workloads)
    relative, means = ratios(summaries)
    report = {
        "schema_version": VERSION, "status": "passed", "timestamp": timestamp,
        "git_sha": source["revision"], "source": source, "compiler": compiler, "c_compiler": compiler_c,
        "machine": {"system": platform.system(), "release": platform.release(), "architecture": platform.machine(),
                    "cpu_model": model, "cpu_affinity": affinity},
        "settings": settings, "interpreters": interpreters, "invocations": invocations,
        "sampler_sha256": file_sha256(sampler) if sampler else None,
        "kernels": {name: {"suite": workload.suite, "sha256": workload.sha256,
                           "stdout_sha256": next(iter(workload.invocations.values())).output.sha256}
                    for name, workload in workloads.items() if workload.invocations},
        "samples": samples, "summaries": summaries, "ratios": relative, "geometric_means": means,
        "skipped": skipped,
    }
    if failures or args.allow_engine_failures:
        report["failures"] = failures
    if hash_seed_checks:
        report["hash_seed_checks"] = hash_seed_checks
    return report


def write_report(path, report):
    if path is None:
        return
    path.parent.mkdir(parents=True, exist_ok=True)
    descriptor, name = tempfile.mkstemp(prefix=".samples_", dir=path.parent)
    try:
        with os.fdopen(descriptor, "w") as output:
            json.dump(report, output, indent=2, allow_nan=False)
            output.write("\n")
        os.replace(name, path)
    finally:
        if os.path.exists(name):
            os.unlink(name)


def print_measurement(report):
    print("| Workload | Engine | Median ms | IQR ms | Min ms | Max ms | Fuel | Mfuel/s | Peak RSS MiB |")
    print("|---|---|---:|---:|---:|---:|---:|---:|---:|")
    for kernel, engines in report["summaries"].items():
        for engine, row in engines.items():
            median, iqr, low, high = (1000 * row[f"{key}_seconds"] for key in ("median", "iqr", "min", "max"))
            fuel = row["fuel"] if row["fuel"] is not None else "—"
            throughput = f"{row['mfuel_per_second']:.2f}" if row["mfuel_per_second"] is not None else "—"
            peak = f"{row['peak_mem'] / (1 << 20):.2f}" if row["peak_mem"] is not None else "—"
            print(f"| {kernel} | {engine} | {median:.3f} | {iqr:.3f} | {low:.3f} | {high:.3f} | "
                  f"{fuel} | {throughput} | {peak} |")
    if report["ratios"]:
        print("\n| Workload | Engines | Time ratio |")
        print("|---|---|---:|")
        for kernel, row in report["ratios"].items():
            for pair, value in row.items():
                print(f"| {kernel} | {pair} | x{value:.3f} |")
        for pair, row in report["geometric_means"].items():
            print(f"| Geometric mean ({row['workloads']}) | {pair} | x{row['ratio']:.3f} |")
    for skipped in report["skipped"]:
        label = " / ".join(skipped[key] for key in ("workload", "engine") if key in skipped)
        print(f"Skipped {label}: {skipped['reason']}", file=sys.stderr)
    for failure in report.get("failures", ()):
        detail = failure.get("error") or failure.get("stderr") or failure.get("got") or ""
        print(f"FAILED {failure['workload']} / {failure['engine']} ({failure['kind']}): {detail[:200]}", file=sys.stderr)


def read_comparison(path):
    report = json.loads(path.read_text())
    if report.get("schema_version") != VERSION or report.get("status") != "passed":
        raise ValueError(f"{path} must be a passed schema {VERSION} report")
    results = {}
    for name, engines in report["summaries"].items():
        for engine, row in engines.items():
            median, fuel, digest = row["median_seconds"], row["fuel"], row["stdout_sha256"]
            workload = report["kernels"][name]["sha256"]
            if (isinstance(median, bool) or not isinstance(median, (float, int)) or
                    not math.isfinite(median) or median <= 0 or not SHA256.fullmatch(digest) or
                    not SHA256.fullmatch(workload) or (fuel is not None and (type(fuel) is not int or fuel < 0))):
                raise ValueError(f"{path}: invalid summary for {name}/{engine}")
            results[name, engine] = median, fuel, digest, workload
    if not results:
        raise ValueError(f"{path}: empty benchmark report")
    return results


def markdown(value):
    return value.replace("\\", "\\\\").replace("|", "\\|").replace("\n", " ")


def compare(before_path, after_path, threshold):
    before, after = read_comparison(before_path), read_comparison(after_path)
    print("| Workload | Engine | Baseline ms | Candidate ms | Time Δ | Base / candidate | Fuel Δ | SHA-256 |")
    print("|---|---|---:|---:|---:|---:|---:|---|")
    failed = False
    speedups = []
    for key in sorted(before.keys() | after.keys()):
        name, engine = map(markdown, key)
        a, b = before.get(key), after.get(key)
        if not a or not b:
            left = f"{a[0] * 1000:.3f}" if a else "—"
            right = f"{b[0] * 1000:.3f}" if b else "—"
            print(f"| {name} | {engine} | {left} | {right} | — | — | — | {'Missing' if a else 'Added'} |")
            failed |= a is not None and threshold is not None
            continue
        speedup = a[0] / b[0]
        delta = (b[0] / a[0] - 1) * 100
        fuel = f"{b[1] - a[1]:+d}" if a[1] is not None and b[1] is not None else "—"
        match = a[2] == b[2]
        same_input = a[3] == b[3]
        verdict = "Match" if match else "**Mismatch**"
        if not same_input:
            verdict += " · input changed"
        if match and same_input:
            speedups.append(speedup)
        failed |= not match
        if threshold is not None:
            if not same_input:
                failed = True
            elif delta > threshold and not math.isclose(delta, threshold, rel_tol=1e-12, abs_tol=1e-12):
                failed = True
        print(f"| {name} | {engine} | {a[0] * 1000:.3f} | {b[0] * 1000:.3f} | {delta:+.2f}% | "
              f"x{speedup:.3f} | {fuel} | {verdict} |")
    if not speedups:
        failed = True
    else:
        print(f"\nGeometric mean speedup over {len(speedups)} matching pairs is "
              f"x{statistics.geometric_mean(speedups):.3f}.")
    return 1 if failed else 0


def parse_args():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("count", nargs="?", type=int, help=argparse.SUPPRESS)
    parser.add_argument("--suite", choices=("micro", "host", "macro", "all", "awfy", "luau", "luau-micro", "luau-all"), default="micro")
    parser.add_argument("--engines", nargs="+", metavar="ENGINE", help="space or comma separated engine names (or 'matrix')")
    parser.add_argument("--runs", type=int, default=5)
    parser.add_argument("--warmup", "--warmups", dest="warmups", type=int, default=1)
    parser.add_argument("--timeout", type=float, default=120, help="per-process deadline in seconds")
    parser.add_argument("--cpu", type=int, help="CPU for timed samples (default: first available)")
    parser.add_argument("--fetch", action="store_true", help="fetch missing pinned references and suite inputs")
    parser.add_argument("--no-build", action="store_true", help="use existing release Rust binaries and libraries")
    parser.add_argument("--filter", help="regex filter on workload names (for awfy/luau suites)")
    parser.add_argument("--allow-engine-failures", action="store_true",
                        help="record per-engine dialect skips (n/a) and correctness/determinism failures without aborting the matrix")
    parser.add_argument("--check-hash-seeds", action="store_true",
                        help="verify luagee produces identical output and fuel across two distinct hash seeds before timing")
    parser.add_argument("--kernels", type=Path, default=HERE)
    parser.add_argument("--json-out", "--output", dest="output", type=Path)
    parser.add_argument("--candidate", action="append", default=[], metavar="NAME=PATH")
    parser.add_argument("--source", action="append", default=[], metavar="NAME=REPO")
    parser.add_argument("--wasm")
    parser.add_argument("--compare", type=Path, nargs=2, metavar=("BASELINE", "CANDIDATE"))
    parser.add_argument("--fail-on-regression", type=float, metavar="PCT")
    args = parser.parse_args()
    args.runs = args.count if args.count is not None else args.runs
    if args.engines is not None:
        expanded = []
        for token in args.engines:
            for name in token.split(","):
                if name == "matrix":
                    expanded.extend(MATRIX_ENGINES)
                else:
                    expanded.append(name)
        args.engines = expanded
        known = (*MATRIX_ENGINES, *COMPILED_ENGINES)
        if set(args.engines) - set(known) or len(set(args.engines)) != len(args.engines):
            parser.error(f"--engines requires unique names from {', '.join(known)} (or 'matrix')")
    if not 1 <= args.runs <= 100 or not 0 <= args.warmups <= 20 or not 0 < args.timeout <= 3600:
        parser.error("runs must be 1..100, warmup 0..20, timeout (0, 3600]")
    if args.candidate and (args.suite != "micro" or args.engines or args.fetch):
        parser.error("--candidate only works with micro and replaces engine selection")
    if args.source and not args.candidate:
        parser.error("--source requires --candidate")
    if args.wasm and args.suite not in ("micro", "all"):
        parser.error("--wasm requires micro or all")
    if args.fail_on_regression is not None and (
            not args.compare or not math.isfinite(args.fail_on_regression) or args.fail_on_regression < 0):
        parser.error("--fail-on-regression needs --compare and a finite nonnegative percentage")
    return parser, args


def main():
    parser, args = parse_args()
    if args.compare:
        try:
            return compare(*args.compare, args.fail_on_regression)
        except (OSError, ValueError, KeyError, TypeError, AttributeError) as error:
            parser.exit(1, f"bench: {error}\n")
    try:
        with tempfile.TemporaryDirectory(prefix="luagee-bench-") as scratch:
            report = measure(args, Path(scratch))
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as error:
        write_report(args.output, {"schema_version": VERSION, "status": "failed", "error": str(error)})
        parser.exit(1, f"bench: {error}\n")
    write_report(args.output, report)
    print_measurement(report)
    return 0


if __name__ == "__main__":
    sys.exit(main())
