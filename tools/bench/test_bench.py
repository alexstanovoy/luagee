"""End-to-end checks for measurement recording and output refusal."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import shlex
from types import SimpleNamespace
import unittest
from unittest.mock import patch

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent


class BenchmarkTests(unittest.TestCase):
    def test_wasm_template_preserves_nested_kernel_paths(self):
        with tempfile.TemporaryDirectory() as directory:
            folder = Path(directory)
            kernels = folder / "kernels"
            (kernels / "nested").mkdir(parents=True)
            (kernels / "nested/answer.lua").write_text("print(42)\n")
            (kernels / "nested/answer.out").write_text("42\n")
            executable = folder / "interpreter"
            executable.write_text(f"#!{sys.executable}\nimport pathlib, sys\nassert pathlib.Path(sys.argv[1]).is_file()\nprint(42)\n")
            executable.chmod(0o700)
            command = shlex.join([str(executable), str(kernels / "{}.lua")])
            result = subprocess.run(
                [sys.executable, str(HERE / "bench.py"), "--runs", "1", "--warmups", "0",
                 "--kernels", str(kernels), "--candidate", f"native={executable}",
                 "--source", f"native={ROOT}", "--wasm", command],
                capture_output=True, timeout=20, check=False,
            )
            self.assertEqual(result.returncode, 0, result.stderr.decode())

    def run_comparison(self, expected, body="print(42)", stale=False, timeout=5):
        with tempfile.TemporaryDirectory() as directory:
            folder = Path(directory)
            kernels = folder / "kernels"
            kernels.mkdir()
            (kernels / "answer.lua").write_text("print(42)\n")
            (kernels / "answer.out").write_text(expected)
            executable = folder / "interpreter"
            executable.write_text(f"#!{sys.executable}\n{body}\n")
            executable.chmod(0o700)
            output = folder / "samples.json"
            if stale:
                output.write_text('{"status":"passed","stale":true}')
            result = subprocess.run(
                [sys.executable, str(HERE / "bench.py"), "--runs", "5", "--warmups", "1",
                 "--kernels", str(kernels), "--output", str(output), "--timeout", str(timeout),
                 "--candidate", f"before={executable}", "--source", f"before={ROOT}",
                 "--candidate", f"after={executable}", "--source", f"after={ROOT}"],
                capture_output=True, timeout=20, check=False,
            )
            recorded = json.loads(output.read_text()) if output.exists() else None
            return result, recorded

    def test_records_interleaved_samples_and_reproducible_provenance(self):
        result, recorded = self.run_comparison("42\n")
        self.assertEqual(result.returncode, 0, result.stderr.decode())
        self.assertEqual(recorded["schema_version"], 2)
        self.assertEqual(len(recorded["git_sha"]), 40)
        self.assertIn("+00:00", recorded["timestamp"])
        self.assertTrue(recorded["machine"]["cpu_model"])
        self.assertEqual(recorded["settings"]["suite"], "micro")
        self.assertEqual(len(recorded["samples"]), 12)
        self.assertEqual([s["interpreter"] for s in recorded["samples"][:4]],
                         ["before", "after", "after", "before"])
        self.assertEqual(sum(s["warmup"] for s in recorded["samples"]), 2)
        for sample in recorded["samples"]:
            self.assertTrue(sample["output_checked"])
            self.assertEqual(sample["stdout_sha256"], recorded["kernels"]["answer.lua"]["stdout_sha256"])
            self.assertIsNone(sample["fuel"])
        for candidate in recorded["interpreters"].values():
            self.assertEqual(len(candidate["binary_sha256"]), 64)
            self.assertEqual(len(candidate["source"]["revision"]), 40)
            self.assertEqual(len(candidate["source"]["tree"]), 40)
        self.assertIn("rustc", recorded["compiler"])
        self.assertEqual(len(recorded["kernels"]["answer.lua"]["sha256"]), 64)
        summary = recorded["summaries"]["answer.lua"]["before"]
        self.assertEqual(summary["runs"], 5)
        self.assertLessEqual(summary["min_seconds"], summary["median_seconds"])
        self.assertLessEqual(summary["median_seconds"], summary["max_seconds"])
        self.assertGreaterEqual(summary["iqr_seconds"], 0)
        self.assertLessEqual(summary["iqr_seconds"], summary["max_seconds"] - summary["min_seconds"])

    def test_output_mismatch_fails_without_publishing_successful_samples(self):
        result, recorded = self.run_comparison("43\n")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(b"answer.lua: before: output mismatch", result.stderr)
        self.assertEqual(recorded["status"], "failed")

    def test_failed_run_replaces_stale_success_with_failure(self):
        result, recorded = self.run_comparison("43\n", stale=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(recorded["status"], "failed")
        self.assertNotIn("stale", recorded)

    def test_nonzero_exit_is_refused(self):
        result, recorded = self.run_comparison("42\n", "raise SystemExit(7)")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("process failed (7)", recorded["error"])

    def test_stderr_is_refused_even_with_correct_stdout(self):
        result, recorded = self.run_comparison("42\n", "import sys\nprint(42)\nprint('warning', file=sys.stderr)")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("warning", recorded["error"])

    def test_timeout_is_refused(self):
        result, recorded = self.run_comparison("42\n", "while True: pass", timeout=0.05)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("deadline exceeded", recorded["error"])

    def test_untracked_file_contents_have_distinct_provenance(self):
        import bench
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            subprocess.run(["git", "init", "-q", str(root)], check=True)
            subprocess.run(["git", "-C", str(root), "-c", "user.name=Test", "-c", "user.email=test@example.invalid",
                            "commit", "-q", "--allow-empty", "-m", "Empty"], check=True)
            script = root / "new.lua"
            script.write_text("print(1)")
            first = bench.source_provenance(root)
            script.write_text("print(2)")
            second = bench.source_provenance(root)
            self.assertEqual(first["tree"], second["tree"])
            self.assertNotEqual(first["untracked"]["new.lua"]["sha256"], second["untracked"]["new.lua"]["sha256"])


class PlatformTests(unittest.TestCase):
    def setUp(self):
        workspace = tempfile.TemporaryDirectory()
        self.addCleanup(workspace.cleanup)
        self.folder = Path(workspace.name)

    def cli(self, *args, env=None):
        return subprocess.run([sys.executable, "-I", str(HERE / "bench.py"), *map(str, args)],
                              capture_output=True, text=True, timeout=20, env=env)

    def fake_binary(self, name, code):
        path = self.folder / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(f"#!{sys.executable}\n{code}\n")
        path.chmod(0o700)
        return path

    def test_engine_modes_and_fuel_telemetry(self):
        kernel = self.folder / "answer.lua"
        kernel.write_text("print(42)\n")
        kernel.with_suffix(".out").write_text("42\n")
        lua = self.fake_binary("release/examples/lua",
                               "import os, sys\nassert os.environ['LUAGEE_BENCH_STATS'] == '1'\n"
                               "assert 'LUA_INIT' not in os.environ\nprint(42)\nprint('fuel=120', file=sys.stderr)")
        jit = self.fake_binary("luajit",
                               "import sys\nassert sys.argv[1] in ('-joff', '-jon')\nprint(42)")
        puc = self.fake_binary("lua51", "raise AssertionError('excluded engine ran')")
        output = self.folder / "samples.json"
        result = self.cli("--suite", "micro", "--engines", "luagee,luajit-jit", "luajit-interp",
                          "--warmup", 1, "--runs", 2, "--no-build", "--json-out", output,
                          "--kernels", self.folder, env=dict(os.environ, LUAJIT=str(jit), PUC_LUA=str(puc),
                                                             LUA_INIT="error('ambient startup!')",
                                                             CARGO_TARGET_DIR=str(lua.parents[2])))
        self.assertEqual(result.returncode, 0, result.stderr)
        report = json.loads(output.read_text())
        rows = report["summaries"]["answer.lua"]
        self.assertEqual(set(rows), {"luagee", "luajit-jit", "luajit-interp"})
        self.assertEqual(rows["luagee"]["fuel"], 120)
        self.assertGreater(rows["luagee"]["mfuel_per_second"], 0)
        if sys.platform in ("linux", "darwin"):
            self.assertGreater(rows["luagee"]["peak_mem"], 0)
            self.assertEqual(len(report["sampler_sha256"]), 64)
        for engine, flag in (("luajit-jit", "-jon"), ("luajit-interp", "-joff")):
            self.assertIsNone(rows[engine]["fuel"])
            self.assertEqual(report["invocations"]["answer.lua"][engine]["command"][1], flag)
            pair = f"luagee / {engine}"
            ratio = rows["luagee"]["median_seconds"] / rows[engine]["median_seconds"]
            self.assertAlmostEqual(report["ratios"]["answer.lua"][pair], ratio)
            self.assertAlmostEqual(report["geometric_means"][pair]["ratio"], ratio)
        self.assertEqual(len(report["samples"]), 9)

    def test_extension_kernels_are_explicitly_skipped(self):
        puc = self.fake_binary("lua51",
                               "from pathlib import Path\nimport sys\n"
                               "sys.stdout.buffer.write(Path(sys.argv[1]).with_suffix('.out').read_bytes())")
        output = self.folder / "samples.json"
        result = self.cli("--engines", "lua51", "--warmup", 0, "--runs", 1, "--json-out", output,
                          env=dict(os.environ, PUC_LUA=str(puc)))
        self.assertEqual(result.returncode, 0, result.stderr)
        report = json.loads(output.read_text())
        self.assertIn("numeric_matrix.lua", report["summaries"])
        self.assertNotIn("string_buffer.lua", report["summaries"])
        self.assertNotIn("host/rust_callback.lua", report["summaries"])
        self.assertNotIn("latency/bit_mixer_tick.lua", report["summaries"])
        skips = {entry["workload"] for entry in report["skipped"]}
        self.assertEqual(skips, {"bit_mixer.lua", "buffer_protocol.lua", "string_buffer.lua", "table_reuse.lua", "table_shape.lua", "utf8_scan.lua"})
        self.assertEqual(len(report["summaries"]) + len(skips), 26)

    def test_jit_mode_mismatch_fails_during_warmup(self):
        kernel = self.folder / "answer.lua"
        kernel.write_text("print(42)\n")
        kernel.with_suffix(".out").write_text("42\n")
        jit = self.fake_binary("luajit", "import sys\nprint(43 if sys.argv[1] == '-jon' else 42)")
        output = self.folder / "samples.json"
        result = self.cli("--engines", "luajit-interp,luajit-jit", "--kernels", self.folder,
                          "--runs", 1, "--warmup", 1, "--json-out", output, env=dict(os.environ, LUAJIT=str(jit)))
        self.assertEqual(result.returncode, 1)
        self.assertIn("answer.lua: luajit-jit: output mismatch", result.stderr)
        self.assertEqual(json.loads(output.read_text())["status"], "failed")

    def test_cli_rejects_invalid_modes_and_threshold(self):
        for arguments in (("--suite", "large"), ("--engines", "unknown"), ("--engines", "lua51,lua51"),
                          ("--fail-on-regression", "3"), ("--compare", "a", "b", "--fail-on-regression", "nan")):
            with self.subTest(arguments=arguments):
                self.assertEqual(self.cli(*arguments).returncode, 2)

    def compare_reports(self, base, candidate, *args):
        before, after = self.folder / "before.json", self.folder / "after.json"
        for path, rows in ((before, base), (after, candidate)):
            report = {"schema_version": 2, "status": "passed",
                      "kernels": {name: {"sha256": "1" * 64} for name in rows},
                      "summaries": {name: {"luagee": {"median_seconds": median, "fuel": fuel,
                                                     "stdout_sha256": digest * 64}}
                                    for name, (median, fuel, digest) in rows.items()}}
            path.write_text(json.dumps(report))
        return self.cli("--compare", before, after, *args)

    def test_compare_math_and_exact_threshold(self):
        baseline = {"a": (2, 1000, "a"), "b": (1, None, "b")}
        candidate = {"a": (1, 900, "a"), "b": (1.1, None, "b")}
        result = self.compare_reports(baseline, candidate, "--fail-on-regression", "10")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("| a | luagee | 2000.000 | 1000.000 | -50.00% | x2.000 | -100 | Match |", result.stdout)
        self.assertIn("| b | luagee | 1000.000 | 1100.000 | +10.00% | x0.909 | — | Match |", result.stdout)
        self.assertIn("2 matching pairs is x1.348", result.stdout)
        self.assertEqual(self.compare_reports(baseline, candidate, "--fail-on-regression", "9.99").returncode, 1)

    def test_compare_detects_output_change_and_missing_pairs(self):
        baseline = {"a": (1, 10, "a"), "b": (1, 10, "b")}
        changed = self.compare_reports(baseline, {"a": (0.5, 10, "c"), "b": (1, 10, "b")})
        self.assertEqual(changed.returncode, 1)
        self.assertIn("**Mismatch**", changed.stdout)
        missing = self.compare_reports(baseline, {"a": (1, 10, "a")}, "--fail-on-regression", "20")
        self.assertEqual(missing.returncode, 1)
        self.assertIn("Missing", missing.stdout)

    def test_embedded_golden_digest_is_required(self):
        import bench
        digest = "f" * 64
        check = bench.Output(digest, fuel=True, summary=("native:", "sha256", {"sha256": digest}))
        self.assertEqual(check.check(f"native: sha256={digest} fuel=17\n".encode(), b""), (digest, 17))
        with self.assertRaisesRegex(ValueError, "output mismatch"):
            check.check(f"native: sha256={'0' * 64} fuel=17\n".encode(), b"")

    def test_wave2_macros_use_staged_inputs_and_engine_specific_oracles(self):
        import bench

        def stage(name, folder, fetch):
            self.assertTrue(fetch)
            folder.mkdir()
            (folder / "input.lua").write_text(f"return '{name}'\n")
            return True

        def streams(folder, stdout):
            self.assertEqual(stdout, b"verification transcript")
            (folder / "streams.lua").write_text("return {}\n")

        args = SimpleNamespace(fetch=True, timeout=10)
        commands = {"luagee": ["luagee"], "luajit-interp": ["luajit", "-joff"], "lua51": ["lua"]}
        skips = []
        with (patch.object(bench.wave2, "stage_suite", side_effect=stage),
              patch.object(bench.wave2, "run_script", return_value=(b"verification transcript", b"")) as preflight,
              patch.object(bench.wave2, "write_libdeflate_streams", side_effect=streams)):
            workloads = dict(bench.wave2_workloads(args, commands, skips, self.folder))
        self.assertEqual(set(workloads), {f"macro/{name}" for name in
                         ("libdeflate_compress", "libdeflate_decompress", "fennel", "mlcache", "jumper", "teal", "inspect")})
        preflight.assert_called_once()
        self.assertEqual(Path(preflight.call_args.args[0][-1]).name, "run.lua")
        for mode in ("compress", "decompress"):
            invocation = workloads[f"macro/libdeflate_{mode}"].invocations["luagee"]
            self.assertEqual(Path(invocation.command[-1]).name, f"{mode}.lua")
            self.assertTrue((invocation.cwd / "streams.lua").is_file())
            self.assertTrue(invocation.output.fuel)
        fennel = workloads["macro/fennel"].invocations
        self.assertNotEqual(fennel["luagee"].output.sha256, fennel["lua51"].output.sha256)
        self.assertEqual(fennel["luagee"].output.sha256, fennel["luajit-interp"].output.sha256)
        self.assertEqual(fennel["luajit-interp"].env["LUA_PATH"], "./?.lua")
        self.assertEqual({row["workload"] for row in skips}, {"macro/mlcache", "macro/inspect"})

    def test_compiled_engines_run_what_the_compiler_can_take(self):
        import bench

        def stage(name, folder, fetch):
            folder.mkdir()
            return True

        commands = {"luajit-jit": ["luajit"], "luagee-aot": ["compiler"], "luagee-aot-fuel": ["compiler", "--fuel"]}
        skips = []
        with (patch.object(bench.wave2, "stage_suite", side_effect=stage),
              patch.object(bench.static, "edit_teal") as edit_teal,
              patch.object(bench.wave2, "run_script", return_value=(b"", b"")) as preflight,
              patch.object(bench.wave2, "write_libdeflate_streams")):
            workloads = dict(bench.wave2_workloads(SimpleNamespace(fetch=False, timeout=10), commands, skips, self.folder))
        edit_teal.assert_called_once_with(self.folder / "teal")
        # The streams a benchmark is checked against come from an engine that runs source.
        self.assertEqual(preflight.call_args.args[0][0], "luajit")
        self.assertEqual({row["engine"] for row in skips if row["workload"] == "macro/fennel"}, set(bench.AOT_ENGINES))
        self.assertEqual(set(workloads["macro/fennel"].invocations), {"luajit-jit"})
        self.assertEqual(set(workloads["macro/teal"].invocations), set(commands))
        self.assertEqual(workloads["macro/teal"].invocations["luagee-aot-fuel"].command[:2], ["compiler", "--fuel"])

    def test_programs_are_compiled_once_and_their_executables_are_what_is_timed(self):
        import bench

        compiler = self.folder / "compiler"
        compiler.write_text(f"#!{sys.executable}\nimport pathlib, sys\nout = pathlib.Path(sys.argv[2])\n"
                            "assert sys.argv[1] == '-o' and sys.argv[-1] == 'answer.lua', sys.argv\n"
                            f"out.write_text('#!{sys.executable}\\nprint(' + str(40 + len(sys.argv) - 3) + ')\\n')\nout.chmod(0o700)\n")
        compiler.chmod(0o700)
        output = bench.Output(bench.sha256(b"41\n"), exact=b"41\n")
        workload = bench.Workload("micro", "", {
            "luagee": bench.Invocation(["lua", "answer.lua"], output, cwd=self.folder),
            "luagee-aot": bench.Invocation([str(compiler), "answer.lua"], output, cwd=self.folder)})
        bench.compile_programs({"answer.lua": workload}, self.folder / "aot")
        self.assertEqual(workload.invocations["luagee"].command, ["lua", "answer.lua"])
        self.assertEqual(bench.run(workload.invocations["luagee-aot"], 5, dict(os.environ), None)["stdout_sha256"], output.sha256)
        workload.invocations["luagee-aot"] = bench.Invocation(["false"], output, cwd=self.folder)
        with self.assertRaisesRegex(ValueError, "answer.lua: luagee-aot"):
            bench.compile_programs({"answer.lua": workload}, self.folder / "aot")

    def test_programs_can_be_measured_after_code_nobody_knew(self):
        import bench

        script = self.folder / "answer.lua"
        script.write_text("print(41)\nprint(42)\n")
        self.assertEqual(bench.after_loaded_code("luagee-aot", ["compiler", str(script)], self.folder / "staged"),
                         ["compiler", str(script)])
        for engine in bench.OPEN_ENGINES:
            command = bench.after_loaded_code(engine, ["compiler", "--fuel", str(script)], self.folder / engine)
            staged = self.folder / engine / "answer.lua"
            self.assertEqual(command, ["compiler", "--fuel", "--path", str(self.folder.resolve()), str(staged)])
            first, *others = staged.read_text().splitlines()
            self.assertTrue(first.startswith("loadstring(") and first.endswith(" print(41)"), first)
            self.assertEqual(others, ["print(42)"])
        self.assertEqual(script.read_text(), "print(41)\nprint(42)\n")

    def test_mlcache_requires_engine_specific_raw_pin_before_canonical_hash(self):
        import bench

        canonical = b"CACHE\t3\tworld\tbar\nARRAY_WIRE\t0102\n"
        native = canonical + b"MAP_WIRE\t0304\n"
        alternate = canonical + b"MAP_WIRE\t0403\n"
        native_pin, alternate_pin = map(bench.sha256, (native, alternate))
        common_pin = bench.sha256(canonical)
        luagee = bench.Output(common_pin, fuel=True, raw_sha256=(native_pin,))
        jit = bench.Output(common_pin, raw_sha256=(native_pin, alternate_pin))
        self.assertEqual(luagee.check(native, b"fuel=12\n"), (common_pin, 12))
        for stdout in (native, alternate):
            self.assertEqual(jit.check(stdout, b""), (common_pin, None))
        with self.assertRaisesRegex(ValueError, "raw stdout SHA-256"):
            luagee.check(alternate, b"fuel=12\n")
        with self.assertRaisesRegex(ValueError, "raw stdout SHA-256"):
            jit.check(canonical + b"MAP_WIRE\t0000\n", b"")

    def test_wave2_rejects_corrupt_cached_archive_before_staging(self):
        import bench

        suite = "libdeflate"
        commit = bench.wave2.PINS[suite]["commit"]
        (self.folder / f"{suite}-{commit}.tar.gz").write_bytes(b"unverified input")
        destination = self.folder / "staged"
        with patch.object(bench.wave2, "CACHE", self.folder):
            with self.assertRaisesRegex(ValueError, r"libdeflate-.*\.tar\.gz SHA-256"):
                bench.wave2.stage_suite(suite, destination)
        self.assertFalse(destination.exists())

    def test_wave2_rejects_nonempty_staging_directory(self):
        import bench

        previous = self.folder / "previous.lua"
        previous.write_text("return true\n")
        with patch.object(bench.wave2, "fetch_archive") as fetch:
            with self.assertRaisesRegex(ValueError, "staging destination must be an empty directory"):
                bench.wave2.stage_suite("mpv", self.folder)
            fetch.assert_not_called()
        self.assertEqual(previous.read_text(), "return true\n")

    def test_micro_workloads_excludes_host_and_latency_directories(self):
        import bench
        args = SimpleNamespace(kernels=HERE, candidate=[])
        skipped = []
        workloads = dict(bench.micro_workloads(args, {"luagee": ["luagee"]}, skipped))
        self.assertEqual(len(workloads), 26)
        self.assertEqual(skipped, [])
        for name in workloads:
            for excluded in ("host/", "latency/", "awfy/", "luau/", "engines/"):
                self.assertFalse(name.startswith(excluded), name)

    def test_awfy_and_luau_suite_discovery(self):
        import bench
        args = SimpleNamespace(candidate=[], filter=None)
        commands = {"luagee": ["luagee"], "lua51": ["lua"]}
        awfy = dict(bench.awfy_workloads(args, commands))
        self.assertEqual(len(awfy), 14)
        luau_main = dict(bench.luau_workloads(args, commands, include_tests=True, include_micro=False))
        self.assertEqual(len(luau_main), 33)
        luau_micro = dict(bench.luau_workloads(args, commands, include_tests=False, include_micro=True))
        self.assertEqual(len(luau_micro), 42)
        for group in (awfy, luau_main, luau_micro):
            for workload in group.values():
                self.assertIn("LUA_PATH", workload.invocations["lua51"].env)
                self.assertTrue(workload.invocations["luagee"].output.fuel)

    def test_matrix_mode_separates_na_skips_from_correctness_failures_and_checks_hash_seeds(self):
        kernel = self.folder / "answer.lua"
        kernel.write_text("print(42)\n")
        kernel.with_suffix(".out").write_text("42\n")
        lua = self.fake_binary("release/examples/lua",
                               "import os, sys\nprint(42)\n"
                               "if os.environ.get('LUAGEE_BENCH_STATS') == '1': print('fuel=77', file=sys.stderr)")
        jit_wrong = self.fake_binary("luajit",
                                     "import sys\nprint(99 if sys.argv[1] == '-jon' else 42)")
        puc_na = self.fake_binary("lua51",
                                  "import sys\nprint(\"module 'bit' not found\", file=sys.stderr)\nraise SystemExit(1)")
        output = self.folder / "matrix.json"
        result = self.cli("--suite", "micro", "--engines", "luagee,luajit-interp,luajit-jit,lua51",
                          "--warmup", 0, "--runs", 1, "--no-build", "--allow-engine-failures", "--check-hash-seeds",
                          "--kernels", self.folder, "--json-out", output,
                          env=dict(os.environ, LUAJIT=str(jit_wrong), PUC_LUA=str(puc_na),
                                   CARGO_TARGET_DIR=str(lua.parents[2])))
        self.assertEqual(result.returncode, 0, result.stderr)
        report = json.loads(output.read_text())
        self.assertEqual(set(report["summaries"]["answer.lua"]), {"luagee", "luajit-interp"})
        self.assertNotIn("luajit-jit", report["summaries"]["answer.lua"])
        self.assertNotIn("lua51", report["summaries"]["answer.lua"])
        self.assertEqual(len(report["failures"]), 1)
        self.assertEqual(report["failures"][0]["engine"], "luajit-jit")
        self.assertEqual(report["failures"][0]["kind"], "output_mismatch")
        self.assertEqual(len(report["skipped"]), 1)
        self.assertEqual(report["skipped"][0]["engine"], "lua51")
        self.assertIn("bit", report["skipped"][0]["reason"])
        self.assertTrue(report["hash_seed_checks"]["answer.lua"]["identical"])

    def test_classify_na_reason_distinguishes_dialect_skips_from_failures(self):
        import bench
        script = self.folder / "sample.lua"
        script.write_text("local x = 1\nassert(x == 1)\n")
        self.assertIsNotNone(bench.classify_na_reason("module 'bit' not found"))
        self.assertIsNotNone(bench.classify_na_reason("long strings are not supported"))
        self.assertIsNotNone(bench.classify_na_reason("bad argument #1 to 'load' (function expected, got string)"))
        self.assertIsNotNone(bench.classify_na_reason("bad argument #2 to 'rep' (number has no integer representation)"))
        self.assertIn("assert", bench.classify_na_reason(f"dellingr: @{script}:2: attempt to call a nil value", script, "dellingr"))
        self.assertIsNone(bench.classify_na_reason("moo: mandelbrot failed verification"))
        self.assertIsNone(bench.classify_na_reason("remedy_lua: Bad checksum 20828216.426"))
        self.assertIsNone(bench.classify_na_reason("piccolo: runtime error: cannot multiply values", script, "piccolo"))


if __name__ == "__main__":
    unittest.main()
