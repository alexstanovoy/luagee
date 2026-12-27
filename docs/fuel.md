# Fuel and Memory Accounting

Every place where a Lua script controls how much CPU work the runtime performs or how much memory it allocates is bounded and prepaid. Three invariants govern every operation across both the interpreter (`luagee`) and ahead-of-time compiled programs (`luagee_aot --fuel`):

1. **Fuel before work**: script-sized work is charged against fuel **before** execution (or bounded by a small fixed constant). A call stopped by `Error::Limit` has performed no more work than its spent fuel paid for and leaves VM state valid.
2. **Memory before reservation**: every heap allocation, arena growth, table rebuild, string intern, and declared userdata payload is charged against `Limits::memory` **before** backing storage is reserved.
3. **Bit-identical cross-engine fuel parity**: any program that does not observe garbage collection spends the exact same `u64` fuel (including mid-segment `Vm::fuel_left()` host observations and exact `0..=exact_cost` exhaustion boundaries) across `luagee`, `luagee_aot` (`--closed`, `--open`, and `LUAGEE_AOT_LEAVE=1`), across hash keys, and across incremental GC stress.

## Canonical Fuel Specification

Fuel is the sum of two engine-independent layers defined once in `luagee_syntax::fuel` and `luagee_core::fuel`:

- **Static AST-segment costs (`luagee_syntax::fuel`)**: computed once on the shared AST and emitted as `OP_FUEL` in bytecode and `vm.burn(cost)?` in AOT Rust:
  - Straight-line segments are charged once on entry (each statement/expression contributes a fixed canonical weight independent of bytecode register allocation or native instruction lowering).
  - `if` / `elseif` / `else` charges the **cheapest** arm up front and only the **difference** inside dearer arms (balanced arms emit zero extra checks).
  - Short-circuit `and` / `or` charges any fuel-bearing right-hand side as its own segment only when evaluated.
  - Under `--fuel`, AOT disables optimizations that would drop, fold, or shift fuel or call depth (pure call elision, constant folding of non-trivial expressions, compiled pattern shortcuts, recursive `pcall` inlining). Non-`--fuel` AOT remains unaffected.
  - **Sound counted-loop fuel batching**: numeric `for` loops whose bounds are exact integers `< 2^53` with `step != 0` (excluding fractional steps such as `0.1`, `0`/`-0`, NaN/inf, and `>= 2^53` exit counters) and whose body has fixed per-iteration cost with no calls, raising/metamethod operations, allocations, early exits, or data-dependent fuel deduct `trips * iter_cost` once before entering the loop. When fuel is insufficient and the body writes observable state, AOT falls back to the per-iteration metered loop so exhaustion stops on the exact same iteration and state.
- **Dynamic semantic runtime costs (`luagee_core::fuel`)**: pure functions of Lua-observable semantic sizes (bytes, argument counts, elements shifted/compared, steps on the shared analyzed pattern form, and canonical object creation constants) with zero dependence on Rust `size_of` or internal heap layout.

Three verification layers enforce these invariants continuously:

- **Deterministic work counters (`crates/luagee/src/work/tests.rs`)**: test-only counters instrumented directly at every script-sized loop verify across sizes `64`, `1024`, and `16384` that counted work stays within fuel spent, half fuel stops cleanly without mutating state past half work, exact fuel succeeds, and one fuel less fails.
- **Mandatory zero-drift parity, exhaustive `0..=exact_cost` budget sweeps, and differential fuzzing**: `crates/luagee_aot/tests/fuel_parity.rs` (mandatory strict 0-drift gate across 180 in-contract programs — all non-GC conformance scripts, AOT corner programs, benchmarks, and targeted probes — plus 10 mid-segment host checkpoints), `crates/luagee_aot/tests/fuel_budget_sweep.rs` (sweeping every integer budget `0..=exact_cost` across 10 feature categories, 32 generated native-AOT programs across closed/open/left/seeds/GC-stress, and DoS regression probes), and `fuzz/fuzz_targets/fuel_parity.rs` (libFuzzer differential fuel parity).
- **Release calibration (`examples/fuel_price.rs`) and tight-cap DoS probes**: times all registered standard-library functions, iterator returns, compiler phases, VM opcode groups, tight-cap allocator & 60k-live-table churn shapes at `1.01x..1.25x` minimum cap, long-string table key lookups, `string.buffer` decode & compaction relocation, and `table.clone(N)+1` / power-of-two rehash probes in `--release` (`<= 60 ns/fuel` across all probes).

