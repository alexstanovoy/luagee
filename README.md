# luagee

**A strictly safe, auditable, fast, deterministic, fuel-metered, sandboxed Lua 5.1 + LuaJIT 2.1 interpreter in zero-dependency Rust.**

- `#![forbid(unsafe_code)]` core · **~30k LoC** (`30,199` lines) · **0** external runtime dependencies
- Pure bytecode interpreter — no JIT, no AOT, no C toolchain required for Rust builds
- Native (`Send`) + `wasm32-unknown-unknown` + `wasm32-wasip1`
- Three first-class embedding interfaces: native Rust ([`luagee`](docs/embedding.md)), `mlua`-compatible Rust ([`luagee_mlua`](crates/luagee_mlua/README.md)), and Lua 5.1 C API ([`luagee_capi`](crates/luagee_capi/README.md))

---

## Why `luagee`

- **Hard, uncatchable resource bounds.** Every VM instruction, stdlib operation, allocation, compile token, and incremental GC step is pre-charged in fuel before the work runs. Memory is capped by the interpreter's own platform-independent byte accounting, not the OS allocator. Crossing fuel (`fuel_per_call`, `fuel_per_tick`), memory, or source budgets stops execution immediately with an uncatchable `Error::Limit` — `pcall` and `xpcall` cannot catch or retry past it. String length, Lua call depth, native recursion depth (200 levels), syntax depth, and pattern depth raise catchable Lua errors, and bounded Rust recursion stays inside a 1 MiB native stack and a 448 KiB WASI stack.
- **Zero ambient authority & hash-flood resistance.** No `io`, `os`, `ffi`, `jit`, `string.dump`, or bytecode loading (`\x1bLua` chunks are rejected). `require`, `loadfile`, and `dofile` accept validated `ModuleName` identifiers routed strictly through the host's `Loader` (or confined `FolderLoader` under default feature `fs`). Table keys and interned strings use host-keyed SipHash-1-3 so untrusted inputs cannot force hash collisions.
- **Bit-exact determinism by default.** Outputs, errors, tracebacks, `%p`/`tostring` identities, insertion-ordered `pairs()`, `math.random` (xoshiro256\*\*), fuel spent, and memory counted depend strictly on source text, host calls, `Limits`, `Keys::random`, and crate version — never on `Keys::hash`, host addresses, clocks, threads, or allocator behavior. `MathMode::Deterministic` is the default, giving bit-identical IEEE 754 binary64 transcendentals across native and WebAssembly (`MathMode::Native` is opt-in).
- **Complete Lua 5.1 + LuaJIT 2.1 dialect.** Supports `goto`, `bit`, `string.buffer` (`lj_serialize` wire format), Lua 5.3 `utf8`, `table.new`/`clear`/`move`/`nkeys`/`isempty`/`isarray`/`clone`, `newproxy`, function environments (`setfenv`/`getfenv`/`module`), deterministic weak tables with Lua 5.2+ ephemeron semantics, reverse-creation-order userdata `__gc` finalizers under fuel and memory bounds, and coroutine yielding across metamethods, `pcall`/`xpcall`, `tostring`, `table.foreach`/`foreachi`/`move`/`sort`, and `string.gsub`.
- **Auditable, fast pure-Rust VM.** 16-byte `SlotVal` registers, 8-byte bytecode `Op`s, polymorphic inline caches for globals/fields/1-hop `__index`, precompiled pattern charsets, live-object GC pacing, and `clippy::float_arithmetic = "deny"` outside the `number` module.

---

## Performance & Sandbox Trade-Offs

Most Lua runtimes force a trade-off between execution speed and complete hostile-input containment. `luagee` delivers C-Lua-class pure-interpreter performance alongside a `11/11` adversarial sandbox, bit-exact determinism, zero `unsafe`, and zero runtime dependencies.

### Broad Cross-Engine Snapshot (11 Engines, 16 Configurations)

Single-threaded 9-workload geometric mean relative to C PUC-Rio Lua 5.1.5 (lower is faster) and 11-test external adversarial sandbox stress score from the pinned `f35af37` cross-engine harness (`docs/benchmarks.md`):

