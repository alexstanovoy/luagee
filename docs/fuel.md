# Fuel and Memory Accounting

Every place where a Lua script controls how much CPU work the interpreter performs or how much memory it allocates is bounded and prepaid. Two invariants govern every operation in `luagee`:

1. **Fuel before work**: script-sized work is charged against fuel **before** execution (or bounded by a small fixed constant). A call stopped by `Error::Limit` has performed no more work than its spent fuel paid for and leaves VM state valid.
2. **Memory before reservation**: every heap allocation, arena growth, table rebuild, string intern, and declared userdata payload is charged against `Limits::memory` **before** backing storage is reserved.

Two verification layers enforce these invariants continuously:

- **Deterministic work counters (`src/work/tests.rs`)**: test-only counters instrumented directly at every script-sized loop (`src/work.rs`) verify across sizes `64`, `1024`, and `16384` that counted work stays within fuel spent, half fuel stops cleanly without mutating state past half work, exact fuel succeeds, and one fuel less fails.
- **149-probe release calibration (`examples/fuel_price.rs`)**: times every registered standard-library function, iterator return, compiler phase, and VM opcode group in `--release` to bound worst-case wall time per unit of fuel.

## Per-Operation Fuel & Memory Contracts

### Tables & Metamethods

| Operation | Work bound | Prepaid fuel rule | Memory check |
|---|---|---|---|
| `t[k]`, `t[k] = v`, `rawget`, `rawset` | Host-keyed SipHash-1-3, load factor <= 0.5 (expected O(1) probes) | 1 per instruction; writes pay copying, hash-to-array migration (1 per moved key), and table rebuilds before mutation | Growth charged through write budget before reservation |
| `table.new(narray, nhash)` | Hints capped at 4096 | Hash capacity hints prepaid before reserving | Storage counted against `Limits::memory` before allocation |
| `__index` / `__newindex` chains | Capped at 100 links | 1 per link (1-hop table fast path stays constant) | — |
| `#t`, `table.getn` | Binary search over array part (<= 64 probes) | Constant | — |
| `table.insert`, `table.remove`, `table.move` | Elements shifted | 1 per move before shifting | Checked on write path |
| `table.concat` | Pieces and output bytes (unused separator not copied) | Each piece and output length before copying | `Limits::string_length` and heap cap |
| `table.sort` | O(n log n) comparisons | 1 per comparison plus comparator (1 per native call, 4 before synchronous Lua callback) | O(log n) range stack |
| `table.maxn` | Retained array tail + hash slots | 1 per 8 inspected slots; scan stops where fuel stops | — |
| `table.clear` | Retained slots | 1 per 8 slots | — |
| `table.foreach`, `table.foreachi`, `next`, `pairs`, `ipairs` | Inspected slots / entries | 1 per empty slot stepped over + 1 per native call (4 per Lua callback); walk stops where fuel stops | — |
| `unpack`, `select`, varargs, `{...}`, table constructors (`SETLIST`) | Values moved | 1 per 8 values | Stack / table storage charged first |

### Strings & Patterns

| Operation | Work bound | Prepaid fuel rule | Memory check |
|---|---|---|---|
| `..`, `string.rep`, `sub`, `upper`, `lower`, `reverse`, `byte`, `char`, `format('%s')` | Input / output bytes (`string.rep` doubles prefix; unused separator not copied) | 1 per 16 bytes before copying | `Limits::string_length`, then heap cap |
| `string.format` (decimal, integer, hex, `%q`, `%p`) | Width/precision <= 99; flags bounded by string length | Prepay field width, precision above 6, large binary/integer exponents, padding, and `%q` escaping (1 per 4 input bytes) before rendering | `Limits::string_length` |
| `string.find(s, p, i, true)` | Source + needle bytes | Plain-pattern check (1 per 16 bytes) + linear search prepaid before scanning | — |
| `find`, `match`, `gmatch`, `gsub` with patterns | Match steps; recursion <= `pattern_depth`; <= 32 captures | Parsing prepaid at 1 per 16 pattern/set bytes without dropping short-set remainders (strictly fixed-size inline analyzed form for <= 32 ops and <= 16 distinct sets; oversized or malformed patterns fall back to the lazy bytewise matcher); 1 per search/scan/backtrack step and per 4 straight-line ops (16 literal bytes); back-references, balances, and replacements prepaid before copying | `Limits::string_length` for `gsub` output; fixed-size inline analyzed form accounted in resumable `gsub` continuations |
| String equality & `<` | Interned strings compare by handle identity; `<` compares bytes | 1 per 16 bytes for `<`; constant for `==`, `#s`, `tostring(s)` | — |
| Interning a new string & index growth | String bytes; index rebuild slots | `ALLOCATION_FUEL` + 1 per 16 bytes (`Vm::new_string`); string-index growth prepaid at 1 per 8 old slots before allocating | Reserved via bounded `Arena::reserve` |

