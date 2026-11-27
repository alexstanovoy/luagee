# Benchmarks and Adversarial Sandbox Comparison

This document reports reproducible single-threaded performance and adversarial sandbox stress results comparing
**luagee** against C Lua 5.1, LuaJIT 2.1, and eight Rust Lua VMs (`dellingr`, `remedy-lua`, `omnilua`, `moonseed`,
`lunita`, `piccolo`, `luars`, and `rilua`), plus the before/after speedup from `luagee v0.1.4` to the current VM.

## Environment and Methodology

- **CPU**: AMD Ryzen 9 9950X3D (16 cores / 32 threads), single-threaded pinned with `taskset -c 0`.
- **OS**: Linux 7.2.12 (`x86_64`).
- **Rust toolchain**: `rustc 1.99.1`, `--release` (`opt-level = 3`, `lto = "thin"`, `codegen-units = 1`).
- **Measurement protocol**: 2 warmup iterations + 9 measured iterations per `(engine, workload)` pair; reported time is
  the **median** in milliseconds. Every workload verifies an exact integer checksum across all engines (zero mismatches).
- **Peak RSS**: `VmHWM` read from `/proc/self/status` for each isolated per-workload process.
- **Engines tested**:
  - `luagee` (current, with full fuel + memory + SipHash-1-3 sandbox enabled) and `luagee v0.1.4` (`2df3348`)
  - `c_lua51` (PUC-Rio Lua 5.1 via `mlua` 0.12.3 + `lua-src`), `luajit_interp` (`jit.off()`), `luajit_jit` (LuaJIT 2.1)
  - `dellingr` 0.7.1 (`109bc6b`, default costing and `Costing::Off`)
  - `remedy-lua` 0.1.2 (`9934bfa`)
  - `omnilua` 0.7.4 (`90234a8`, default Lua 5.4, Lua 5.1 mode, and `SandboxConfig::strict()`)
  - `moonseed` 0.2.0 (`5cf7ee2`, safe core libraries; `MemoryErrorPolicy::Terminal` for stress tests)
  - `lunita` 0.1.3 (`90fb944`, hardened fork of `piccolo`)
  - `piccolo` 0.3.3 (`ce709eb`, core libraries; omits `string.find` and `string.rep`)
  - `luars` 0.26.3 (`79d69c7`, `sandbox` feature enabled)
  - `rilua` 0.1.27 (`0880b72`)

### Workloads

All nine workloads are pure Lua 5.1 scripts verified to produce identical integer outputs on every engine:

1. **`fib_rec`**: recursive `fib(28)` (`317811`) — function call/return and upvalue overhead.
2. **`arith_loop`**: 200,000-iteration integer-in-double arithmetic/modulo/branch loop (`827441086`).
3. **`table_array`**: populate 50,000 array slots, then 6 passes of read-modify-write (`151110996`).
4. **`table_hash_str`**: 1,000 entity tables with 6 string fields updated across 80 ticks (`54020600`).
5. **`table_sparse_next`**: sparse integer table (2,000 keys, half deleted) iterated 30× with `pairs()` + 10× lookups (`711280000`).
6. **`alloc_gc_churn`**: 40,000 short-lived `{ id, val, label }` tables with `tostring` + string concat in a 64-slot ring (`20079786`).
7. **`string_ops`**: 300 iterations of `string.find` with captures + `string.gsub` over a 40-item record string (`5243400`).
8. **`host_tick_callbacks`**: 1,000 host ticks invoking Lua `on_tick(tick, entity)`, calling back into Rust `host_get` and `host_set` (`501747`).
9. **`cold_compile`**: `VM::new` + compile + execute once on a ~175-line multi-function actor simulation (`3598`).

## Before vs After Optimization (`luagee v0.1.4` → Current)

Key pure-safe-Rust changes (`#![forbid(unsafe_code)]`, 0 external dependencies, identical determinism/fuel/memory contracts):
- **16-byte internal `SlotVal`** (moving `owner: u64` to host-boundary `Value`/`Handle` only; table `Entry` 56B → 40B).
- **8-byte compact `Op` bytecode** with split arithmetic/comparison opcodes and `Copy` `Frame` (no `Rc::clone` on calls/returns).
- **Polymorphic per-site `Cell<u32>` inline field caches** for globals, string fields, and method calls (`GetGlobal`/`SetGlobal`/`GetField`/`SetField`/`SelfField`), preserving 100% hash-key independence and insertion order.
- **Fast array index paths**, `Table::next` slot hint with lazy hashing, inline 9-byte SipHash-1-3 word path, local register `RunState` (`fuel`, `need_gc`), SSE2 fast positive-quotient floor in `%`, and stack-buffer integer formatting.

