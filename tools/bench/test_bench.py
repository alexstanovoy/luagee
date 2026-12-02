"""End-to-end checks for measurement recording and output refusal."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import shlex
import unittest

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
        skips = {entry["workload"] for entry in report["skipped"]}
        self.assertEqual(skips, {"bit_mixer.lua", "string_buffer.lua", "table_reuse.lua", "table_shape.lua", "utf8_scan.lua"})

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
        self.assertIn("| a | luagee | 2000.000 | 1000.000 | -50.00% | 2.000× | -100 | Match |", result.stdout)
        self.assertIn("| b | luagee | 1000.000 | 1100.000 | +10.00% | 0.909× | — | Match |", result.stdout)
        self.assertIn("2 matching pairs is 1.348×", result.stdout)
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

    def test_bota_checks_canonical_match_without_performance_fields(self):
        import bench
        data = {"world_fingerprint": "42", "final_tick": 12}
        digest = bench.sha256(b'{"final_tick":12,"world_fingerprint":"42"}')
        manifest = self.folder / "arena.json"
        manifest.write_text(json.dumps({"binary": "bota_arena", "args": ["--seed", "7"], "sha256": digest}))
        invocation = bench.bota_workload(manifest).invocations["luagee"]
        self.assertEqual(invocation.cwd, self.folder)
        for timing in (1, 2):
            actual = json.dumps({"match": data, "performance": {"wall_ns": timing}}).encode()
            self.assertEqual(invocation.output.check(actual, b""), (digest, None))
        with self.assertRaisesRegex(ValueError, "output SHA-256 mismatch"):
            invocation.output.check(b'{"match":{"final_tick":1}}', b"")


if __name__ == "__main__":
    unittest.main()
