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
- **Mandatory zero-drift parity, exhaustive `0..=exact_cost` budget sweeps, and differential fuzzing**: `crates/luagee_aot/tests/fuel_parity.rs` (mandatory strict 0-drift gate across 198 in-contract programs — all non-GC conformance scripts, AOT corner programs, benchmarks, and targeted probes including native-recursion, tree-walking interpreter, 40-statement tail-step, and left-everywhere tail-depth checks — plus 10 mid-segment host checkpoints), `crates/luagee_aot/tests/fuel_budget_sweep.rs` (sweeping every integer budget `0..=exact_cost` across 10 feature categories, 32 generated native-AOT programs across closed/open/left/seeds/GC-stress, and 9 DoS regression probes), and `fuzz/fuzz_targets/fuel_parity.rs` (libFuzzer differential fuel parity).
- **Release calibration (`examples/fuel_price.rs`) and tight-cap DoS probes**: times all registered standard-library functions, iterator returns, compiler phases, VM opcode groups, tight-cap allocator & 60k-live-table churn shapes (including captured-local churn) at `1.01x..1.25x` minimum cap, deep-stack (9,600-frame) introspection, invalid-key `next`, long-string table key lookups, `string.buffer` decode & compaction relocation, and `table.clone(N)+1` / power-of-two rehash probes in `--release` (`<= 60 ns/fuel` across all probes).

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
| `table.foreach`, `table.foreachi`, `next`, `pairs`, `ipairs` | Inspected slots / entries | 1 per empty slot skipped + call entry per callback; invalid `next` key pays `ERROR_COST` (4); walk stops where fuel stops | — |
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
| Creating a closure / captured binding | Upvalues copied <= `Limits::function_upvalues` (default 60, max 255); captured locals/params/loop vars | `CLOSURE_COST` (4) + 1 per 8 upvalues; `CELL_COST` (1) statically charged per captured binding | Cells counted before building function storage |
| `assert`, `error`, error location, host export | O(1) error location lookup + message bytes | `error` pays `ERROR_COST` (4) + `error_prefix(len)` (`len / 16`) when prepending location; error export to host pays `len / 16`; `assert(false, s)` reuses `s` without copying | — |
| `pcall`, `xpcall` | Arguments & results | 1 per 8 values; native handler pays call entry | Stack counted |
| `tonumber`, numeric string coercion (`+`, `for`, etc.) | String bytes | 1 + 1 per 16 bytes before parsing | — |
| `print`, implicit number formatting | Formatted bytes & decimal exponent work | 1 per argument + 1 per 16 output bytes; implicit decimal formatting prepays exponent work on non-integers (`default_format_fuel`) | — |
| `math.*`, `bit.*` | Constant or variadic arguments / `fmod` exponent gap / `bit.tohex` digits | Constant for unary/binary ops; 1 per 4 arguments for variadic `min`/`max`/`band`/`bor`/`bxor`; `math.fmod` prepays large exponent gaps; `bit.tohex` pays `digits / 8` | — |
| `debug.traceback`, `debug.getinfo`, `getfenv`/`setfenv` | O(1) frame indexing (`debug.*`, `error`) / O(log depth) env lookup (`getfenv`/`setfenv`); at most 22 visible traceback frames | Only visible frames formatted (`debug_traceback_frame` = 8 per frame + output `len / 16`); `debug.getinfo` pays `DEBUG_GETINFO_COST` (16) | `getinfo` table reserved against cap |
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
- **Fixed constant caps**: `#t` (64 probes), `__index` chains (100 links), `string.format` widths (99), native C-reentry nesting (`MAX_C_DEPTH = 200`, enforced identically across non-resumable builtins, `xpcall` handlers, coroutine resumes, and host callbacks in both engines), and cumulative active-call-chain Lua call depth (`Limits::call_depth`, enforced across main, resumed coroutines, and host callbacks in both engines) are bounded by hard limits rather than linear fuel loops. In AOT, non-self tail calls additionally consume native stack frames bounded proportionally to `Limits::call_depth` and caller frame size (at default `call_depth = 10,000`, up to ~800,000 frames for tiny non-yielding dispatchers, ~200,000–600,000 for medium/larger non-yielding functions such as message loops, lexers, and 40-statement helpers, and ~12,500 for yielding functions, with proportionally smaller ceilings at lower host `call_depth` limits) before raising `stack overflow`; ordinary recursion including mixed tail dispatch (such as tree-walking interpreters and 40-statement helpers) matches `Limits::call_depth`, while very large tail-calling bodies (e.g. hundreds of temporaries per tail frame) or long tail chains can hit the native ceiling first.

