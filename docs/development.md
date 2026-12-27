# Developing, Verifying, and Testing `luagee`

How to run the fast inner loop, the full 13-step merge gate, WebAssembly verification, differential fuzzing, all 15 extended real-world upstream suites, mutation testing, and benchmarks. For determinism pins and embedding limits, see [determinism.md](determinism.md) and [embedding.md](embedding.md).

## Fast Loop & Full Merge Gate

- **`tools/precheck.sh`** — fast inner loop (`clippy`, workspace tests).
- **`tools/gate.sh`** — full 13-step merge gate (stops at the first failure; nothing skips silently):
  1. `ignored-audit` (`tools/ignored_audit.sh`): verifies every `#[ignore]`d test is wired to a runner.
  2. `bench-tooling`: runs the 27 Python unit tests for `tools/bench/bench.py` and `tools/suites/static.py`.
  3. `wasm-audit` (`tools/wasm_audit.sh`): proves `luagee_core`, `luagee_syntax`, `luagee`, and `luagee_mlua` use no host clock, environment, threads, OS randomness, or filesystem calls outside feature `fs`.
  4. `fuzz-check` (`fuzz/fuzz.sh check`): compiles all **9 libFuzzer targets** (`determinism`, `differential`, `fuel_parity`, `host_api`, `parse`, `pattern_fuel`, `run_bytes`, `run_structured`, `stdlib`).
  5. `clippy`: `cargo clippy --workspace --all-targets --all-features -- -D warnings` (with `clippy::float_arithmetic = "deny"` outside `number`).
  6. `test`: `cargo test --workspace --profile test-release --all-features` (**796 Rust tests**, 0 ignored: 585 of the interpreter, shared core/syntax crates, and facades, 211 of the ahead-of-time compiler and runtime — unit tests, 93 LuaJIT-matched conformance scripts, 166 hostile sandbox scripts, PUC-Rio Lua 5.1, LuaJIT-test-cleanup, Luau conformance, Valkey `scripting.tcl` [178 cases / 579 runs], `bevy_mod_scripting` [50 upstream scripts + multi-script `Send` ECS], `faf_patterns`, `GcStress::Incremental`/`Full`, and 1 MiB native stack checks; then the conformance corpus, the suites and the benchmarks again, compiled ahead of time by [`luagee_aot`](../crates/luagee_aot/README.md#tests), and loaded by a program that was, and compared with the interpreter). The cross-engine `fuel_parity` harness separately compares exact fuel consumption between the interpreter and `luagee_aot` across closed, open, left-everywhere, hash-seed, GC-stress, and host-callback modes. The gate sets `LUAGEE_FUEL_DRIFT_REPORT=$GATE_LOGS/fuel-drift.tsv`, validates the resulting TSV and footer, and prints its per-class cross-engine and GC-stress drift summaries; run `fuel_parity` standalone with `LUAGEE_FUEL_DRIFT_REPORT=temp/fuel-drift.tsv` to record a report or `LUAGEE_FUEL_PARITY_STRICT=1` to fail on any non-zero fuel drift for programs outside GC observation.
  7. `wasm`: warning-free release build of `luagee_core`, `luagee_syntax`, `luagee`, `luagee_mlua`, and `luagee_aot_rt` (both closed `--no-default-features` and open `--features open`) for `wasm32-unknown-unknown`.
  8. `capi-test` (`tools/capi_test.sh`): builds `libluagee_capi.so` and `libluagee_capi.a`, verifies **126 exported C symbols**, compiles all headers under strict C89 (`-std=c89 -pedantic -Wall -Wextra -Werror`), and runs `c_smoke.c` dynamically and statically under both `-fno-exceptions` and `-fexceptions`. Re-run with `env CC=clang tools/capi_test.sh` to verify under Clang.
  9. `fuzz-smoke` (`fuzz/fuzz.sh smoke`): runs all 9 fuzz targets concurrently (`GATE_FUZZ_SECONDS`, default 20 s), including differential fuzzing against reference LuaJIT 2.1 `-joff` built from pinned source via `tools/ref/build.sh` and cross-engine `fuel_parity` fuzzing against a prebuilt `luagee-aot --fuel --open` launcher.
  10. `wasm-corpus` (`tools/wasm.sh corpus`): runs the conformance, hostile, borrowed suites, `bevy_suite`, pinned deterministic math bits, and all **17,406 WASI fuzz corpus scripts** under pinned `wasmtime` (`wasm32-wasip1`, single-threaded, 448 KiB engine stack / 512 KiB linear stack).
  11. `wasm-aot` (`tools/wasm.sh aot`): compiles the conformance corpus, the suites and the benchmarks ahead of time for `wasm32-wasip1` and compares what they print under `wasmtime` with the interpreter.
  12. `deny`: `cargo deny check`.
  13. `fmt`: `cargo fmt --check`.

## WebAssembly Tooling (`tools/wasm.sh`)

- `tools/wasm.sh corpus` — full WASI corpus, borrowed suites, `bevy_suite`, deterministic math bits, and fuzz corpus verification under pinned `wasmtime`.
- `tools/wasm.sh aot` — the programs of `crates/luagee_aot/tests` compiled ahead of time for `wasm32-wasip1`: on another instruction set, with pointers of half the size, they print the same.
- `tools/wasm.sh deterministic` — runs `lua_deterministic_math_mode_produces_exact_pinned_bits` under `wasmtime` to verify bit-exact IEEE 754 binary64 transcendentals on `wasm32-wasip1`.
- `tools/wasm.sh size` — measures minimal embedding (`examples/embed.rs`) binary sizes across `opt-level` `3`/`s`/`z` with `wasm-opt -Oz` and `gzip -9`.
- `tools/wasm.sh bench` — interleaved native vs `wasmtime` benchmark comparison on `tools/bench`.

External tools (`wasmtime`, Binaryen `wasm-opt`) are pinned by version and SHA-256 and downloaded into gitignored `temp/wasm-tools/`; missing Rust targets are installed via `rustup`.

## Extended Real-World Upstream Suites (`tools/extended_suites.sh`)

`tools/extended_suites.sh all` runs **15 external suites** fetched from SHA-256-verified upstream archives into gitignored `temp/suites/` (keeping non-MIT/GPL/AGPL/proprietary upstream bytes out of git and Cargo crates) and enforces the pinned golden SHA-256 digests, exact fuel, and retained-memory counts recorded in [determinism.md](determinism.md):

- **Rust & `luagee_mlua` suites:**
  - `factorio` — 131K+ LOC `wube/factorio-data` + `serpent.lua` (`examples/factorio_suite.rs`): verifies hash-key independence (Seed A vs B), `x86-64` vs `wasm32-wasip1`, `GcStress::Off` vs `Incremental`, and sorted `data.raw` SHA-256 + prototype-count parity with LuaJIT `-joff`.
  - `faf` — SupCom Forged Alliance Forever core modules (`FAForever/fa`, `examples/faf_suite.rs`): same 4 invariants plus raw-iteration and ephemeron pins.
  - `kividb` — `kividbio/kividb` Lua scripting and parallel-scripts suites (`luagee_mlua/examples/kividb_suite.rs`): verifies single-thread vs multi-thread `Send` migration, Seed A/B, GC stress, and `wasm32-wasip1`.
- **C-API suites (`tools/extended_suites.sh capi`, or individually `openra`, `aergo`, `luanti`, `recoil`, `mpv`):**
  - Compiles C11 host harnesses (`tools/suites/*_capi_harness.c`) with `-std=c11 -O2 -Wall -Wextra -Werror` under **both GCC and Clang** against **both `libluagee_capi.so` and `libluagee_capi.a`**, verifies pinned golden SHA-256 transcripts, exact fuel, `luagee_set_keys` hash-key independence, `lua_gc`/`lua_close` userdata `__gc` finalizer counts (`udata_gc`), and drop-in parity against reference `libluajit.a` (`-joff`) and `liblua.a` (PUC Lua 5.1.5).
- **Wave-2 Lua suites (`libdeflate`, `fennel`, `mlcache`, `jumper`, `teal`, `inspect`, `awesome`):**
  - Runs all 8 combinations of native `x86-64` / `wasm32-wasip1`, Seed A / Seed B, and default / incremental GC stress, verifies exact fuel and retained VM bytes against `tools/suites/wave2/pins.json`, and checks parity against reference LuaJIT `-joff` (and PUC Lua 5.1.5 where applicable).

## Mutation Testing (`tools/mutants.sh`)

`tools/mutants.sh` wraps `cargo-mutants` using `.cargo/mutants.toml` (`test-release` profile, workspace `--lib --tests` across `luagee` and `luagee_capi`, skipping `--doc` and the 5 slow multi-pass `corpus.rs` tests, excluding non-library code, test-only `work.rs`, and internal `fmt::Debug` placeholders). If `cargo-mutants` is not in `PATH`, the script fetches a pinned, SHA-256-verified Linux `x86_64` binary into `temp/tools/cargo-mutants/`.

- `tools/mutants.sh check` — validates `.cargo/mutants.toml` and counts mutants without running tests (**11,599 mutants** at `d490f9d`).
- `tools/mutants.sh diff [BASE]` — mutates only lines changed since `BASE` (default `HEAD`).
- `tools/mutants.sh critical` — targets security- and correctness-critical modules (`limits.rs`, `host.rs`, `vm/gc.rs`, `heap.rs`, `number/det/`).
- `tools/mutants.sh all` — full workspace mutation run (narrow with `-p luagee` or `-p luagee_capi`; `MUTANTS_JOBS` overrides worker count, capped at 4). When `CARGO_TARGET_DIR` is set, per-worker scratch trees are isolated under `$CARGO_TARGET_DIR/mutants-scratch` and cleaned on exit.

Mutation testing is kept outside `tools/gate.sh` so the merge gate stays fast.

## Fuzzing & Benchmarks

- **`fuzz/fuzz.sh`** — builds and runs the 9 coverage-guided libFuzzer targets on stable Rust.
- **`tools/bench/bench.py`** — times `luagee`, `luagee_mlua`, `luagee_capi`, PUC Lua 5.1.5, and LuaJIT 2.1 (`-joff` and JIT-on) across 21 micro kernels, 3 host-boundary benchmarks, and real-world macro suites (see [tools/bench/README.md](../tools/bench/README.md) and [benchmarks.md](benchmarks.md)).
- **`examples/bench_latency.rs`** — measures per-tick responsiveness percentiles (`p50`/`p95`/`p99`/`p99.9`/`max` µs) across the 8 workloads in `tools/bench/latency/*.lua`.
