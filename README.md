# luagee

Deterministic, safe, zero-dependency, resource-bounded, sandboxed, fast, small, and auditable Lua 5.1 + LuaJIT 2.1 pure bytecode interpreter.

Most Lua runtimes force a trade-off between execution speed and complete hostile-input containment. `luagee` delivers C-Lua-class pure-interpreter performance alongside an adversarial sandbox, bit-exact determinism, zero `unsafe`, and zero runtime dependencies.

- **Deterministic**: Bit-exact determinism by default across platforms and architectures (`Limits::math_mode` defaults to `MathMode::Deterministic` for portable IEEE-754 binary64 transcendentals without host `libm` or FMA drift; opt into host `libm` via `MathMode::Native`). Verified across 34 golden SHA-256 pins, 17 real-world upstream integrations, and extensive deterministic multi-hour gameplay simulations. See [Determinism & Cross-Engine Suite](docs/determinism.md).
- **Safe**: Strict `#![forbid(unsafe_code)]` policy without compromises. Zero tolerance for safety, resource-exhaustion, or corruption bugs; aggressively fuzzed and mutation-tested.
- **Resource-bounded**: VM instructions, stdlib operations, allocations, compiler tokens, and incremental GC steps are pre-charged in fuel and tracked memory before the work runs; crossing fuel, memory, or source budgets stops execution immediately with an uncatchable `Error::Limit`. Structural bounds (call depth, syntax/pattern recursion, string length) raise catchable Lua errors.
- **Sandboxed**: Zero ambient authority & hash-flood resistance. No `io`, `os`, `string.dump`, or bytecode loading. `require`, `loadfile`, and `dofile` accept validated `ModuleName` identifiers routed strictly through the host's `Loader` (or confined `FolderLoader` under default feature `fs`). Table keys and interned strings use host-keyed SipHash-1-3 so untrusted inputs cannot force hash collisions.
- **Fast**: The fastest IEEE-754 deterministic and full-sandbox (`11/11`) Lua interpreter tested on `matrix9`, landing within 4% of PUC-Rio C Lua 5.1.5. See [Benchmarks](docs/benchmarks.md).
- **Small & auditable**: ~30k LoC (`30,199` lines) with **zero** runtime dependencies, making `luagee` tiny and straightforward to audit.
- **Complete Lua 5.1 + LuaJIT 2.1 dialect**: Full support for Lua 5.1 plus LuaJIT 2.1 extensions (`goto`, `bit`, `string.buffer`, `utf8`, `newproxy`, ephemeron weak tables, `__gc`, yielding across metamethods/`pcall`/`xpcall`/`table.sort`/`string.gsub`). See [Features & non-goals](docs/features.md).
- **Portable targets**: Native (`Send`) + `wasm32-unknown-unknown` + `wasm32-wasip1`.
- **Three first-class embedding interfaces**: Native Rust ([`luagee`](docs/embedding.md)), `mlua`-compatible Rust ([`luagee_mlua`](crates/luagee_mlua/README.md)), and Lua 5.1 C API ([`luagee_capi`](crates/luagee_capi/README.md)).

## Performance & Determinism Comparison

Measured on an isolated CCD1 core (AMD Ryzen 9 9950X3D, pinned CPU 8, `rustc 1.99.1 --release`, alternating interleaved medians of 9 runs, 192/192 exact checksum matches across 22 configurations of 16 runtimes) over all 9 `matrix9` workloads (`fib_rec`, `arith_loop`, `table_array`, `table_hash_str`, `table_sparse_next`, `alloc_gc_churn`, `string_ops`, `host_tick_callbacks`, `cold_compile`), a **9-test cross-engine determinism suite** (5 ASLR processes + source audit for portable math/PRNG/hashing), and an **11-test hostile-input containment suite**.

Multiplier is `luagee / runtime` geometric mean over `matrix9` (values `> x1.00` are faster than `luagee`; `< x1.00` are slower).

