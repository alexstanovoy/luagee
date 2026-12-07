# Benchmarks, Determinism & Containment Comparison

Reproducible single-threaded performance (`matrix9`, `AWFY`, `Luau`, and `Luau micro`), cross-engine determinism (9-test suite), resource containment (11-test matrix), and per-tick tail latency (`bench_latency`) comparing **`luagee` `1.0.1`** against C/C++ reference runtimes and every major pure-Rust / sandboxed / deterministic Lua VM.

For the complete cross-engine determinism breakdown and `luagee`'s 34 golden SHA-256 pins across 17 real-world suites, see [determinism.md](determinism.md). For worst-case fuel-pricing measurements across 149 stdlib/VM/compiler probes, see [Fuel and memory accounting](fuel.md#release-measurements-with-a-250000-fuel-call-limit).

## 1. Environment & Methodology

- **Host CPU**: AMD Ryzen 9 9950X3D (16 cores / 32 threads).
- **Isolation & pinning**: All timing runs executed on an exclusively isolated CCD1 (`CPUs 8–15, 24–31`, dedicated 32 MiB L3) with every measurement pinned to **CPU 8** (`taskset -c 8`).
- **Toolchain**: `rustc 1.99.1`, `--release` (`opt-level = 3`, `lto = "thin"`, `codegen-units = 1`). C/C++ backends (`LuaJIT`, `Luau`, `PUC-Rio Lua 5.1.5`) built via `mlua 0.12.3` (`mlua-sys 0.14.0`, vendored); `moo v1.4.0` built natively with CMake `Release` (`-O3 -ffp-contract=off`); `Zenroom v5.38.1` built natively with `RELEASE=1` (`-O3`).
- **Protocol**: `2` warmup + `9` measured runs per `(engine, workload)` pair in alternating forward/reverse interleaved order. Reported times are **medians** in milliseconds (lower is better), covering fresh VM setup, compilation, execution, and teardown. The original 17 configurations ran in one CCD1 sweep at `luagee d490f9d`; the 5 added configurations (`moo`, `moo_sandbox`, `rustia`, `zenroom`, `zenroom_capped`) ran on the same isolated CCD1 CPU 8 against the same `d490f9d` `luagee` baseline (interleaved with a live `luagee` anchor confirming `x1.03` geomean parity, within 1%–3% on core workloads). All **192/192** supported `(engine, workload)` pairs verified exact integer output checksums with **0 mismatches**.

### Workloads (`matrix9`, 9 Pure Lua 5.1 Scripts + Host Callbacks)

1. **`fib_rec`** (`317,811`): recursive `fib(28)` — call/return and upvalue overhead.
2. **`arith_loop`** (`224,369,173`): 200,000-iteration arithmetic/modulo/branch loop (seeded with `1.0` for uniform binary64 semantics across dual-number Lua 5.4/5.5 VMs).
3. **`table_array`** (`501,318,976`): populate 50,000 array slots, then 6 passes of read-modify-write.
4. **`table_hash_str`** (`8,423,760`): 1,000 entity tables with 6 string fields updated across 80 ticks.
5. **`table_sparse_next`** (`630,670,000`): sparse integer table (2,000 keys, half deleted) iterated x30 with `pairs()` + x10 lookups.
6. **`alloc_gc_churn`** (`23,015,997`): 40,000 short-lived `{ id, val, label }` tables with `tostring` + concatenation in a 64-slot ring.
7. **`string_ops`** (`237,300`): 300 iterations of `string.find` with captures + `string.gsub` over a 40-item record string.
8. **`host_tick_callbacks`** (`470,161`): 1,000 host ticks invoking Lua `on_tick(tick, entity)` calling back into Rust `host_get` and `host_set` across 32 entities.
9. **`cold_compile`** (`25,343`): fresh VM + compile + execute once on a ~175-line multi-function actor simulation.

## 2. Summary Across All 22 Configurations (16 Runtimes, 4 Suites / 98 Workloads)

