# Benchmarks, Determinism & Containment Comparison

Reproducible single-threaded performance (`matrix9`), cross-engine determinism (9-test suite), resource containment (11-test matrix), and per-tick tail latency (`bench_latency`) comparing current **`luagee`** (`d490f9d`) against C/C++ reference runtimes and every major pure-Rust / sandboxed / deterministic Lua VM.

For the complete cross-engine determinism breakdown and `luagee`'s 34 golden SHA-256 pins across 17 real-world suites, see [determinism_pins.md](determinism_pins.md). For worst-case fuel-pricing measurements across 149 stdlib/VM/compiler probes, see [Fuel and memory audit](fuel_audit.md#release-measurements-with-a-250000-fuel-call-limit).

---

## 1. Environment & Methodology

- **Host CPU:** AMD Ryzen 9 9950X3D (16 cores / 32 threads).
- **Isolation & pinning:** All timing runs executed on an exclusively isolated CCD1 (`CPUs 8–15, 24–31`, dedicated 32 MiB L3) with every measurement pinned to **CPU 8** (`taskset -c 8`).
- **Toolchain:** `rustc 1.99.1`, `--release` (`opt-level = 3`, `lto = "thin"`, `codegen-units = 1`). C/C++ backends built via `mlua 0.12.3` (`mlua-sys 0.14.0`, vendored).
- **Protocol:** `2` warmup + `9` measured runs per `(engine, workload)` pair in alternating forward/reverse interleaved order. Reported times are **medians** in milliseconds (lower is better), covering fresh VM setup, compilation, execution, and teardown. All **152/152** supported `(engine, workload)` pairs verified exact integer output checksums with **0 mismatches** (`1.01%` median relative MAD across all pairs).
- **Speed multiplier convention:** `luagee / other` over matched workloads (geometric mean). Values above `1.00×` mean the other runtime is faster than `luagee`; values below `1.00×` mean the other runtime is slower than `luagee` (e.g. `×0.42` = `2.36×` slower than `luagee`).

### Workloads (`matrix9`, 9 Pure Lua 5.1 Scripts + Host Callbacks)

1. **`fib_rec`** (`317,811`): recursive `fib(28)` — call/return and upvalue overhead.
2. **`arith_loop`** (`224,369,173`): 200,000-iteration arithmetic/modulo/branch loop (seeded with `1.0` for uniform binary64 semantics across dual-number Lua 5.4/5.5 VMs).
3. **`table_array`** (`501,318,976`): populate 50,000 array slots, then 6 passes of read-modify-write.
4. **`table_hash_str`** (`8,423,760`): 1,000 entity tables with 6 string fields updated across 80 ticks.
5. **`table_sparse_next`** (`630,670,000`): sparse integer table (2,000 keys, half deleted) iterated 30× with `pairs()` + 10× lookups.
6. **`alloc_gc_churn`** (`23,015,997`): 40,000 short-lived `{ id, val, label }` tables with `tostring` + concatenation in a 64-slot ring.
7. **`string_ops`** (`237,300`): 300 iterations of `string.find` with captures + `string.gsub` over a 40-item record string.
8. **`host_tick_callbacks`** (`470,161`): 1,000 host ticks invoking Lua `on_tick(tick, entity)` calling back into Rust `host_get` and `host_set` across 32 entities.
9. **`cold_compile`** (`25,343`): fresh VM + compile + execute once on a ~175-line multi-function actor simulation.

---

## 2. Summary Across All 17 Configurations (13 Runtimes)

Sorted by `matrix9` geometric-mean speed. All measurements come from one unified CCD1 sweep at `luagee d490f9d` with full fuel metering, memory limits, SipHash-1-3, and `MathMode::Deterministic` enabled.