### Base Library, Errors, Loading & Compilation

| Operation | Work bound | Prepaid fuel rule | Memory check |
|---|---|---|---|
| `loadstring`, `load`, `require`, `dofile` | Source bytes <= `module_size`; tokens; upvalues taken; cross-block jumps | 1 per 4 source bytes before parsing (`load(reader)` pays per piece before copying); `TOKEN_FUEL` (8) per token as lexed; `CAPTURE_FUEL` (4) per upvalue captured through nested functions (O(1) local name lookup, zero nested scan); cross-block pending jumps prepaid; refused binary bytecode chunks cost constant fuel with zero copy | `Limits::module_size`, `Limits::modules`, then heap cap (`PROTO_OVERHEAD` = 256 B) |
| Creating a closure | Upvalues copied <= `Limits::function_upvalues` (default 60, max 255) | `ALLOCATION_FUEL` + 1 per 8 upvalues before copying any cells | Cells counted before building function storage |
| `assert`, `error`, error location, error naming, host export | Message bytes; code/locals scanned for register name | `assert(false, s)` reuses `s` without copying; Lua frame location copies/hashes at 2 per 16 bytes; register naming scans at 1 per 8 units stopping on fuel; exporting error message to host pays 1 per 16 bytes before conversion | — |
| `pcall`, `xpcall` | Arguments & results | 1 per 8 values; native handler pays 1 per call | Stack counted |
| `tonumber`, numeric string coercion (`+`, `for`, etc.) | String bytes | 1 + 1 per 16 bytes before parsing | — |
| `print`, implicit number formatting | Formatted bytes & decimal exponent work | 1 per 16 bytes; implicit decimal formatting prepays exponent work (small integers and non-finite values use the fast path) | — |
| `math.*`, `bit.*` | Constant or variadic arguments / `fmod` exponent gap / `bit.tohex` digits | Constant for unary/binary ops; 1 per 4 arguments for variadic `min`/`max`/`band`/`bor`/`bxor` and `string.char`; `math.fmod` prepays large exponent gaps | — |
| `debug.traceback`, `debug.getinfo` | At most 22 visible frames | Only visible frames indexed; each frame and name scan prepaid before rendering | `getinfo` table via `Arena::reserve` |
| Constant base helpers (`select('#', ...)`, `type`, `rawequal`, `getmetatable`, `setmetatable`, `getfenv`, `setfenv`, `gcinfo`, `collectgarbage`) | Constant (`getfenv(level)` indexes frames directly; invalid `collectgarbage` option not copied) | Constant | — |

### Coroutines, Garbage Collector & Host Boundaries

| Operation | Work bound | Prepaid fuel rule | Memory check |
|---|---|---|---|
| `coroutine.create`, `coroutine.wrap` | Constant | `ALLOCATION_FUEL` | `Arena::reserve` |
| `coroutine.resume`, `coroutine.yield`, wrapped call | Passed values (boundary frame cached, no walk) | 1 per 8 values | Stack counted |
| GC roots | Running stack, pins, frames, fixed names (including nil registers) | 1 per 4 roots | — |
| GC marking & ephemerons | Object slots (tables/coroutine stacks traced in pieces <= 4096) | 1 per 4 units before tracing each piece; already-marked/empty slots cost 0; coroutine switch retraces in paid pieces rather than copying | Gray worklist growth counted as memory |
| GC sweeping & string-index shrink | Arena slots | 1 per 4 slots before stepping; sweep pauses cleanly on fuel at any slot/arena and resumes next call; string-index shrink paid before rebuilding | Freed storage refunded deterministically |
| `Lua::call` (host -> Lua) | Arguments & results | `1 + args / 8` to enter + callee work (1 for native callee, or Lua instructions; empty native and empty Lua function both cost 2) + `1 + results / 8` on return | Stack counted |
| `Vm::call` (callback -> Lua) | Arguments & results | `1 + args / 8` in + callee (1 for native) + `1 + results / 8` out | Stack counted |
| Host setup (`Lua::load`, `pin`, `string`, `set_global`, `collect`) & callbacks | Trusted Rust host code | Host setup runs outside script tick fuel (still enforces memory and string-length caps); callbacks bill custom work with `Vm::charge_fuel` | Memory and string limits enforced |

