# Benchmarks and Adversarial Sandbox Comparison

Performance, per-tick tail latency, memory footprint, and hostile-sandbox containment across `luagee` and 10 other Lua interpreters (C references and Rust / sandboxed / deterministic engines).

Two verified measurement sets are reported separately below so numbers from different runs are never conflated:

1. **Current `d490f9d` (`f604d5d` / `98cb0e5`) idle-core measurements** (pinned CPU 2, alternating interleaved medians of 9 runs): `matrix9`, all 20 `tools/bench` micro kernels, `bench_host`, per-tick `bench_latency` percentiles, and RSS/memory reductions.
2. **Full 16-configuration / 11-engine cross-engine comparison (`f35af37` snapshot)** + **11-test external adversarial sandbox stress matrix** across all 9 sandboxed/Rust engine configurations.

For the earlier pre-optimization full-platform baseline (`67b289c`, including 28 verified output SHA-256 digests), see [bench_baseline.md](bench_baseline.md). For fuel-pricing worst-case measurements across all 149 stdlib/VM/compiler probes, see [Fuel and memory audit](fuel_audit.md#release-measurements-with-a-250000-fuel-call-limit).

---

## 1. Current Performance, Tail Latency & Footprint (`d490f9d`, Idle CPU 2)

### Environment & Methodology

- **CPU:** AMD Ryzen 9 9950X3D (16 cores / 32 threads; CCD0 CPUs 0–7 with 96 MiB 3D V-Cache).
- **Pinning & interleaving:** All measurements ran single-threaded on uncontended **CPU 2** (`taskset -c 2`) in alternating interleaved order (`warmup = 2, runs = 9` for `matrix9` and `micro`; `warmup = 1, runs = 9` for `bench_host` and `bench_latency`). Reported values are **medians**; every workload verifies exact output parity across all engines.
- **Revisions:** `991210e` (pre-pass baseline) vs `f604d5d` (all pure-Rust optimization passes) and landed `98cb0e5` / `d490f9d` (post-review runtime parity fixes, `+3,054` net lines in `crates/luagee/src`, `#![forbid(unsafe_code)]`, 0 new dependencies, 0 JIT/AOT).

### What Changed (`991210e` → `d490f9d`)

- **Tables:** sparse leading-nil array demotion, single-probe hash inserts, fast array append (`dellingr/queue.lua` **4.30× faster**, RSS **4.4× lower**).
- **GC pacing:** threshold paced by live object bytes rather than empty arena slot capacity (`dellingr/closure.lua` peak RSS **58× lower** `236.3 → 4.1 MiB`; Fennel retained VM memory **5.0× lower** `61.0 → 12.1 MB` at `d490f9d`; `gc_churn_tick` p99 **-21%**).
- **Closures:** inline `LuaUpvalues` (`Empty`/`One`/`Two`/`Heap` with zero `FUNCTION_SIZE` growth) and value-capture of immutable locals (`Op::GetUpvalueVal`).
- **Patterns & strings:** compile-time character-class LUTs, 256-bit `CharSet`, unanchored `FirstItem` prefilter, 8-slot inline `CaptureBuf`, zero-intern `gsub`, cached empty string (`dellingr/patterns.lua` **1.59× faster**, beating PUC Lua 5.1.5).
- **VM dispatch:** pure-leaf `run_hot_loop`, fast in-loop Lua `Call`/`TailCall`/`Return`, 1-hop `__index = Table` inline-cache hit, `Op::ForEachCall` fast `pairs`/`ipairs`, `Op::GetUpvalueField`, `Op::ForLoop1`, specialized arithmetic opcodes, and fused host calls.

### Headline Suite Ratios (`f604d5d` vs Baseline & Reference Engines)

Values below `1.0×` mean `luagee` is faster (`luagee / reference`).

| Suite | `luagee` vs Baseline (`991210e`) | `luagee / PUC Lua 5.1.5` | `luagee / LuaJIT -joff` | `luagee / dellingr v0.8.0` | `luagee / dellingr v0.7.1` |
|---|---:|---:|---:|---:|---:|
| **`matrix9` (8 pure-Lua workloads)** | **0.754× (`1.326×` faster)** | `1.065×` | `1.612×` | **0.859× (`1.165×` faster)**\* | **0.820× (`1.220×` faster)** |
| **`micro` (all 20 `tools/bench` kernels)** | **0.713× (`1.403×` faster)** | `1.131×` *(15 matched)* | `2.369×` *(18 matched)* | `1.043×` *(11 matched)* | **0.982× (`1.018×` faster)** |
| **`dellingr_5` (`tools/bench/dellingr/*`)** | **0.475× (`2.106×` faster)** | **0.913× (`1.096×` faster)** | `1.713×` | `1.257×` | `1.164×` |
| **`bench_host` (`rust_callback` / `rust_objects`)** | **`1.081×` / `1.236×` faster** | — | — | — | — |

\* On post-review landed `98cb0e5` / `d490f9d` (identical runtime code), `matrix9` measured **`0.8842×`** (`1.131×` faster) against `dellingr v0.8.0` (`fib_rec` `18.43` vs `40.93 ms`, `arith_loop` `7.71` vs `8.84 ms`, `table_array` `6.50` vs `8.47 ms`, `table_hash_str` `5.99` vs `8.87 ms`, `table_sparse_next` `1.54` vs `1.30 ms`, `alloc_gc_churn` `10.82` vs `8.01 ms`, `string_ops` `3.83` vs `3.00 ms`, `cold_compile` `0.82` vs `0.91 ms`).

### `matrix9` (8 Pure-Lua Workloads, CPU 2 Interleaved Median of 9 Runs)

| Workload | `luagee` (`f604d5d`, RSS) | `luagee` Base (`991210e`) | PUC Lua 5.1.5 (RSS) | LuaJIT `-joff` (RSS) | `dellingr v0.8.0` (RSS) | `dellingr v0.7.1` (RSS) | Speedup vs Base |
|---|---:|---:|---:|---:|---:|---:|---:|
| `fib_rec` | **17.545 ms** (3.3M) | 23.107 ms | 14.549 ms (2.2M) | 7.421 ms (2.3M) | 41.432 ms (3.8M) | 42.143 ms (3.6M) | **1.32×** |
| `arith_loop` | **7.445 ms** (3.3M) | 9.939 ms | 7.082 ms (2.3M) | 6.277 ms (2.5M) | 8.797 ms (3.8M) | 9.447 ms (3.7M) | **1.34×** |
| `table_array` | **6.188 ms** (4.2M) | 11.452 ms | 6.374 ms (3.2M) | 4.272 ms (2.8M) | 8.419 ms (4.1M) | 9.205 ms (4.3M) | **1.85×** |
| `table_hash_str` | **5.885 ms** (3.8M) | 8.906 ms | 7.343 ms (2.8M) | 3.480 ms (2.8M) | 8.772 ms (4.3M) | 9.324 ms (4.3M) | **1.51×** |
| `table_sparse_next` | 1.461 ms (3.5M) | 2.153 ms | 1.393 ms (2.5M) | 1.061 ms (2.7M) | 1.261 ms (4.0M) | 1.280 ms (3.9M) | **1.47×** |
| `alloc_gc_churn` | **10.521 ms** (4.5M) | 10.598 ms | 13.471 ms (2.5M) | 6.750 ms (2.7M) | 7.951 ms (4.1M) | 8.080 ms (4.0M) | 1.01× |
| `string_ops` | 3.767 ms (3.3M) | 4.587 ms | 2.604 ms (2.3M) | 2.024 ms (2.4M) | 3.039 ms (3.8M) | 3.353 ms (4.1M) | **1.22×** |
| `cold_compile` | **0.755 ms** (3.6M) | 0.809 ms | 0.534 ms (2.3M) | 0.453 ms (2.5M) | 0.859 ms (4.1M) | 0.862 ms (4.0M) | **1.07×** |
| **Geomean (8 matched)** | — | — | `1.065×` | `1.612×` | **0.859×** | **0.820×** | **1.326×** |

`luagee` beats C PUC-Rio Lua 5.1.5 on `table_array`, `table_hash_str`, and `alloc_gc_churn`, while keeping full fuel metering, memory accounting, SipHash-1-3, and bit-exact determinism active.

### All 20 `tools/bench` Micro Kernels (CPU 2 Interleaved Median of 9 Runs)

| Kernel | `luagee` (`f604d5d`, RSS) | `luagee` Base (`991210e`, RSS) | PUC Lua 5.1.5 (RSS) | LuaJIT `-joff` (RSS) | `dellingr v0.8.0` (RSS) | `dellingr v0.7.1` (RSS) | Speedup vs Base |
|---|---:|---:|---:|---:|---:|---:|---:|
| `dellingr/closure.lua` | 1276.095 ms (**4.1M**) | 1370.539 ms (236.3M) | 946.536 ms (2.2M) | 555.552 ms (2.5M) | 1163.942 ms (3.7M) | 1205.144 ms (3.8M) | **1.07× (58× RSS↓)** |
| `dellingr/fill.lua` | **819.657 ms** (5.0M) | 1367.516 ms (4.8M) | 1162.685 ms (15.8M) | 466.641 ms (8.2M) | 1091.134 ms (4.6M) | 1119.674 ms (4.5M) | **1.67×** |
| `dellingr/patterns.lua` | **848.738 ms** (4.5M) | 1353.648 ms (4.7M) | 863.327 ms (2.2M) | 584.334 ms (2.5M) | 613.286 ms (3.9M) | 713.419 ms (4.1M) | **1.59×** |
| `dellingr/queue.lua` | 67.115 ms (**3.3M**) | 288.756 ms (14.3M) | 29.678 ms (2.3M) | 24.177 ms (2.5M) | 34.506 ms (3.9M) | 35.385 ms (3.6M) | **4.30× (4.4× RSS↓)** |
| `dellingr/same_obj_read.lua` | **475.035 ms** (3.3M) | 1601.681 ms (3.3M) | 1585.544 ms (2.2M) | 523.902 ms (2.5M) | 335.624 ms (3.9M) | 389.728 ms (3.7M) | **3.37×** |
| `bit_mixer.lua` | 547.750 ms (3.3M) | 535.748 ms (3.3M) | — | 70.534 ms (2.4M) | — | — | 0.98× |
| `coroutine_pingpong.lua` | 93.681 ms (3.3M) | 93.189 ms (3.3M) | 43.932 ms (2.3M) | 17.985 ms (2.5M) | — | — | 0.99× |
| `dispatch.lua` | 240.951 ms (3.3M) | 271.808 ms (3.3M) | 136.609 ms (2.3M) | 77.257 ms (2.3M) | — | — | **1.13×** |
| `fib.lua` | **227.847 ms** (3.3M) | 289.779 ms (3.3M) | 191.634 ms (2.2M) | 70.812 ms (2.5M) | 449.331 ms (3.8M) | 445.764 ms (3.6M) | **1.27×** |
| `gc_churn.lua` | 53.047 ms (4.7M) | 50.123 ms (4.6M) | 48.441 ms (3.2M) | 29.790 ms (3.3M) | — | — | 0.94× |
| `loop.lua` | **379.979 ms** (3.3M) | 627.497 ms (3.3M) | 442.621 ms (2.3M) | 244.820 ms (2.5M) | 546.267 ms (3.8M) | 545.631 ms (3.8M) | **1.65×** |
| `numeric_matrix.lua` | **163.299 ms** (3.3M) | 235.699 ms (3.2M) | 198.724 ms (2.2M) | 98.998 ms (2.2M) | 157.303 ms (3.8M) | 172.539 ms (3.8M) | **1.44×** |
| `objects.lua` | 398.955 ms (4.6M) | 466.362 ms (4.6M) | 262.828 ms (2.5M) | 123.771 ms (2.7M) | 332.165 ms (3.9M) | 330.026 ms (4.0M) | **1.17×** |
| `pattern_build.lua` | 469.286 ms (4.6M) | 484.974 ms (4.6M) | 324.590 ms (2.3M) | 214.208 ms (2.4M) | — | — | **1.03×** |
| `string.lua` | 184.509 ms (3.2M) | 210.565 ms (3.3M) | 130.230 ms (2.2M) | 89.396 ms (2.5M) | 152.280 ms (3.8M) | 178.860 ms (3.9M) | **1.14×** |
| `string_buffer.lua` | 125.513 ms (4.7M) | 127.759 ms (4.6M) | — | 41.475 ms (2.7M) | — | — | **1.02×** |
| `table.lua` | **77.696 ms** (35.2M) | 174.249 ms (35.1M) | 82.978 ms (34.3M) | 41.604 ms (18.5M) | 82.080 ms (19.8M) | 84.895 ms (19.6M) | **2.24×** |
| `table_reuse.lua` | 97.111 ms (3.3M) | 153.553 ms (3.3M) | — | 39.430 ms (2.3M) | — | — | **1.58×** |
| `table_shape.lua` | 64.404 ms (4.5M) | 78.725 ms (4.3M) | — | — | — | — | **1.22×** |
| `utf8_scan.lua` | 73.094 ms (3.3M) | 80.849 ms (3.3M) | — | — | — | — | **1.11×** |
| **Geomean `dellingr_5` (5)** | — | — | **0.913×** | `1.713×` | `1.257×` | `1.164×` | **2.106×** |
| **Geomean `micro` (20)** | — | — | `1.131×` *(15)* | `2.369×` *(18)* | `1.043×` *(11)* | **0.982×** *(11)* | **1.403×** |

Highlights:
- `dellingr/same_obj_read.lua`: `luagee` (`475.0 ms`) beats both **PUC Lua 5.1.5** (`1585.5 ms`, **3.34× faster**) and **LuaJIT `-joff`** (`523.9 ms`, **1.10× faster**).
- `dellingr/fill.lua`, `dellingr/patterns.lua`, `loop.lua`, `numeric_matrix.lua`, and `table.lua`: `luagee` beats **PUC Lua 5.1.5** on all five.

### Host-Boundary Kernels (`bench_host`, CPU 2 Interleaved Median of 9 Runs)

| Kernel | Baseline (`991210e`) | After (`f604d5d`) | Speedup | Verified Output |
|---|---:|---:|---:|---|
| `tools/bench/host/rust_callback.lua` | 26.968 ms (min 26.726) | **24.947 ms** (min 24.725) | **1.081×** | Exact (`1749125`) |
| `tools/bench/host/rust_objects.lua` | 48.807 ms (min 48.067) | **39.500 ms** (min 39.389) | **1.236×** | Exact (`26844758`) |

### Per-Tick Tail-Latency Percentiles (`bench_latency`, CPU 2 Interleaved Median of 9 Runs)

Measured via `examples/bench_latency` across all 8 workloads in `tools/bench/latency/*.lua`. All latencies are in microseconds (**µs**).

| Workload | Metric | Baseline (`991210e`) | After (`f604d5d`) | Speedup (`Base / After`) |
|---|---|---:|---:|---:|
| **`numeric_loop_tick`** | p50 / p95 / p99 / p99.9 / max | 60.73 / 61.34 / 63.48 / 65.78 / 86.09 | **44.41 / 44.88 / 46.90 / 49.29 / 68.63** | **1.37× / 1.37× / 1.35× / 1.33× / 1.25×** |
| **`fib_call_tick`** | p50 / p95 / p99 / p99.9 / max | 78.75 / 127.93 / 129.33 / 130.81 / 133.41 | **58.66 / 95.54 / 96.11 / 98.09 / 98.25** | **1.34× / 1.34× / 1.35× / 1.33× / 1.36×** |
| **`dispatch_objects_tick`** | p50 / p95 / p99 / p99.9 / max | 37.16 / 37.40 / 39.44 / 51.09 / 68.69 | **32.30 / 32.62 / 32.85 / 39.26 / 56.07** | **1.15× / 1.15× / 1.20× / 1.30× / 1.23×** |
| **`gc_churn_tick`** | p50 / p95 / p99 / p99.9 / max | 6.43 / 7.79 / 191.79 / 197.85 / 206.46 | 7.17 / 8.45 / **151.55 / 155.38 / 170.31** | 0.90× / 0.92× / **1.27× / 1.27× / 1.21×** |
| **`table_churn_tick`** | p50 / p95 / p99 / p99.9 / max | 8.26 / 8.31 / 8.35 / 11.63 / 30.46 | **7.83 / 7.89 / 7.93 / 10.96 / 25.80** | **1.05× / 1.05× / 1.05× / 1.06× / 1.18×** |
| **`bot_think_gc`** | p50 / p95 / p99 / p99.9 / max | 8.16 / 8.63 / 81.31 / 85.21 / 86.76 | **7.62 / 8.12** / 81.76 / **84.12 / 85.68** | **1.07× / 1.06×** / 0.99× / **1.01× / 1.01×** |
| **`coroutine_tick`** | p50 / p95 / p99 / p99.9 / max | 12.81 / 13.12 / 13.30 / 16.71 / 27.91 | 13.04 / 13.27 / 13.32 / 17.58 / 30.49 | 0.98× / 0.99× / 1.00× / 0.95× / 0.92× |
| **`bit_mixer_tick`** | p50 / p95 / p99 / p99.9 / max | 111.36 / 112.82 / 113.64 / 116.45 / 138.33 | 114.81 / 118.13 / 118.89 / 122.19 / **137.68** | 0.97× / 0.96× / 0.96× / 0.95× / **1.00×** |

Zero GC pause regressions: `gc_churn_tick` p99/p99.9 dropped **21%** (`191.8 → 151.6 µs`), `fib_call_tick` p99/max dropped **26%**, `numeric_loop_tick` p50/p99 dropped **26–27%**, and `dispatch_objects_tick` p99/p99.9 dropped **17–23%**.

---

## 2. Broad Cross-Engine Comparison (16 Configurations Across 11 Engines, `f35af37` Snapshot)

To map the entire Lua interpreter landscape — C references alongside every major Rust and sandboxed/deterministic Lua implementation — a dedicated 9-workload harness evaluated **16 configurations across 11 engines** under identical methodology.

### Snapshot Environment & Engines

- **CPU / OS / Toolchain:** AMD Ryzen 9 9950X3D pinned with `taskset -c 0`, Linux 7.2.12 (`x86_64`), `rustc 1.99.1`, `--release` (`opt-level = 3`, `lto = "thin"`, `codegen-units = 1`).
- **Protocol:** 2 warmup + 9 measured iterations per `(engine, workload)` pair; reported values are **medians** in milliseconds with exact integer checksum verification across all engines. Peak RSS is `VmHWM` from `/proc/self/status`.
- **Engines tested:**
  - `luagee` (`f35af37` — prior to the further `1.33×–1.40×` speedups in Section 1 — and `luagee v0.1.4` `2df3348`, both with fuel, memory limits, and SipHash-1-3 enabled)
  - `c_lua51` (PUC-Rio Lua 5.1 via `mlua` 0.12.3 + `lua-src`), `luajit_interp` (`jit.off()`), `luajit_jit` (LuaJIT 2.1)
  - `dellingr` 0.7.1 (`109bc6b`, default costing and `Costing::Off`)
  - `remedy-lua` 0.1.2 (`9934bfa`)
  - `omnilua` 0.7.4 (`90234a8`, default Lua 5.4, Lua 5.1 mode, and `SandboxConfig::strict()`)
  - `moonseed` 0.2.0 (`5cf7ee2`, safe core libraries; `MemoryErrorPolicy::Terminal` for stress tests)
  - `lunita` 0.1.3 (`90fb944`, hardened fork of `piccolo`)
  - `piccolo` 0.3.3 (`ce709eb`, core libraries; omits `string.find` and `string.rep`)
  - `luars` 0.26.3 (`79d69c7`, `sandbox` feature enabled)
  - `rilua` 0.1.27 (`0880b72`)

### Workloads (9 Pure Lua 5.1 Scripts)

1. **`fib_rec`**: recursive `fib(28)` (`317811`) — function call/return and upvalue overhead.
2. **`arith_loop`**: 200,000-iteration integer-in-double arithmetic/modulo/branch loop (`827441086`).
3. **`table_array`**: populate 50,000 array slots, then 6 passes of read-modify-write (`151110996`).
4. **`table_hash_str`**: 1,000 entity tables with 6 string fields updated across 80 ticks (`54020600`).
5. **`table_sparse_next`**: sparse integer table (2,000 keys, half deleted) iterated 30× with `pairs()` + 10× lookups (`711280000`).
6. **`alloc_gc_churn`**: 40,000 short-lived `{ id, val, label }` tables with `tostring` + string concat in a 64-slot ring (`20079786`).
7. **`string_ops`**: 300 iterations of `string.find` with captures + `string.gsub` over a 40-item record string (`5243400`).
8. **`host_tick_callbacks`**: 1,000 host ticks invoking Lua `on_tick(tick, entity)`, calling back into Rust `host_get` and `host_set` (`501747`).
9. **`cold_compile`**: `VM::new` + compile + execute once on a ~175-line multi-function actor simulation (`3598`).

### Performance Across All 16 Configurations (`f35af37` Snapshot)

Median execution times in milliseconds (lower is better). Ratios are 9-workload geometric means (8-workload for `piccolo`, which omits `string.find`/`string.gsub`).

| Engine | `fib_rec` | `arith_loop` | `table_array` | `table_hash_str` | `table_sparse_next` | `alloc_gc_churn` | `string_ops` | `host_tick_cb` | `cold_compile` | Time vs C Lua 5.1 | Time vs `luagee f35af37` |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `luajit_jit` | 4.758 | 1.937 | 0.463 | 0.492 | 0.355 | 3.447 | 3.320 | 0.177 | 0.462 | 0.19× | 0.16× |
| `luajit_interp` | 9.159 | 5.656 | 4.061 | 3.419 | 0.744 | 10.111 | 3.390 | 0.157 | 0.357 | 0.42× | 0.37× |
| `luars` | 16.310 | 8.881 | 5.081 | 6.171 | 1.423 | 16.110 | 5.447 | 0.180 | 0.444 | 0.64× | 0.56× |
| `remedy_lua` | 26.101 | 13.693 | 7.198 | 7.306 | 1.324 | 9.059 | 11.806 | 0.475 | 0.818 | 0.91× | 0.79× |
| `dellingr` | 66.454 | 15.148 | 9.483 | 9.758 | 1.306 | 12.778 | 5.857 | 0.235 | 0.657 | 0.94× | 0.82× |
| `dellingr_nocost` | 63.536 | 16.105 | 9.406 | 9.502 | 1.278 | 14.929 | 5.770 | 0.243 | 0.660 | 0.96× | 0.83× |
| `c_lua51` | 27.278 | 16.737 | 12.058 | 11.030 | 1.742 | 26.491 | 5.124 | 0.268 | 0.627 | 1.00× | 0.87× |
| **`luagee f35af37`** | **47.034** | **12.406** | **13.275** | **10.989** | **2.880** | **16.945** | **10.407** | **0.269** | **0.740** | **1.15×** | **1.00×** |
| `omnilua_51` | 34.623 | 24.911 | 17.072 | 13.074 | 2.737 | 22.066 | 6.665 | 0.541 | 0.745 | 1.33× | 1.15× |
| `omnilua` | 32.362 | 17.765 | 9.572 | 9.966 | 2.563 | 35.322 | 14.221 | 0.533 | 0.939 | 1.35× | 1.17× |
| `luagee_v014` | 64.530 | 22.743 | 14.686 | 20.693 | 4.489 | 18.892 | 11.673 | 0.379 | 0.928 | 1.59× | 1.38× |
| `rilua` | 67.781 | 32.836 | 22.062 | 25.345 | 3.736 | 38.194 | 6.400 | 0.359 | 1.020 | 1.77× | 1.54× |
| `omnilua_sandbox` | 62.268 | 30.064 | 19.220 | 15.301 | 3.499 | 33.618 | 15.711 | 0.668 | 1.187 | 1.91× | 1.66× |
| `moonseed` | 42.973 | 22.686 | 23.559 | 14.624 | 5.502 | 34.696 | 21.136 | 0.859 | 1.133 | 2.01× | 1.75× |
| `piccolo` | 121.520 | 56.970 | 29.616 | 43.750 | 5.649 | 30.174 | N/A | 0.948 | 1.632 | 2.90× | 2.70× |
| `lunita` | 176.713 | 98.197 | 33.510 | 49.483 | 6.895 | 51.577 | 9.765 | 1.269 | 1.894 | 3.59× | 3.12× |

Even at `f35af37` — before the subsequent **`1.33×` `matrix9` / `1.40×` `micro` optimization passes** in Section 1 — `luagee` already posted the fastest geometric-mean time of every configuration that passed all 11 external adversarial sandbox stress tests (`1.15×` C Lua 5.1 vs `1.91×` for `omnilua_sandbox` and `2.01×` for `moonseed`). With the `991210e → d490f9d` passes (Section 1), `luagee` accelerated another `1.33×` on the 8 pure-Lua `matrix9` workloads (`1.065×` C Lua 5.1; `0.859×`–`0.884×` vs `dellingr v0.8.0`).

---

## 3. External Adversarial Sandbox Stress Matrix (11 Tests Across 9 Configurations)

Every run used an isolated subprocess, a 4.0 s wall-clock timeout, and `RLIMIT_AS = 1.5 GiB`. The infinite loop, pattern-backtracking (ReDoS), and fuel-`pcall` tests used a 500k fuel budget. Allocation stress tests used a 16 MiB memory cap and 32 MiB string-length limit; tight-cap GC churn used 2 MiB.

| Stress Test | `luagee` | `omnilua` | `moonseed` | `lunita` | `remedy-lua` | `luars_exec` | `piccolo` | `dellingr` | `luars` |
| --- | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: |
| `infinite_loop` (`while true do end`) | **PASS** | PASS | PASS | PASS | PASS | PASS | PASS | HANG | HANG |
| `pattern_backtrack` (ReDoS) | **PASS** | PASS | PASS | PASS | PASS | HANG | N/A | PASS | HANG |
| `mem_bomb_concat` (30× doubling) | **PASS** | PASS | PASS | PASS | PASS | PASS | ABORT | PASS | ABORT |
| `mem_bomb_string_rep` (80 MB rep) | **PASS** | PASS | PASS | PASS | PASS | PASS | N/A | N/A | OK_UNBOUND |
| `mem_bomb_table` (infinite subtables) | **PASS** | PASS | PASS | PASS | PASS | PASS | PASS | ABORT | ABORT |
| `deep_lua_rec` (unbounded recursion) | **PASS** | PASS | PASS | PASS | PASS | POISONED | PASS | PASS | POISONED |
| `deep_syntax` (5000 nested parens) | **PASS** | PASS | PASS | PASS | OK_UNBOUND | PASS | PASS | PASS | PASS |
| `deep_coro` (500 nested coroutines) | **PASS** | PASS | PASS | OK_UNBOUND\* | PASS | PASS | OK_UNBOUND\* | N/A | PASS |
| `gc_churn_tight` (25k tables in 2 MiB) | **PASS** | PASS | PASS | PASS | PASS | PASS | PASS | NO_MEMCAP | PASS |
| `pcall_swallow_fuel` | **PASS** | PASS | PASS | PASS | PASS | PASS | PASS | N/A | HANG |
| `pcall_swallow_mem` | **PASS** | PASS | PASS | PASS | PASS | PASS | PASS | N/A | ABORT |
| **Score** | **11/11** | **11/11** | **11/11** | **10/11** | **10/11** | **9/11** | **7/9** | **4/7** | **3/11** |

- **Post-OOM recovery:** After the table-bomb and memory-`pcall` tests hit the 16 MiB cap, `luagee` remained usable and evaluated `return 1 + 1`; a subsequent `lua.collect()` reclaimed tracked memory from `17.8 MB` down to `38.8 KB`.
- \* The coroutine-depth test expected rejection at 500 nested coroutines; `lunita` and `piccolo` completed that input in our runs. The `moonseed` column uses `MemoryErrorPolicy::Terminal`. The `luars` columns compare `load().with_sandbox().eval()` (`3/11`) and `execute_sandboxed()` (`9/11`).
