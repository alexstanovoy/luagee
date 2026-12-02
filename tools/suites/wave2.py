#!/usr/bin/env python3
"""Stage and verify the pinned Wave-2 external Lua workloads."""

import argparse
import hashlib
from io import BytesIO
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import subprocess
import tarfile
import tempfile
import zlib

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
DRIVERS = HERE / "wave2"
CACHE = ROOT / "temp/suites/wave2"
LUA51 = ROOT / "temp/ref/lua-5.1.5/src/lua"
LUA51_SHA256 = "2640fc56a795f29d28ef15e13c34a47e223960b0240e8cb0a82d9b0738695333"
PINS = json.loads((DRIVERS / "pins.json").read_text())
MACRO_SUITES = ("libdeflate", "fennel", "mlcache", "jumper", "teal", "inspect")
LIBDEFLATE_INPUTS = ("smalltest", "64kminus1", "64kplus1", "warlockWeakAuras", "totalrp3")
LUA_PATHS = {"LUA_PATH": "./?.lua", "LUA_CPATH": ""}
TIMEOUT = 600


def digest(data):
    return hashlib.sha256(data).hexdigest()


def check(label, actual, expected):
    if actual != expected:
        raise ValueError(f"{label}: expected {expected!r}, got {actual!r}")


def verified_bytes(path, expected):
    data = path.read_bytes()
    check(f"{path.name} SHA-256", digest(data), expected)
    return data


def fetch_archive(name, fetch):
    """Return the exact verified bytes so extraction never reopens the cache."""
    pin = PINS[name]
    commit, repo = pin["commit"], pin["repo"]
    suffix = ".tar" if name == "fennel" else ".tar.gz"
    archive = CACHE / f"{name}-{commit}{suffix}"
    if archive.is_file():
        return verified_bytes(archive, pin["archive_sha256"])
    if not fetch:
        return None

    CACHE.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=f".{name}-", dir=CACHE) as directory:
        partial = Path(directory) / archive.name
        if name == "fennel":
            # This exact uncompressed git archive is pinned independently of
            # SourceHut's tarball compression and response headers.
            git = ["git", "-C", directory]
            subprocess.run([*git, "init", "--quiet"], check=True)
            subprocess.run([*git, "fetch", "--quiet", "--depth=1", repo, commit],
                           check=True, timeout=TIMEOUT)
            fetched = subprocess.check_output([*git, "rev-parse", "FETCH_HEAD"], text=True).strip()
            check("Fennel fetched commit", fetched, commit)
            subprocess.run([*git, "-c", "tar.umask=0002", "archive", "--format=tar", "--prefix=fennel/",
                            f"--output={partial}", commit], check=True)
        else:
            url = f"https://codeload.github.com/{repo}/tar.gz/{commit}"
            subprocess.run(["curl", "--fail", "--silent", "--show-error", "--location", "--proto", "=https",
                            "--retry", "2", "--max-time", "90", "--output", partial, url], check=True)
        data = verified_bytes(partial, pin["archive_sha256"])
        partial.replace(archive)
    return data


def lua_environment():
    env = dict(os.environ, **LUA_PATHS, LC_ALL="C", TZ="UTC")
    for key in ("LUA_INIT", "FENNEL_PATH", "FENNEL_MACRO_PATH", "FENNEL_DEBUG"):
        env.pop(key, None)
    return env


def lua_quote(data):
    """Represent source, CR/LF and arbitrary binary fixtures as Lua strings."""
    return '"' + "".join(chr(byte) if 32 <= byte < 127 and byte not in (34, 92)
                         else f"\\{byte:03}" for byte in data) + '"'


def write_file(destination, name, data):
    parts = name.split("/")
    if "\\" in name or Path(name).drive or any(part in ("", ".", "..") for part in parts):
        raise ValueError(f"invalid staged file path: {name!r}")
    path = destination.joinpath(*parts)
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("xb") as target:
        target.write(data)


def write_input(destination, name, data):
    write_file(destination, f"inputs/{name}.lua", f"return {lua_quote(data)}\n".encode("ascii"))


def adapt_spec(path, old, new):
    original = path.read_bytes()
    check(f"{path.name} compatibility edit count", original.count(old), 1)
    path.write_bytes(original.replace(old, new))


def archive_root(bundle):
    return bundle.getmembers()[0].name.split("/", 1)[0]


