# Benchmark baseline (pre-optimization `67b289c` capture)

> **Historical baseline:** This document records the pre-optimization full-platform baseline captured at `67b289c` (unchanged through `97b3008`), along with the 28 canonical workload output SHA-256 digests enforced across engines. For current post-optimization (`d490f9d`) measurements — including `1.33×` faster `matrix9`, `1.40×` faster 20-kernel `micro`, `58×` lower closure-churn peak RSS (`236.3 → 4.1 MiB`), per-tick latency percentiles, and the 11-engine comparison — see [benchmarks.md](benchmarks.md).

The three runtime source trees (`luagee`, `luagee_mlua`, and
`luagee_capi`) match `67b289c` (unchanged through `97b3008`) byte for byte.
Release binaries were built with the benchmark entry points and runner
introduced alongside this baseline. The capture
started at 2026-12-02 07:59:47 UTC. The host was an AMD Ryzen 9 9950X3D 16-Core Processor
running Linux `7.2.12+deb14-amd64`. The scheduler reserved one CCD
and measurements used logical CPU 12. The Rust compiler was
`rustc 1.99.1 (58cf8f9c3 2026-10-13)` with LLVM 23.1.1. The C driver and launcher used `cc (Debian 16.2.0-3) 16.2.0`.
References were PUC Lua 5.1.5 and LuaJIT 2.1 at
`ea9eb7edb5eac4a9d175d74523db34fac0fa5180`, built with `tools/ref/build.sh`.

```sh
python3 -I tools/bench/bench.py --suite all --fetch --warmup 2 --runs 9 --cpu 12 \
  --engines luagee,luajit-interp,luajit-jit,lua51 --json-out temp/baseline.json
```

Each cell shows median wall time and IQR in milliseconds. The final column
shows luagee fuel, Mfuel/s, and maximum measured process RSS in MiB. A dash
marks a workload outside that engine's support. All 968 samples (176
warmups and 792 measurements) matched their goldens across 88
workload/engine pairs. Timing includes workload process startup, Lua
compilation, execution, and teardown. The IQR was at most 5% of the
median for 85 of 88 pairs and at most 5.8% overall. The JSON retains all
measured and warmup times, including minima and maxima.

## Micro

| Workload | luagee | PUC Lua 5.1.5 | LuaJIT -joff | LuaJIT JIT-on | luagee fuel / Mfuel/s / MiB |
|---|---:|---:|---:|---:|---:|
| `bit_mixer.lua` | 576.678 (12.084) | — | 70.400 (1.686) | 8.662 (0.283) | 56,000,043 / 97.1 / 3.26 |
| `coroutine_pingpong.lua` | 101.647 (2.574) | 44.660 (0.864) | 18.805 (0.211) | 12.345 (0.330) | 13,500,105 / 132.8 / 3.21 |
| `dellingr/closure.lua` | 1400.501 (34.789) | 931.479 (9.903) | 546.103 (5.124) | 554.865 (17.504) | 242,246,667 / 173.0 / 275.75 |
| `dellingr/fill.lua` | 967.237 (55.953) | 705.298 (16.163) | 276.068 (2.682) | 165.424 (6.106) | 221,753,510 / 229.3 / 4.84 |
| `dellingr/patterns.lua` | 797.087 (20.485) | 532.289 (17.499) | 342.473 (5.277) | 337.426 (6.279) | 141,925,498 / 178.1 / 4.81 |
| `dellingr/queue.lua` | 293.213 (10.744) | 30.036 (0.718) | 24.232 (1.023) | 8.753 (0.114) | 1,939,288,735 / 6613.9 / 14.14 |
| `dellingr/same_obj_read.lua` | 1080.615 (20.072) | 804.822 (5.050) | 337.769 (8.041) | 50.215 (0.374) | 412,517,352 / 381.7 / 3.27 |
| `dispatch.lua` | 172.760 (2.071) | 75.431 (1.088) | 61.560 (1.137) | 8.445 (0.237) | 32,000,124 / 185.2 / 3.06 |
| `fib.lua` | 163.462 (3.934) | 102.187 (3.002) | 52.353 (0.911) | 8.854 (0.307) | 38,770,368 / 237.2 / 3.25 |
| `gc_churn.lua` | 28.464 (0.823) | 27.817 (0.645) | 18.868 (0.267) | 15.623 (0.497) | 4,593,301 / 161.4 / 4.52 |
| `loop.lua` | 376.052 (5.840) | 240.880 (3.516) | 161.125 (2.551) | 82.360 (0.999) | 145,714,303 / 387.5 / 3.25 |
| `numeric_matrix.lua` | 155.617 (0.832) | 99.455 (0.574) | 78.195 (1.241) | 21.338 (0.283) | 60,000,032 / 385.6 / 3.27 |
| `objects.lua` | 298.937 (8.030) | 150.992 (1.657) | 77.008 (0.949) | 17.962 (0.291) | 37,948,334 / 126.9 / 4.52 |
| `pattern_build.lua` | 284.910 (5.158) | 197.502 (5.203) | 129.665 (2.001) | 129.368 (2.074) | 37,936,088 / 133.2 / 4.54 |
| `string.lua` | 208.632 (5.533) | 131.560 (2.001) | 89.799 (1.354) | 81.873 (1.791) | 36,441,471 / 174.7 / 3.25 |
| `string_buffer.lua` | 131.349 (2.072) | — | 42.631 (0.423) | 27.132 (0.363) | 14,594,439 / 111.1 / 4.53 |
| `table.lua` | 183.476 (2.715) | 90.861 (1.900) | 43.020 (1.381) | 8.028 (0.341) | 43,054,257 / 234.7 / 34.98 |
| `table_reuse.lua` | 158.441 (2.528) | — | 41.649 (0.636) | 9.901 (0.288) | 53,000,075 / 334.5 / 3.23 |
| `table_shape.lua` | 81.210 (3.177) | — | — | — | 17,821,138 / 219.4 / 4.31 |
| `utf8_scan.lua` | 89.053 (1.108) | — | — | — | 13,050,016 / 146.5 / 3.26 |