## Known Calibration Boundaries

- **Per-token compilation pricing**: `TOKEN_FUEL` (8) bounds worst-case syntax constructs (~20–32 ns/fuel on nested tables/globals), so trivial 1-byte tokens (`;`) or comments are overcharged relative to wall time (~1–2 ns/fuel); typical Lua code averages 10–17 ns/fuel. At default `fuel_per_call` (500,000), a single script `load` handles ~180–240 KB of typical Lua source; hosts loading larger modules can either raise `fuel_per_call` or load them via `Lua::load` outside script fuel.
- **Expected-O(1) keyed hashing**: individual hash probe steps are not separately metered because host-keyed SipHash-1-3 prevents adversarial collisions and load factor stays at most 0.5 (hash writes remain within x3 of array writes at 262,144 keys).
- **Fixed constant caps**: `#t` (64 probes), `__index` chains (100 links), `string.format` widths (99), and coroutine frame depth (`Limits::call_depth`) are bounded by hard limits rather than linear fuel loops.

## Release Measurements with a 250,000-Fuel Call Limit

The release probe (`cargo run --locked --release -p luagee --example fuel_price`) exercises 149 named cases across all registered standard-library functions, iterator returns, and representative compiler and VM paths (AMD Ryzen 9 9950X3D, Linux `x86-64`, `rustc 1.99.1`, pinned CPU 12, 128 prepared host calls per sample, median of 5 samples per input, highest median per case across two runs; float grid covers 15 binary exponents, 7 precisions, and 2 widths per decimal conversion).

Across all 149 probes, the worst-case sampled ratio is **51.75 ns/fuel** (`error`), projecting **12.94 ms per 250,000 fuel** (precision-99 formatting projects 5.10 ms for `%g`, 5.73 ms for `%e`, and 3.07 ms for `%f`). Separate string-index rebuild calibration across 8,192 to 1,048,576 old slots measured 0.04 to 6.77 ms at 35.9–51.7 ns/fuel, and adversarial inline/oversized pattern probes (`("%a"):rep(31).."1"`, `("%f[%a]"):rep(31).."1"`, `("[ab]"):rep(16)`, and `("[ab]"):rep(250000)` on `""`) measure 4.4–20.3 ns/fuel.

