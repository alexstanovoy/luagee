# Developing luagee

How to check, fuzz, benchmark and wasm-test the crate, and what each script does.
For what the crate promises see [guarantees.md](guarantees.md).

`tools/precheck.sh` is the quick loop (clippy, tests); `tools/gate.sh` is the merge gate (adds the wasm32 build and
its audit, a fuzz smoke, the corpora under wasm, `cargo deny`, fmt). `fuzz/fuzz.sh` builds and runs the
coverage-guided fuzz targets on stable Rust; `tools/bench/bench.py` times luagee against reference interpreters.

`tools/wasm.sh corpus` runs the conformance, hostile and fuzz corpora and the borrowed suites (PUC-Rio Lua 5.1,
LuaJIT-test-cleanup, Luau conformance, and Valkey `scripting.tcl`) under wasmtime for `wasm32-wasip1`, on one thread
and less stack than wasm's defaults (`examples/corpus.rs`, which checks what `tests/corpus.rs` checks, for any folder
of scripts of a kind, and runs `tests/suites.rs` without its threads). `tools/wasm.sh size` reports the size of a
minimal embedding (`examples/embed.rs`), `tools/wasm.sh bench` the speed under wasmtime against native. Its tools
(wasmtime, binaryen's `wasm-opt`) are pinned by version and sha256 and downloaded into `temp/`; the Rust targets come
from rustup.

`tools/extended_suites.sh` runs 15 suites that fetch external corpora into gitignored `temp/suites/` and verify
their pinned SHA-256. See [determinism_pins.md](determinism_pins.md) for the enforced pins. `tools/extended_suites.sh
factorio` invokes `tools/suites/fetch_factorio.sh` (pinned `wube/factorio-data` + MIT `serpent.lua`), runs the full
131K+ LOC Factorio data-stage through `examples/factorio_suite.rs` under `MathMode::Deterministic`, and verifies four
hard invariants: hash-key independence (two `Keys::hash` seeds produce bit-identical `pairs()` SHA-256 and fuel),
cross-platform determinism (native `x86-64` vs `wasm32-wasip1` under wasmtime), GC determinism (`GcStress::Off` vs
`GcStress::Incremental`), and sorted `data.raw` SHA-256 + prototype count equivalence against reference LuaJIT (`-joff`,
via `tools/suites/factorio_ref.lua`). `faf` and `kividb` run the SupCom FAF core modules and `kividb` Lua scripting &
parallel `Send` suites under the same native/WASM/GC/seed invariants. `tools/extended_suites.sh capi` (also runnable
individually as `openra`, `aergo`, `luanti`, `recoil`, and `mpv`)
compiles C11 engine host harnesses (`tools/suites/*_capi_harness.c`) with both GCC and Clang against both
`libluagee_capi.so` and `libluagee_capi.a`, fetches pinned SHA-256-verified upstream corpora into `temp/suites/` (never
committing GPL/LGPL/upstream files), and verifies pinned golden SHA-256 transcripts, exact fuel counts,
`luagee_set_keys` hash-key independence, applicable `lua_gc`/`lua_close` userdata `__gc` finalizer counts, and drop-in equivalence
against reference `libluajit.a` (`-joff`) and `liblua.a` (PUC Lua 5.1.5) where applicable.
`libdeflate`, `fennel`, `mlcache`, `jumper`, `teal`, `inspect`, and `awesome` compare staged Lua workloads under
both hash seeds and GC modes on native and WASI, then check the reference interpreters. Run `all` for all 15 suites.

`tools/mutants.sh` runs mutation testing with `cargo-mutants`, configured by `.cargo/mutants.toml` (which uses the
`test-release` profile, runs workspace-wide `--lib --tests` across `luagee` and `luagee_capi` while skipping `--doc`
and the 5 slow multi-pass `corpus.rs` tests, excludes non-library code, test-only `work.rs`, and internal `fmt::Debug`
placeholders, and writes artifacts under gitignored `temp/mutants/`). If `cargo-mutants` is not in `PATH`, the script
fetches a pinned, sha256-verified Linux `x86_64` release into `temp/tools/cargo-mutants/`. Modes: `tools/mutants.sh
check` validates `.cargo/mutants.toml` and counts mutants without running tests; `tools/mutants.sh diff [BASE]` mutates
only lines changed since `BASE` (default `HEAD`); `tools/mutants.sh critical` targets the security- and
correctness-critical modules (`limits.rs`, `host.rs`, `vm/gc.rs`, `heap.rs`, `number/det/`); `tools/mutants.sh all`
runs across the whole workspace (pass `-p luagee` or `-p luagee_capi` to narrow to one crate). Extra `cargo-mutants`
flags (such as `--jobs`, `--file`, `--re`, `--test-workspace=false`) pass through; `MUTANTS_JOBS` overrides the default
worker count (capped at 4), and when `CARGO_TARGET_DIR` is set per-worker scratch build trees are isolated under a
per-run directory in `$CARGO_TARGET_DIR/mutants-scratch` (cleaned on exit, so parallel workers never race on a shared
`target/`). Mutation testing is intentionally not part of `tools/gate.sh` so the merge gate stays fast.