| Engine | Class | 9-Workload Geomean vs C Lua 5.1 (`f35af37` run) | External Sandbox Stress (11 Tests) | Notes |
|---|---|---:|---:|---|
| **LuaJIT 2.1 (JIT)** | C + tracing JIT | `0.19×` | — | Unsandboxed reference |
| **LuaJIT 2.1 (`-joff`)** | C + asm interpreter | `0.42×` | — | Unsandboxed reference |
| **`luars`** (default / `execute_sandboxed`) | Rust | `0.64×` | `3/11` / `9/11` | Default aborts/hangs; `execute_sandboxed` hangs ReDoS, poisons on deep recursion |
| **`remedy-lua`** | Rust | `0.91×` | `10/11` | Unbounded syntax nesting (5,000 parens) |
| **`dellingr`** (`v0.7.1`, costing on / off) | Rust | `0.94×` / `0.96×` | `4/7` | Hangs infinite loop, aborts on table bomb, no memory cap |
| **PUC-Rio Lua 5.1.5** (`c_lua51`) | C interpreter | `1.00×` | — | Reference C interpreter |
| **`luagee` (`f35af37`)** | **Safe Rust, 0 deps** | **`1.15×`** *(see `d490f9d` below)* | **`11/11`** | **Fastest `11/11` sandbox; `#![forbid(unsafe_code)]`; bit-exact deterministic** |
| **`omnilua`** (5.1 / 5.4 / `strict`) | Rust | `1.33×` / `1.35×` / `1.91×` | `11/11` | Full sandbox under strict config |
| **`rilua`** | Rust | `1.77×` | — | Pure Rust Lua 5.1 port |
| **`moonseed`** | Rust | `2.01×` | `11/11` | `MemoryErrorPolicy::Terminal` |
| **`piccolo`** | Rust | `2.90×` *(8/9)* | `7/9` | Omits `string.find` / `string.rep` |
| **`lunita`** | Rust | `3.59×` | `10/11` | Hardened `piccolo` fork |

### Current `luagee` Speed, Tail Latency & Footprint (`d490f9d`, Idle CPU 2)

After the `991210e → d490f9d` pure-Rust VM, table, closure, pattern, and GC optimization passes (verified on pinned idle CPU 2, alternating interleaved medians of 9 runs — separate from the `f35af37` table above):

- **On par with C PUC-Rio Lua 5.1.5:** **`1.065×`** geomean across the 8 pure-Lua `matrix9` workloads (`1.326×` faster than `991210e`), beating C Lua 5.1 on `table_array`, `table_hash_str`, `alloc_gc_churn`, and the 5-kernel `tools/bench/dellingr/*` set (**`0.913×`**, `1.10×` faster than C Lua 5.1).
- **Ahead of both sandboxed and faster-tier Rust interpreters on `matrix9`:** faster than every other `11/11` sandbox-complete Rust engine, and **`0.884×`** (`1.13×` faster on landed `98cb0e5`/`d490f9d`; `0.859×` on `f604d5d`) against `dellingr v0.8.0` while keeping all `11/11` hostile sandbox bounds enabled.
- **Broad suite gains:** **`1.403×`** geomean speedup across all 20 `tools/bench` micro kernels, **`2.106×`** on the 5 `tools/bench/dellingr/*` kernels (`same_obj_read` beats both PUC Lua 5.1.5 by `3.34×` and LuaJIT `-joff` by `1.10×`), and **`1.08×–1.24×`** faster Rust host-boundary calls (`bench_host`).
- **Predictable per-tick tail latency & low RSS:** `bench_latency` cuts p99 latency by **26%** on recursive calls, **21%** on GC churn (`191.8 → 151.6 µs`), and **17–23%** on object dispatch; live-object GC pacing cuts closure-churn peak RSS **58×** (`236.3 → 4.1 MiB`) and Fennel retained VM memory **5.0×** (`61.0 → 12.1 MB` at `d490f9d`).

See [docs/benchmarks.md](docs/benchmarks.md) for full tables, methodology, and per-tick latency percentiles.

---

## Verification, Fuzzing, Determinism & Real-World Suites