| Runtime | `matrix9` vs `luagee` | Determinism (9-test) | Containment (11-test) | Factual comparison vs `luagee` |
| --- | ---: | :---: | :---: | --- |
| **`LuaJIT 2.1` (JIT)** *(C/asm)* | **x2.84 faster** | 3/9 | 7/11 | Native tracing JIT, much faster peak speed; non-deterministic (`libm`, addresses, `pairs()`), active traces escape hook. |
| **`moo` `1.4.0`** *(C++, sandbox / default)* | **x1.57** / x1.36 faster, 8/9 | 6/9 | 10/11 | Deterministic C++ Luau `0.741` fork with Q48.16 fixed-point numbers (no floats; `arith_loop` saturates at `2^47`), safepoint interrupts, unkeyed hash, `pcall` catches OOM, no `__gc`. |
| **`LuaJIT 2.1` (`-joff`)** *(C/asm)* | **x1.53 faster** | 4/9 | 8/11 | Hand-tuned assembly interpreter; native FFI, host `libm`, address leaks, `pcall` catches hook error. |
| **`luars` `0.26.3`** *(sandbox / default)* | **x1.25 faster** | 5/9 · 2/9 | 10/11 · 3/11 | Faster Lua 5.5 Rust VM; `208` `unsafe` blocks, 9 deps, host `libm`, pointer leaks, ReDoS uncapped. |
| **`Luau` `0.748`** *(sandbox / default)* | **x1.12** / x1.06 faster | 1/9 | 10/11 | C++ VM with gradual typing; host `libm`, clocks, address formatting, `pcall` catches OOM, no `__gc`. |
| **`PUC-Rio Lua 5.1.5`** *(C)* | **x1.04 faster** | 3/9 | 8/11 | Reference C interpreter (`luagee` beats it on 4/9 workloads); host `libm`/`rand()`, addresses, catchable limits. |
| **`luagee`** *(Rust, `forbid(unsafe)`, 0 deps)* | **x1.00 (baseline)** | **9/9** | **11/11** | **Only runtime passing 9/9 determinism + 11/11 containment with 0 `unsafe`, 0 runtime deps, and IEEE-754 portable math.** |
| **`remedy-lua` `0.4.1`** *(Rust, `deny(unsafe)`)* | x1.03 slower | 3/9 | 10/11 | Lua 5.4 superset with async host API & 0 deps (`x1.04` faster on 8 pure-Lua); host `libm`, clocks, seed-dependent `pairs()`, no `__gc`. |
| **`dellingr` `0.8.0`** *(Rust)* | x1.08 slower | 6/9 | 4/11 | Portable CORE-MATH & optional save-state; `15` `unsafe`, 6 deps, no heap cap, fixed hash, hangs `while true`, no `pcall`/coroutines/`__gc`. |
| **`rilua` `0.1.30`** *(Rust)* | x1.89 slower | 6/9 | 6/11 | PUC 5.1.1 binary-chunk compatibility, 0 deps; `89` `unsafe`, host `libm`, default `io`/`os`, unkeyed hash, catchable limits. |
| **`omnilua` `0.7.6`** *(strict / `5.1`)* | x2.00 / x1.44 slower | 4/9 · 2/9 | **11/11** · 3/11 | Selectable Lua 5.1–5.5 dialects, full `11/11` in strict mode; 7 deps, host `libm`, pointer leaks, clocks in strict mode, x2 slower. |
| **`moonseed` `0.2.0`** *(Rust, `forbid(unsafe)`)* | x2.36 slower | 8/9 | **11/11** | Safe Lua 5.4 with portable math & VM checkpoint/restore; unkeyed table hash (fails hash-DoS decoupling), x2.36 slower. |
| **`piccolo` `0.3.3`** *(Rust)* | x3.10 slower, 8/9 | 2/9 | 3/11 | Stackless resumable VM; `18` `unsafe`, 24 deps, no heap cap, omits `string.find`/`gsub`/`rep`, no weak tables/`__gc`. |
| **`Zenroom` `5.38.1`** *(C, capped / default)* | x3.14 slower, 8/9 | 3/9 · 1/9 | 8/11 · 5/11 | AGPL-3.0 crypto VM embedding Lua 5.4 (`LUA_32BITS=1`, 32-bit float); host `libm`, `%p` leaks, default `os`/`io`, no Lua fuel/heap cap out of the box, ~5 ms VM init. |
| **`lunita` `0.1.3`** *(Rust)* | x4.28 slower | 6/9 | 10/11 | Stackless hardened `piccolo` fork with keyed ordered tables; `17` `unsafe`, 16 deps, host `libm`, pointer leaks, no `__gc`, x4.28 slower. |
| **`rustia` `0.2`** *(Rust, `forbid(unsafe)`)* | x7.50 slower, 8/9 | 7/9 | 9/11 | Safe deterministic Luau interpreter (`libm`, hot reload, 21 deps); unkeyed hash, `string.find` omits captures, ReDoS uncapped, `pcall` catches OOM, no `__gc`. |
| **`slew` `0.2.0`** *(Rust)* | x7.53 slower | 8/9 | 7/11 | Safe fuel-suspendable Lua 5.4 with keyed ordered maps & `__gc`; host `libm`, ReDoS/depth gaps, x7.53 slower. |

