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
- **Mandatory zero-drift parity, exhaustive `0..=exact_cost` budget sweeps, and differential fuzzing**: `crates/luagee_aot/tests/fuel_parity.rs` (mandatory strict 0-drift gate across 34 in-contract programs and 10 mid-segment host checkpoints), `crates/luagee_aot/tests/fuel_budget_sweep.rs` (sweeping every integer budget `0..=exact_cost` across 10 feature categories plus generated native-AOT batches), and `fuzz/fuzz_targets/fuel_parity.rs` (libFuzzer differential fuel parity).
- **Release calibration (`examples/fuel_price.rs`) and tight-cap DoS probes**: times all registered standard-library functions, iterator returns, compiler phases, VM opcode groups, 20 tight-cap allocator shapes at `1.0x..2.0x` minimum cap, and `table.clone(N)+1` / power-of-two rehash probes in `--release` (`<= 60 ns/fuel` across all DoS probes).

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
| `unpack`, `select`, varargs, `{...}`, table constructors with open tails | Values moved | 1 per 8 values | Stack / table storage charged first |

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
| `assert`, `error`, error location, host export | Message bytes | Error export to host pays `len / 16`; `assert(false, s)` reuses `s` without copying | — |
| `pcall`, `xpcall` | Arguments & results | 1 per 8 values; native handler pays call entry | Stack counted |
| `tonumber`, numeric string coercion (`+`, `for`, etc.) | String bytes | 1 + 1 per 16 bytes before parsing | — |
| `print`, implicit number formatting | Formatted bytes & decimal exponent work | 1 per argument + 1 per 16 output bytes; implicit decimal formatting prepays exponent work on non-integers (`default_format_fuel`) | — |
| `math.*`, `bit.*` | Constant or variadic arguments / `fmod` exponent gap / `bit.tohex` digits | Constant for unary/binary ops; 1 per 4 arguments for variadic `min`/`max`/`band`/`bor`/`bxor`; `math.fmod` prepays large exponent gaps; `bit.tohex` pays `digits / 8` | — |
| `debug.traceback`, `debug.getinfo` | At most 22 visible frames | Only visible frames indexed; each frame and name scan prepaid before rendering | `getinfo` table reserved against cap |
| `newproxy`, userdata, `string.buffer.new` | Canonical object cost | `USERDATA_COST` (8) (+ `TABLE_COST` (4) for `newproxy(true)`); `BUFFER_COST` (10) | Reserved against cap |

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
- **Amortized hash growth (`table.thrash.pow2_65535`)**: because hash table growth/rehash charges zero dynamic fuel and relies on 25% growth slack, a micro-benchmark that pre-fills a 65,535-entry table during untimed setup and then runs only 128 timed calls measures the one-time setup-deferred rehash amortized over 128 calls (~208 ns/fuel in `fuel_price`). When table construction is billed inside the same call (`table.thrash.pow2_65535_full`), the full build + 16,384 delete/insert thrash runs at **15.74 ns/fuel**, and `table.clone(256..65536) + 1` runs at **1.41–6.76 ns/fuel**.
- **Fixed constant caps**: `#t` (64 probes), `__index` chains (100 links), `string.format` widths (99), and coroutine frame depth (`Limits::call_depth`) are bounded by hard limits rather than linear fuel loops.

## Release Measurements with a 250,000-Fuel Call Limit

The release probe (`cargo run --locked --release -p luagee --example fuel_price`) exercises 153 named cases across all registered standard-library functions, iterator returns, compiler phases, VM opcode groups, and adversarial GC/rehash/ephemeron workloads (Linux `x86-64`, `--release`, 128 prepared host calls per sample, median of 5 samples per input; float grid covers 15 binary exponents, 7 precisions, and 2 widths per decimal conversion).

