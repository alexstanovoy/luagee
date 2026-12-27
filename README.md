# luagee

Deterministic, safe, zero-dependency, resource-bounded, sandboxed, fast, small, and auditable Lua 5.1 + LuaJIT 2.1 pure bytecode interpreter.

Most Lua runtimes force a trade-off between execution speed and complete hostile-input containment. `luagee` delivers C-Lua-class pure-interpreter performance alongside an adversarial sandbox, bit-exact determinism, zero `unsafe`, and zero runtime dependencies.

- **Deterministic**: Bit-exact determinism by default across platforms and architectures (`Limits::math_mode` defaults to `MathMode::Deterministic` for portable IEEE-754 binary64 transcendentals without host `libm` or FMA drift; opt into host `libm` via `MathMode::Native`). Verified across 34 golden SHA-256 pins, 17 real-world upstream integrations, and extensive deterministic multi-hour gameplay simulations. See [Determinism & Cross-Engine Suite](docs/determinism.md).
- **Safe**: Strict `#![forbid(unsafe_code)]` policy without compromises. Zero tolerance for safety, resource-exhaustion, or corruption bugs; aggressively fuzzed and mutation-tested.
- **Resource-bounded**: VM instructions, stdlib operations, allocations, compiler tokens, and incremental GC steps are pre-charged in fuel and tracked memory before the work runs; crossing fuel, memory, or source budgets stops execution immediately with an uncatchable `Error::Limit`. Structural bounds (call depth, syntax/pattern recursion, string length) raise catchable Lua errors.
- **Sandboxed**: Zero ambient authority & hash-flood resistance. No `io`, `os`, `string.dump`, or bytecode loading. `require`, `loadfile`, and `dofile` accept validated `ModuleName` identifiers routed strictly through the host's `Loader` (or confined `FolderLoader` under default feature `fs`). Table keys and interned strings use host-keyed SipHash-1-3 so untrusted inputs cannot force hash collisions.
- **Fast**: The fastest IEEE-754 deterministic and full-sandbox (`11/11`) Lua interpreter across `matrix9`, `AWFY`, `Luau`, and `Luau micro` (98 workloads total), landing within 3% of PUC-Rio C Lua 5.1.5 overall and beating it on `AWFY`. See [Benchmarks](docs/benchmarks.md).
- **Small & auditable**: ~32k LoC (`31,879` lines) with **zero** runtime dependencies, making `luagee` tiny and straightforward to audit.
- **Complete Lua 5.1 + LuaJIT 2.1 dialect**: Full support for Lua 5.1 plus LuaJIT 2.1 extensions (`goto`, `bit`, `string.buffer`, `utf8`, `newproxy`, ephemeron weak tables, `__gc`, yielding across metamethods/`pcall`/`xpcall`/`table.sort`/`string.gsub`). See [Features & non-goals](docs/features.md).
- **Portable targets**: Native (`Send`) + `wasm32-unknown-unknown` + `wasm32-wasip1`.
- **Three first-class embedding interfaces**: Native Rust ([`luagee`](docs/embedding.md)), `mlua`-compatible Rust ([`luagee_mlua`](crates/luagee_mlua/README.md)), and Lua 5.1 C API ([`luagee_capi`](crates/luagee_capi/README.md)).

## Performance & Determinism Comparison

Measured on an isolated CCD1 core (AMD Ryzen 9 9950X3D, pinned CPU 8, `rustc 1.99.1 --release`, 2 warmup + 9 alternating interleaved measured medians) across **22 configurations of 16 runtimes** over **4 benchmark suites (98 workloads total)**: `matrix9` (9 mixed pure-Lua + host-callback + compile-startup workloads, measured at `luagee 1.0.0`), **AWFY** (14 Are-We-Fast-Yet programs), **Luau** (`tests/` + `gc/`, 33 benchmarks), and **Luau micro** (`micro_tests/`, 42 benchmarks) — with `AWFY`, `Luau`, and `Luau micro` measured in the same session against `luagee 1.0.1` (`x1.30`, `x1.16`, and `x1.33` faster than `1.0.0` respectively) alongside a **9-test cross-engine determinism suite** and an **11-test hostile-input containment suite**.