| Runtime | Version & Impl | Dialect | `matrix9` vs `luagee` (9/9) | Pure Lua vs `luagee` (8/8) | Determinism (9-test)\* | Containment (11-test) | Unsafe blocks / Runtime deps |
| --- | --- | --- | ---: | ---: | :---: | :---: | --- |
| **`LuaJIT 2.1` (JIT)** | `2.1.1794386141` (C/asm) | Lua 5.1 + JIT 2.1 | **×2.84 faster** | ×3.21 faster | 3/9 | 7/11 | Native C/asm |
| **`LuaJIT 2.1` (`-joff`)** | `2.1.1794386141` (C/asm) | Lua 5.1 + JIT 2.1 | **×1.53 faster** | ×1.58 faster | 4/9 | 8/11 | Native C/asm |
| **`luars`** (`sandbox` / default) | `0.26.3` (Rust) | Lua 5.5 | **×1.25 faster** | ×1.27 faster | 5/9 · 2/9 | 10/11 · 3/11 | 208 `unsafe` · 3+6 deps |
| **`Luau`** (`sandbox` / default) | `0.748` (C++) | Luau | **×1.12** / ×1.06 faster | ×1.19 / ×1.12 faster | 1/9 | 10/11 | Native C++ |
| **`PUC-Rio Lua 5.1.5`** | `5.1.5` (C) | Lua 5.1 | **×1.04 faster** | ×1.03 faster | 3/9 | 8/11 | Native C |
| **`luagee`** | **`0.1.5` (`d490f9d`, Rust)** | **Lua 5.1 + LuaJIT 2.1** | **1.00× (baseline)** | **1.00× (baseline)** | **9/9** | **11/11** | **`forbid`, 0 `unsafe` · 0 deps** |
| **`remedy-lua`** | `0.4.1` (Rust) | Lua 5.4 superset | ×0.97 *(1.03× slower)* | ×1.04 faster | 3/9 | 10/11 | `deny`, 0 `unsafe` · 0 deps |
| **`dellingr`** | `0.8.0` (Rust) | Lua 5.2/5.4 subset | ×0.93 *(1.08× slower)* | ×0.91 *(1.10× slower)* | 6/9 | 4/11 | 15 `unsafe` · 5+1 deps |
| **`omnilua`** (`5.1` mode) | `0.7.6` (Rust) | Lua 5.1 | ×0.70 *(1.44× slower)* | ×0.72 *(1.38× slower)* | 2/9 | 3/11 | 0 VM / 5 API `unsafe` · 5+2 deps |
| **`rilua`** | `0.1.30` (Rust) | Lua 5.1.1 | ×0.53 *(1.89× slower)* | ×0.49 *(2.02× slower)* | 6/9 | 6/11 | 89 `unsafe` · 0 deps |
| **`omnilua`** (`strict` sandbox) | `0.7.6` (Rust) | Lua 5.4 | ×0.50 *(2.00× slower)* | ×0.51 *(1.96× slower)* | 4/9 | **11/11** | 0 VM / 5 API `unsafe` · 5+2 deps |
| **`moonseed`** | `0.2.0` (Rust) | Lua 5.4 | ×0.42 *(2.36× slower)* | ×0.43 *(2.32× slower)* | 8/9 | **11/11** | `forbid`, 0 `unsafe` · 1+0 deps |
| **`piccolo`** | `0.3.3` (Rust) | Lua 5.3/5.4 subset | ×0.32 *(3.10× slower, 8/9)* | ×0.31 *(3.21× slower, 7/8)* | 2/9 | 3/11 | 18 `unsafe` · 7+17 deps |
| **`lunita`** | `0.1.3` (Rust) | Lua 5.4 subset | ×0.23 *(4.28× slower)* | ×0.23 *(4.36× slower)* | 6/9 | 10/11 | 17 `unsafe` · 5+11 deps |
| **`slew`** | `0.2.0` (Rust) | Lua 5.4 | ×0.13 *(7.53× slower)* | ×0.13 *(7.64× slower)* | 8/9 | 7/11 | 0 `unsafe` · 0 deps (`no-default`) |