Excluding the setup-deferred single-rehash artifact (`table.thrash.pow2_65535`, which measures **15.74 ns/fuel** end-to-end when construction is billed), the worst-case sampled ratio across the remaining 152 cases is **61.78 ns/fuel** (`error`, ~15.45 ms per 250k fuel), with `debug.getinfo` at **45.09 ns/fuel** and `collectgarbage.churn.near_cap` at **24.04 ns/fuel**. Across the separate 22-workload tight-cap allocator sweep (`1.00x..2.00x` minimum memory cap, net of process startup) plus all 6 rehash/`table.clone`/ephemeron DoS probes under zero-fuel automatic GC, the worst-case ratio is **55.37 ns/fuel** (`weakval_str_60k@100%`, strictly `<= 60 ns/fuel`).

| Operation or workload | ns/fuel | Projected ms / 250k fuel | Mean fuel / call at sampled max |
|---|---:|---:|---:|
| `table.thrash.pow2_65535` *(128 calls after untimed 65,535-key setup; 15.74 ns/fuel end-to-end)* | 208.471 | 52.117 | 15.00 |
| `error` | 61.783 | 15.445 | 3.00 |
| `debug.getinfo` | 45.094 | 11.273 | 8.00 |
| `rawset` | 44.500 | 11.125 | 2.00 |
| `xpcall` | 39.763 | 9.940 | 9.00 |
| `pcall.error` | 36.437 | 9.109 | 4.00 |
| `string.format.f` | 34.825 | 8.706 | 13.00 |
| `tostring.integer` | 34.179 | 8.544 | 3.00 |
| `string.format.g` | 33.964 | 8.491 | 13.00 |
| `string.format.e` | 33.885 | 8.471 | 11.00 |
| `math.pow` | 32.287 | 8.071 | 4.00 |
| `tonumber.base` | 32.065 | 8.016 | 3.00 |
| `print` | 31.250 | 7.812 | 4.00 |
| `type` | 30.473 | 7.618 | 3.00 |
| `string.char` | 30.426 | 7.606 | 7.00 |
| `pcall` | 29.683 | 7.420 | 4.00 |
| `math.tan` | 28.080 | 7.020 | 4.00 |
| `ipairs.iterator` | 27.864 | 6.966 | 3.00 |
| `table.foreach` | 27.658 | 6.914 | 262.00 |
| `vm.call.tailcall.return` | 27.176 | 6.794 | 5.00 |
| `math.cos` | 26.984 | 6.746 | 4.00 |
| `math.tanh` | 26.984 | 6.746 | 4.00 |
| `collectgarbage.count` | 26.979 | 6.744 | 3.00 |
| `string.gmatch` | 26.513 | 6.628 | 4.00 |
| `next` | 26.354 | 6.588 | 3.00 |
| `math.sin` | 26.279 | 6.569 | 4.00 |
| `select` | 25.700 | 6.425 | 3.00 |
| `math.cosh` | 25.320 | 6.330 | 4.00 |
| `math.sinh` | 25.205 | 6.301 | 4.00 |
| `rawget` | 25.203 | 6.300 | 3.00 |
| `math.exp` | 25.087 | 6.271 | 4.00 |
| `getfenv` | 24.968 | 6.242 | 3.00 |
| `dofile` | 24.910 | 6.227 | 31.00 |
| `pairs` | 24.812 | 6.203 | 3.00 |
| `string.format.p` | 24.684 | 6.171 | 8.00 |
| `math.log10` | 24.500 | 6.125 | 4.00 |
| `math.log` | 24.498 | 6.124 | 4.00 |
| `getmetatable` | 24.421 | 6.105 | 3.00 |
| `collectgarbage.churn.near_cap` | 24.039 | 6.009 | 14340.00 |
| `rawequal` | 23.979 | 5.994 | 3.00 |
| `coroutine.status` | 23.775 | 5.943 | 4.00 |
| `math.acos` | 23.775 | 5.943 | 4.00 |
| `math.asin` | 23.697 | 5.924 | 4.00 |
| `math.atan` | 23.482 | 5.870 | 4.00 |
| `module` | 23.257 | 5.814 | 8.04 |
| `tonumber` | 23.207 | 5.801 | 4.00 |
| `vm.newindex` | 23.148 | 5.787 | 4.00 |
| `select.count` | 23.039 | 5.759 | 3.00 |
| `vm.return` | 22.855 | 5.713 | 2.00 |
| `gcinfo` | 22.567 | 5.641 | 3.00 |
| `assert` | 22.489 | 5.622 | 3.00 |
| `bit.lshift` | 22.306 | 5.576 | 4.00 |
| `table.sort` | 22.294 | 5.573 | 95.00 |
| `math.frexp` | 22.228 | 5.557 | 4.00 |
| `bit.rol` | 22.189 | 5.547 | 4.00 |
| `bit.rshift` | 22.052 | 5.513 | 4.00 |
| `require.preload` | 21.936 | 5.484 | 15.00 |
| `bit.ror` | 21.818 | 5.454 | 4.00 |
| `bit.arshift` | 21.623 | 5.405 | 4.00 |
| `string.format.a` | 21.478 | 5.369 | 10.00 |
| `loadstring` | 21.465 | 5.366 | 29.00 |
| `math.sqrt` | 21.427 | 5.356 | 4.00 |
| `load` | 21.379 | 5.344 | 29.00 |
| `bit.bnot` | 21.230 | 5.307 | 4.00 |
| `bit.bswap` | 21.193 | 5.298 | 4.00 |
| `bit.tobit` | 21.132 | 5.283 | 4.00 |
| `math.ceil` | 21.076 | 5.269 | 4.00 |
| `math.rad` | 20.800 | 5.200 | 4.00 |
| `math.deg` | 20.605 | 5.151 | 4.00 |
| `string.gmatch.iterator` | 20.539 | 5.134 | 10.00 |
| `math.atan2` | 20.443 | 5.110 | 5.00 |
| `string.upper` | 20.215 | 5.053 | 212.00 |
| `string.lower` | 20.208 | 5.052 | 212.00 |
| `table.foreachi` | 20.185 | 5.046 | 520.00 |
| `string.format.x` | 20.003 | 5.000 | 7.00 |
| `bit.tohex` | 19.395 | 4.848 | 5.00 |
| `load.reader` | 19.391 | 4.847 | 42.00 |
| `string.format.o` | 19.389 | 4.847 | 7.00 |
| `string.format.d` | 19.222 | 4.805 | 7.00 |
| `table.maxn` | 19.216 | 4.804 | 4.00 |
| `require.cached` | 19.151 | 4.787 | 4.06 |
| `vm.getglobal.setglobal` | 19.020 | 4.755 | 3.00 |
| `string.match` | 18.675 | 4.668 | 10.00 |
| `math.ldexp` | 18.660 | 4.665 | 5.00 |
| `table.getn` | 18.550 | 4.637 | 4.00 |
| `vm.selfmethod` | 18.149 | 4.537 | 8.00 |
| `string.len` | 18.140 | 4.535 | 4.00 |
| `string.format.u` | 18.103 | 4.525 | 7.00 |
| `coroutine.isyieldable` | 17.611 | 4.402 | 4.00 |
| `collectgarbage.ephemeron.reverse` | 17.149 | 4.287 | 12518.96 |
| `coroutine.running` | 16.964 | 4.241 | 4.00 |
| `math.randomseed` | 16.906 | 4.226 | 4.00 |
| `math.random` | 16.687 | 4.171 | 5.00 |
| `string.format.c` | 16.660 | 4.165 | 7.00 |
| `table.move` | 16.595 | 4.148 | 260.00 |
| `string.format.i` | 16.378 | 4.094 | 8.00 |
| `math.abs` | 16.359 | 4.089 | 5.00 |
| `bit.band` | 16.258 | 4.064 | 7.00 |
| `math.floor` | 16.218 | 4.054 | 5.00 |
| `bit.bxor` | 16.213 | 4.053 | 7.00 |
| `bit.bor` | 16.190 | 4.047 | 7.00 |
| `ipairs` | 16.153 | 4.038 | 8.00 |
| `string.find.pattern` | 16.085 | 4.021 | 10.00 |
| `math.min` | 15.878 | 3.969 | 7.00 |
| `math.max` | 15.800 | 3.950 | 7.00 |
| `tostring` | 15.386 | 3.846 | 19.00 |
| `math.modf` | 15.153 | 3.788 | 5.00 |
| `collectgarbage.ephemeron.pow2_waitlist` | 14.364 | 3.591 | 26357.45 |
| `table.thrash.pow2` | 14.297 | 3.574 | 15.00 |
| `vm.index` | 13.762 | 3.440 | 11.00 |
| `vm.call.metamethod` | 13.606 | 3.401 | 12.00 |
| `table.clear` | 13.514 | 3.378 | 12.00 |
| `package.seeall` | 13.430 | 3.357 | 12.00 |
| `string.format.s` | 12.936 | 3.234 | 11.00 |
| `collectgarbage.step` | 12.639 | 3.159 | 199.00 |
| `coroutine.wrap.iterator` | 12.442 | 3.110 | 32.00 |
| `vm.vararg` | 12.438 | 3.109 | 11.00 |
| `setfenv` | 12.046 | 3.011 | 11.00 |
| `vm.move.loadk.loadbool.loadnil` | 11.975 | 2.993 | 5.00 |
| `setmetatable` | 11.384 | 2.846 | 11.00 |
| `coroutine.resume` | 11.373 | 2.843 | 29.00 |
| `string.format.q` | 11.142 | 2.785 | 1047.00 |
| `compiler.labels` | 10.604 | 2.651 | 101.00 |
| `vm.newcell.getcell.setcell.getupvalue.setupvalue.closure` | 10.416 | 2.604 | 12.00 |
| `table.concat` | 10.149 | 2.537 | 317.00 |
| `string.format.e.precision99` | 10.047 | 2.511 | 253.00 |
| `coroutine.yield` | 9.446 | 2.361 | 29.00 |
| `compiler.constants` | 9.113 | 2.278 | 3540.00 |
| `vm.newtable.setlist.gettable.settable` | 9.113 | 2.278 | 14.00 |
| `string.format.g.precision99` | 9.057 | 2.264 | 245.00 |
| `compiler.upvalues` | 8.759 | 2.189 | 385.00 |
| `vm.foreachloop` | 8.172 | 2.043 | 22.00 |
| `vm.arith.neg.not.len.concat` | 8.111 | 2.027 | 19.00 |
| `debug.traceback` | 7.904 | 1.976 | 353.00 |
| `compiler.statements` | 7.884 | 1.971 | 16395.00 |
| `compiler.expressions` | 7.738 | 1.934 | 7051.00 |
| `math.fmod` | 6.635 | 1.658 | 13.00 |
| `string.find.plain` | 6.420 | 1.605 | 212.00 |
| `vm.compare.test.jump` | 6.121 | 1.530 | 10.00 |
| `coroutine.create` | 5.968 | 1.492 | 20.00 |
| `coroutine.wrap` | 5.883 | 1.470 | 24.00 |
| `string.format.f.precision99` | 4.904 | 1.226 | 1191.00 |
| `string.byte` | 4.115 | 1.028 | 260.00 |
| `string.gsub` | 3.589 | 0.897 | 2420.00 |
| `compiler.gotos` | 3.533 | 0.883 | 2391.00 |
| `string.rep` | 2.677 | 0.669 | 259.00 |
| `string.reverse` | 2.632 | 0.658 | 212.00 |
| `string.sub` | 2.541 | 0.635 | 212.00 |
| `unpack` | 2.345 | 0.586 | 259.00 |
| `compiler.lexer` | 1.948 | 0.487 | 989.00 |
| `table.new` | 1.279 | 0.319 | 103.00 |
| `vm.forprep.forloop` | 1.154 | 0.288 | 772.00 |
| `table.insert` | 0.607 | 0.151 | 263.00 |
| `table.remove` | 0.264 | 0.066 | 516.00 |
