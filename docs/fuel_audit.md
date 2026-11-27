# Fuel and memory audit

Every place where a script decides how much work the interpreter does or how much it allocates, what bounds it, where
it is paid and where its memory is checked. The rule each row is held to: the work is paid **before** it is done (or
is a bounded constant), a call refused for want of fuel has done no more than its fuel paid for, and memory is counted
**before** it is allocated.

Two kinds of evidence back the rows:

- `src/work/tests.rs` (`script_sized_work_is_paid_in_proportion_and_before_it_is_done`): test-only work counters at
  the loops that do the work (`src/work.rs`), at three sizes (64, 1024 and 16384). For every row: the counted work,
  priced as the operation prices it, stays within the fuel spent; a call given half that fuel is refused having done
  no more work than the half pays for, and leaves the state as it was; the exact fuel suffices and one less is refused.
  The counters are deterministic: no clock is involved.
- Measurements of nanoseconds per fuel at three sizes (1024, 16384 and 262144 unless noted; finite prepared calls, a
  release build, a busy machine, so read them to a factor of about two). A row whose cost a fuel stays flat across the
  sizes is paid in proportion; the columns give the value before (the base this work started from) and after.

"Constant" means the work does not depend on anything a script sizes (or on a bound fixed by `Limits`), so there is
nothing to grow.

The tables below through **Known limits** record earlier work. The release table at the end covers 0.1.4 and the current pricing.

## Rows that were wrong, and are fixed