Correctness and containment are continuously enforced across unit tests, upstream conformance suites, adversarial stress scripts, differential fuzzing, WebAssembly, C ABI verification, mutation testing, and 17 real-world upstream Lua codebases:

- **Conformance & hostile-sandbox gate (`tools/gate.sh`):** **558** Rust tests (`0` ignored) covering PUC-Rio Lua 5.1, LuaJIT-test-cleanup, Lua 5.1-compatible Luau conformance, **93** LuaJIT-matched conformance scripts, **166** hostile sandbox scripts, `11/11` adversarial sandbox bounds, `GcStress::Incremental` and `GcStress::Full`, and 1 MiB native stack limits — plus **126 exported C-API symbols** verified under GCC and Clang (`.so` and `.a`, `-fno-exceptions` and `-fexceptions`, strict C89 headers).
- **Cross-platform determinism pins:** **34 SHA-256 pins** in [docs/determinism_pins.md](docs/determinism_pins.md) (golden outputs, transcripts, and verified upstream archives) verified across hash seeds A/B, GC stress modes, cross-thread `Send` migration, native `x86-64` vs `wasm32-wasip1`, GCC/Clang static and shared C builds, and reference LuaJIT `-joff` / PUC Lua 5.1.5 — plus bit-exact `MathMode::Deterministic` transcendentals pinned under `wasmtime` (`tools/wasm.sh deterministic`).
- **Differential fuzzing, WASI corpus & mutation testing:** **7 libFuzzer targets** (`differential` vs LuaJIT `-joff`, `determinism`, `parse`, `run_bytes`, `run_structured`, `stdlib`, `host_api`), **17,406 WASI fuzz corpus scripts** verified under pinned `wasmtime` (448 KiB engine stack / 512 KiB module stack), and **11,599 mutation-testing targets** (`tools/mutants.sh`, `cargo-mutants`).
- **17 real-world upstream Lua projects (`15/15` extended suites + offline harnesses, 100% bit-identical golden SHA-256):**
  **Factorio** (131K+ LOC data-stage), **Forged Alliance Forever (FAF)**, **Valkey** (`scripting.tcl`, 178 cases / 579 runs), **KiviDB** (parallel `Send` scripts), **OpenRA**, **Aergo**, **Luanti (Minetest)** (137 specs), **Recoil (Spring RTS)**, **mpv**, **LibDeflate** (outputs independently decoded by Python `zlib`), **Fennel**, **mlcache**, **Jumper**, **Teal**, **inspect**, **AwesomeWM**, and **Bevy Mod Scripting** (50 upstream Lua scripts + multi-script `Send` ECS).
- **Full benchmark platform:** **20** micro kernels, **9**-workload multi-engine matrix (`matrix9`), **8** per-tick tail-latency workloads (`bench_latency`: p50/p95/p99/p99.9/max µs), **3** host-boundary benchmarks (`capi`, `rust_callback`, `rust_objects`), and real-world macro suites (`Factorio`, `FAF`, `KiviDB`, `Valkey`, `Bevy`, plus Wave-2 profiles).

---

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

---

## Development & Documentation

- Fast check loop: `tools/precheck.sh` or `cargo test --profile test-release --all-features`
- Full merge gate: `tools/gate.sh` (lints, 558 tests, `wasm32` build & audit, C-API GCC test, 7-target fuzz smoke, WASI corpus, `cargo deny`, `cargo fmt`)
- Extended real-world suites (15/15): `tools/extended_suites.sh all`
- Mutation testing: `tools/mutants.sh check` / `diff` / `critical` / `all`
- Wasm build: `cargo build --release -p luagee -p luagee_mlua --no-default-features --target wasm32-unknown-unknown`

Documentation index:
[Guarantees](docs/guarantees.md) ·
[Embedding](docs/embedding.md) ·
[Language differences](docs/differences.md) ·
[Benchmarks](docs/benchmarks.md) ·
[Historical baseline](docs/bench_baseline.md) ·
[Determinism pins](docs/determinism_pins.md) ·
[Fuel & memory audit](docs/fuel_audit.md) ·
[Arena reservations](docs/table_allocation.md) ·
[Development](docs/development.md) ·
[Benchmark tooling](tools/bench/README.md)

## License

MIT, see [LICENSE](LICENSE).