Sorted descending by **Overall** (equal-weighted 4-suite geometric mean of `luagee / runtime` across `matrix9`, `AWFY`, `Luau`, and `Luau micro`; `> x1.00` faster than `luagee`, `< x1.00` slower). `AWFY` (14), `Luau` (33), and `Luau micro` (42) were measured in the same CCD1 session against `luagee 1.0.1` (`ad45ed8` / `68b47fe`, full fuel metering, memory limits, SipHash-1-3, and default `MathMode::Deterministic`); `matrix9` (9) was measured on the same isolated CPU 8 against `luagee 1.0.0` (`d490f9d`).

| Runtime | Version & Impl | Dialect | Determinism (9)\* | Containment (11) | Overall (4-suite) | `matrix9` (9) | `AWFY` (14) | `Luau` (33) | `Luau micro` (42) | Unsafe blocks / Runtime deps |
| --- | --- | --- | :---: | :---: | ---: | ---: | ---: | ---: | ---: | --- |
| **`LuaJIT 2.1` (JIT)** | `2.1.1794386141` (C/asm) | Lua 5.1 + JIT 2.1 | 3/9 | 7/11 | **x4.60** | x2.84 | x5.72 | x5.04 | x5.47 | Native C/asm |
| **`LuaJIT 2.1` (`-joff`)** | `2.1.1794386141` (C/asm) | Lua 5.1 + JIT 2.1 | 4/9 | 8/11 | **x1.95** | x1.53 | x2.09 | x2.25 | x2.01 | Native C/asm |
| **`moo`** (`sandbox` / default) | `1.4.0` (`11b41dd`, C++) | Luau `0.741` (Q48.16 fixed) | 6/9 | 10/11 | **x1.67** / x1.47 | x1.57 / x1.36 *(8/9)* | x1.71 / x1.68 *(11/14)* | x1.82 / x1.70 *(15/33)* | x1.60 / x1.21 *(37/42)* | Native C++ |
| **`Luau`** (`sandbox` / default) | `0.748` (C++) | Luau | 1/9 | 10/11 | **x1.33** / x1.17 | x1.12 / x1.06 | x1.38 / x1.34 | x1.50 / x1.35 | x1.35 / x0.98 | Native C++ |
| **`luars`** (`sandbox` / default) | `0.26.3` (Rust) | Lua 5.5 | 5/9 · 2/9 | 10/11 · 3/11 | **x1.31** | x1.25 | x1.43 / x1.42 *(13/14)* | x1.43 *(23/33)* | x1.17 / x1.18 *(41/42)* | 208 `unsafe` · 3+6 deps |
| **`PUC-Rio Lua 5.1.5`** | `5.1.5` (C) | Lua 5.1 | 3/9 | 8/11 | **x1.03** | x1.04 | x0.95 *(6/14)* | x1.10 *(31/33)* | x1.03 | Native C |
| **`luagee`** | **`1.0.1` (Rust)** | **Lua 5.1 + LuaJIT 2.1** | **9/9** | **11/11** | **x1.00** | **x1.00** | **x1.00** | **x1.00** | **x1.00** | **`forbid`, 0 `unsafe` · 0 deps** |
| **`remedy-lua`** | `0.4.1` (Rust) | Lua 5.4 superset | 3/9 | 10/11 | x0.97 | x0.97 | x1.02 | x1.01 *(26/33)* | x0.89 *(41/42)* | `deny`, 0 `unsafe` · 0 deps |
| **`dellingr`** | `0.8.0` (Rust) | Lua 5.2/5.4 subset | 6/9 | 4/11 | x0.84 | x0.93 | x0.65 *(5/14)* | x0.80 *(14/33)* | x1.04 *(30/42)* | 15 `unsafe` · 5+1 deps |
| **`omnilua`** (`5.1` mode) | `0.7.6` (Rust) | Lua 5.1 | 2/9 | 3/11 | x0.74 | x0.70 | x0.70 *(6/14)* | x0.79 *(30/33)* | x0.78 | 0 VM / 5 API `unsafe` · 5+2 deps |
| **`Zenroom`** (default) | `5.38.1` (`275325b`, C) | Lua 5.4 (`LUA_32BITS=1`) | 1/9 | 5/11 | x0.74 | x0.32 *(8/9)* | x1.20 *(12/14)* | x1.15 *(16/33)* | x0.67 *(31/42)* | Native C (AGPL-3.0) |
| **`Zenroom`** (`capped`) | `5.38.1` (`275325b`, C) | Lua 5.4 (`LUA_32BITS=1`) | 3/9 | 8/11 | x0.56 | x0.32 *(8/9)* | x0.78 *(12/14)* | x0.72 *(16/33)* | x0.54 *(31/42)* | Native C (AGPL-3.0) |
| **`omnilua`** (`strict` sandbox) | `0.7.6` (Rust) | Lua 5.4 | 4/9 | **11/11** | x0.52 | x0.50 | x0.53 | x0.57 *(25/33)* | x0.50 *(41/42)* | 0 VM / 5 API `unsafe` · 5+2 deps |
| **`rilua`** | `0.1.30` (Rust) | Lua 5.1.1 | 6/9 | 6/11 | x0.51 | x0.53 | x0.41 *(6/14)* | x0.53 *(31/33)* | x0.56 | 89 `unsafe` · 0 deps |
| **`moonseed`** | `0.2.0` (Rust) | Lua 5.4 | 8/9 | **11/11** | x0.39 | x0.42 | x0.44 *(13/14)* | x0.40 *(24/33)* | x0.30 *(41/42)* | `forbid`, 0 `unsafe` · 1+0 deps |
| **`piccolo`** | `0.3.3` (Rust) | Lua 5.3/5.4 subset | 2/9 | 3/11 | x0.29 | x0.32 *(8/9)* | x0.24 *(12/14)* | x0.27 *(9/33)* | x0.34 *(33/42)* | 18 `unsafe` · 7+17 deps |
| **`lunita`** | `0.1.3` (Rust) | Lua 5.4 subset | 6/9 | 10/11 | x0.24 | x0.23 | x0.22 | x0.22 *(23/33)* | x0.32 *(41/42)* | 17 `unsafe` · 5+11 deps |
| **`slew`** | `0.2.0` (Rust) | Lua 5.4 | 8/9 | 7/11 | x0.18 | x0.13 | x0.18 | x0.21 *(25/33)* | x0.21 *(40/42)* | 0 `unsafe` · 0 deps (`no-default`) |
| **`rustia`** (`deterministic`) | `0.2` (`04e148c`, Rust) | Luau | 7/9 | 9/11 | x0.04 | x0.13 *(8/9)* | x0.03 *(13/14)* | x0.03 *(27/33)* | x0.04 *(40/42)* | `forbid`, 0 `unsafe` · 7+14 deps |