## Per-Operation Fuel & Memory Contracts

### Tables & Metamethods

| Operation | Work bound | Prepaid fuel rule | Memory check |
|---|---|---|---|
| Table creation (`{}`, `table.new`, `table.clone`) | Canonical object cost + preallocated slot scan | `TABLE_COST` (4) + `slots / 8` for `table.new` / `table.clone` (zero dependence on Rust `size_of`) | Storage counted against `Limits::memory` before allocation |
| `t[k]`, `t[k] = v`, `rawget`, `rawset`, `#t`, `table.getn` | Host-keyed SipHash-1-3, load factor <= 0.5, 25% growth slack on hash rehash and `table.clone` | **0 dynamic fuel** (paid by static AST segment; growth slack amortizes rehashes against the inserts that built the table) | Growth charged before reservation |
| `__index` / `__newindex` chains | Capped at 100 links | 1 per metatable hop | — |
| `table.insert`, `table.remove`, `table.move` | Elements shifted | 1 per move before shifting | Checked on write path |
| `table.concat` | Pieces and output bytes (unused separator not copied) | 1 per item + 1 per 16 bytes copied | `Limits::string_length` and heap cap |
| `table.sort` | O(n log n) comparisons | 1 per comparison plus comparator | O(log n) range stack |
| `table.maxn`, `table.clear`, `table.nkeys`, `table.isempty`, `table.isarray` | Retained slots scanned | 1 per 8 inspected slots; scan stops where fuel stops | — |
| `table.foreach`, `table.foreachi`, `next`, `pairs`, `ipairs` | Inspected slots / entries | 1 per empty slot skipped + call entry per callback; walk stops where fuel stops | — |
| `unpack`, `select`, varargs | Values moved | 1 per 8 values | Stack storage charged first |
| `{...}`, table constructors with open trailing multi-results | Values appended into new table | 1 per 2 values (`open_table_extend`) | Table storage charged first |

### Strings & Patterns

| Operation | Work bound | Prepaid fuel rule | Memory check |
|---|---|---|---|
| `..` (concatenation) | Output bytes + decimal formatting of non-integer numbers | `STRING_COST` (4) + non-integer decimal format fuel + 1 per 16 bytes copied | `Limits::string_length`, then heap cap |
| `string.rep`, `sub`, `upper`, `lower`, `reverse`, `byte`, `char`, `format('%s')` | Input / output bytes (`string.rep` doubles prefix; unused separator not copied) | 1 per 16 bytes before copying (`string.byte`: 1 per returned byte; `string.char`: 1 per 4 args + copy) | `Limits::string_length`, then heap cap |
| `string.format` (decimal, integer, hex, `%q`, `%p`) | Width/precision <= 99; flags bounded by string length | Canonical conversion cost + width/precision padding + decimal/fixed exponent work + `%q` escaping (`3 + len / 4`) | `Limits::string_length` |
| `string.find(s, p, i, true)` | Source + needle bytes | Plain-pattern scan (`pat / 16`) + linear search (`(s + pat) / 16`) prepaid before scanning | — |
| `find`, `match`, `gmatch`, `gsub` with patterns | Match steps on shared analyzed form (`luagee_core::pattern`); recursion <= `pattern_depth`; <= 32 captures | Parsing prepaid at 1 per 16 pattern/set bytes; 1 per search/scan/backtrack step and per 4 straight-line ops (16 literal bytes); back-references, balances, and replacements prepaid before copying | `Limits::string_length` for `gsub` output |
| String equality (`==`, `~=`, `rawequal`) & `<` | Long strings (`> 38` bytes) charge length unconditionally | `==` / `~=` / `rawequal` charge `len / 16` whenever both operands are `> 38` bytes (including identical objects, so pointer/interning identity never leaks); `<` charges `min(a, b) / 16` | — |
| Host string creation (`Vm::new_string`) | String bytes | `STRING_COST` (4) + 1 per 16 bytes | Reserved via bounded arena charge |