| Operation or workload | ns/fuel | Projected ms / 250k fuel | Mean fuel / call at sampled max |
|---|---:|---:|---:|
| `error` | 51.754 | 12.938 | 5.00 |
| `string.format.g` | 40.076 | 10.019 | 19.00 |
| `coroutine.wrap` | 36.990 | 9.247 | 5.00 |
| `string.format.f` | 35.876 | 8.969 | 20.00 |
| `pairs` | 34.890 | 8.722 | 4.00 |
| `string.format.e` | 34.550 | 8.637 | 17.00 |
| `table.new` | 32.013 | 8.003 | 9.00 |
| `dofile` | 31.980 | 7.995 | 33.00 |
| `math.tan` | 29.587 | 7.396 | 5.00 |
| `math.cos` | 29.367 | 7.341 | 5.00 |
| `math.sin` | 29.070 | 7.267 | 5.00 |
| `coroutine.create` | 29.023 | 7.255 | 5.00 |
| `gcinfo` | 28.934 | 7.233 | 3.00 |
| `tonumber.base` | 28.929 | 7.232 | 5.00 |
| `coroutine.wrap.iterator` | 28.648 | 7.162 | 18.00 |
| `load` | 28.134 | 7.033 | 30.00 |
| `loadstring` | 27.526 | 6.881 | 30.00 |
| `tonumber` | 26.910 | 6.727 | 5.00 |
| `vm.return` | 25.398 | 6.349 | 2.00 |
| `coroutine.resume` | 24.894 | 6.223 | 20.00 |
| `coroutine.yield` | 24.866 | 6.216 | 16.00 |
| `getmetatable` | 24.812 | 6.203 | 4.00 |
| `collectgarbage.count` | 24.734 | 6.183 | 4.00 |
| `math.tanh` | 24.498 | 6.124 | 5.00 |
| `getfenv` | 24.441 | 6.110 | 4.00 |
| `math.frexp` | 24.123 | 6.030 | 5.00 |
| `coroutine.running` | 24.089 | 6.022 | 4.00 |
| `coroutine.isyieldable` | 24.087 | 6.021 | 4.00 |
| `string.format.p` | 23.622 | 5.905 | 15.00 |
| `math.asin` | 23.090 | 5.772 | 5.00 |
| `pcall.error` | 23.023 | 5.755 | 7.00 |
| `math.log10` | 22.965 | 5.741 | 5.00 |
| `string.format.e.precision99` | 22.939 | 5.734 | 265.00 |
| `string.gmatch` | 22.920 | 5.730 | 6.00 |
| `debug.getinfo` | 22.917 | 5.729 | 19.00 |
| `string.format.a` | 22.791 | 5.697 | 16.00 |
| `math.acos` | 22.526 | 5.631 | 5.00 |
| `math.ldexp` | 22.477 | 5.619 | 6.00 |
| `math.cosh` | 21.995 | 5.498 | 5.00 |
| `math.atan` | 21.931 | 5.482 | 5.00 |
| `math.sinh` | 21.665 | 5.416 | 5.00 |
| `math.exp` | 21.525 | 5.381 | 5.00 |
| `table.maxn` | 21.509 | 5.377 | 5.00 |
| `require.cached` | 21.186 | 5.296 | 5.10 |
| `math.modf` | 20.835 | 5.208 | 5.00 |
| `bit.bswap` | 20.775 | 5.193 | 5.00 |
| `math.sqrt` | 20.773 | 5.193 | 5.00 |
| `rawget` | 20.757 | 5.189 | 5.00 |
| `math.abs` | 20.570 | 5.142 | 5.00 |
| `math.floor` | 20.539 | 5.134 | 5.00 |
| `math.deg` | 20.523 | 5.130 | 5.00 |
| `next` | 20.523 | 5.130 | 5.00 |
| `bit.bnot` | 20.492 | 5.123 | 5.00 |
| `table.getn` | 20.460 | 5.115 | 5.00 |
| `math.ceil` | 20.445 | 5.111 | 5.00 |
| `math.rad` | 20.445 | 5.111 | 5.00 |
| `bit.tobit` | 20.429 | 5.107 | 5.00 |
| `string.format.g.precision99` | 20.403 | 5.100 | 257.00 |
| `string.len` | 20.320 | 5.080 | 5.00 |
| `string.format.o` | 20.176 | 5.044 | 13.00 |
| `load.reader` | 20.059 | 5.014 | 52.00 |
| `rawequal` | 20.053 | 5.013 | 5.00 |
| `math.atan2` | 19.985 | 4.996 | 6.00 |
| `xpcall` | 19.875 | 4.968 | 27.00 |
| `ipairs.iterator` | 19.803 | 4.950 | 5.00 |
| `string.format.x` | 19.664 | 4.916 | 13.00 |
| `assert` | 19.647 | 4.911 | 6.00 |
| `math.log` | 19.606 | 4.901 | 6.00 |
| `math.pow` | 19.320 | 4.830 | 6.00 |
| `tostring` | 18.899 | 4.724 | 24.00 |
| `math.random` | 18.786 | 4.696 | 6.00 |
| `bit.arshift` | 18.733 | 4.683 | 6.00 |
| `bit.ror` | 18.733 | 4.683 | 6.00 |
| `bit.rol` | 18.667 | 4.666 | 6.00 |
| `bit.lshift` | 18.524 | 4.631 | 6.00 |
| `bit.rshift` | 18.446 | 4.611 | 6.00 |
| `string.format.q` | 18.293 | 4.573 | 1261.00 |
| `bit.tohex` | 18.265 | 4.566 | 56.00 |
| `math.randomseed` | 17.753 | 4.438 | 5.00 |
| `string.format.i` | 17.539 | 4.384 | 13.00 |
| `select` | 16.417 | 4.104 | 8.00 |
| `string.format.u` | 16.202 | 4.050 | 13.00 |
| `string.format.d` | 16.046 | 4.011 | 13.00 |
| `package.seeall` | 16.013 | 4.003 | 12.00 |
| `string.gmatch.iterator` | 15.803 | 3.950 | 20.00 |
| `module` | 15.571 | 3.892 | 17.08 |
| `require.preload` | 15.562 | 3.890 | 23.00 |
| `tostring.integer` | 15.527 | 3.881 | 8.00 |
| `select.count` | 14.626 | 3.656 | 7.00 |
| `vm.newindex` | 14.607 | 3.651 | 6.02 |
| `rawset` | 14.451 | 3.612 | 8.00 |
| `type` | 14.373 | 3.593 | 8.00 |
| `vm.index` | 14.259 | 3.564 | 12.00 |
| `vm.selfmethod` | 14.198 | 3.549 | 15.00 |
| `coroutine.status` | 14.088 | 3.522 | 9.00 |
| `ipairs` | 13.847 | 3.461 | 12.00 |
| `pcall` | 13.846 | 3.461 | 10.00 |
| `compiler.constants` | 13.825 | 3.456 | 3543.17 |
| `print` | 13.782 | 3.445 | 12.00 |
| `compiler.labels` | 13.630 | 3.407 | 102.00 |
| `string.format.c` | 13.625 | 3.406 | 13.00 |
| `table.concat` | 13.570 | 3.392 | 380.00 |
| `collectgarbage.step` | 13.278 | 3.319 | 160.00 |
| `string.find.plain` | 13.054 | 3.263 | 216.00 |
| `vm.call.metamethod` | 12.864 | 3.216 | 14.00 |
| `vm.getglobal.setglobal` | 12.445 | 3.111 | 6.00 |
| `string.find.pattern` | 12.376 | 3.094 | 24.00 |
| `string.format.f.precision99` | 12.285 | 3.071 | 1222.00 |
| `string.format.s` | 12.247 | 3.061 | 23.00 |
| `bit.bor` | 12.227 | 3.056 | 14.00 |
| `setfenv` | 11.947 | 2.986 | 14.00 |
| `compiler.expressions` | 11.923 | 2.980 | 7052.00 |
| `compiler.upvalues` | 11.778 | 2.944 | 386.00 |
| `string.match` | 11.607 | 2.901 | 24.00 |
| `bit.bxor` | 11.108 | 2.777 | 14.00 |
| `bit.band` | 10.986 | 2.746 | 14.00 |
| `vm.call.tailcall.return` | 10.958 | 2.739 | 16.00 |
| `vm.foreachloop` | 10.838 | 2.709 | 44.00 |
| `table.clear` | 10.737 | 2.684 | 22.00 |
| `math.min` | 10.606 | 2.651 | 14.00 |
| `math.max` | 10.471 | 2.617 | 14.00 |
| `debug.traceback` | 10.130 | 2.532 | 444.00 |
| `string.char` | 10.088 | 2.522 | 18.00 |
| `vm.newcell.getcell.setcell.getupvalue.setupvalue.closure` | 10.072 | 2.518 | 19.00 |
| `compiler.statements` | 10.023 | 2.505 | 16397.35 |
| `setmetatable` | 9.994 | 2.498 | 13.00 |
| `vm.vararg` | 9.742 | 2.435 | 19.00 |
| `vm.compare.test.jump` | 9.480 | 2.370 | 9.00 |
| `vm.arith.neg.not.len.concat` | 9.222 | 2.305 | 23.00 |
| `vm.move.loadk.loadbool.loadnil` | 9.175 | 2.293 | 9.00 |
| `table.foreachi` | 9.137 | 2.284 | 1290.00 |
| `string.gsub` | 8.518 | 2.129 | 6637.00 |
| `table.foreach` | 8.394 | 2.098 | 1547.00 |
| `math.fmod` | 7.879 | 1.969 | 15.00 |
| `table.sort` | 7.732 | 1.933 | 273.00 |
| `vm.newtable.setlist.gettable.settable` | 7.425 | 1.856 | 23.00 |
| `unpack` | 5.321 | 1.330 | 292.00 |
| `table.move` | 5.309 | 1.327 | 519.00 |
| `compiler.gotos` | 4.964 | 1.241 | 2392.00 |
| `vm.forprep.forloop` | 4.401 | 1.100 | 519.00 |
| `table.insert` | 4.187 | 1.046 | 525.26 |
| `string.byte` | 3.984 | 0.996 | 295.00 |
| `table.remove` | 3.815 | 0.953 | 524.00 |
| `compiler.lexer` | 2.868 | 0.717 | 990.00 |
| `string.rep` | 1.679 | 0.419 | 521.00 |
| `string.reverse` | 1.652 | 0.413 | 425.00 |
| `string.lower` | 1.645 | 0.411 | 425.00 |
| `string.upper` | 1.635 | 0.408 | 425.00 |
| `string.sub` | 1.553 | 0.388 | 425.00 |