Each speed column shows the suite geometric mean of `luagee / runtime` (`> x1.00` faster than `luagee`, `< x1.00` slower; parenthesized `(pass/total)` appears where an engine skips or fails workloads). Rows are sorted descending by **Overall**: the **equal-weighted 4-suite geometric mean** across `matrix9`, `AWFY`, `Luau`, and `Luau micro` (so each suite carries 25% weight rather than letting the 42 tiny micro-ops dominate).

| Runtime | Determinism (9) | Containment (11) | Overall (4-suite geomean) | `matrix9` (9) | `AWFY` (14) | `Luau` (33) | `Luau micro` (42) | Factual comparison vs `luagee` |
| --- | :---: | :---: | ---: | ---: | ---: | ---: | ---: | --- |
| **`LuaJIT 2.1` (JIT)** *(C/asm)* | 3/9 | 7/11 | **x4.60** | x2.84 | x5.72 | x5.04 | x5.47 | Native tracing JIT (98/98 pass), much higher peak speed; non-deterministic (`libm`, addresses, `pairs()`), active traces escape hook. |
| **`LuaJIT 2.1` (`-joff`)** *(C/asm)* | 4/9 | 8/11 | **x1.95** | x1.53 | x2.09 | x2.25 | x2.01 | Hand-tuned assembly interpreter (98/98 pass); native FFI, host `libm`, address leaks, `pcall` catches hook error. |
| **`moo` `1.4.0`** *(C++, sbx / def)* | 6/9 | 10/11 | **x1.67** / x1.47 | x1.57 / x1.36 *(8/9)* | x1.71 / x1.68 *(11/14)* | x1.82 / x1.70 *(15/33)* | x1.60 / x1.21 *(37/42)* | C++ Luau `0.741` fork with Q48.16 fixed-point numbers (fails IEEE-754 float/precision checks on 27/98 workloads), unkeyed hash, `pcall` catches OOM, no `__gc`. |
| **`Luau` `0.748`** *(C++, sbx / def)* | 1/9 | 10/11 | **x1.33** / x1.17 | x1.12 / x1.06 | x1.38 / x1.34 | x1.50 / x1.35 | x1.35 / x0.98 | C++ VM with gradual typing (98/98 pass; `luagee` beats default `Luau` on `Luau micro`); host `libm`, clocks, addresses, `pcall` catches OOM, no `__gc`. |
| **`luars` `0.26.3`** *(Rust, sbx / def)* | 5/9 · 2/9 | 10/11 · 3/11 | **x1.31** | x1.25 | x1.43 / x1.42 *(13/14)* | x1.43 *(23/33)* | x1.17 / x1.18 *(41/42)* | Faster Lua 5.5 Rust VM (86/98 pass); `208` `unsafe` blocks, 9 deps, host `libm`, pointer leaks, ReDoS uncapped. |
| **`PUC-Rio Lua 5.1.5`** *(C)* | 3/9 | 8/11 | **x1.03** | x1.04 | x0.95 *(6/14)* | x1.10 *(31/33)* | x1.03 | Reference C interpreter (88/98 pass, within 3% overall; `luagee` beats it on `AWFY` and 36/88 workloads); host `libm`/`rand()`, addresses, catchable limits. |
| **`luagee` `1.0.1`** *(Rust, `forbid(unsafe)`, 0 deps)* | **9/9** | **11/11** | **x1.00** | **x1.00** | **x1.00** | **x1.00** | **x1.00** | **Only runtime passing 9/9 determinism + 11/11 containment + 98/98 workloads with 0 `unsafe`, 0 runtime deps, and IEEE-754 portable math.** |
| **`remedy-lua` `0.4.1`** *(Rust, `deny(unsafe)`)* | 3/9 | 10/11 | x0.97 | x0.97 | x1.02 | x1.01 *(26/33)* | x0.89 *(41/42)* | Lua 5.4 superset with async host API & 0 deps (90/98 pass); host `libm`, clocks, seed-dependent `pairs()`, no `__gc`. |
| **`dellingr` `0.8.0`** *(Rust)* | 6/9 | 4/11 | x0.84 | x0.93 | x0.65 *(5/14)* | x0.80 *(14/33)* | x1.04 *(30/42)* | Portable CORE-MATH & optional save-state (58/98 pass); `15` `unsafe`, 6 deps, no heap cap, fixed hash, hangs `while true`, no `pcall`/coroutines/`__gc`. |
| **`omnilua` `0.7.6`** *(Rust, `5.1`)* | 2/9 | 3/11 | x0.74 | x0.70 | x0.70 *(6/14)* | x0.79 *(30/33)* | x0.78 | Unsandboxed Lua 5.1 mode (87/98 pass); 7 deps, host `libm`, pointer leaks, no fuel/heap cap. |
| **`Zenroom` `5.38.1`** *(C, default)* | 1/9 | 5/11 | x0.74 | x0.32 *(8/9)* | x1.20 *(12/14)* | x1.15 *(16/33)* | x0.67 *(31/42)* | AGPL-3.0 crypto VM embedding Lua 5.4 (`LUA_32BITS=1`, 67/98 pass); ~5 ms VM init penalizes short workloads, host `libm`, `%p` leaks, default `os`/`io`. |
| **`Zenroom` `5.38.1`** *(C, capped)* | 3/9 | 8/11 | x0.56 | x0.32 *(8/9)* | x0.78 *(12/14)* | x0.72 *(16/33)* | x0.54 *(31/42)* | Capped AGPL-3.0 Lua 5.4 (`LUA_32BITS=1`, 67/98 pass); catchable limits, host `libm`, `%p` leaks. |
| **`omnilua` `0.7.6`** *(Rust, `strict`)* | 4/9 | **11/11** | x0.52 | x0.50 | x0.53 | x0.57 *(25/33)* | x0.50 *(41/42)* | Full `11/11` containment (89/98 pass); 7 deps, host `libm`, pointer leaks, clocks in strict mode, x1.91 slower overall. |
| **`rilua` `0.1.30`** *(Rust)* | 6/9 | 6/11 | x0.51 | x0.53 | x0.41 *(6/14)* | x0.53 *(31/33)* | x0.56 | PUC 5.1.1 binary-chunk compatibility, 0 deps (88/98 pass); `89` `unsafe`, host `libm`, default `io`/`os`, unkeyed hash, catchable limits. |
| **`moonseed` `0.2.0`** *(Rust, `forbid(unsafe)`)* | 8/9 | **11/11** | x0.39 | x0.42 | x0.44 *(13/14)* | x0.40 *(24/33)* | x0.30 *(41/42)* | Safe Lua 5.4 with portable math & VM checkpoint/restore (87/98 pass); unkeyed table hash (fails hash-DoS decoupling), x2.59 slower overall. |
| **`piccolo` `0.3.3`** *(Rust)* | 2/9 | 3/11 | x0.29 | x0.32 *(8/9)* | x0.24 *(12/14)* | x0.27 *(9/33)* | x0.34 *(33/42)* | Stackless resumable VM (62/98 pass); `18` `unsafe`, 24 deps, no heap cap, omits `string.find`/`gsub`/`rep`, no weak tables/`__gc`. |
| **`lunita` `0.1.3`** *(Rust)* | 6/9 | 10/11 | x0.24 | x0.23 | x0.22 | x0.22 *(23/33)* | x0.32 *(41/42)* | Stackless hardened `piccolo` fork with keyed ordered tables (87/98 pass); `17` `unsafe`, 16 deps, host `libm`, pointer leaks, no `__gc`. |
| **`slew` `0.2.0`** *(Rust)* | 8/9 | 7/11 | x0.18 | x0.13 | x0.18 | x0.21 *(25/33)* | x0.21 *(40/42)* | Safe fuel-suspendable Lua 5.4 with keyed ordered maps & `__gc` (88/98 pass); host `libm`, ReDoS/depth gaps, x5.51 slower overall. |
| **`rustia` `0.2`** *(Rust, `forbid(unsafe)`)* | 7/9 | 9/11 | x0.04 | x0.13 *(8/9)* | x0.03 *(13/14)* | x0.03 *(27/33)* | x0.04 *(40/42)* | Safe deterministic Luau interpreter (`libm`, hot reload, 21 deps, 88/98 pass); unkeyed hash, ReDoS uncapped, `pcall` catches OOM, no `__gc`. |