## Host boundaries

| Workload | luagee | PUC Lua 5.1.5 | LuaJIT -joff | LuaJIT JIT-on | luagee_mlua | luagee fuel / Mfuel/s / MiB |
|---|---:|---:|---:|---:|---:|---:|
| `capi` | 121.221 (3.658) | 12.667 (0.447) | 7.181 (0.394) | 7.174 (0.225) | — | 2,000,000 / 16.5 / 3.51 |
| `rust_callback` | 18.813 (0.716) | — | — | — | 107.985 (3.552) | 3,000,008 / 159.5 / 3.28 |
| `rust_objects` | 30.230 (0.803) | — | — | — | 209.341 (6.809) | 4,500,017 / 148.9 / 3.25 |

## Macro

| Workload | luagee | PUC Lua 5.1.5 | LuaJIT -joff | LuaJIT JIT-on | luagee fuel / Mfuel/s / MiB |
|---|---:|---:|---:|---:|---:|
| `factorio` | 215.395 (6.308) | — | 405.033 (8.147) | 293.097 (16.553) | 10,055,724 / 46.7 / 40.54 |
| `faf` | 6.257 (0.228) | — | 7.366 (0.192) | 15.352 (0.458) | 200,950 / 32.1 / 4.55 |
| `kividb` | 4.550 (0.148) | — | — | — | 20,706 / 4.6 / 5.07 |
| `valkey` | 541.816 (12.494) | — | — | — | 40,500,468 / 74.7 / 45.53 |
| `bevy_mod_scripting` | 6.423 (0.113) | — | — | — | 71,248 / 11.1 / 5.11 |

## Relative time

| Ratio | Matched workloads | Geometric mean |
|---|---:|---:|
| luagee / LuaJIT -joff | 21 | 3.067× |
| luagee / LuaJIT JIT-on | 21 | 6.755× |
| luagee / PUC Lua 5.1.5 | 16 | 2.015× |
| luagee_mlua / luagee | 2 | 6.305× |

The mlua callback consumed 3,000,008 fuel and peaked at
3.30 MiB RSS. The table/userdata workload consumed
4,500,017 fuel and peaked at 3.33 MiB RSS.

## Baseline observations (pre-`d490f9d`)

Many of the micro-kernel and GC bottlenecks observed in this `67b289c` baseline were addressed in the `991210e → d490f9d` optimization series (see [benchmarks.md](benchmarks.md) for current CPU 2 numbers):

- **Allocations, closures, and table churn (largely resolved at `d490f9d`).** In this baseline, `dellingr/closure.lua` peaked at `275.75 MiB` RSS and `dellingr/queue.lua` took `293.2 ms` (`14.14 MiB`). Live-object GC pacing and sparse leading-nil array demotion at `d490f9d` cut `dellingr/closure.lua` RSS to `4.1 MiB` and sped up `dellingr/queue.lua` by `4.3×` (`3.3 MiB` RSS), while `dellingr/same_obj_read.lua` sped up `3.4×` to beat both PUC Lua 5.1.5 and LuaJIT `-joff`.
- **Numeric and dispatch loops (partially resolved, headroom remaining).** `loop.lua`, `table.lua`, and `numeric_matrix.lua` now beat PUC Lua 5.1.5 at `d490f9d`, while `bit_mixer.lua` and `coroutine_pingpong.lua` remain key remaining targets for pure-interpreter tuning.
- **Boundary overhead.** In this baseline, `luagee_mlua` took `5.7×` the native `rust_callback` time and `6.9×` the native `rust_objects` time, and the protected C loop took `16.9×` the LuaJIT interpreter time. Native `bench_host` improved `1.08×` / `1.24×` at `d490f9d`; facade and C-ABI crossing overhead remain measurable targets.
- **Library and macro host costs.** In this baseline, Factorio ran at `0.53×` LuaJIT `-joff` and `0.73×` LuaJIT JIT-on because the native driver hashes the canonical payload in-process while the LuaJIT driver serializes through stdout; Valkey includes Tcl evaluation, a mock server, and RESP transcript recording.
- **Small workloads.** FAF, Bevy, kividb, and the fastest reference kernels include process startup and host setup in their reported times; compare IQRs before interpreting small A/B shifts.