Full per-workload tables, methodology, per-tick tail-latency percentiles (`bench_latency`), and source citations are in [docs/benchmarks.md](docs/benchmarks.md) and [docs/determinism.md](docs/determinism.md#cross-engine-determinism-comparison-9-test-suite).

### Where `luagee` Wins — and Where It Doesn't

- **Stronger by facts:**
  - **Unmatched determinism + containment + safety combination:** the only tested runtime scoring **9/9** on the determinism suite and **11/11** on hostile-input containment simultaneously, under `#![forbid(unsafe_code)]` and **0** runtime dependencies.
  - **Fastest IEEE-754 deterministic & full-sandbox (`11/11`) interpreter:** faster on `matrix9` than `remedy-lua` (`x1.03`), `dellingr` (`x1.08`), `omnilua strict` (`x2.00`), `moonseed` (`x2.36`), `Zenroom` (`x3.14`), `lunita` (`x4.28`), `rustia` (`x7.50`), and `slew` (`x7.53`), while running within **3.7%** of C **PUC-Rio Lua 5.1.5** (beating it on 4/9 workloads) and **5.9%–11.6%** of C++ **Luau** (beating it on 5/9 workloads).
  - **Tight memory footprint & broad embedding:** lowest peak RSS on the 4 MiB tracked-limit probe (`7.4 MiB` vs `8.7–20.1 MiB` for capped peers including `moo`, `rustia`, and `zenroom_capped`, and `130–240 MiB` uncapped), full native + `wasm32` support, and Rust / `mlua` / Lua 5.1 C-API interfaces out of the box.
- **Weaker by facts:**
  - **Interpreter-only & IEEE-754 ceiling:** `LuaJIT 2.1 (JIT)` is **x2.84 faster** (`x3.21` on pure Lua), C++ `moo 1.4.0` (Q48.16 fixed-point Luau fork) is **x1.36–x1.57 faster** on the 8/9 workloads it supports, `LuaJIT (-joff)` assembly is **x1.53 faster**, `luars` (`208` `unsafe`, Lua 5.5) is **x1.25 faster**, C++ `Luau` is **x1.06–x1.12 faster**, and C `PUC-Rio Lua 5.1.5` is **x1.04 faster**.
  - **Lua 5.1 + LuaJIT 2.1 dialect only:** no Lua 5.3/5.4/5.5 syntax (`64-bit integer` subtype, `//`, `& | ~ << >>`, `<const>`/`<close>`, `_ENV`) provided by `omnilua`, `moonseed`, `remedy-lua`, `luars`, `Zenroom`, or `slew`, and no Luau gradual typing or fixed-point `vec3`/`quat`/`transform` primitives (`Luau`, `moo`, `rustia`).
  - **No built-in VM checkpointing or async-first host suspension:** `moonseed` and `dellingr` include VM save-state serialization, and `piccolo`/`lunita`/`remedy-lua`/`slew` target stackless or `async` host suspension (`luagee` yields Lua coroutines across VM/stdlib frames, not across Rust/C host callbacks).
  - **No ambient OS/FFI/bytecode loading:** intentionally excludes `io`, `os`, `ffi`, `string.dump`, and binary chunk loading (unlike general-purpose C Lua, LuaJIT, or `rilua`).

## Verification, Fuzzing, Determinism & Real-World Suites

Correctness and containment are continuously enforced across unit tests, upstream conformance suites, adversarial stress scripts, differential fuzzing, WebAssembly, C ABI verification, mutation testing, and 17 real-world upstream Lua codebases:

- **Conformance & hostile-sandbox gate (`tools/gate.sh`):** **558** Rust tests (`0` ignored) covering PUC-Rio Lua 5.1, LuaJIT-test-cleanup, Lua 5.1-compatible Luau conformance, **93** LuaJIT-matched conformance scripts, **166** hostile sandbox scripts, `11/11` adversarial sandbox bounds, `GcStress::Incremental` and `GcStress::Full`, and 1 MiB native stack limits — plus **126 exported C-API symbols** verified under GCC and Clang (`.so` and `.a`, `-fno-exceptions` and `-fexceptions`, strict C89 headers).
- **Cross-platform determinism pins:** **34 SHA-256 pins** in [docs/determinism.md](docs/determinism.md) (golden outputs, transcripts, and verified upstream archives) verified across hash seeds A/B, GC stress modes, cross-thread `Send` migration, native `x86-64` vs `wasm32-wasip1`, GCC/Clang static and shared C builds, and reference LuaJIT `-joff` / PUC Lua 5.1.5 — plus bit-exact `MathMode::Deterministic` transcendentals pinned under `wasmtime` (`tools/wasm.sh deterministic`).
- **Differential fuzzing, WASI corpus & mutation testing:** **7 libFuzzer targets** (`differential` vs LuaJIT `-joff`, `determinism`, `parse`, `run_bytes`, `run_structured`, `stdlib`, `host_api`), **17,406 WASI fuzz corpus scripts** verified under pinned `wasmtime` (448 KiB engine stack / 512 KiB module stack), and **11,599 mutation-testing targets** (`tools/mutants.sh`, `cargo-mutants`).
- **17 real-world upstream Lua projects (`15/15` extended suites + offline harnesses, 100% bit-identical golden SHA-256):**
  **Factorio** (131K+ LOC data-stage), **Forged Alliance Forever (FAF)**, **Valkey** (`scripting.tcl`, 178 cases / 579 runs), **KiviDB** (parallel `Send` scripts), **OpenRA**, **Aergo**, **Luanti (Minetest)** (137 specs), **Recoil (Spring RTS)**, **mpv**, **LibDeflate** (outputs independently decoded by Python `zlib`), **Fennel**, **mlcache**, **Jumper**, **Teal**, **inspect**, **AwesomeWM**, and **Bevy Mod Scripting** (50 upstream Lua scripts + multi-script `Send` ECS).
- **Full benchmark platform:** **20** micro kernels, **9**-workload multi-engine matrix (`matrix9`), **8** per-tick tail-latency workloads (`bench_latency`: p50/p95/p99/p99.9/max µs), **3** host-boundary benchmarks (`capi`, `rust_callback`, `rust_objects`), and real-world macro suites (`Factorio`, `FAF`, `KiviDB`, `Valkey`, `Bevy`, plus Wave-2 profiles).

## Workspace Crates

| Crate | Interface | Safety | Targets & MSRV | Docs |
|---|---|---|---|---|
| `luagee` | Native Rust VM, host callbacks, typed userdata, `Loader` | `#![forbid(unsafe_code)]`, 0 runtime deps | Native + `wasm32`, Rust 1.85 | [Embedding guide](docs/embedding.md) |
| `luagee_mlua` | `mlua` 0.10–0.12 compatible `Send + Sync` facade | `#![forbid(unsafe_code)]`, 0 external deps | Native + `wasm32`, Rust 1.85 | [crates/luagee_mlua/README.md](crates/luagee_mlua/README.md) |
| `luagee_capi` | Lua 5.1 C API (`cdylib` + `staticlib` + `rlib`), 126 exported symbols | FFI isolated in `luagee_capi`; `luagee` stays safe | Native C89/C11, Rust 1.88 + C compiler | [crates/luagee_capi/README.md](crates/luagee_capi/README.md) |

---

## Quick Start

Add `luagee` with `cargo add luagee` (MSRV: Rust 1.85 for `luagee` and `luagee_mlua`; Rust 1.88 + C89 compiler for `luagee_capi`):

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

MIT, see [LICENSE](LICENSE).