| Workload | `luagee v0.1.4` (ms) | `luagee` current (ms) | Speedup | Peak RSS (KiB) |
| --- | ---: | ---: | ---: | ---: |
| `fib_rec` | 64.530 | 47.034 | **1.37×** | 4,024 → 3,992 |
| `arith_loop` | 22.743 | 12.406 | **1.83×** | 4,328 → 4,288 |
| `table_array` | 14.686 | 13.275 | **1.11×** | 6,864 → 5,436 |
| `table_hash_str` | 20.693 | 10.989 | **1.88×** | 5,396 → 5,472 |
| `table_sparse_next` | 4.489 | 2.880 | **1.56×** | 4,796 → 4,820 |
| `alloc_gc_churn` | 18.892 | 16.945 | **1.11×** | 5,148 → 5,252 |
| `string_ops` | 11.673 | 10.407 | **1.12×** | 4,224 → 4,236 |
| `host_tick_callbacks` | 0.379 | 0.269 | **1.41×** | 4,280 → 4,436 |
| `cold_compile` | 0.928 | 0.740 | **1.25×** | 5,020 → 4,736 |
| **9-workload geomean** | **1.59× C Lua 5.1** | **1.15× C Lua 5.1** | **1.38×** | — |

*(In isolated back-to-back runs without other engines warming/throttling the core, `luagee v0.1.4` → current measures up to **1.50×** geomean, with `table_hash_str` at **2.05×** and `fib_rec` at **1.57×**.)*

## Full 16-Engine Performance Comparison

Median execution times in milliseconds (lower is better). Ratios are 9-workload geometric means (8-workload for `piccolo`, which omits `string.find`/`string.gsub`).

| Engine | `fib_rec` | `arith_loop` | `table_array` | `table_hash_str` | `table_sparse_next` | `alloc_gc_churn` | `string_ops` | `host_tick_cb` | `cold_compile` | Geomean vs C Lua 5.1 | Geomean vs `luagee` |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `luajit_jit` | 4.758 | 1.937 | 0.463 | 0.492 | 0.355 | 3.447 | 3.320 | 0.177 | 0.462 | 0.19× | 0.16× |
| `luajit_interp` | 9.159 | 5.656 | 4.061 | 3.419 | 0.744 | 10.111 | 3.390 | 0.157 | 0.357 | 0.42× | 0.37× |
| `luars` | 16.310 | 8.881 | 5.081 | 6.171 | 1.423 | 16.110 | 5.447 | 0.180 | 0.444 | 0.64× | 0.56× |
| `remedy_lua` | 26.101 | 13.693 | 7.198 | 7.306 | 1.324 | 9.059 | 11.806 | 0.475 | 0.818 | 0.91× | 0.79× |
| `dellingr` | 66.454 | 15.148 | 9.483 | 9.758 | 1.306 | 12.778 | 5.857 | 0.235 | 0.657 | 0.94× | 0.82× |
| `dellingr_nocost` | 63.536 | 16.105 | 9.406 | 9.502 | 1.278 | 14.929 | 5.770 | 0.243 | 0.660 | 0.96× | 0.83× |
| `c_lua51` | 27.278 | 16.737 | 12.058 | 11.030 | 1.742 | 26.491 | 5.124 | 0.268 | 0.627 | 1.00× | 0.87× |
| **`luagee` (current)** | **47.034** | **12.406** | **13.275** | **10.989** | **2.880** | **16.945** | **10.407** | **0.269** | **0.740** | **1.15×** | **1.00×** |
| `omnilua_51` | 34.623 | 24.911 | 17.072 | 13.074 | 2.737 | 22.066 | 6.665 | 0.541 | 0.745 | 1.33× | 1.15× |
| `omnilua` | 32.362 | 17.765 | 9.572 | 9.966 | 2.563 | 35.322 | 14.221 | 0.533 | 0.939 | 1.35× | 1.17× |
| `luagee_v014` | 64.530 | 22.743 | 14.686 | 20.693 | 4.489 | 18.892 | 11.673 | 0.379 | 0.928 | 1.59× | 1.38× |
| `rilua` | 67.781 | 32.836 | 22.062 | 25.345 | 3.736 | 38.194 | 6.400 | 0.359 | 1.020 | 1.77× | 1.54× |
| `omnilua_sandbox` | 62.268 | 30.064 | 19.220 | 15.301 | 3.499 | 33.618 | 15.711 | 0.668 | 1.187 | 1.91× | 1.66× |
| `moonseed` | 42.973 | 22.686 | 23.559 | 14.624 | 5.502 | 34.696 | 21.136 | 0.859 | 1.133 | 2.01× | 1.75× |
| `piccolo` | 121.520 | 56.970 | 29.616 | 43.750 | 5.649 | 30.174 | N/A | 0.948 | 1.632 | 2.90× | 2.70× |
| `lunita` | 176.713 | 98.197 | 33.510 | 49.483 | 6.895 | 51.577 | 9.765 | 1.269 | 1.894 | 3.59× | 3.12× |