def read_member(bundle, root, name):
    member = bundle.getmember(f"{root}/{name}")
    if not member.isfile():
        raise ValueError(f"expected a regular upstream file: {name}")
    with bundle.extractfile(member) as source:
        return source.read()


def build_fennel(bundle, root, destination):
    verified_bytes(LUA51.parents[2] / "lua-5.1.5.tar.gz", LUA51_SHA256)
    with tempfile.TemporaryDirectory(prefix=".bootstrap-", dir=destination) as directory:
        build = Path(directory)
        files = [member.name.removeprefix(f"{root}/") for member in bundle.getmembers()
                 if member.isfile() and member.name.startswith((f"{root}/src/", f"{root}/bootstrap/"))]
        for name in ["Makefile", *files]:
            write_file(build, name, read_member(bundle, root, name))
        # Give Make a fixed relative command so it never expands the host path.
        shutil.copy2(LUA51, build / "lua51")
        env = lua_environment()
        for key in ("MAKEFLAGS", "MFLAGS", "GNUMAKEFLAGS", "MAKEFILES"):
            env.pop(key, None)
        subprocess.run(["make", "-s", "LUA=./lua51", "fennel.lua"],
                       cwd=build, env=env, check=True, timeout=TIMEOUT)
        compiler = build / "fennel.lua"
        write_file(destination, "fennel.lua", verified_bytes(compiler, PINS["fennel"]["bootstrap_sha256"]))


def stage_upstream(name, bundle, destination):
    root = archive_root(bundle)

    def copy(source, target=None):
        write_file(destination, target or source, read_member(bundle, root, source))

    def byte_input(source, target):
        write_input(destination, target, read_member(bundle, root, source))

    if name == "libdeflate":
        copy("LibDeflate.lua")
        references = ("item_strings", "item_strings_deflate", "item_strings_zlib",
                      "item_strings_deflate_with_dict", "item_strings_zlib_with_dict",
                      "decode_6bit_weakaura", "encode_6bit_weakaura")
        for item in (*LIBDEFLATE_INPUTS, *(f"reference/{case}" for case in references)):
            byte_input(f"tests/data/{item}.txt", item)
        byte_input("tests/dictionary32768.txt", "wowdict")
    elif name == "fennel":
        build_fennel(bundle, root, destination)
        for case in ("core", "loops", "mangling", "quoting", "parser", "fennelview",
                     "bad/mismatched-closing", "bad/odd-table"):
            byte_input(f"test/{case}.fnl", f"test/{case}")
    elif name == "mlcache":
        copy("lib/resty/mlcache.lua", "resty/mlcache.lua")
    elif name == "jumper":
        for member in bundle.getmembers():
            if member.name.startswith((f"{root}/jumper/", f"{root}/specs/")) and member.name.endswith(".lua"):
                copy(member.name.removeprefix(f"{root}/"))
        # Fix one invalid escape in a test label while preserving its assertion.
        adapt_spec(destination / "specs/pathfinder_specs.lua", b"\\\x60", b"\\'")
        # False is ignored. Seed a numeric item so the other inputs reach the comparator.
        adapt_spec(destination / "specs/bheap_specs.lua",
                   b"h:push(false)\n\t\t\tassert_error(pcall(h.push, h, false))",
                   b"h:push(1)\n\t\t\th:push(false)\n\t\t\tassert_equal(h._size, 1)")
    elif name == "teal":
        copy("tl.lua")
        copy("spec/api/v2/gen_spec.lua")
        for module in ("util", "attributes"):
            byte_input(f"teal/{module}.tl", module)
    elif name == "inspect":
        for file in ("inspect.lua", "spec/inspect_spec.lua", "spec/unindent.lua"):
            copy(file)
    elif name == "awesome":
        for module in ("object", "object/properties", "cache", "table", "math", "sort/topological"):
            copy(f"lib/gears/{module}.lua", f"gears/{module}.lua")
        for spec in ("object", "cache", "sort_topological"):
            copy(f"spec/gears/{spec}_spec.lua")
    elif name == "mpv":
        for module in ("assdraw.lua", "options.lua"):
            copy(f"player/lua/{module}", module)