| Operation | Bound on the work | Paid before | ns per fuel before | after | Test |
|---|---|---|---|---|---|
| `table.maxn`, cleared array | retained array slots | slots looked at, 8 a fuel, scan stops where fuel stops | 86, 861, 15978 | 10, 6, 5 | work rows `table.maxn, *` |
| `table.maxn`, removed hash keys | retained hash entries | as above | 168, 2615, 44670 | 3, 3, 5 | work rows |
| `table.foreachi` with a native callback | `#t` calls | each native-to-native call 1 fuel | 5686, 87108, 1305246 | 34, 34, 36 | work row `table.foreachi, native callback` |
| `table.foreach` with a native callback | entries | as above (and 1 an entry, as before) | 64, 47, 58 | 32, 33, 33 | work row |
| `table.sort` with a native comparator | comparisons | as above | 29, 30, 29 | 19, 20, 20 | work row |
| `next`, `table.foreach` over empty slots | retained slots | 1 a slot stepped over, walk stops where fuel stops (price unchanged) | flat, but refused only after walking all | flat | work rows `next, *`, `table.foreach, removed keys` |
| `string.rep` unused separator | separator length | no copy any more | 18, 32, 248 | 24, 23, 23 | measurement |
| `table.concat` unused separator | separator length | no copy any more | 23, 34, 221 | 25, 25, 26 | measurement |
| `collectgarbage` invalid option | option length | no copy any more | 104, 120, 511 | 104, 92, 100 | measurement |
| `assert(false, s)` | message length | no copy (the same string is raised) | 57, 367, 5674 | 30, 30, 30 | measurement, work row `assert, long message, Lua caller` |
| error located by a Lua frame | message length | copy and hash, 2 fuel a 16 bytes | 67, 402, 6487 (assert from Lua) | 5, 2, 1 | work rows `assert, ...`, `error, ...` |
| error message going to the host | message length | conversion, 1 fuel a 16 bytes; ends by fuel when unpaid | 95, 1084, 15648 | 11, 9, 8 | `an_error_message_exported_to_the_host_is_paid_before_it_is_converted` |
| pattern set `[...]`, finding its `]` | set length | 1 fuel a 16 bytes, scan stops where fuel stops | 188, 3811, 43608 | 8, 7, 6 | work rows `string.match, long set*`, `a_long_unclosed_set_is_malformed_only_when_its_scan_is_paid` |
| pattern set tested at each position | set length × positions | 1 fuel a 16 bytes of set at each test | 25, 345, 4517 (sets of 16, 256, 4096) | 10, 9, 9 | work row `string.find, long set at each position` |
| `string.find` deciding a pattern is plain | pattern length | 1 fuel a 16 bytes | constant fuel | flat | work row `string.find, long plain-looking pattern` |
| numeric string coercion (arithmetic, `tonumber`, `check_number`, `for`) | string length | 1 + 1 a 16 bytes, refused before parsing (was taken without checking, then parsed) | flat, but a tail-called `tonumber` succeeded on half its price | flat | work rows `tonumber, ...`, `arithmetic, ...` |
| error naming (`local 'x'`, `field 'y'`) | code before the error, locals at each register followed, name length | 1 unit a step, 8 a fuel, scan stops where fuel stops; name copy counted | flat, but copy and scan unpaid past an estimate | flat | work row `error naming, long field name` |
| collector roots | running stack, pins, frames | 1 fuel per 4 roots, nil registers included | 55, 349, 9395 (16, 128, 1024 frames of 180 nils) | 4, 2, 2 | work row `collectgarbage, deep nil registers` |
| collector, one large table or coroutine stack | object size | traced in pieces, each paid before, nothing past the fuel | 4225 fuel of work before refusing at 2147 (16384 slots) | within the fuel | work rows `collectgarbage, one large *`, `vm::tests::*` |
| collector, refusing at exact fuel | — | a marked or empty value costs nothing and is never refused | exact fuel refused | exact fuel suffices | work row `collectgarbage, live tables` |
| coroutine switch while marking | coroutine stack | traced again (in pieces, paid) instead of copied | unpaid copy at each switch | paid | `vm::tests::a_coroutine_traced_before_it_runs_is_traced_again_when_it_stops` |
| `coroutine.resume` of a deep coroutine | frames | the boundary frame is known, no walk | 27, 31, 69 (16, 128, 1024 frames) | 25, 20, 28 | measurement |
| hash-to-array migration | moved keys | second lookup, 1 a key | 13, 14, 32 (whole fill + move) | 13, 17, 23 | work row `a write moving hash keys into the array` |
| function, cell, userdata, string, coroutine arenas | arena size | relocation of a capped growth, before reserving | false memory errors in bands of the cap | none | `garbage_functions_cells_and_coroutines_exhaust_fuel_without_false_memory_errors` |
| `loadstring(s)`, `load(s)` refused (bytecode) | source length | no copy any more: constant | 17000 ns a fuel at 4 MB, caught and repeated | constant fuel at any length | `a_refused_bytecode_chunk_costs_the_same_at_any_length` |
| `load(reader)` pieces | source length, at most `module_size` | each piece at the compile price (1 a 4 bytes) before it is copied; the compile itself pays for the upvalues it takes (below) | 1150 ns a fuel at 1 MB | within the fuel | work row `load, a reader's piece then a number` |
| pattern set that never closes | pattern length | the scan to the pattern's end, 1 a 16 bytes, before the error | 190000 ns a fuel at 4 MB, caught and repeated | paid | `a_long_unclosed_set_is_malformed_only_when_its_scan_is_paid` |
| a sweep stopped by fuel at an arena's end | — | each sweep step and the string index's shrink paid before; the arena is an enum ending in `Done` | the next call panicked ("six arenas") | resumes | `*_collection_stopped_by_fuel_anywhere_resumes_on_the_next_call` (plain, incremental, full) |
| compile, a token | tokens, each lexed, parsed and compiled: 5 to 300 ns whatever its length | `TOKEN_FUEL` (8) as the lexer reads it, after the quarter fuel a byte up front; a compile the call cannot pay for stops at the token it cannot pay | 80 to 400 (`examples/compile_price.rs`: one-line statements 250, operator chains 350 to 430, field chains 600, distinct globals 200) | at most 32 (nested tables 20 to 32, distinct globals 21 to 24, distinct strings 14 to 24, typical code 10 to 17) | work rows `load, reads under 60 upvalues`, `load, reads under 40 nested functions of 150 locals`, `load, a block of labels`, `a_compile_whose_fuel_ends_stops_reading_tokens_where_it_ends`, prices in `tests/fuel_prices.rs` |
| compile, a name use (`resolve`) | functions nested x locals and upvalues scanned for each use | no scan: an index of the active locals by name finds the innermost declaration in one lookup; the upvalues a use makes each function take are paid when taken (`CAPTURE_FUEL`, 4) | 3338 (40 functions of 150 locals nested), 516 (255 upvalues) | 231 and 215 with the quarter fuel a byte alone; 14 and 22 with the token price above | work rows `load, reads under 60 upvalues`, `load, reads under 40 nested functions of 150 locals`, `upvalues_taken_through_nested_functions_are_paid_one_by_one_before_they_are_taken` |
| compile, a block of labels | statements after each, to see whether only labels follow | looked for once from the block's end | 8000 (40000 labels) | 290 | work row `load, a block of labels` |
| creating a closure | upvalues copied, at most `Limits::function_upvalues` (default 60, at most 255) | `ALLOCATION_FUEL` + 1 a 8 upvalues, before the copy (the cells are counted as memory before the function's storage is built, `Heap::new_lua_function`) | 19, 49 (60, 255 upvalues) | 8, 12 | `a_closure_costs_its_instruction_an_allocation_and_one_fuel_for_every_eight_upvalues_it_copies`, `a_closure_whose_copy_is_not_paid_is_refused_before_it_is_made`, work row `closures of 56 upvalues`, `a_closure_the_call_cannot_pay_for_copies_no_cells` (the order: no cell is copied before the price is paid) |
| `table.new(narray, nhash)` storage | hints up to 4096 | memory counted before the storage is built | built, then refused | refused first | `table_new_is_refused_by_the_memory_cap_before_allocating_its_storage` |

## Rows that hold

### Table library and table access

| Operation | Bound on the work | Paid before | Memory before | ns per fuel after |
|---|---|---|---|---|
| `t[k]`, `t[k] = v`, `rawget`, `rawset` | keyed SipHash with a secret key, index at most half full: expected O(1) probes | 1 an instruction; writes pay copying, migration and rebuilds (`Table::set`) | growth charged through the write budget before reserving | 10, 11, 15 (existing keys) |
| `__index` / `__newindex` chains | 100 links | 1 a link (an instruction's lookups) | — | 17, 17, 17 / 36, 34, 32 |
| `#t`, `table.getn` | binary search over the array part: at most 64 probes | constant | — | constant |
| `table.insert`, `table.remove`, `table.move` | elements moved | 1 a move, before moving | through the write path | 4, 4, 4 / 6, 6, 6 |
| `table.concat` | pieces and their bytes | each piece and its length before copying | string length limit | 8, 8, 8 |
| `table.sort` | comparisons, O(n log n) | 1 a comparison (plus the comparator) | the range stack is O(log n) | 8, 7, 7 |
| `table.clear` | retained slots | 1 a 8 slots | — | 2, 1, 2 |
| `unpack`, `select`, varargs, `{...}` | values moved | 1 a 8 values | stack growth counted | 3, 3, 3 / 5, 5, 5 |
| `pairs`, `ipairs` loops | an entry a step | 1 an instruction + `next` | — | 16, 16, 17 / 13, 12, 12 |
| table constructor `{a, b, ...}` | values | 1 a 8 values (SETLIST) | table storage counted first | 4, 4, 4 |

### Strings

| Operation | Bound on the work | Paid before | Memory before | ns per fuel after |
|---|---|---|---|---|
| `..`, `string.rep`, `sub`, `upper`, `lower`, `reverse`, `byte`, `char`, `format('%s')` | output or input bytes | 1 a 16 bytes before copying | string length limit, then the heap | 2, 1, 2 / 22, 21, 25 / 1–6 |
| `string.format('%q')` | escaped output | expansion before copying | string length limit | 29, 27, 27 |
| other `format` items | field width at most 99 | constant | — | constant |
| `string.find(s, p, i, true)` | source and needle | 1 a 16 bytes before searching (linear search) | — | 27, 26, 26 |
| `find`, `match`, `gmatch`, `gsub` with patterns | match steps; recursion at most `pattern_depth`; 32 captures | 1 a step, back-references and balances before comparing, sets as above | — | 19, 14, 13 / 13, 8, 9 / 6, 4, 6 |
| `gsub` replacement | replacement bytes per match | before appending | string length limit | 13, 11, 10 |
| string comparison, equality | interned: equality is identity; `<` compares bytes, paid | 1 a 16 bytes | — | 2, 0.2, 0.2 |
| `#s`, `tostring(s)` | constant | — | — | constant |
| interning a new string | its bytes | `ALLOCATION_FUEL` + 1 a 16 bytes (`Vm::new_string`) | reserved through `Arena::reserve` | — |

### Base library, errors, loading

| Operation | Bound on the work | Paid before | Memory before | ns per fuel after |
|---|---|---|---|---|
| `error(v, level)` | message bytes; the level walk stops at a boundary or `pcall` frame, and the frames it walks are unwound by the error | message copy and new string, before copying | — | 32, 32, 32 (no position) / 5, 2, 1 (with one) |
| `pcall`, `xpcall` | arguments and results | 1 a 8 values; a native handler 1 a call | stack counted | 5, 4, 4 |
| `loadstring`, `load` | source bytes, at most `module_size`; tokens; upvalues taken, at most functions nested x `Limits::function_upvalues` | 1 a 4 bytes before parsing, `TOKEN_FUEL` (8) a token as the lexer reads it, and `CAPTURE_FUEL` (4) when a function takes an upvalue, each before it is done; a string source is shared, not copied; a reader's pieces are paid before they are copied | source limits, then the heap | 6, 3, 3 |
| `require`, `dofile` | module source through the host's loader (trusted Rust), at most `module_size` | as `load` | module count and size limits | — |
| `tonumber(s, base)` | digits | 1 + 1 a 16 bytes | — | 8, 6, 6 |
| `print` | bytes written | 1 a 16 bytes | — | 3, 0.4, 0.3 |
| `select('#', ...)`, `type`, `rawequal`, `getmetatable`, `setmetatable`, `getfenv`, `setfenv`, `gcinfo`, `collectgarbage('count')` | constant (`getfenv(level)` indexes the frames directly) | — | — | constant |
| `math.*`, `bit.*` | constant, or arguments for `max`, `min`, `band`, `bor`, `bxor` | 1 a 8 arguments | — | 5, 5, 6 |
| `debug.traceback` | at most 22 frames shown, each name paid | before rendering | — | 11, 11, 12 (16, 128, 1024 frames) |
| `debug.getinfo` | constant | — | its table through `Arena::reserve` | constant |

### Coroutines

| Operation | Bound on the work | Paid before | Memory before | ns per fuel after |
|---|---|---|---|---|
| `coroutine.create`, `wrap` | constant | `ALLOCATION_FUEL` | `Arena::reserve` | — |
| `coroutine.resume`, `yield`, a wrapped call | values passed | 1 a 8 values | stack counted | 5, 5, 7 |
| a dead coroutine's frames | frames | its calls paid for them | — | — |

### Collector

| Step | Bound on the work | Paid before | ns per fuel after |
|---|---|---|---|
| roots | running stack, pins, frames, fixed names | 1 a 4 roots | 4, 2, 2 |
| marking an object | a string, cell, userdata: 1; a function: upvalues (at most `Limits::function_upvalues`, 255) and, once a collection, its prototypes' constants (compiled code, paid when loaded) | 1 a 4 units, nothing started past the fuel | 8, 2, 1 (one large table) |
| a table or coroutine stack | its slots, in pieces of up to 4096 | each piece before it is traced | 11, 15, 28 (a hash of tables) |
| sweeping | slots | 1 a 4 slots, each step paid before it is walked; an arena ends with its last slot | 4, 4, 5 |
| the worklist (gray values) | values grayed by paid stores and traces | its growth counted as memory when it grows, and at the end of a collection | — |
| freeing a string | its run in the string index: expected O(1) (secret hash, index at most half full) | with its slot | — |
| freeing a function's last reference to compiled code | the prototype's size | paid when it was compiled | — |
| shrinking the string index | the index | paid before rebuilding, out of the same run as the sweep step, else left for later | — |

### Host boundaries

| Crossing | Bound | Paid before |
|---|---|---|
| `Lua::call` arguments | count | 1 + 1 a 8 values |
| `Lua::call` of a native function | the call itself | 1, on top of the arguments: 2 + 1 a 8 values for a function that does no paid work. A Lua callee pays its instructions instead (an empty one, its return, 1), so an empty native and an empty Lua function cost the same, and no call is free |
| `Lua::call` results | count | the returning instruction, 1 a 8 values |
| an error message to the host | message bytes | 1 a 16 bytes, ending by fuel when unpaid |
| `Vm::call` from a host callback | arguments and results | 1 + 1 a 8 values each way; a native callee also pays 1 for the call, as a native called by a native does |
| host callbacks themselves | arbitrary Rust | trusted: callbacks charge their own work (`Vm::charge_fuel`) |
| `Lua::load`, `pin`, `string`, `set_global`, `collect` | host setup | trusted, outside script fuel (as before) |

## Known limits of this audit

- Compiling is paid per token, by the worst source's cost (`TOKEN_FUEL`), so source that is cheap to read is
  overcharged: a comment or a string is only the quarter fuel a byte it is read at, which makes that 1 to 2 ns a fuel,
  and a run of empty statements, a token of 1 byte each, about 1.3 (against the ~35 of the dearest). Typical code is
  paid at 10 to 17 ns a fuel.
- Hash probing (tables and the string index) is not priced per probe. With a secret SipHash key a script cannot
  choose colliding keys, and every index is kept at most half full, so probe runs are short in expectation; the
  measurements of hash writes stay within a factor of three of array writes at 262144 keys.
- Some work is bounded by a limit rather than paid in proportion: `#t` (64 probes), `__index` chains (100 links),
  `string.format` widths (99, with additional conversion fuel below), the frames of one coroutine (`call_depth`).
- Time per fuel varies by operation and input. The release measurements below show the sampled range.

## Release measurements with a 250,000-fuel call limit

The release probe covers 149 named cases across all registered standard-library functions, iterator returns, and
representative compiler and VM paths. Run `cargo run --locked --release -p luagee --example fuel_price`.
The recorded native math runs compare Turbo (`f35af37`) with the integrated fuel audit (`63ef639`).

AMD Ryzen 9 9950X3D, Linux x86-64, rustc 1.99.1, CPU 12. Each sample times 128 prepared host calls. The probe
uses the median of five samples per input, then the highest median per case. The table takes the higher ratio
from two interleaved runs per revision. The float grid covers 15 binary exponents, seven precisions and two
widths per decimal conversion. The time column projects a 250,000-fuel call from that ratio and includes
host-call overhead.

At `63ef639`, the highest sampled ratio was **51.75 ns/fuel** (`error`), or **12.94 ms per 250,000 fuel**.
The precision-99 cases took 5.10 ms for `%g`, 5.73 ms for `%e` and 3.07 ms for `%f` at the same projection.

A separate calibration at the audit revision `3f9a5a2` timed string-index rebuilds. Median times for 8,192,
65,536, 262,144, 524,288 and 1,048,576 old slots were 0.04, 0.32, 1.33, 2.93 and 6.77 ms on the same CPU,
at 35.9 to 51.7 ns/fuel.

### Pricing changes since 0.1.4

| Work | Charge or change | Evidence |
|---|---|---|
| Decimal `string.format` | Prepay the field, precision above 6 and large binary exponents. Fixed notation also pays for large integer exponents. Scientific `%g` uses its already rounded digits. | `high_precision_decimal_conversions_require_fuel_before_rendering` |
| Implicit number formatting | Default decimal price before formatting in strings, errors, printing, concatenation and replacements. Small integers and non-finite values take the cheap path. | `implicit_decimal_formatting_and_remainder_prepay_exponent_work` |
| Integer and hex fields, pointers, strings and replacements | Numeric fields pay before rendering. Integer padding makes one prefix. Quoting and literal replacement inspection prepay one fuel per four input bytes. `bit.tohex` renders the requested digits. | `rendering_padding_escaping_and_traceback_frames_are_prepaid` |
| `string.rep` | Prepay the output copy and build it by doubling the existing prefix. | Work counter for repeated output |
| Lua callbacks through native functions or metamethods | Four fuel before crossing the synchronous native boundary. Host boundary call prices follow the existing contract. | Work counter for Lua callbacks in `table.foreachi` |
| `math.fmod`, variadic bit folds, `math.min` / `max`, `string.char` | Prepay large exponent gaps or one fuel per four arguments. | `implicit_decimal_formatting_and_remainder_prepay_exponent_work`, `native_argument_loops_require_fuel` |
| `debug.traceback` | Index only the visible frames. Prepay each frame and check name scan fuel before emitting it. | `rendering_padding_escaping_and_traceback_frames_are_prepaid`, LuaJIT conformance |
| String index and hash table allocation | Prepay string-index growth at eight old slots per fuel before allocating the new index. Prepay table hash hints before reserving. | `string_index_growth_requires_fuel_before_mutation`, `hash_capacity_reservation_requires_fuel` |
| Compiler jumps across block boundaries | Prepay pending jumps on each transfer to an enclosing block. Preserve the fuel limit from string interning. | Work counter for jumps leaving blocks |

Regression tests exercise exact and short budgets. The decimal work counter records zero work when prepayment fails.
The hash-key suite checks outputs, errors, fuel and memory under six keys.

### Ranked results

| Operation or workload | `f35af37` ns/fuel | `63ef639` ns/fuel | `63ef639` projected ms/250k fuel | `63ef639` mean fuel/call at sampled max |
|---|---:|---:|---:|---:|
| `error` | 51.879 | 51.754 | 12.938 | 5.00 |
| `string.format.g` | 572.808 | 40.076 | 10.019 | 19.00 |
| `coroutine.wrap` | 35.660 | 36.990 | 9.247 | 5.00 |
| `string.format.f` | 363.309 | 35.876 | 8.969 | 20.00 |
| `pairs` | 31.662 | 34.890 | 8.722 | 4.00 |
| `string.format.e` | 298.532 | 34.550 | 8.637 | 17.00 |
| `table.new` | 214.511 | 32.013 | 8.003 | 9.00 |
| `dofile` | 31.546 | 31.980 | 7.995 | 33.00 |
| `math.tan` | 29.556 | 29.587 | 7.396 | 5.00 |
| `math.cos` | 29.948 | 29.367 | 7.341 | 5.00 |
| `math.sin` | 29.728 | 29.070 | 7.267 | 5.00 |
| `coroutine.create` | 28.115 | 29.023 | 7.255 | 5.00 |
| `gcinfo` | 28.856 | 28.934 | 7.233 | 3.00 |
| `tonumber.base` | 28.335 | 28.929 | 7.232 | 5.00 |
| `coroutine.wrap.iterator` | 29.756 | 28.648 | 7.162 | 18.00 |
| `load` | 28.381 | 28.134 | 7.033 | 30.00 |
| `loadstring` | 28.079 | 27.526 | 6.881 | 30.00 |
| `tonumber` | 30.495 | 26.910 | 6.727 | 5.00 |
| `vm.return` | 25.750 | 25.398 | 6.349 | 2.00 |
| `coroutine.resume` | 25.532 | 24.894 | 6.223 | 20.00 |
| `coroutine.yield` | 26.436 | 24.866 | 6.216 | 16.00 |
| `getmetatable` | 24.929 | 24.812 | 6.203 | 4.00 |
| `collectgarbage.count` | 24.910 | 24.734 | 6.183 | 4.00 |
| `math.tanh` | 25.156 | 24.498 | 6.124 | 5.00 |
| `getfenv` | 24.753 | 24.441 | 6.110 | 4.00 |
| `math.frexp` | 24.295 | 24.123 | 6.030 | 5.00 |
| `coroutine.running` | 24.265 | 24.089 | 6.022 | 4.00 |
| `coroutine.isyieldable` | 24.363 | 24.087 | 6.021 | 4.00 |
| `string.format.p` | 32.447 | 23.622 | 5.905 | 15.00 |
| `math.asin` | 22.731 | 23.090 | 5.772 | 5.00 |
| `pcall.error` | 22.128 | 23.023 | 5.755 | 7.00 |
| `math.log10` | 23.090 | 22.965 | 5.741 | 5.00 |
| `string.format.e.precision99` | 289.072 | 22.939 | 5.734 | 265.00 |
| `string.gmatch` | 22.738 | 22.920 | 5.730 | 6.00 |
| `debug.getinfo` | 23.304 | 22.917 | 5.729 | 19.00 |
| `string.format.a` | 38.075 | 22.791 | 5.697 | 16.00 |
| `math.acos` | 24.765 | 22.526 | 5.631 | 5.00 |
| `math.ldexp` | 22.555 | 22.477 | 5.619 | 6.00 |
| `math.cosh` | 21.962 | 21.995 | 5.498 | 5.00 |
| `math.atan` | 22.401 | 21.931 | 5.482 | 5.00 |
| `math.sinh` | 22.418 | 21.665 | 5.416 | 5.00 |
| `math.exp` | 21.821 | 21.525 | 5.381 | 5.00 |
| `table.maxn` | 21.681 | 21.509 | 5.377 | 5.00 |
| `require.cached` | 21.255 | 21.186 | 5.296 | 5.10 |
| `math.modf` | 21.931 | 20.835 | 5.208 | 5.00 |
| `bit.bswap` | 22.934 | 20.775 | 5.193 | 5.00 |
| `math.sqrt` | 21.603 | 20.773 | 5.193 | 5.00 |
| `rawget` | 20.851 | 20.757 | 5.189 | 5.00 |
| `math.abs` | 20.804 | 20.570 | 5.142 | 5.00 |
| `math.floor` | 20.962 | 20.539 | 5.134 | 5.00 |
| `math.deg` | 23.356 | 20.523 | 5.130 | 5.00 |
| `next` | 20.585 | 20.523 | 5.130 | 5.00 |
| `bit.bnot` | 20.726 | 20.492 | 5.123 | 5.00 |
| `table.getn` | 20.664 | 20.460 | 5.115 | 5.00 |
| `math.ceil` | 20.976 | 20.445 | 5.111 | 5.00 |
| `math.rad` | 20.679 | 20.445 | 5.111 | 5.00 |
| `bit.tobit` | 20.726 | 20.429 | 5.107 | 5.00 |
| `string.format.g.precision99` | 472.638 | 20.403 | 5.100 | 257.00 |
| `string.len` | 20.521 | 20.320 | 5.080 | 5.00 |
| `string.format.o` | 26.734 | 20.176 | 5.044 | 13.00 |
| `load.reader` | 24.003 | 20.059 | 5.014 | 52.00 |
| `rawequal` | 20.006 | 20.053 | 5.013 | 5.00 |
| `math.atan2` | 20.403 | 19.985 | 4.996 | 6.00 |
| `xpcall` | 23.056 | 19.875 | 4.968 | 27.00 |
| `ipairs.iterator` | 20.445 | 19.803 | 4.950 | 5.00 |
| `string.format.x` | 33.735 | 19.664 | 4.916 | 13.00 |
| `assert` | 19.725 | 19.647 | 4.911 | 6.00 |
| `math.log` | 21.589 | 19.606 | 4.901 | 6.00 |
| `math.pow` | 20.024 | 19.320 | 4.830 | 6.00 |
| `tostring` | 55.486 | 18.899 | 4.724 | 24.00 |
| `math.random` | 18.342 | 18.786 | 4.696 | 6.00 |
| `bit.arshift` | 18.641 | 18.733 | 4.683 | 6.00 |
| `bit.ror` | 18.720 | 18.733 | 4.683 | 6.00 |
| `bit.rol` | 18.654 | 18.667 | 4.666 | 6.00 |
| `bit.lshift` | 18.694 | 18.524 | 4.631 | 6.00 |
| `bit.rshift` | 18.682 | 18.446 | 4.611 | 6.00 |
| `string.format.q` | 42.285 | 18.293 | 4.573 | 1261.00 |
| `bit.tohex` | 99.111 | 18.265 | 4.566 | 56.00 |
| `math.randomseed` | 17.940 | 17.753 | 4.438 | 5.00 |
| `string.format.i` | 23.646 | 17.539 | 4.384 | 13.00 |
| `select` | 16.554 | 16.417 | 4.104 | 8.00 |
| `string.format.u` | 21.246 | 16.202 | 4.050 | 13.00 |
| `string.format.d` | 34.477 | 16.046 | 4.011 | 13.00 |
| `package.seeall` | 15.530 | 16.013 | 4.003 | 12.00 |
| `string.gmatch.iterator` | 15.275 | 15.803 | 3.950 | 20.00 |
| `module` | 20.091 | 15.571 | 3.892 | 17.08 |
| `require.preload` | 18.826 | 15.562 | 3.890 | 23.00 |
| `tostring.integer` | 15.654 | 15.527 | 3.881 | 8.00 |
| `select.count` | 14.357 | 14.626 | 3.656 | 7.00 |
| `vm.newindex` | 14.346 | 14.607 | 3.651 | 6.02 |
| `rawset` | 14.421 | 14.451 | 3.612 | 8.00 |
| `type` | 14.363 | 14.373 | 3.593 | 8.00 |
| `vm.index` | 14.330 | 14.259 | 3.564 | 12.00 |
| `vm.selfmethod` | 13.812 | 14.198 | 3.549 | 15.00 |
| `coroutine.status` | 13.836 | 14.088 | 3.522 | 9.00 |
| `ipairs` | 13.039 | 13.847 | 3.461 | 12.00 |
| `pcall` | 13.971 | 13.846 | 3.461 | 10.00 |
| `compiler.constants` | 13.744 | 13.825 | 3.456 | 3543.17 |
| `print` | 13.743 | 13.782 | 3.445 | 12.00 |
| `compiler.labels` | 14.041 | 13.630 | 3.407 | 102.00 |
| `string.format.c` | 18.941 | 13.625 | 3.406 | 13.00 |
| `table.concat` | 21.314 | 13.570 | 3.392 | 380.00 |
| `collectgarbage.step` | 13.926 | 13.278 | 3.319 | 160.00 |
| `string.find.plain` | 9.598 | 13.054 | 3.263 | 216.00 |
| `vm.call.metamethod` | 13.166 | 12.864 | 3.216 | 14.00 |
| `vm.getglobal.setglobal` | 12.902 | 12.445 | 3.111 | 6.00 |
| `string.find.pattern` | 12.027 | 12.376 | 3.094 | 24.00 |
| `string.format.f.precision99` | 255.533 | 12.285 | 3.071 | 1222.00 |
| `string.format.s` | 13.278 | 12.247 | 3.061 | 23.00 |
| `bit.bor` | 13.078 | 12.227 | 3.056 | 14.00 |
| `setfenv` | 11.477 | 11.947 | 2.986 | 14.00 |
| `compiler.expressions` | 12.046 | 11.923 | 2.980 | 7052.00 |
| `compiler.upvalues` | 11.952 | 11.778 | 2.944 | 386.00 |
| `string.match` | 11.535 | 11.607 | 2.901 | 24.00 |
| `bit.bxor` | 12.869 | 11.108 | 2.777 | 14.00 |
| `bit.band` | 12.914 | 10.986 | 2.746 | 14.00 |
| `vm.call.tailcall.return` | 11.217 | 10.958 | 2.739 | 16.00 |
| `vm.foreachloop` | 10.561 | 10.838 | 2.709 | 44.00 |
| `table.clear` | 10.524 | 10.737 | 2.684 | 22.00 |
| `math.min` | 12.425 | 10.606 | 2.651 | 14.00 |
| `math.max` | 12.354 | 10.471 | 2.617 | 14.00 |
| `debug.traceback` | 18.229 | 10.130 | 2.532 | 444.00 |
| `string.char` | 11.824 | 10.088 | 2.522 | 18.00 |
| `vm.newcell.getcell.setcell.getupvalue.setupvalue.closure` | 10.216 | 10.072 | 2.518 | 19.00 |
| `compiler.statements` | 10.172 | 10.023 | 2.505 | 16397.35 |
| `setmetatable` | 9.964 | 9.994 | 2.498 | 13.00 |
| `vm.vararg` | 9.594 | 9.742 | 2.435 | 19.00 |
| `vm.compare.test.jump` | 9.749 | 9.480 | 2.370 | 9.00 |
| `vm.arith.neg.not.len.concat` | 9.950 | 9.222 | 2.305 | 23.00 |
| `vm.move.loadk.loadbool.loadnil` | 9.479 | 9.175 | 2.293 | 9.00 |
| `table.foreachi` | 44.813 | 9.137 | 2.284 | 1290.00 |
| `string.gsub` | 8.577 | 8.518 | 2.129 | 6637.00 |
| `table.foreach` | 25.147 | 8.394 | 2.098 | 1547.00 |
| `math.fmod` | 66.048 | 7.879 | 1.969 | 15.00 |
| `table.sort` | 12.492 | 7.732 | 1.933 | 273.00 |
| `vm.newtable.setlist.gettable.settable` | 7.116 | 7.425 | 1.856 | 23.00 |
| `unpack` | 5.185 | 5.321 | 1.330 | 292.00 |
| `table.move` | 5.195 | 5.309 | 1.327 | 519.00 |
| `compiler.gotos` | 5.400 | 4.964 | 1.241 | 2392.00 |
| `vm.forprep.forloop` | 4.449 | 4.401 | 1.100 | 519.00 |
| `table.insert` | 4.158 | 4.187 | 1.046 | 525.26 |
| `string.byte` | 3.886 | 3.984 | 0.996 | 295.00 |
| `table.remove` | 3.771 | 3.815 | 0.953 | 524.00 |
| `compiler.lexer` | 3.076 | 2.868 | 0.717 | 990.00 |
| `string.rep` | 25.534 | 1.679 | 0.419 | 521.00 |
| `string.reverse` | 1.661 | 1.652 | 0.413 | 425.00 |
| `string.lower` | 1.612 | 1.645 | 0.411 | 425.00 |
| `string.upper` | 1.626 | 1.635 | 0.408 | 425.00 |
| `string.sub` | 1.601 | 1.553 | 0.388 | 425.00 |