### Key Takeaways

- **Fastest 11/11 sandboxed VM**: Among the three engines that pass every adversarial sandbox test (`luagee`,
  `omnilua_sandbox`, `moonseed`), `luagee` is **1.66× faster than `omnilua_sandbox`** and **1.75× faster than
  `moonseed`** while using zero external dependencies and `#![forbid(unsafe_code)]`.
- **Faster than C Lua 5.1 on 3 workloads, tied on 1**: `arith_loop` (1.35× faster), `alloc_gc_churn` (1.56× faster),
  `table_hash_str` (1.00×), and `host_tick_callbacks` (0.269 ms vs 0.268 ms).
- **Direct dispatch vs stackless trampolines**: `piccolo` (2.90× C Lua 5.1) and its hardened fork `lunita` (3.59× C Lua
  5.1) pay a high cost for `gc-arena` locking, per-instruction bytecode decoding, and stackless trampoline dispatch.

## Adversarial Sandbox Stress Matrix (11 Tests)

Each test runs in an isolated subprocess with a 4.0 s wall-clock timeout and `RLIMIT_AS = 1.5 GiB`. Limits configured
per test: 500k fuel for `infinite_loop`/`pattern_backtrack`/`pcall_swallow_fuel`; 16 MiB memory + 32 MiB string length
for OOM bombs; 2 MiB memory for `gc_churn_tight`.

| Stress Test | `luagee` | `omnilua` | `moonseed` | `lunita` | `remedy-lua` | `luars_exec` | `piccolo` | `dellingr` | `luars` |
| --- | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: |
| `infinite_loop` (`while true do end`) | **PASS** | PASS | PASS | PASS | PASS | PASS | PASS | HANG | HANG |
| `pattern_backtrack` (ReDoS) | **PASS** | PASS | PASS | PASS | PASS | HANG | N/A | PASS | HANG |
| `mem_bomb_concat` (30× doubling) | **PASS** | PASS | PASS | PASS | PASS | PASS | ABORT | PASS | ABORT |
| `mem_bomb_string_rep` (80 MB rep) | **PASS** | PASS | PASS | PASS | PASS | PASS | N/A | N/A | OK_UNBOUND |
| `mem_bomb_table` (infinite subtables) | **PASS** | PASS | PASS | PASS | PASS | PASS | PASS | ABORT | ABORT |
| `deep_lua_rec` (unbounded recursion) | **PASS** | PASS | PASS | PASS | PASS | POISONED | PASS | PASS | POISONED |
| `deep_syntax` (5000 nested parens) | **PASS** | PASS | PASS | PASS | OK_UNBOUND | PASS | PASS | PASS | PASS |
| `deep_coro` (500 nested coroutines) | **PASS** | PASS | PASS | OK_UNBOUND* | PASS | PASS | OK_UNBOUND* | N/A | PASS |
| `gc_churn_tight` (25k tables in 2 MiB) | **PASS** | PASS | PASS | PASS | PASS | PASS | PASS | NO_MEMCAP | PASS |
| `pcall_swallow_fuel` | **PASS** | PASS | PASS | PASS | PASS | PASS | PASS | N/A | HANG |
| `pcall_swallow_mem` | **PASS** | PASS | PASS | PASS | PASS | PASS | PASS | N/A | ABORT |
| **Score** | **11/11** | **11/11** | **11/11** | **10/11** | **10/11** | **9/11** | **7/9** | **4/7** | **3/11** |

Notes:
- **luagee OOM recovery**: After `mem_bomb_table` and `pcall_swallow_mem` trip the 16 MiB memory cap, `luagee` remains
  immediately usable (`return 1 + 1` succeeds without prior manual GC) and `lua.collect()` shrinks empty trailing arena
  capacities back to baseline (`17.8 MB → 38.8 KB`).
- `*` `lunita` and `piccolo` execute coroutines on a heap-allocated stackless VM, so 500 nested coroutines complete
  safely without touching the Rust call stack (they do not reject depth 500, hence `OK_UNBOUND` against the 200-depth
  PUC Lua / LuaJIT C-stack expectation).
- `moonseed` passes 11/11 with `MemoryErrorPolicy::Terminal` (limiting errors terminate execution as designed; hosts
  restore from snapshot or construct a fresh runtime afterward).
- `luars` tested both via `load().with_sandbox().eval()` (`luars`, 3/11) and `execute_sandboxed()` (`luars_exec`, 9/11).