Full per-suite tables, per-workload medians, `1.0.1` vs `1.0.0` speedups, methodology, per-tick tail-latency percentiles (`bench_latency`), and source citations are in [docs/benchmarks.md](docs/benchmarks.md) and [docs/determinism.md](docs/determinism.md#cross-engine-determinism-comparison-9-test-suite).

### Where `luagee` Wins — and Where It Doesn't

- **Stronger by facts:**
  - **Unmatched determinism + containment + completeness + safety:** the only tested runtime scoring **9/9** on determinism, **11/11** on hostile-input containment, and **98/98** benchmark pass rate simultaneously, under `#![forbid(unsafe_code)]` and **0** runtime dependencies.
  - **Fastest IEEE-754 deterministic & full-sandbox (`11/11`) interpreter:** faster on the 4-suite geomean than `remedy-lua` (`x1.03`), `dellingr` (`x1.19`), `omnilua 5.1` (`x1.35`), `Zenroom` (`x1.36` default / `x1.79` capped), `omnilua strict` (`x1.91`), `rilua` (`x1.98`), `moonseed` (`x2.59`), `piccolo` (`x3.43`), `lunita` (`x4.11`), `slew` (`x5.51`), and `rustia` (`x23.0`), while running within **3%** of C **PUC-Rio Lua 5.1.5** overall (beating it on `AWFY` and 36/88 workloads) and beating unsandboxed C++ **Luau** on `Luau micro` (`x0.98`).
  - **Tight memory footprint & broad embedding:** lowest peak RSS on the 4 MiB tracked-limit probe (`7.4 MiB` vs `8.7–20.1 MiB` for capped peers including `moo`, `rustia`, and `zenroom_capped`, and `130–240 MiB` uncapped), full native + `wasm32` support, and Rust / `mlua` / Lua 5.1 C-API interfaces out of the box.
- **Weaker by facts:**
  - **Interpreter-only & IEEE-754 ceiling:** across the 4-suite geomean, `LuaJIT 2.1 (JIT)` is **x4.60 faster** (up to `x5.72` on `AWFY`), `LuaJIT (-joff)` assembly is **x1.95 faster**, C++ `moo 1.4.0` (Q48.16 fixed-point Luau fork, `71/98` pass) is **x1.47–x1.67 faster**, C++ `Luau` is **x1.17–x1.33 faster**, `luars` (`208` `unsafe`, Lua 5.5, `86/98` pass) is **x1.31 faster**, and C `PUC-Rio Lua 5.1.5` (`88/98` pass) is **x1.03 faster**.
  - **Lua 5.1 + LuaJIT 2.1 dialect only:** no Lua 5.3/5.4/5.5 syntax (`64-bit integer` subtype, `//`, `& | ~ << >>`, `<const>`/`<close>`, `_ENV`) provided by `omnilua`, `moonseed`, `remedy-lua`, `luars`, `Zenroom`, or `slew`, and no Luau gradual typing or fixed-point `vec3`/`quat`/`transform` primitives (`Luau`, `moo`, `rustia`).
  - **No built-in VM checkpointing or async-first host suspension:** `moonseed` and `dellingr` include VM save-state serialization, and `piccolo`/`lunita`/`remedy-lua`/`slew` target stackless or `async` host suspension (`luagee` yields Lua coroutines across VM/stdlib frames, not across Rust/C host callbacks).
  - **No ambient OS/FFI/bytecode loading:** intentionally excludes `io`, `os`, `ffi`, `string.dump`, and binary chunk loading (unlike general-purpose C Lua, LuaJIT, or `rilua`).

## Verification, Fuzzing, Determinism & Real-World Suites

Correctness and containment are continuously enforced across unit tests, upstream conformance suites, adversarial stress scripts, differential fuzzing, WebAssembly, C ABI verification, mutation testing, and 17 real-world upstream Lua codebases:

- **Conformance & hostile-sandbox gate (`tools/gate.sh`):** **743** Rust tests (`0` ignored) covering PUC-Rio Lua 5.1, LuaJIT-test-cleanup, Lua 5.1-compatible Luau conformance, **93** LuaJIT-matched conformance scripts, **166** hostile sandbox scripts, `11/11` adversarial sandbox bounds, `GcStress::Incremental` and `GcStress::Full`, and 1 MiB native stack limits — plus **126 exported C-API symbols** verified under GCC and Clang (`.so` and `.a`, `-fno-exceptions` and `-fexceptions`, strict C89 headers).
- **Cross-platform determinism pins:** **34 SHA-256 pins** in [docs/determinism.md](docs/determinism.md) (golden outputs, transcripts, and verified upstream archives) verified across hash seeds A/B, GC stress modes, cross-thread `Send` migration, native `x86-64` vs `wasm32-wasip1`, GCC/Clang static and shared C builds, and reference LuaJIT `-joff` / PUC Lua 5.1.5 — plus bit-exact `MathMode::Deterministic` transcendentals pinned under `wasmtime` (`tools/wasm.sh deterministic`).
- **Differential fuzzing, WASI corpus & mutation testing:** **9 libFuzzer targets** (`differential` vs LuaJIT `-joff`, `determinism`, `fuel_parity`, `host_api`, `parse`, `pattern_fuel`, `run_bytes`, `run_structured`, `stdlib`), **17,406 WASI fuzz corpus scripts** verified under pinned `wasmtime` (448 KiB engine stack / 512 KiB module stack), and **11,599 mutation-testing targets** (`tools/mutants.sh`, `cargo-mutants`).
- **17 real-world upstream Lua projects (`15/15` extended suites + offline harnesses, 100% bit-identical golden SHA-256):**
  **Factorio** (131K+ LOC data-stage), **Forged Alliance Forever (FAF)**, **Valkey** (`scripting.tcl`, 178 cases / 579 runs), **KiviDB** (parallel `Send` scripts), **OpenRA**, **Aergo**, **Luanti (Minetest)** (137 specs), **Recoil (Spring RTS)**, **mpv**, **LibDeflate** (outputs independently decoded by Python `zlib`), **Fennel**, **mlcache**, **Jumper**, **Teal**, **inspect**, **AwesomeWM**, and **Bevy Mod Scripting** (50 upstream Lua scripts + multi-script `Send` ECS).
- **Full benchmark platform:** **20** micro kernels, **9**-workload multi-engine matrix (`matrix9`), **14** Are-We-Fast-Yet (`AWFY`) benchmarks, **75** Luau benchmarks (**33** `tests/`+`gc/` and **42** `micro_tests/`), **8** per-tick tail-latency workloads (`bench_latency`: p50/p95/p99/p99.9/max µs), **3** host-boundary benchmarks (`capi`, `rust_callback`, `rust_objects`), and real-world macro suites (`Factorio`, `FAF`, `KiviDB`, `Valkey`, `Bevy`, plus Wave-2 profiles).

## Workspace Crates

| Crate | Interface | Safety | Targets & MSRV | Docs |
|---|---|---|---|---|
| `luagee_core` | Shared foundational types, limits, errors, keys, deterministic math, patterns, formatting, UTF-8, wire codec, loaders | `#![forbid(unsafe_code)]`, 0 external deps | Native + `wasm32`, Rust 1.85 | `crates/luagee_core` |
| `luagee_syntax` | Shared Lua 5.1 / LuaJIT-dialect lexer, parser, AST, and single-pass static validator | `#![forbid(unsafe_code)]`, 0 external deps | Native + `wasm32`, Rust 1.85 | `crates/luagee_syntax` |
| `luagee` | Native Rust VM, host callbacks, typed userdata, `Loader` | `#![forbid(unsafe_code)]`, 0 external deps | Native + `wasm32`, Rust 1.85 | [Embedding guide](docs/embedding.md) |
| `luagee_mlua` | `mlua` 0.10–0.12 compatible `Send + Sync` facade | `#![forbid(unsafe_code)]`, 0 external deps | Native + `wasm32`, Rust 1.85 | [crates/luagee_mlua/README.md](crates/luagee_mlua/README.md) |
| `luagee_capi` | Lua 5.1 C API (`cdylib` + `staticlib` + `rlib`), 126 exported symbols | FFI isolated in `luagee_capi`; `luagee` stays safe | Native C89/C11, Rust 1.88 + C compiler | [crates/luagee_capi/README.md](crates/luagee_capi/README.md) |
| `luagee_aot_rt` | Ahead-of-time runtime and host embedding API (`default` closed mode depends only on `luagee_core`; feature `open` adds `luagee_syntax`) | `#![forbid(unsafe_code)]`, 0 external deps | Native + `wasm32`, Rust 1.88 | [crates/luagee_aot/README.md](crates/luagee_aot/README.md) |
| `luagee_aot` | Ahead-of-time compiler (`luagee-aot`): compiles Lua programs to safe Rust modules targeting `luagee_aot_rt` | `#![forbid(unsafe_code)]`, generated code included; fuel and memory limits | Programs for native + `wasm32`, Rust 1.88 | [crates/luagee_aot/README.md](crates/luagee_aot/README.md) |

---

## Quick Start

Add `luagee` with `cargo add luagee` (MSRV: Rust 1.85 for `luagee` and `luagee_mlua`; Rust 1.88 for `luagee_aot`; Rust 1.88 + C89 compiler for `luagee_capi`):

```rust
use luagee::{Error, Keys, Limits, Lua};

// Draw both from the host's entropy: scripts must never learn the hash key.
let keys = Keys { hash: [0x1234_5678_9abc_def0, 0x0fed_cba9_8765_4321], random: 42 };
let mut lua = Lua::new(Limits::DEFAULT, keys)?;
let results = lua.exec("squares", b"local t = {} for i = 1, 3 do t[i] = i * i end return table.concat(t, ' ')")?;
assert_eq!(lua.bytes(results[0]), Some(&b"1 4 9"[..]));

// A runaway script runs out of fuel; the interpreter is still usable afterwards.
lua.begin_tick();
assert!(matches!(lua.exec("loop", b"while true do end"), Err(Error::Limit(_))));
```

Run a script in the sandbox directly from a clone:

```sh
cargo run --release -p luagee --example lua -- script.lua
```

## Development & Documentation

- Fast check loop: `tools/precheck.sh` or `cargo test --profile test-release --all-features`
- Full merge gate: `tools/gate.sh` (lints, tests, `wasm32` build & audit, C-API GCC test, 7-target fuzz smoke, WASI corpus, `cargo deny`, `cargo fmt`)
- Extended real-world suites (15/15): `tools/extended_suites.sh all`
- Mutation testing: `tools/mutants.sh check` / `diff` / `critical` / `all`
- Wasm build: `cargo build --release -p luagee -p luagee_mlua --no-default-features --target wasm32-unknown-unknown`

Documentation:

- [Benchmarks & containment](docs/benchmarks.md)
- [Determinism & cross-engine suite](docs/determinism.md)
- [Features & non-goals](docs/features.md)
- [Embedding](docs/embedding.md)
- [Fuel & memory accounting](docs/fuel.md)
- [Development](docs/development.md)
- [Benchmark tooling](tools/bench/README.md)

## License

BSD-3-Clause, see [LICENSE](LICENSE).