### Base Library, Errors, Loading & Compilation

| Operation | Work bound | Prepaid fuel rule | Memory check |
|---|---|---|---|
| `loadstring`, `load`, `require`, `dofile` | Source bytes <= `module_size`; tokens; upvalues taken; cross-block jumps | Shared canonical formula in `luagee_core` (`source / 4` + `TOKEN_FUEL` (8) per token + `CAPTURE_FUEL` (4) per nested upvalue capture + cross-block jump propagation), charged identically for chunks compiled ahead of time | `Limits::module_size`, `Limits::modules`, then heap cap |
| Creating a closure | Upvalues copied <= `Limits::function_upvalues` (default 60, max 255) | `CLOSURE_COST` (4) + 1 per 8 upvalues | Cells counted before building function storage |
| `assert`, `error`, error location, host export | Message bytes | `error` pays `ERROR_COST` (4) + `error_prefix(len)` (`len / 16`) when prepending location; error export to host pays `len / 16`; `assert(false, s)` reuses `s` without copying | — |
| `pcall`, `xpcall` | Arguments & results | 1 per 8 values; native handler pays call entry | Stack counted |
| `tonumber`, numeric string coercion (`+`, `for`, etc.) | String bytes | 1 + 1 per 16 bytes before parsing | — |
| `print`, implicit number formatting | Formatted bytes & decimal exponent work | 1 per argument + 1 per 16 output bytes; implicit decimal formatting prepays exponent work on non-integers (`default_format_fuel`) | — |
| `math.*`, `bit.*` | Constant or variadic arguments / `fmod` exponent gap / `bit.tohex` digits | Constant for unary/binary ops; 1 per 4 arguments for variadic `min`/`max`/`band`/`bor`/`bxor`; `math.fmod` prepays large exponent gaps; `bit.tohex` pays `digits / 8` | — |
| `debug.traceback`, `debug.getinfo` | At most 22 visible frames | Only visible frames indexed (`debug_traceback_frame` = 8 per frame + output `len / 16`); `debug.getinfo` pays `DEBUG_GETINFO_COST` (16) | `getinfo` table reserved against cap |
| `newproxy`, userdata, `string.buffer` | Canonical object cost + buffer bytes moved/copied | `USERDATA_COST` (8) (+ `TABLE_COST` (4) for `newproxy(true)`); `BUFFER_COST` (10) + `hint / 16`; in-place compaction & growth relocation prepay `buffer_relocate(live_len)` (`1 + live_len / 16`); `buffer.decode` / `buf:decode` read slices zero-copy (bill only decoded bytes) | Reserved against cap |

### Coroutines, Garbage Collector & Host Boundaries

| Operation | Work bound | Prepaid fuel rule | Memory check |
|---|---|---|---|
| `coroutine.create`, `coroutine.wrap` | Canonical object cost | `THREAD_COST` (16) (+ `CLOSURE_COST` (4) for `coroutine.wrap`) | Reserved against cap |
| `coroutine.resume`, `coroutine.yield`, wrapped call | Passed values (boundary frame cached, no walk) | 1 per 8 values | Stack counted |
| Automatic GC (`GcStress::Off` & `GcStress::Incremental`) | Bounded 25% working headroom (`cap + cap / 4`) + linear ephemeron convergence | **0 fuel** in both engines so collector timing never causes fuel drift | Freed storage refunded deterministically; strict `live <= cap` at call boundaries |
| Explicit `collectgarbage("collect")` / `"step"` (and test-only `GcStress::Full`) | Roots, gray objects, weak tables, arena sweep slots | 1 per 4 roots/objects/slots (outside the non-GC-observing parity contract) | Freed storage refunded deterministically |
| `Lua::call` / `Vm::call` (host <-> Lua) | Arguments & results | `1 + args / 8` to enter + callee work + `1 + results / 8` on return | Stack counted |
| Host setup (`Lua::load`, `pin`, `string`, `set_global`, `collect`) & callbacks | Trusted Rust host code | Host setup runs outside script tick fuel (still enforces memory and string-length caps); callbacks bill custom work with `Vm::charge_fuel` | Memory and string limits enforced |