def stage_suite(name, destination, fetch=False):
    if destination.is_symlink() or (destination.exists() and
                                    (not destination.is_dir() or any(destination.iterdir()))):
        raise ValueError(f"suite staging destination must be an empty directory: {destination}")
    archive = fetch_archive(name, fetch)
    if archive is None:
        return False
    if name == "fennel" and not (LUA51.is_file() and os.access(LUA51, os.X_OK)):
        if not fetch:
            return False
        subprocess.run([ROOT / "tools/ref/build.sh"], cwd=ROOT, stdout=subprocess.DEVNULL,
                       check=True, timeout=TIMEOUT)

    destination.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=f".{name}-stage-", dir=destination.parent) as directory:
        staged = Path(directory)
        with tarfile.open(fileobj=BytesIO(archive)) as bundle:
            stage_upstream(name, bundle, staged)
        for source in sorted((DRIVERS / name).glob("*.lua")):
            write_file(staged, source.name, source.read_bytes())
        if name != "mpv":
            write_file(staged, "survey.lua", (DRIVERS / "survey.lua").read_bytes())
        staged.replace(destination)
    return True


def raw_pins(name, engine):
    pin = PINS[name]
    if name != "mlcache":
        return ()
    return ((pin["raw_luagee_sha256"],) if engine == "luagee" else tuple(pin["raw_luajit_sha256"]))


def transcript_sha256(stdout, allowed_raw=()):
    raw = digest(stdout)
    if not allowed_raw:
        return raw
    if raw not in allowed_raw:
        raise ValueError(f"mlcache raw stdout SHA-256: expected one of {allowed_raw}, got {raw}")
    records = stdout.splitlines(keepends=True)
    canonical = [line for line in records if not line.startswith(b"MAP_WIRE\t")]
    check("mlcache map wire record count", len(records) - len(canonical), 1)
    return digest(b"".join(canonical))


def write_libdeflate_streams(directory, transcript):
    """Materialize the proven exact byte streams before benchmark sampling."""
    check("LibDeflate verification stdout SHA-256", digest(transcript), PINS["libdeflate"]["stdout_sha256"])
    records = [line.split(b"\t") for line in transcript.splitlines() if line.startswith(b"STREAM\t")]
    check("LibDeflate stream fixtures", [record[1].decode("ascii") for record in records], list(LIBDEFLATE_INPUTS))
    output = ["return {"]
    archive = fetch_archive("libdeflate", fetch=False)
    if archive is None:
        raise ValueError("LibDeflate archive missing while preparing stream oracles")
    with tarfile.open(fileobj=BytesIO(archive)) as bundle:
        root = archive_root(bundle)
        for _, raw_name, length, adler, deflate_hex, zlib_hex in records:
            name = raw_name.decode("ascii")
            plain = read_member(bundle, root, f"tests/data/{name}.txt")
            deflate, wrapped = bytes.fromhex(deflate_hex.decode("ascii")), bytes.fromhex(zlib_hex.decode("ascii"))
            check(f"{name} length", len(plain), int(length))
            check(f"{name} Adler-32", zlib.adler32(plain), int(adler, 16))
            check(f"{name} independent raw decode", zlib.decompress(deflate, wbits=-15) == plain, True)
            check(f"{name} independent zlib decode", zlib.decompress(wrapped) == plain, True)
            output.append(f"  [{lua_quote(raw_name)}] = {{deflate = {lua_quote(deflate)}, zlib = {lua_quote(wrapped)}}},")
    output.append("}\n")
    (directory / "streams.lua").write_text("\n".join(output), encoding="ascii")


def run_script(command, directory, env=None, timeout=TIMEOUT):
    process = subprocess.run(command, cwd=directory, env=env if env is not None else lua_environment(),
                             capture_output=True, timeout=timeout)
    if process.returncode:
        raise ValueError(f"{shlex.join(map(str, command))} exited {process.returncode}\n"
                         f"{process.stdout[-2000:].decode(errors='replace')}\n"
                         f"{process.stderr.decode(errors='replace')}")
    return process.stdout, process.stderr