## Release Measurements with a 250,000-Fuel Call Limit

The release probe (`cargo run --locked --release -p luagee --example fuel_price`) exercises 165 named cases across all registered standard-library functions, iterator returns, compiler phases, VM opcode groups, deep-stack introspection, and adversarial GC/rehash/ephemeron/buffer/long-string-key/captured-local workloads (Linux `x86-64`, `--release`, 128 prepared host calls per sample, median of 5 samples per input; float grid covers 15 binary exponents, 7 precisions, and 2 widths per decimal conversion).

Excluding the setup-deferred single-rehash artifact (`table.thrash.pow2_65535`, which measures **15.74 ns/fuel** end-to-end when construction is billed), the worst-case sampled ratio across all remaining 164 cases is **45.164 ns/fuel** (`rawset`, ~11.29 ms per 250k fuel), with `string.buffer.decode_1b` at **32.180 ns/fuel**, `error` at **24.454 ns/fuel**, `collectgarbage.churn.near_cap` at **22.716 ns/fuel**, `pcall.next.invalid_key` at **19.911 ns/fuel**, `table.long_string_key_lookup` at **19.359 ns/fuel**, `debug.getinfo` at **17.607 ns/fuel**, `pcall.error.deep_stack` at **15.539 ns/fuel**, `debug.getinfo.churn_near_cap` at **15.263 ns/fuel**, `getfenv.deep_stack` at **12.260 ns/fuel**, `debug.traceback.deep_stack` at **9.654 ns/fuel**, `table.open_vararg_churn_near_cap` at **9.243 ns/fuel**, `vm.captured_local_churn_near_cap` at **6.713 ns/fuel**, `debug.getinfo.deep_stack` at **5.524 ns/fuel**, and `string.buffer.put_relocate_near_cap` at **0.577 ns/fuel**.

Across standalone 6-run isolated `--release` probes (500k–1M fuel), all deep-stack (9,600-frame) introspection cases stay strictly under **25 ns/fuel** in both engines with **0 fuel drift** (`debug.getinfo(20000)`: **6.74** interp / **1.56** AOT ns/fuel; `debug.traceback("", 20000)`: **13.15** interp / **4.79** AOT ns/fuel; `getfenv(9000)`: **11.51** interp / **3.00** AOT ns/fuel; `pcall(error, "x", 9000)`: **23.01** interp / **2.90** AOT ns/fuel), `pcall(next, t, "missing")` measures **22.21 ns/fuel** (21.93–22.81), and 60,000-live-table captured-local churn at a 7 MB cap measures **15.65 ns/fuel** (14.97–17.52).