## Verified output digests

| Workload | Canonical SHA-256 |
|---|---|
| `bit_mixer.lua` | `5fd2500da3dadf759354211eeef4efb0208722f80ed303a25d0dae0da0e0b4fd` |
| `coroutine_pingpong.lua` | `ac53c3e207f6d858bea33fffc300476dc92298b62da77384b3a2286f466f6a56` |
| `dellingr/closure.lua` | `673bba81f5506f96c94a4edf304c86adf6ee635a9ced506bcf02c46d5c220d1d` |
| `dellingr/fill.lua` | `c26cf7a788ae08e59cadf77fd9b97241aa4d6cd0ece22e9c28535050b4d65d99` |
| `dellingr/patterns.lua` | `62caf8ed99469e0851ac94ef007d717d03473e1b2e0d840e3b82ea2b6cd12203` |
| `dellingr/queue.lua` | `c2c93f5e3cb7e113ed7c042cb5c0e3e71ccf0ee4575255347b59ebfa79d82381` |
| `dellingr/same_obj_read.lua` | `7ed0d902a49251754527eb1a1d3447e70fb0e196f9f31479956ec96f2ec715af` |
| `dispatch.lua` | `b5cb58842667acb85eff2c5b3bcdc7276c7e8d0d4a1f603da12c1c5642a1b04c` |
| `fib.lua` | `c57b376ca4883de409932a8847c48e75c39e0c17ffe579e7b01cae10348fc264` |
| `gc_churn.lua` | `d6f3dad30cf446c1c82a9e0ab580a1281f35770654d885fa5387baf0d9287b07` |
| `loop.lua` | `0ca94f442520aa16b9b3fb66befb40f75f26dd3851075b2a14c5aa461a540b73` |
| `numeric_matrix.lua` | `a4c3cf7b426ed01efbd0bc57b228270b2702ae2118e7f7f18e1c62baa930a5d2` |
| `objects.lua` | `2c2dbc0add0f1bbafd68ee15973ac7ba0bdc2205a62c9aacfc2985da2da827f6` |
| `pattern_build.lua` | `6aa2d808b16ad9ba626d8fc1ba5a6df2c172715de716e8e64822f16672b35675` |
| `string.lua` | `8c1e741b637aa3594d52bb903199b94e0d7c6f992a164d03b8c25014903c386d` |
| `string_buffer.lua` | `0294b4a18d646bce3753c497a41d595936ab565a88f66fc6a7b5ade9ecf7831a` |
| `table.lua` | `bfdecaf7453f588711f21fb8e50ddb56f108c6e98dd46bb8f31160cd2e492d3c` |
| `table_reuse.lua` | `f3eefdc79e99c20076fc7e0b942f83b805e927e4edd264a8e7d138967f09685a` |
| `table_shape.lua` | `124708761eb247bb1a0e284d4ea17416cd06919bcf774bde3e853300c77813b9` |
| `utf8_scan.lua` | `a955d731997498687c4d5ca13fd621e2f4ccc418fb5b022e4ac6b062273fb77c` |
| `host/capi` | `a1c5950bc8c08b353a389a8c01a8d1fae10151422d1c2314ce252e40ebad03d9` |
| `host/rust_callback` | `a1c5950bc8c08b353a389a8c01a8d1fae10151422d1c2314ce252e40ebad03d9` |
| `host/rust_objects` | `0c5d15b342d08b8dd5119829683a1b8b7a680ac5f62cd1f0d89b58d501ddc824` |
| `macro/factorio` | `356f3c80936ae75f2fcfbf179be72ed41a17c14e81e42f4aaf81adbc3480cf54` |
| `macro/faf` | `0527512eeec90578aeacc8b22342d4863b37e3781ef79417d531094faf101914` |
| `macro/kividb` | `15ae776c7501b8cf9ea8b901932724ecbcd0db4263ea8f9379a8ee6cb466fb41` |
| `macro/valkey` | `becb40db6d5803cb53210c016b0623210f1488ca975e6862386fa1ce14cc5923` |
| `macro/bevy_mod_scripting` | `225028a2d3b0b239ddb94513e4a2735d341b5cafe74a4224627883e233fb1bbe` |

The Factorio and FAF entries show the sorted payload pins shared across
engines. The native runs also enforce their raw iteration pins, and FAF
enforces its ephemeron pin. The kividb and Bevy entries use their existing
transcript digests. Valkey includes 178 distinct cases and 579 runs.