## Known Calibration Boundaries

- **Per-token compilation pricing**: `TOKEN_FUEL` (8) bounds worst-case syntax constructs (~10–25 ns/fuel), so trivial 1-byte tokens (`;`) or comments are overcharged relative to wall time (~2 ns/fuel). At default `fuel_per_call` (500,000), a single script `load` handles ~180–240 KB of typical Lua source; hosts loading larger modules can raise `fuel_per_call` or load them via `Lua::load` outside script fuel.
- **Amortized hash growth (`table.thrash.pow2_65535`)**: because hash table growth/rehash charges zero dynamic fuel and relies on 25% growth slack, a micro-benchmark that pre-fills a 65,535-entry table during untimed setup and then runs only 128 timed calls measures the one-time setup-deferred rehash amortized over 128 calls (~247 ns/fuel in `fuel_price`). When table construction is billed inside the same call (`table.thrash.pow2_65535_full`), the full build + 16,384 delete/insert thrash runs at **15.74 ns/fuel**, and `table.clone(256..65536) + 1` runs at **1.41–6.76 ns/fuel**.
- **Fixed constant caps**: `#t` (64 probes), `__index` chains (100 links), `string.format` widths (99), and coroutine frame depth (`Limits::call_depth`) are bounded by hard limits rather than linear fuel loops.

## Release Measurements with a 250,000-Fuel Call Limit

The release probe (`cargo run --locked --release -p luagee --example fuel_price`) exercises 159 named cases across all registered standard-library functions, iterator returns, compiler phases, VM opcode groups, and adversarial GC/rehash/ephemeron/buffer/long-string-key workloads (Linux `x86-64`, `--release`, 128 prepared host calls per sample, median of 5 samples per input; float grid covers 15 binary exponents, 7 precisions, and 2 widths per decimal conversion).

Excluding the setup-deferred single-rehash artifact (`table.thrash.pow2_65535`, which measures **15.74 ns/fuel** end-to-end when construction is billed), the worst-case sampled ratio across all remaining 158 cases is **46.804 ns/fuel** (`rawset`, ~11.70 ms per 250k fuel), with `string.buffer.decode_1b` at **34.635 ns/fuel**, `error` at **26.467 ns/fuel**, `collectgarbage.churn.near_cap` at **24.232 ns/fuel**, `table.long_string_key_lookup` at **20.455 ns/fuel**, `debug.getinfo` at **18.879 ns/fuel**, `debug.getinfo.churn_near_cap` at **16.741 ns/fuel**, `table.open_vararg_churn_near_cap` at **9.965 ns/fuel**, and `string.buffer.put_relocate_near_cap` at **0.619 ns/fuel**. Across the standalone sustained 60,000-live-table tight-cap churn sweeps (`1.01x..1.25x` minimum memory cap, 2M fuel) under zero-fuel automatic GC, worst-case ratios stay strictly `<= 60 ns/fuel` in both engines (`60k_getinfo`: **29.55–30.51 ns/fuel** interp / **5.09–5.49 ns/fuel** AOT; `60k_vararg1000`: **24.76–27.56 ns/fuel** interp / **2.24–2.43 ns/fuel** AOT; `60k_empty_tbl`: **17.88–18.25 ns/fuel** interp / **1.76–2.07 ns/fuel** AOT), and all long-string-key, `string.buffer.decode`, and tight-cap buffer relocation DoS reproducers run at **1.57–23.70 ns/fuel** across both engines.