| Operation or workload | ns/fuel | Projected ms / 250k fuel | Mean fuel / call at sampled max |
|---|---:|---:|---:|
| `table.thrash.pow2_65535` *(128 calls after untimed 65,535-key setup; 15.74 ns/fuel end-to-end)* | 198.761 | 49.690 | 15.00 |
| `rawset` | 45.164 | 11.291 | 2.00 |
| `string.format.f` | 34.668 | 8.667 | 13.00 |
| `string.format.g` | 33.910 | 8.477 | 13.00 |
| `tonumber.base` | 32.588 | 8.147 | 3.00 |
| `string.format.e` | 32.326 | 8.081 | 11.00 |
| `tostring.integer` | 32.273 | 8.068 | 3.00 |
| `string.buffer.decode_1b` | 32.180 | 8.045 | 8.00 |
| `print` | 31.564 | 7.891 | 4.00 |
| `math.pow` | 31.562 | 7.890 | 4.00 |
| `type` | 28.934 | 7.233 | 3.00 |
| `pcall` | 28.001 | 7.000 | 4.00 |
| `math.tan` | 27.160 | 6.790 | 4.00 |
| `string.format.p` | 27.150 | 6.787 | 8.00 |
| `math.tanh` | 27.083 | 6.770 | 4.00 |
| `xpcall` | 26.697 | 6.674 | 13.00 |
| `next` | 26.325 | 6.581 | 3.00 |
| `ipairs.iterator` | 26.299 | 6.574 | 3.00 |
| `collectgarbage.count` | 26.195 | 6.548 | 3.00 |
| `vm.call.tailcall.return` | 26.190 | 6.547 | 5.00 |
| `select` | 26.143 | 6.535 | 3.00 |
| `math.sin` | 26.083 | 6.520 | 4.00 |
| `string.gmatch` | 26.005 | 6.501 | 4.00 |
| `math.cos` | 25.849 | 6.462 | 4.00 |
| `table.foreach` | 25.828 | 6.457 | 262.00 |
| `getfenv` | 24.994 | 6.248 | 3.00 |
| `getmetatable` | 24.968 | 6.242 | 3.00 |
| `rawget` | 24.942 | 6.235 | 3.00 |
| `dofile` | 24.812 | 6.203 | 31.00 |
| `math.cosh` | 24.792 | 6.198 | 4.00 |
| `math.sinh` | 24.753 | 6.188 | 4.00 |
| `math.exp` | 24.517 | 6.129 | 4.00 |
| `error` | 24.454 | 6.113 | 7.00 |
| `pairs` | 24.419 | 6.104 | 3.00 |
| `math.log` | 24.382 | 6.095 | 4.00 |
| `select.count` | 23.976 | 5.994 | 3.00 |
| `math.log10` | 23.970 | 5.992 | 4.00 |
| `rawequal` | 23.716 | 5.929 | 3.00 |
| `math.atan` | 23.501 | 5.875 | 4.00 |
| `gcinfo` | 23.325 | 5.831 | 3.00 |
| `math.asin` | 23.306 | 5.826 | 4.00 |
| `module` | 23.296 | 5.824 | 8.04 |
| `math.acos` | 23.246 | 5.811 | 4.00 |
| `coroutine.status` | 22.974 | 5.743 | 4.00 |
| `vm.newindex` | 22.875 | 5.718 | 4.00 |
| `assert` | 22.778 | 5.694 | 3.00 |
| `collectgarbage.churn.near_cap` | 22.716 | 5.679 | 14340.00 |
| `vm.return` | 22.308 | 5.577 | 2.00 |
| `tonumber` | 22.306 | 5.576 | 4.00 |
| `string.format.a` | 21.978 | 5.494 | 10.00 |
| `table.sort` | 21.860 | 5.465 | 95.00 |
| `bit.rol` | 21.759 | 5.439 | 4.00 |
| `bit.lshift` | 21.722 | 5.430 | 4.00 |
| `bit.ror` | 21.701 | 5.425 | 4.00 |
| `bit.arshift` | 21.662 | 5.415 | 4.00 |
| `require.preload` | 21.618 | 5.404 | 15.00 |
| `bit.rshift` | 21.583 | 5.395 | 4.00 |
| `math.frexp` | 21.466 | 5.366 | 4.00 |
| `loadstring` | 21.320 | 5.330 | 29.00 |
| `load` | 21.255 | 5.313 | 29.00 |
| `math.sqrt` | 21.037 | 5.259 | 4.00 |
| `bit.bnot` | 20.957 | 5.239 | 4.00 |
| `bit.bswap` | 20.839 | 5.209 | 4.00 |
| `bit.tobit` | 20.800 | 5.200 | 4.00 |
| `math.ceil` | 20.253 | 5.063 | 4.00 |
| `string.gmatch.iterator` | 20.241 | 5.060 | 10.00 |
| `math.deg` | 20.134 | 5.033 | 4.00 |
| `math.atan2` | 20.131 | 5.032 | 5.00 |
| `table.foreachi` | 20.119 | 5.029 | 520.00 |
| `math.rad` | 20.076 | 5.019 | 4.00 |
| `pcall.next.invalid_key` | 19.911 | 4.977 | 8.00 |
| `string.format.x` | 19.791 | 4.947 | 7.00 |
| `string.upper` | 19.716 | 4.929 | 212.00 |
| `string.lower` | 19.642 | 4.910 | 212.00 |
| `bit.tohex` | 19.584 | 4.896 | 5.00 |
| `table.long_string_key_lookup` | 19.359 | 4.839 | 3.00 |
| `string.format.d` | 19.132 | 4.783 | 7.00 |
| `string.format.o` | 19.075 | 4.768 | 7.00 |
| `table.getn` | 18.943 | 4.735 | 4.00 |
| `require.cached` | 18.938 | 4.734 | 4.06 |
| `table.maxn` | 18.921 | 4.730 | 4.00 |
| `string.len` | 18.826 | 4.706 | 4.00 |
| `string.char` | 18.696 | 4.674 | 7.00 |
| `vm.getglobal.setglobal` | 18.679 | 4.669 | 3.00 |
| `load.reader` | 18.663 | 4.665 | 43.00 |
| `math.ldexp` | 18.128 | 4.532 | 5.00 |
| `coroutine.isyieldable` | 18.041 | 4.510 | 4.00 |
| `string.format.u` | 17.902 | 4.475 | 7.00 |
| `debug.getinfo` | 17.607 | 4.401 | 20.00 |
| `vm.selfmethod` | 17.455 | 4.363 | 8.00 |
| `pcall.error` | 17.279 | 4.319 | 8.00 |
| `coroutine.running` | 16.945 | 4.236 | 4.00 |
| `string.format.c` | 16.907 | 4.226 | 7.00 |
| `math.randomseed` | 16.810 | 4.202 | 4.00 |
| `collectgarbage.ephemeron.reverse` | 16.798 | 4.199 | 12518.96 |
| `string.match` | 16.632 | 4.158 | 10.00 |
| `math.random` | 16.468 | 4.117 | 5.00 |
| `string.format.i` | 16.212 | 4.053 | 8.00 |
| `math.abs` | 16.185 | 4.046 | 5.00 |
| `math.floor` | 16.029 | 4.007 | 5.00 |
| `ipairs` | 15.928 | 3.982 | 8.00 |
| `bit.band` | 15.822 | 3.955 | 7.00 |
| `bit.bor` | 15.811 | 3.952 | 7.00 |
| `bit.bxor` | 15.787 | 3.946 | 7.00 |
| `table.move` | 15.541 | 3.885 | 260.00 |
| `pcall.error.deep_stack` | 15.539 | 3.884 | 128008.00 |
| `math.max` | 15.308 | 3.827 | 7.00 |
| `debug.getinfo.churn_near_cap` | 15.263 | 3.815 | 5124.00 |
| `math.modf` | 15.232 | 3.808 | 5.00 |
| `math.min` | 15.162 | 3.790 | 7.00 |
| `table.thrash.pow2` | 14.417 | 3.604 | 15.00 |
| `string.find.pattern` | 14.409 | 3.602 | 10.00 |
| `collectgarbage.ephemeron.pow2_waitlist` | 14.077 | 3.519 | 26357.45 |
| `tostring` | 14.043 | 3.510 | 19.00 |
| `vm.call.metamethod` | 13.776 | 3.444 | 12.00 |
| `vm.index` | 13.470 | 3.367 | 11.00 |
| `package.seeall` | 13.240 | 3.310 | 12.00 |
| `string.format.s` | 13.099 | 3.274 | 11.00 |
| `table.clear` | 12.986 | 3.246 | 12.00 |
| `coroutine.wrap.iterator` | 12.643 | 3.160 | 32.00 |
| `getfenv.deep_stack` | 12.260 | 3.065 | 108008.00 |
| `vm.vararg` | 12.218 | 3.054 | 11.00 |
| `collectgarbage.step` | 12.192 | 3.048 | 199.00 |
| `coroutine.resume` | 11.978 | 2.994 | 29.00 |
| `setfenv` | 11.691 | 2.922 | 11.00 |
| `vm.move.loadk.loadbool.loadnil` | 11.678 | 2.919 | 5.00 |
| `setmetatable` | 10.936 | 2.734 | 11.00 |
| `string.format.q` | 10.671 | 2.667 | 1223.00 |
| `compiler.labels` | 10.272 | 2.568 | 101.00 |
| `table.concat` | 9.769 | 2.442 | 317.00 |
| `string.format.e.precision99` | 9.766 | 2.441 | 253.00 |
| `debug.traceback.deep_stack` | 9.654 | 2.413 | 108008.00 |
| `vm.newcell.getcell.setcell.getupvalue.setupvalue.closure` | 9.260 | 2.315 | 13.00 |
| `table.open_vararg_churn_near_cap` | 9.243 | 2.310 | 1637.00 |
| `vm.arith.neg.not.len.concat` | 9.207 | 2.301 | 19.00 |
| `coroutine.yield` | 9.203 | 2.300 | 29.00 |
| `compiler.constants` | 8.873 | 2.218 | 3540.00 |
| `compiler.upvalues` | 8.869 | 2.217 | 385.00 |
| `string.format.g.precision99` | 8.853 | 2.213 | 245.00 |
| `vm.newtable.setlist.gettable.settable` | 8.794 | 2.198 | 14.00 |
| `compiler.statements` | 8.369 | 2.092 | 16395.00 |
| `vm.foreachloop` | 8.144 | 2.036 | 22.00 |
| `compiler.expressions` | 7.421 | 1.855 | 7051.00 |
| `debug.traceback` | 7.170 | 1.792 | 353.00 |
| `vm.captured_local_churn_near_cap` | 6.713 | 1.678 | 3588.00 |
| `math.fmod` | 6.629 | 1.657 | 13.00 |
| `vm.compare.test.jump` | 6.128 | 1.532 | 10.00 |
| `coroutine.wrap` | 5.955 | 1.488 | 24.00 |
| `coroutine.create` | 5.803 | 1.450 | 20.00 |
| `debug.getinfo.deep_stack` | 5.524 | 1.381 | 108008.00 |
| `string.format.f.precision99` | 4.775 | 1.193 | 1191.00 |
| `string.find.plain` | 4.412 | 1.103 | 212.00 |
| `string.byte` | 4.115 | 1.028 | 260.00 |
| `string.gsub` | 3.446 | 0.861 | 2420.00 |
| `compiler.gotos` | 3.316 | 0.829 | 2391.00 |
| `string.rep` | 2.589 | 0.647 | 259.00 |
| `string.reverse` | 2.585 | 0.646 | 212.00 |
| `string.sub` | 2.437 | 0.609 | 212.00 |
| `unpack` | 2.283 | 0.570 | 259.00 |
| `compiler.lexer` | 2.140 | 0.535 | 989.00 |
| `table.new` | 1.322 | 0.330 | 103.00 |
| `vm.forprep.forloop` | 1.106 | 0.276 | 772.00 |
| `table.insert` | 0.613 | 0.153 | 263.00 |
| `string.buffer.put_relocate_near_cap` | 0.577 | 0.144 | 81932.00 |
| `table.remove` | 0.275 | 0.068 | 516.00 |