def check_mlcache_interop(directory, native, luajit, producers):
    output = ["return {"]
    for transcript in producers:
        payloads = []
        for tag in (b"MAP_WIRE", b"ARRAY_WIRE"):
            matches = re.findall(rb"(?m)^" + tag + rb"\t([0-9a-f]+)$", transcript)
            check(f"{tag.decode()} record count", len(matches), 1)
            payloads.append(lua_quote(bytes.fromhex(matches[0].decode("ascii"))))
        output.append(f"  {{map = {payloads[0]}, array = {payloads[1]}}},")
    output.append("}\n")
    (directory / "wire_cases.lua").write_text("\n".join(output), encoding="ascii")
    for command in ([native, "cross_decode.lua", "A", "off"], [luajit, "-joff", "cross_decode.lua"]):
        stdout, stderr = run_script(command, directory)
        check("mlcache cross-decode", stdout, b"MLCACHE-CROSS-DECODE-OK 4\n")
        if command[0] == luajit:
            check("mlcache reference cross-decode stderr", stderr, b"")
        print(f"  {Path(command[0]).name}: {stdout.decode().strip()}", flush=True)


def verify_suite(name, directory, native, wasmtime, wasm, luajit, lua51):
    pin = PINS[name]
    expected = pin["stdout_sha256"]
    native_a = None
    wasi = [wasmtime, "run", "-W", "max-wasm-stack=458752", "-W", "timeout=600s",
            "--dir", f"{directory}::/fixture", wasm, "/fixture/run.lua"]
    for platform, command in (("native", [native, "run.lua"]), ("wasm32-wasip1", wasi)):
        for seed in ("A", "B"):
            for mode, stress in enumerate(("off", "incremental")):
                label = f"{name}/{platform}/seed-{seed}/{stress}"
                stdout, stderr = run_script([*command, seed, stress], directory)
                sha = transcript_sha256(stdout, raw_pins(name, "luagee"))
                expected_stats = f"fuel={pin['fuel'][mode]} vm_retained_bytes={pin['memory'][mode]}"
                check(f"{label} stdout SHA-256", sha, expected)
                check(f"{label} VM accounting", stderr, (expected_stats + "\n").encode())
                raw = f" raw_sha256={digest(stdout)}" if name == "mlcache" else ""
                print(f"  {label}: sha256={sha}{raw} {expected_stats}", flush=True)
                if (platform, seed, mode) == ("native", "A", 0):
                    native_a = stdout

    ref_jit, stderr = run_script([luajit, "-joff", "run.lua"], directory)
    check(f"{name}/ref-luajit-joff stderr", stderr, b"")
    check(f"{name}/ref-luajit-joff stdout SHA-256", transcript_sha256(ref_jit, raw_pins(name, "luajit")), expected)
    raw = f" raw_sha256={digest(ref_jit)}" if name == "mlcache" else ""
    print(f"  {name}/ref-luajit-joff: sha256={expected}{raw}", flush=True)
    if pin.get("lua51"):
        ref_51, stderr = run_script([lua51, "run.lua"], directory)
        expected_51 = pin.get("lua51_sha256", expected)
        check(f"{name}/ref-lua51 stderr", stderr, b"")
        check(f"{name}/ref-lua51 stdout SHA-256", digest(ref_51), expected_51)
        print(f"  {name}/ref-lua51: sha256={expected_51}", flush=True)
    if name == "libdeflate":
        write_libdeflate_streams(directory, native_a)
        print("  libdeflate: independent zlib decoded all 10 exact streams", flush=True)
    if name == "mlcache":
        check_mlcache_interop(directory, native, luajit, [native_a, ref_jit])
    print(f"{name.upper()}-SUITE-OK (sha256={expected})", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    stage = commands.add_parser("stage")
    stage.add_argument("name", choices=PINS)
    stage.add_argument("directory", type=Path)
    stage.add_argument("--fetch", action="store_true")
    verify = commands.add_parser("verify")
    verify.add_argument("name", choices=(*MACRO_SUITES, "awesome"))
    verify.add_argument("directory", type=Path)
    for executable in ("native", "wasmtime", "wasm", "luajit", "lua51"):
        verify.add_argument(executable, type=lambda value: Path(value).resolve())
    args = parser.parse_args()
    try:
        if args.command == "stage":
            if not stage_suite(args.name, args.directory, fetch=args.fetch):
                raise ValueError(f"{args.name}: pinned inputs unavailable; use --fetch")
        else:
            verify_suite(args.name, args.directory.resolve(), args.native, args.wasmtime,
                         args.wasm, args.luajit, args.lua51)
    except (KeyError, OSError, ValueError, subprocess.SubprocessError, tarfile.TarError, zlib.error) as error:
        parser.exit(1, f"wave2: {error}\n")


if __name__ == "__main__":
    main()