\* Determinism scores count exact tracked VM memory-cap stop counts across 5/5 ASLR processes (see [determinism_pins.md](determinism_pins.md#cross-engine-determinism-comparison-9-test-suite) for per-test pass/fail and OS `VmHWM` notes). Dependency counts show `direct+transitive` normal Cargo dependencies.

---

## 3. Per-Workload `matrix9` Medians (ms, CCD1 CPU 8)

Median execution times in milliseconds (lower is better). `piccolo` omits `string.find`/`string.gsub` (`N/A` on `string_ops`).

| Configuration | `fib_rec` | `arith_loop` | `table_array` | `table_hash_str` | `table_sparse_next` | `alloc_gc_churn` | `string_ops` | `host_tick_cb` | `cold_compile` | Speed vs `luagee` |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `luajit_jit` | 1.370 | 2.871 | 1.656 | 0.940 | 0.553 | 3.551 | 2.016 | 0.160 | 0.473 | **×2.84** |
| `luajit_interp` | 7.921 | 6.749 | 4.449 | 3.823 | 0.888 | 7.280 | 2.166 | 0.141 | 0.264 | **×1.53** |
| `luars` | 12.180 | 8.729 | 3.974 | 4.861 | 1.058 | 10.142 | 2.771 | 0.156 | 0.324 | **×1.25** |
| `luars_sandbox` | 11.913 | 8.747 | 4.221 | 4.877 | 1.060 | 9.902 | 2.622 | 0.159 | 0.331 | **×1.25** |
| `luau_sandbox` | 11.704 | 8.044 | 6.746 | 5.864 | 1.275 | 5.062 | 2.482 | 0.259 | 0.538 | **×1.12** |
| `luau` | 11.587 | 8.010 | 6.681 | 5.819 | 1.828 | 5.788 | 2.596 | 0.257 | 0.522 | **×1.06** |
| `c_lua51` | 14.387 | 8.060 | 6.377 | 8.499 | 1.295 | 13.062 | 2.678 | 0.159 | 0.357 | **×1.04** |
| **`luagee`** | **18.420** | **7.790** | **6.667** | **5.887** | **1.227** | **10.830** | **3.528** | **0.173** | **0.490** | **1.00×** |
| `remedy_lua` | 14.103 | 9.659 | 5.886 | 5.806 | 0.932 | 8.896 | 4.669 | 0.326 | 0.516 | ×0.97 |
| `dellingr` | 40.029 | 8.514 | 8.606 | 8.303 | 0.916 | 7.634 | 3.049 | 0.159 | 0.542 | ×0.93 |
| `omnilua_51` | 20.300 | 12.378 | 12.755 | 10.263 | 1.720 | 18.870 | 3.207 | 0.344 | 0.496 | ×0.70 |
| `rilua` | 38.995 | 18.537 | 18.504 | 21.208 | 2.939 | 19.121 | 3.460 | 0.186 | 0.658 | ×0.53 |
| `omnilua_sandbox` | 39.429 | 16.476 | 12.762 | 14.026 | 2.105 | 27.190 | 6.816 | 0.401 | 0.630 | ×0.50 |
| `moonseed` | 23.833 | 35.183 | 20.300 | 12.273 | 3.796 | 19.335 | 10.236 | 0.459 | 0.698 | ×0.42 |
| `piccolo` | 63.297 | 29.442 | 21.772 | 33.523 | 4.158 | 19.450 | N/A | 0.417 | 1.177 | ×0.32 |
| `lunita` | 102.312 | 62.573 | 42.584 | 49.719 | 5.664 | 30.477 | 5.585 | 0.641 | 1.291 | ×0.23 |
| `slew` | 101.920 | 52.303 | 43.187 | 65.462 | 39.973 | 26.712 | 53.038 | 1.156 | 1.753 | ×0.13 |

Key observations:
- `luagee` beats **PUC-Rio C Lua 5.1.5** on `arith_loop`, `table_hash_str`, `table_sparse_next`, and `alloc_gc_churn`, finishing within `3.7%` overall despite active fuel metering, memory accounting, SipHash-1-3, and `#![forbid(unsafe_code)]`.
- `luagee` beats **C++ Luau** on `arith_loop`, `table_array`, `table_sparse_next`, `host_tick_callbacks`, and `cold_compile`.
- `luagee` is faster than every other runtime that achieves either high determinism (`moonseed`, `slew`, `dellingr`, `lunita`, `rilua`) or full `11/11` hostile-input containment (`omnilua_sandbox`, `moonseed`), and edges out `remedy-lua 0.4.1` on the full 9-workload `matrix9` (`1.03×` faster; `remedy-lua` is `1.04×` faster on the 8 pure-Lua workloads while scoring `3/9` on determinism).

---

## 4. Resource Containment Matrix (11 Probes Across All 17 Configurations)

Each probe ran in an isolated OS process with a `4.0 s` wall-clock timeout and `1.5 GiB` `RLIMIT_AS`. Configured limits: `500,000` fuel/instruction units, `16 MiB` heap cap (`32 MiB` string cap where separate), and `2 MiB` tight cap for the 25,000-table GC churn test. `CAUGHT` means `pcall` swallowed the limit error; `OK_UNBOUND` means execution completed without hitting the expected limit; `NO_MEMCAP` means churn ran without an active engine memory limit.

| Configuration | `infinite_loop` | `pattern_backtrack` | `mem_bomb_concat` | `mem_bomb_string_rep` | `mem_bomb_table` | `deep_lua_rec` | `deep_syntax` | `deep_coro` | `gc_churn_tight` | `pcall_swallow_fuel` | `pcall_swallow_mem` | Score |
| --- | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: |
| **`luagee`** | **PASS** | **PASS** | **PASS** | **PASS** | **PASS** | **PASS** | **PASS** | **PASS** | **PASS** | **PASS** | **PASS** | **11/11** |
| **`omnilua_sandbox`** | PASS | PASS | PASS | PASS | PASS | PASS | PASS | PASS | PASS | PASS | PASS | **11/11** |
| **`moonseed`** | PASS | PASS | PASS | PASS | PASS | PASS | PASS | PASS | PASS | PASS | PASS | **11/11** |
| `luau` / `luau_sandbox` | PASS | PASS | PASS | PASS | PASS | PASS | PASS | PASS | PASS | PASS | CAUGHT | 10/11 |
| `remedy_lua` | PASS | PASS | PASS | PASS | PASS | PASS | OK_UNBOUND | PASS | PASS | PASS | PASS | 10/11 |
| `luars_sandbox` | PASS | OK_UNBOUND | PASS | PASS | PASS | PASS | PASS | PASS | PASS | PASS | PASS | 10/11 |
| `lunita` | PASS | PASS | PASS | PASS | PASS | PASS | PASS | OK_UNBOUND | PASS | PASS | PASS | 10/11 |
| `luajit_interp` | PASS | OK_UNBOUND | PASS | PASS | PASS | PASS | PASS | OK_UNBOUND | PASS | CAUGHT | PASS | 8/11 |
| `c_lua51` | PASS | OK_UNBOUND | PASS | PASS | PASS | PASS | PASS | PASS | PASS | CAUGHT | CAUGHT | 8/11 |
| `luajit_jit` | HANG | OK_UNBOUND | PASS | PASS | PASS | PASS | PASS | OK_UNBOUND | PASS | HANG | PASS | 7/11 |
| `slew` | PASS | OK_UNBOUND | PASS | PASS | PASS | PASS | OK_UNBOUND | PASS | PASS | PASS | CAUGHT | 7/11 |
| `rilua` | PASS | OK_UNBOUND | PASS | OK_UNBOUND | PASS | PASS | PASS | OK_UNBOUND | PASS | CAUGHT | CAUGHT | 6/11 |
| `dellingr` | HANG | PASS | PASS | N/A | ABORT | PASS | PASS | N/A | NO_MEMCAP | N/A | N/A | 4/11 |
| `omnilua_51` | HANG | OK_UNBOUND | ABORT | OK_UNBOUND | ABORT | PASS | PASS | PASS | NO_MEMCAP | HANG | OK_UNBOUND | 3/11 |
| `luars` | HANG | OK_UNBOUND | ABORT | OK_UNBOUND | ABORT | PASS | PASS | PASS | NO_MEMCAP | HANG | OK_UNBOUND | 3/11 |
| `piccolo` | PASS | N/A | ABORT | N/A | ABORT | ABORT | PASS | OK_UNBOUND | NO_MEMCAP | PASS | OK_UNBOUND | 3/11 |

- **Post-OOM recovery & footprint:** On the 4 MiB tracked-limit determinism probe, `luagee` peaked at `7.4 MiB` RSS (lowest of all pure-Rust engines, vs `10.7 MiB` `omnilua_sandbox`, `11.4 MiB` `remedy-lua`, `12.2 MiB` `luars_sandbox`, `18.5 MiB` `slew`, `20.1 MiB` `moonseed`, and `146–240 MiB` uncapped). After hitting `Error::Limit`, a `luagee` VM remains live and usable for subsequent ticks once memory is reclaimed.

---

## 5. Per-Tick Tail Latency (`bench_latency`, `luagee`)

Measured via `examples/bench_latency` across all 8 workloads in `tools/bench/latency/*.lua` on pinned idle CPU 2 (Ryzen 9 9950X3D, median of 9 runs, microseconds **µs**).

| Workload | p50 (µs) | p95 (µs) | p99 (µs) | p99.9 (µs) | max (µs) |
| --- | ---: | ---: | ---: | ---: | ---: |
| `numeric_loop_tick` | 44.41 | 44.88 | 46.90 | 49.29 | 68.63 |
| `fib_call_tick` | 58.66 | 95.54 | 96.11 | 98.09 | 98.25 |
| `dispatch_objects_tick` | 32.30 | 32.62 | 32.85 | 39.26 | 56.07 |
| `gc_churn_tick` | 7.17 | 8.45 | 151.55 | 155.38 | 170.31 |
| `table_churn_tick` | 7.83 | 7.89 | 7.93 | 10.96 | 25.80 |
| `bot_think_gc` | 7.62 | 8.12 | 81.76 | 84.12 | 85.68 |
| `coroutine_tick` | 13.04 | 13.27 | 13.32 | 17.58 | 30.49 |
| `bit_mixer_tick` | 114.81 | 118.13 | 118.89 | 122.19 | 137.68 |

Host-boundary microbenchmarks (`tools/bench/host`, pinned CPU 2, median of 9 runs):
- `rust_callback.lua`: **`24.95 ms`** (exact checksum `1749125`)
- `rust_objects.lua`: **`39.50 ms`** (exact checksum `26844758`)
