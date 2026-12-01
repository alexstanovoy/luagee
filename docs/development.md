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

`tools/extended_suites.sh` is the extended stress gate kept outside `tools/gate.sh` and offline `cargo test` for large
or non-MIT external corpora downloaded into gitignored `temp/suites/` by pinned SHA-256. `tools/extended_suites.sh
factorio` invokes `tools/suites/fetch_factorio.sh` (pinned `wube/factorio-data` + MIT `serpent.lua`), runs the full
131K+ LOC Factorio data-stage through `examples/factorio_suite.rs` under `MathMode::Deterministic`, and verifies four
hard invariants: hash-key independence (two `Keys::hash` seeds produce bit-identical `pairs()` SHA-256 and fuel),
cross-platform determinism (native `x86-64` vs `wasm32-wasip1` under wasmtime), GC determinism (`GcStress::Off` vs
`GcStress::Incremental`), and sorted `data.raw` SHA-256 + prototype count equivalence against reference LuaJIT (`-joff`,
via `tools/suites/factorio_ref.lua`).