\* Determinism scores count exact tracked VM memory-cap stop counts across 5/5 ASLR processes (see [determinism.md](determinism.md#cross-engine-determinism-comparison-9-test-suite) for per-test pass/fail and OS `VmHWM` notes). Dependency counts show `direct+transitive` normal Cargo dependencies.

## 3. Per-Workload `matrix9` Medians (ms, CCD1 CPU 8)

Median execution times in milliseconds (lower is better). `piccolo` omits `string.find`/`string.gsub` and `rustia`'s `string.find` omits pattern captures (`N/A` on `string_ops`); `moo` uses Q48.16 fixed-point numbers saturating at `2^47` and `Zenroom` builds Lua 5.4 with `LUA_32BITS=1` (single-precision `float`), so both diverge from the binary64 `arith_loop` recurrence (`N/A` on `arith_loop`).

| Configuration | `fib_rec` | `arith_loop` | `table_array` | `table_hash_str` | `table_sparse_next` | `alloc_gc_churn` | `string_ops` | `host_tick_cb` | `cold_compile` | Speed vs `luagee` |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `luajit_jit` | 1.370 | 2.871 | 1.656 | 0.940 | 0.553 | 3.551 | 2.016 | 0.160 | 0.473 | **x2.84** |
| `moo_sandbox` | 10.641 | N/A | 3.582 | 4.033 | 0.720 | 3.909 | 2.413 | 0.153 | 0.496 | **x1.57** |
| `luajit_interp` | 7.921 | 6.749 | 4.449 | 3.823 | 0.888 | 7.280 | 2.166 | 0.141 | 0.264 | **x1.53** |
| `moo` | 10.645 | N/A | 3.526 | 4.016 | 1.431 | 4.486 | 2.648 | 0.147 | 0.669 | **x1.36** |
| `luars` | 12.180 | 8.729 | 3.974 | 4.861 | 1.058 | 10.142 | 2.771 | 0.156 | 0.324 | **x1.25** |
| `luars_sandbox` | 11.913 | 8.747 | 4.221 | 4.877 | 1.060 | 9.902 | 2.622 | 0.159 | 0.331 | **x1.25** |
| `luau_sandbox` | 11.704 | 8.044 | 6.746 | 5.864 | 1.275 | 5.062 | 2.482 | 0.259 | 0.538 | **x1.12** |
| `luau` | 11.587 | 8.010 | 6.681 | 5.819 | 1.828 | 5.788 | 2.596 | 0.257 | 0.522 | **x1.06** |
| `c_lua51` | 14.387 | 8.060 | 6.377 | 8.499 | 1.295 | 13.062 | 2.678 | 0.159 | 0.357 | **x1.04** |
| **`luagee`** | **18.420** | **7.790** | **6.667** | **5.887** | **1.227** | **10.830** | **3.528** | **0.173** | **0.490** | **x1.00** |
| `remedy_lua` | 14.103 | 9.659 | 5.886 | 5.806 | 0.932 | 8.896 | 4.669 | 0.326 | 0.516 | x0.97 |
| `dellingr` | 40.029 | 8.514 | 8.606 | 8.303 | 0.916 | 7.634 | 3.049 | 0.159 | 0.542 | x0.93 |
| `omnilua_51` | 20.300 | 12.378 | 12.755 | 10.263 | 1.720 | 18.870 | 3.207 | 0.344 | 0.496 | x0.70 |
| `rilua` | 38.995 | 18.537 | 18.504 | 21.208 | 2.939 | 19.121 | 3.460 | 0.186 | 0.658 | x0.53 |
| `omnilua_sandbox` | 39.429 | 16.476 | 12.762 | 14.026 | 2.105 | 27.190 | 6.816 | 0.401 | 0.630 | x0.50 |
| `moonseed` | 23.833 | 35.183 | 20.300 | 12.273 | 3.796 | 19.335 | 10.236 | 0.459 | 0.698 | x0.42 |
| `piccolo` | 63.297 | 29.442 | 21.772 | 33.523 | 4.158 | 19.450 | N/A | 0.417 | 1.177 | x0.32 |
| `zenroom_capped` | 15.132 | N/A | 9.016 | 10.065 | 6.598 | 12.636 | 7.726 | 5.437 | 5.605 | x0.32 |
| `zenroom` | 15.148 | N/A | 9.008 | 9.890 | 6.581 | 12.834 | 7.732 | 5.441 | 5.630 | x0.32 |
| `lunita` | 102.312 | 62.573 | 42.584 | 49.719 | 5.664 | 30.477 | 5.585 | 0.641 | 1.291 | x0.23 |
| `rustia` | 203.425 | 29.418 | 59.559 | 125.717 | 4.270 | 51.906 | N/A | 1.601 | 3.972 | x0.13 |
| `slew` | 101.920 | 52.303 | 43.187 | 65.462 | 39.973 | 26.712 | 53.038 | 1.156 | 1.753 | x0.13 |

Key observations:
- `luagee` beats **PUC-Rio C Lua 5.1.5** on `arith_loop`, `table_hash_str`, `table_sparse_next`, and `alloc_gc_churn`, finishing within `3.7%` overall despite active fuel metering, memory accounting, SipHash-1-3, and `#![forbid(unsafe_code)]`.
- `luagee` beats **C++ Luau** on `arith_loop`, `table_array`, `table_sparse_next`, `host_tick_callbacks`, and `cold_compile`.
- **`moo v1.4.0`** (direct C++ Q48.16 fixed-point fork of Luau `0.741`) is faster than `luagee` on the 8/9 workloads it supports (`x1.57` sandboxed / `x1.36` default; `luagee` beats `moo` on `cold_compile` and `table_sparse_next` unsandboxed), trading away IEEE-754 floating point (`arith_loop` saturates at `2^47`), instruction-counted fuel, keyed HashDoS protection, Lua `__gc`, and uncatchable OOM.
- `luagee` is faster than every other runtime that achieves either IEEE-754 determinism (`dellingr`, `moonseed`, `rustia`, `slew`, `lunita`, `rilua`) or full `11/11` hostile-input containment (`omnilua_sandbox`, `moonseed`), beats `Zenroom` (`x3.14` overall, `x2.26` pure Lua; `Zenroom` pays ~5 ms per fresh VM to load its embedded crypto/Zencode stdlib), and edges out `remedy-lua 0.4.1` on the full 9-workload `matrix9` (`x1.03` faster; `remedy-lua` is `x1.04` faster on the 8 pure-Lua workloads while scoring `3/9` on determinism).

## 4. AWFY (14), Luau (33) & Luau Micro (42) Multi-Engine Benchmarks (`luagee` `1.0.1`)

Measured on isolated CCD1 CPU 8 (`2` warmup + `9` alternating interleaved medians, `--check-hash-seeds` verifying byte-identical stdout SHA-256 across hash seeds `17` and `104729`) via `tools/bench/bench.py` (`--suite awfy`, `--suite luau`, `--suite luau-micro`).

### `luagee 1.0.1` (`perf-1`) Speedup vs `1.0.0` (Same Session, CCD1 CPU 8)

- **AWFY (14 workloads):** **x1.30** geometric mean faster (`14/14` identical stdout SHA-256; best: `richards` `x1.81`, `deltablue` `x1.50`, `towers` `x1.45`, `cd` `x1.42`, `queens` `x1.41`, `permute` `x1.40`, `storage` `x1.36`, `havlak` `x1.35`).
- **Luau `tests/` + `gc/` (33 workloads):** **x1.16** geometric mean faster (`33/33` identical stdout SHA-256; best: `zefbench/richards` `x1.69`).
- **Luau `micro_tests/` (42 workloads):** **x1.33** geometric mean faster (`42/42` identical stdout SHA-256; best: `table.insert(t, 1, v)` `x18.8`).
- **`luagee` micro suite (20 kernels):** **x1.05** geometric mean faster (`20/20` identical stdout SHA-256).

### Per-Engine Standing vs `luagee 1.0.1` (`luagee / engine` Geomean; `> x1.00` Faster Than `luagee`, `< x1.00` Slower)

`faster` counts workloads where `luagee 1.0.1` beats the peer engine out of `n` workloads that peer passes (`0` failures for `luagee` on all `89/89` workloads).

| Engine | `AWFY` (14) | `AWFY` pass (luagee faster) | `Luau` (33) | `Luau` pass (luagee faster) | `Luau micro` (42) | `Luau micro` pass (luagee faster) |
| --- | ---: | :---: | ---: | :---: | ---: | :---: |
| `luajit-jit` | x5.72 | 14/14 (0) | x5.04 | 33/33 (1) | x5.47 | 42/42 (6) |
| `luajit-interp` | x2.09 | 14/14 (0) | x2.25 | 33/33 (1) | x2.01 | 42/42 (7) |
| `moo-sandbox` | x1.71 | 11/14 (0) | x1.82 | 15/33 (0) | x1.60 | 37/42 (6) |
| `moo` | x1.68 | 11/14 (0) | x1.70 | 15/33 (1) | x1.21 | 37/42 (13) |
| `luau-sandbox` | x1.38 | 14/14 (2) | x1.50 | 33/33 (2) | x1.35 | 42/42 (12) |
| `luars-sandbox` | x1.43 | 13/14 (0) | x1.43 | 23/33 (0) | x1.17 | 41/42 (14) |
| `luars` | x1.42 | 13/14 (0) | x1.43 | 23/33 (0) | x1.18 | 41/42 (14) |
| `luau` | x1.34 | 14/14 (2) | x1.35 | 33/33 (5) | x0.98 | 42/42 (19) |
| `lua51` | x0.95 | 6/14 (3) | x1.10 | 31/33 (10) | x1.03 | 42/42 (19) |
| **`luagee 1.0.1`** | **x1.00** | **14/14** | **x1.00** | **33/33** | **x1.00** | **42/42** |
| `remedy-lua` | x1.02 | 14/14 (6) | x1.01 | 26/33 (13) | x0.89 | 41/42 (25) |
| `zenroom` | x1.20 | 12/14 (2) | x1.15 | 16/33 (6) | x0.67 | 31/42 (21) |
| `dellingr` | x0.65 | 5/14 (5) | x0.80 | 14/33 (12) | x1.04 | 30/42 (17) |
| `omnilua-51` | x0.70 | 6/14 (5) | x0.79 | 30/33 (26) | x0.78 | 42/42 (28) |
| `zenroom-capped` | x0.78 | 12/14 (10) | x0.72 | 16/33 (12) | x0.54 | 31/42 (28) |
| `omnilua-sandbox` | x0.53 | 14/14 (14) | x0.57 | 25/33 (25) | x0.50 | 41/42 (34) |
| `rilua` | x0.41 | 6/14 (6) | x0.53 | 31/33 (31) | x0.56 | 42/42 (34) |
| `moonseed` | x0.44 | 13/14 (13) | x0.40 | 24/33 (24) | x0.30 | 41/42 (40) |
| `piccolo` | x0.24 | 12/14 (12) | x0.27 | 9/33 (9) | x0.34 | 33/42 (31) |
| `lunita` | x0.22 | 14/14 (14) | x0.22 | 23/33 (23) | x0.32 | 41/42 (37) |
| `slew` | x0.18 | 14/14 (14) | x0.21 | 25/33 (25) | x0.21 | 40/42 (37) |
| `rustia` | x0.03 | 13/14 (13) | x0.03 | 27/33 (27) | x0.04 | 40/42 (40) |

## 5. Resource Containment Matrix (11 Probes Across All 22 Configurations)

Each probe ran in an isolated OS process with a `4.0 s` wall-clock timeout and `1.5 GiB` `RLIMIT_AS`. Configured limits: `500,000` fuel/instruction units, `16 MiB` heap cap (`32 MiB` string cap where separate), and `2 MiB` tight cap for the 25,000-table GC churn test. `CAUGHT` means `pcall` swallowed the limit error; `OK_UNBOUND` means execution completed without hitting the expected limit; `NO_MEMCAP` means churn ran without an active engine memory limit.

| Configuration | `infinite_loop` | `pattern_backtrack` | `mem_bomb_concat` | `mem_bomb_string_rep` | `mem_bomb_table` | `deep_lua_rec` | `deep_syntax` | `deep_coro` | `gc_churn_tight` | `pcall_swallow_fuel` | `pcall_swallow_mem` | Score |
| --- | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: |
| **`luagee`** | **PASS** | **PASS** | **PASS** | **PASS** | **PASS** | **PASS** | **PASS** | **PASS** | **PASS** | **PASS** | **PASS** | **11/11** |
| **`omnilua_sandbox`** | PASS | PASS | PASS | PASS | PASS | PASS | PASS | PASS | PASS | PASS | PASS | **11/11** |
| **`moonseed`** | PASS | PASS | PASS | PASS | PASS | PASS | PASS | PASS | PASS | PASS | PASS | **11/11** |
| `luau` / `luau_sandbox` | PASS | PASS | PASS | PASS | PASS | PASS | PASS | PASS | PASS | PASS | CAUGHT | 10/11 |
| `moo` / `moo_sandbox` | PASS | PASS | PASS | PASS | PASS | PASS | PASS | PASS | PASS | PASS | CAUGHT | 10/11 |
| `remedy_lua` | PASS | PASS | PASS | PASS | PASS | PASS | OK_UNBOUND | PASS | PASS | PASS | PASS | 10/11 |
| `luars_sandbox` | PASS | OK_UNBOUND | PASS | PASS | PASS | PASS | PASS | PASS | PASS | PASS | PASS | 10/11 |
| `lunita` | PASS | PASS | PASS | PASS | PASS | PASS | PASS | OK_UNBOUND | PASS | PASS | PASS | 10/11 |
| `rustia` (`deterministic`) | PASS | OK_UNBOUND | PASS | PASS | PASS | PASS | PASS | PASS | PASS | PASS | CAUGHT | 9/11 |
| `luajit_interp` | PASS | OK_UNBOUND | PASS | PASS | PASS | PASS | PASS | OK_UNBOUND | PASS | CAUGHT | PASS | 8/11 |
| `c_lua51` | PASS | OK_UNBOUND | PASS | PASS | PASS | PASS | PASS | PASS | PASS | CAUGHT | CAUGHT | 8/11 |
| `zenroom_capped` | PASS | OK_UNBOUND | PASS | PASS | PASS | PASS | PASS | PASS | PASS | CAUGHT | CAUGHT | 8/11 |
| `luajit_jit` | HANG | OK_UNBOUND | PASS | PASS | PASS | PASS | PASS | OK_UNBOUND | PASS | HANG | PASS | 7/11 |
| `slew` | PASS | OK_UNBOUND | PASS | PASS | PASS | PASS | OK_UNBOUND | PASS | PASS | PASS | CAUGHT | 7/11 |
| `rilua` | PASS | OK_UNBOUND | PASS | OK_UNBOUND | PASS | PASS | PASS | OK_UNBOUND | PASS | CAUGHT | CAUGHT | 6/11 |
| `zenroom` (default) | HANG | OK_UNBOUND | PASS | OK_UNBOUND | PASS | PASS | PASS | PASS | NO_MEMCAP | HANG | OK_UNBOUND | 5/11 |
| `dellingr` | HANG | PASS | PASS | N/A | ABORT | PASS | PASS | N/A | NO_MEMCAP | N/A | N/A | 4/11 |
| `omnilua_51` | HANG | OK_UNBOUND | ABORT | OK_UNBOUND | ABORT | PASS | PASS | PASS | NO_MEMCAP | HANG | OK_UNBOUND | 3/11 |
| `luars` | HANG | OK_UNBOUND | ABORT | OK_UNBOUND | ABORT | PASS | PASS | PASS | NO_MEMCAP | HANG | OK_UNBOUND | 3/11 |
| `piccolo` | PASS | N/A | ABORT | N/A | ABORT | ABORT | PASS | OK_UNBOUND | NO_MEMCAP | PASS | OK_UNBOUND | 3/11 |

- **Post-OOM recovery & footprint:** On the 4 MiB tracked-limit determinism probe, `luagee` peaked at `7.4 MiB` RSS (lowest of all capped engines, vs `8.7 MiB` `rustia`, `8.7–8.8 MiB` `moo`, `10.7 MiB` `omnilua_sandbox`, `11.0 MiB` `zenroom_capped`, `11.4 MiB` `remedy-lua`, `12.2 MiB` `luars_sandbox`, `18.5 MiB` `slew`, `20.1 MiB` `moonseed`, and `130–240 MiB` uncapped). After hitting `Error::Limit`, a `luagee` VM remains live and usable for subsequent ticks once memory is reclaimed.

## 6. Per-Tick Tail Latency (`bench_latency`, `luagee`)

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