| Operation or workload | ns/fuel | Projected ms / 250k fuel | Mean fuel / call at sampled max |
|---|---:|---:|---:|
| `table.thrash.pow2_65535` *(128 calls after untimed 65,535-key setup; 15.74 ns/fuel end-to-end)* | 247.039 | 61.759 | 15.00 |
| `rawset` | 46.804 | 11.701 | 2.00 |
| `string.format.f` | 36.012 | 9.003 | 13.00 |
| `tostring.integer` | 35.848 | 8.962 | 3.00 |
| `string.format.g` | 35.198 | 8.799 | 13.00 |
| `string.buffer.decode_1b` | 34.635 | 8.658 | 8.00 |
| `math.pow` | 33.011 | 8.252 | 4.00 |
| `string.format.e` | 32.902 | 8.225 | 11.00 |
| `tonumber.base` | 32.666 | 8.166 | 3.00 |
| `print` | 32.484 | 8.121 | 4.00 |
| `type` | 31.544 | 7.886 | 3.00 |
| `pcall` | 29.509 | 7.377 | 4.00 |
| `math.tanh` | 28.980 | 7.245 | 4.00 |
| `math.tan` | 28.648 | 7.162 | 4.00 |
| `table.foreach` | 27.678 | 6.919 | 262.00 |
| `collectgarbage.count` | 27.473 | 6.868 | 3.00 |
| `vm.call.tailcall.return` | 27.348 | 6.837 | 5.00 |
| `math.sin` | 27.277 | 6.819 | 4.00 |
| `string.format.p` | 27.258 | 6.814 | 8.00 |
| `math.cos` | 27.257 | 6.814 | 4.00 |
| `select` | 27.210 | 6.802 | 3.00 |
| `string.gmatch` | 27.160 | 6.790 | 4.00 |
| `dofile` | 26.829 | 6.707 | 31.00 |
| `ipairs.iterator` | 26.794 | 6.698 | 3.00 |
| `xpcall` | 26.787 | 6.696 | 13.00 |
| `next` | 26.533 | 6.633 | 3.00 |
| `error` | 26.467 | 6.616 | 7.00 |
| `rawget` | 26.010 | 6.502 | 3.00 |
| `math.cosh` | 25.966 | 6.491 | 4.00 |
| `math.sinh` | 25.771 | 6.442 | 4.00 |
| `math.exp` | 25.673 | 6.418 | 4.00 |
| `math.log` | 25.400 | 6.350 | 4.00 |
| `getmetatable` | 25.385 | 6.346 | 3.00 |
| `getfenv` | 25.333 | 6.333 | 3.00 |
| `math.atan` | 25.302 | 6.325 | 4.00 |
| `pairs` | 25.046 | 6.261 | 3.00 |
| `math.log10` | 24.988 | 6.247 | 4.00 |
| `rawequal` | 24.890 | 6.222 | 3.00 |
| `math.acos` | 24.812 | 6.203 | 4.00 |
| `math.asin` | 24.734 | 6.183 | 4.00 |
| `select.count` | 24.289 | 6.072 | 3.00 |
| `module` | 24.278 | 6.069 | 8.04 |
| `collectgarbage.churn.near_cap` | 24.232 | 6.058 | 14340.00 |
| `coroutine.status` | 24.166 | 6.041 | 4.00 |
| `vm.return` | 23.757 | 5.939 | 2.00 |
| `string.format.a` | 23.747 | 5.936 | 10.00 |
| `vm.newindex` | 23.716 | 5.929 | 4.00 |
| `tonumber` | 23.345 | 5.836 | 4.00 |
| `gcinfo` | 23.065 | 5.766 | 3.00 |
| `assert` | 23.039 | 5.759 | 3.00 |
| `require.preload` | 22.907 | 5.726 | 15.00 |
| `table.sort` | 22.881 | 5.720 | 95.00 |
| `math.frexp` | 22.679 | 5.669 | 4.00 |
| `bit.lshift` | 22.621 | 5.655 | 4.00 |
| `bit.rol` | 22.503 | 5.625 | 4.00 |
| `bit.ror` | 22.406 | 5.601 | 4.00 |
| `bit.arshift` | 22.328 | 5.582 | 4.00 |
| `bit.rshift` | 22.306 | 5.576 | 4.00 |
| `bit.bswap` | 21.974 | 5.493 | 4.00 |
| `math.sqrt` | 21.935 | 5.483 | 4.00 |
| `bit.tobit` | 21.837 | 5.459 | 4.00 |
| `table.foreachi` | 21.729 | 5.432 | 520.00 |
| `bit.bnot` | 21.701 | 5.425 | 4.00 |
| `loadstring` | 21.320 | 5.330 | 29.00 |
| `load` | 21.306 | 5.326 | 29.00 |
| `math.rad` | 21.152 | 5.288 | 4.00 |
| `math.deg` | 21.132 | 5.283 | 4.00 |
| `math.ceil` | 21.093 | 5.273 | 4.00 |
| `string.gmatch.iterator` | 20.985 | 5.246 | 10.00 |
| `string.lower` | 20.916 | 5.229 | 212.00 |
| `math.atan2` | 20.898 | 5.224 | 5.00 |
| `string.upper` | 20.740 | 5.185 | 212.00 |
| `string.format.x` | 20.507 | 5.126 | 7.00 |
| `table.long_string_key_lookup` | 20.455 | 5.113 | 3.00 |
| `bit.tohex` | 20.148 | 5.037 | 5.00 |
| `string.format.d` | 19.970 | 4.992 | 7.00 |
| `string.format.o` | 19.891 | 4.972 | 7.00 |
| `table.maxn` | 19.802 | 4.950 | 4.00 |
| `table.getn` | 19.568 | 4.892 | 4.00 |
| `require.cached` | 19.517 | 4.879 | 4.06 |
| `vm.getglobal.setglobal` | 19.281 | 4.820 | 3.00 |
| `load.reader` | 19.238 | 4.809 | 42.00 |
| `string.char` | 19.210 | 4.802 | 7.00 |
| `string.len` | 18.960 | 4.740 | 4.00 |
| `debug.getinfo` | 18.879 | 4.719 | 20.00 |
| `vm.selfmethod` | 18.843 | 4.710 | 8.00 |
| `math.ldexp` | 18.754 | 4.688 | 5.00 |
| `coroutine.isyieldable` | 18.726 | 4.681 | 4.00 |
| `string.format.u` | 18.617 | 4.654 | 7.00 |
| `math.randomseed` | 18.355 | 4.588 | 4.00 |
| `pcall.error` | 17.934 | 4.483 | 8.00 |
| `collectgarbage.ephemeron.reverse` | 17.786 | 4.446 | 12518.96 |
| `string.match` | 17.478 | 4.369 | 10.00 |
| `table.move` | 17.388 | 4.347 | 260.00 |
| `coroutine.running` | 17.160 | 4.290 | 4.00 |
| `string.format.c` | 17.119 | 4.279 | 7.00 |
| `math.random` | 16.860 | 4.215 | 5.00 |
| `math.abs` | 16.829 | 4.207 | 5.00 |
| `tostring` | 16.824 | 4.206 | 19.00 |
| `string.format.i` | 16.818 | 4.204 | 8.00 |
| `math.floor` | 16.812 | 4.203 | 5.00 |
| `debug.getinfo.churn_near_cap` | 16.741 | 4.185 | 5124.00 |
| `bit.bor` | 16.560 | 4.140 | 7.00 |
| `bit.bxor` | 16.515 | 4.128 | 7.00 |
| `bit.band` | 16.469 | 4.117 | 7.00 |
| `ipairs` | 16.202 | 4.050 | 8.00 |
| `math.max` | 15.867 | 3.966 | 7.00 |
| `math.modf` | 15.795 | 3.948 | 5.00 |
| `math.min` | 15.722 | 3.930 | 7.00 |
| `table.thrash.pow2` | 15.477 | 3.869 | 15.00 |
| `string.find.pattern` | 15.114 | 3.778 | 10.00 |
| `collectgarbage.ephemeron.pow2_waitlist` | 15.002 | 3.750 | 26357.45 |
| `table.clear` | 14.401 | 3.600 | 12.00 |
| `package.seeall` | 14.238 | 3.559 | 12.00 |
| `vm.index` | 14.166 | 3.541 | 11.00 |
| `vm.call.metamethod` | 13.854 | 3.463 | 12.00 |
| `collectgarbage.step` | 13.558 | 3.389 | 199.00 |
| `string.format.s` | 13.299 | 3.324 | 11.00 |
| `coroutine.wrap.iterator` | 13.274 | 3.318 | 32.00 |
| `coroutine.resume` | 12.377 | 3.094 | 29.00 |
| `vm.move.loadk.loadbool.loadnil` | 12.304 | 3.076 | 5.00 |
| `vm.vararg` | 12.302 | 3.075 | 11.00 |
| `setfenv` | 12.103 | 3.025 | 11.00 |
| `setmetatable` | 11.683 | 2.920 | 11.00 |
| `string.format.q` | 10.930 | 2.732 | 1047.00 |
| `compiler.labels` | 10.611 | 2.652 | 101.00 |
| `vm.newcell.getcell.setcell.getupvalue.setupvalue.closure` | 10.436 | 2.609 | 12.00 |
| `table.concat` | 10.413 | 2.603 | 317.00 |
| `string.format.e.precision99` | 10.345 | 2.586 | 253.00 |
| `table.open_vararg_churn_near_cap` | 9.965 | 2.491 | 1637.00 |
| `coroutine.yield` | 9.700 | 2.425 | 29.00 |
| `compiler.constants` | 9.675 | 2.418 | 3540.00 |
| `string.format.g.precision99` | 9.344 | 2.336 | 245.00 |
| `vm.newtable.setlist.gettable.settable` | 9.074 | 2.268 | 14.00 |
| `compiler.upvalues` | 8.890 | 2.222 | 385.00 |
| `compiler.statements` | 8.795 | 2.198 | 16395.00 |
| `vm.arith.neg.not.len.concat` | 8.164 | 2.041 | 19.00 |
| `vm.foreachloop` | 8.154 | 2.038 | 22.00 |
| `compiler.expressions` | 8.043 | 2.010 | 7051.00 |
| `debug.traceback` | 7.547 | 1.886 | 353.00 |
| `math.fmod` | 6.833 | 1.708 | 13.00 |
| `vm.compare.test.jump` | 6.230 | 1.557 | 10.00 |
| `coroutine.create` | 5.983 | 1.495 | 20.00 |
| `coroutine.wrap` | 5.938 | 1.484 | 24.00 |
| `string.find.plain` | 5.125 | 1.281 | 212.00 |
| `string.format.f.precision99` | 5.054 | 1.263 | 1191.00 |
| `string.byte` | 4.305 | 1.076 | 260.00 |
| `string.gsub` | 3.646 | 0.911 | 2420.00 |
| `compiler.gotos` | 3.529 | 0.882 | 2391.00 |
| `string.rep` | 2.739 | 0.684 | 259.00 |
| `string.reverse` | 2.678 | 0.669 | 212.00 |
| `string.sub` | 2.588 | 0.647 | 212.00 |
| `unpack` | 2.511 | 0.627 | 259.00 |
| `compiler.lexer` | 1.903 | 0.475 | 989.00 |
| `table.new` | 1.317 | 0.329 | 103.00 |
| `vm.forprep.forloop` | 1.084 | 0.271 | 772.00 |
| `table.insert` | 0.627 | 0.156 | 263.00 |
| `string.buffer.put_relocate_near_cap` | 0.619 | 0.154 | 81932.00 |
| `table.remove` | 0.279 | 0.069 | 516.00 |
