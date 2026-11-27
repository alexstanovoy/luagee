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
- Times per fuel differ between operations by about an order of magnitude (from under 1 to some 35 ns): the prices
  are proportional, not equal.

## Release measurements with a 250,000-fuel call limit

The release probe covers 149 named cases across all registered standard-library functions, iterator returns, and
representative compiler and VM paths. Run `cargo run --locked --release -p luagee --example fuel_price` or add
`-- --ordinary` for the common-input subset used for the before and after comparison.

AMD Ryzen 9 9950X3D, Linux x86-64, rustc 1.99.1, CPU 12. Each sample times 128 finite host calls after state setup.
Fuel is obtained from the interpreter's tick balance. Each workload uses the median of five fresh-state samples after
a warm-up. For a row with multiple inputs, the table gives the highest median observed. The float grid covers 15
binary exponents, seven precisions and two widths per decimal conversion. The time column multiplies ns/fuel by
250,000. The projection includes host-call overhead.

The highest sampled ratio was 69.41 ns/fuel, or 17.35 ms per 250,000 fuel, for `table.new`.
A call that immediately returns uses 25.99 ns/fuel. The sampled high-precision fields cost
20.68 ns/fuel for `%g`, 23.05 for `%e`, and 14.62 for `%f`. Host wall time varies with scheduling,
allocator state, collection work and platform math. Operand shapes, compiler states and VM states are sampled.

A trusted-host calibration timed one string-index rebuild per prepared state. Median times for 8,192, 65,536,
262,144, 524,288 and 1,048,576 old slots were 0.04, 0.32, 1.33, 2.93 and 6.77 ms on the same CPU, at 35.9 to
51.7 ns/fuel. The largest rebuild took a median of 17.36 ms during a concurrent verification run.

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

| Operation or workload | Base ordinary ns/fuel | Patched ordinary ns/fuel | Patched sampled max ns/fuel | Projected ms/250k fuel | Fuel/call at sampled max |
|---|---:|---:|---:|---:|---:|
| `table.new` | 106.08 | 53.11 | 69.41 | 17.35 | 9.00 |
| `error` | 56.25 | 51.94 | 58.47 | 14.62 | 5.00 |
| `coroutine.wrap` | 40.95 | 43.65 | 46.77 | 11.69 | 5.00 |
| `pairs` | 41.52 | 38.55 | 42.72 | 10.68 | 4.00 |
| `string.format.g` | 74.18 | 38.10 | 41.98 | 10.49 | 19.00 |
| `string.format.e` | 61.26 | 34.14 | 37.17 | 9.29 | 17.00 |
| `coroutine.create` | 40.81 | 35.15 | 37.02 | 9.26 | 5.00 |
| `gcinfo` | 32.98 | 34.93 | 36.81 | 9.20 | 3.00 |
| `math.cos` | 38.09 | 34.72 | 36.65 | 9.16 | 5.00 |
| `string.format.f` | 45.41 | 31.97 | 36.27 | 9.07 | 20.00 |
| `compiler.constants` | 36.69 | 35.86 | 35.69 | 8.92 | 3543.09 |
| `math.tan` | 39.79 | 33.70 | 35.41 | 8.85 | 5.00 |
| `coroutine.wrap.iterator` | 33.25 | 33.52 | 35.27 | 8.82 | 18.00 |
| `math.sin` | 37.45 | 33.67 | 35.10 | 8.77 | 5.00 |
| `getmetatable` | 33.17 | 33.60 | 35.07 | 8.77 | 4.00 |
| `dofile` | 33.84 | 32.81 | 34.44 | 8.61 | 33.00 |
| `tonumber.base` | 33.67 | 32.91 | 34.33 | 8.58 | 5.00 |
| `coroutine.yield` | 30.47 | 32.16 | 33.25 | 8.31 | 16.00 |
| `string.gmatch` | 29.34 | 31.13 | 33.11 | 8.28 | 6.00 |
| `getfenv` | 29.74 | 31.02 | 31.92 | 7.98 | 4.00 |
| `tonumber` | 28.32 | 29.24 | 31.78 | 7.94 | 5.00 |
| `next` | 28.27 | 26.64 | 31.56 | 7.89 | 5.00 |
| `collectgarbage.count` | 30.92 | 28.20 | 31.50 | 7.88 | 4.00 |
| `loadstring` | 29.66 | 27.67 | 31.48 | 7.87 | 30.00 |
| `coroutine.isyieldable` | 33.03 | 29.20 | 31.43 | 7.86 | 4.00 |
| `coroutine.running` | 27.30 | 29.70 | 30.88 | 7.72 | 4.00 |
| `math.frexp` | 33.72 | 31.06 | 30.68 | 7.67 | 5.00 |
| `load` | 30.27 | 30.62 | 30.59 | 7.65 | 30.00 |
| `coroutine.resume` | 26.47 | 28.54 | 30.29 | 7.57 | 20.00 |
| `math.log10` | 30.34 | 27.75 | 29.74 | 7.43 | 5.00 |
| `math.tanh` | 32.52 | 29.74 | 29.60 | 7.40 | 5.00 |
| `table.foreachi` | 136.96 | 11.65 | 29.49 | 7.37 | 1290.00 |
| `math.rad` | 30.24 | 26.88 | 29.34 | 7.33 | 5.00 |
| `math.ldexp` | 30.85 | 28.23 | 29.16 | 7.29 | 6.00 |
| `math.asin` | 31.15 | 28.37 | 28.63 | 7.16 | 5.00 |
| `math.modf` | 29.27 | 28.18 | 28.63 | 7.16 | 5.00 |
| `require.cached` | 26.28 | 26.12 | 28.36 | 7.09 | 5.10 |
| `math.acos` | 30.95 | 28.11 | 28.16 | 7.04 | 5.00 |
| `math.atan` | 30.39 | 27.43 | 28.16 | 7.04 | 5.00 |
| `table.foreach` | 83.61 | 13.53 | 27.96 | 6.99 | 1547.00 |
| `math.sqrt` | 29.54 | 25.12 | 27.91 | 6.98 | 5.00 |
| `assert` | 27.13 | 23.30 | 27.84 | 6.96 | 6.00 |
| `pcall.error` | 26.53 | 31.45 | 27.82 | 6.96 | 7.00 |
| `math.cosh` | 29.95 | 26.43 | 27.80 | 6.95 | 5.00 |
| `math.exp` | 30.23 | 26.88 | 27.74 | 6.93 | 5.00 |
| `math.sinh` | 29.93 | 26.08 | 27.54 | 6.88 | 5.00 |
| `math.floor` | 28.63 | 26.24 | 27.49 | 6.87 | 5.00 |
| `debug.getinfo` | 24.23 | 26.20 | 27.45 | 6.86 | 19.00 |
| `math.deg` | 27.30 | 25.14 | 27.00 | 6.75 | 5.00 |
| `compiler.expressions` | — | — | 26.83 | 6.71 | 7053.39 |
| `math.abs` | 28.62 | 25.59 | 26.60 | 6.65 | 5.00 |
| `math.ceil` | 29.24 | 25.28 | 26.55 | 6.64 | 5.00 |
| `math.atan2` | 28.69 | 23.82 | 26.50 | 6.62 | 6.00 |
| `rawget` | 26.13 | 26.33 | 26.38 | 6.59 | 5.00 |
| `table.maxn` | 24.61 | 26.18 | 26.35 | 6.59 | 5.00 |
| `bit.tobit` | 28.08 | 24.17 | 26.19 | 6.55 | 5.00 |
| `string.len` | 23.28 | 26.16 | 26.02 | 6.50 | 5.00 |
| `vm.return` | 28.49 | 31.35 | 25.99 | 6.50 | 2.00 |
| `bit.bnot` | 28.74 | 25.36 | 25.86 | 6.46 | 5.00 |
| `bit.rol` | 25.55 | 24.32 | 25.58 | 6.39 | 6.00 |
| `table.getn` | 23.56 | 36.94 | 25.48 | 6.37 | 5.00 |
| `rawequal` | 25.34 | 26.07 | 25.45 | 6.36 | 5.00 |
| `bit.bswap` | 28.46 | 26.02 | 25.25 | 6.31 | 5.00 |
| `ipairs.iterator` | 30.09 | 24.83 | 24.86 | 6.21 | 5.00 |
| `string.format.a` | 41.34 | 25.21 | 24.71 | 6.18 | 16.00 |
| `math.log` | 27.42 | 24.61 | 24.71 | 6.18 | 6.00 |
| `math.pow` | 26.75 | 24.77 | 24.36 | 6.09 | 6.00 |
| `math.random` | 24.89 | 21.89 | 24.00 | 6.00 | 6.00 |
| `bit.ror` | 25.54 | 21.70 | 23.13 | 5.78 | 6.00 |
| `bit.arshift` | 25.24 | 23.17 | 23.08 | 5.77 | 6.00 |
| `string.format.e.precision99` | — | — | 23.05 | 5.76 | 265.00 |
| `table.concat` | 21.21 | 22.22 | 22.89 | 5.72 | 380.00 |
| `bit.rshift` | 25.54 | 21.98 | 22.88 | 5.72 | 6.00 |
| `bit.lshift` | 25.69 | 23.98 | 22.73 | 5.68 | 6.00 |
| `compiler.statements` | 23.77 | 24.53 | 22.72 | 5.68 | 16397.31 |
| `math.randomseed` | 25.13 | 22.14 | 22.64 | 5.66 | 5.00 |
| `string.format.p` | 33.62 | 24.79 | 22.63 | 5.66 | 15.00 |
| `xpcall` | 25.02 | 19.03 | 22.59 | 5.65 | 27.00 |
| `load.reader` | 25.16 | 21.43 | 22.02 | 5.50 | 52.00 |
| `bit.tohex` | 104.62 | 20.73 | 21.52 | 5.38 | 10.00 |
| `select` | 20.90 | 20.34 | 21.33 | 5.33 | 8.00 |
| `rawset` | 18.00 | 18.75 | 21.30 | 5.32 | 8.00 |
| `type` | 17.42 | 17.65 | 20.97 | 5.24 | 8.00 |
| `string.format.g.precision99` | — | — | 20.68 | 5.17 | 257.00 |
| `tostring.integer` | 19.40 | 18.45 | 20.59 | 5.15 | 8.00 |
| `string.format.q` | 78.14 | 37.78 | 20.39 | 5.10 | 1677.00 |
| `string.format.x` | 26.58 | 21.31 | 20.03 | 5.01 | 13.00 |
| `tostring` | 62.08 | 17.99 | 20.02 | 5.00 | 24.00 |
| `string.gmatch.iterator` | 15.33 | 18.26 | 19.76 | 4.94 | 20.00 |
| `vm.selfmethod` | 19.08 | 17.41 | 19.56 | 4.89 | 15.00 |
| `module` | 25.82 | 16.08 | 18.88 | 4.72 | 17.08 |
| `string.format.o` | 26.57 | 21.39 | 18.78 | 4.69 | 13.00 |
| `vm.call.metamethod` | 19.21 | 19.21 | 18.63 | 4.66 | 14.00 |
| `package.seeall` | 19.64 | 16.75 | 18.52 | 4.63 | 12.00 |
| `vm.index` | 19.62 | 19.57 | 18.32 | 4.58 | 12.00 |
| `select.count` | 18.04 | 17.50 | 18.11 | 4.53 | 7.00 |
| `require.preload` | 24.05 | 17.74 | 17.84 | 4.46 | 23.00 |
| `coroutine.status` | 15.21 | 15.87 | 17.79 | 4.45 | 9.00 |
| `pcall` | 17.79 | 15.28 | 17.68 | 4.42 | 10.00 |
| `string.format.i` | 23.13 | 18.80 | 17.66 | 4.42 | 13.00 |
| `string.gsub` | 18.74 | 15.50 | 17.53 | 4.38 | 6637.00 |
| `print` | 16.27 | 15.05 | 17.46 | 4.37 | 12.00 |
| `vm.getglobal.setglobal` | 16.67 | 17.29 | 17.38 | 4.34 | 6.00 |
| `vm.newindex` | 18.41 | 18.57 | 17.05 | 4.26 | 6.02 |
| `ipairs` | 15.99 | 16.67 | 16.66 | 4.17 | 12.00 |
| `collectgarbage.step` | 17.04 | 14.92 | 16.53 | 4.13 | 160.00 |
| `string.format.d` | 22.46 | 17.94 | 16.43 | 4.11 | 13.00 |
| `string.format.u` | 21.86 | 17.27 | 15.37 | 3.84 | 13.00 |
| `string.format.s` | 1.72 | 1.77 | 15.08 | 3.77 | 23.00 |
| `vm.foreachloop` | 12.44 | 14.73 | 14.84 | 3.71 | 44.00 |
| `compiler.gotos` | — | — | 14.64 | 3.66 | 2392.00 |
| `string.format.f.precision99` | — | — | 14.62 | 3.65 | 1222.00 |
| `compiler.labels` | 14.97 | 14.61 | 14.51 | 3.63 | 102.00 |
| `setfenv` | 13.87 | 14.42 | 14.38 | 3.60 | 14.00 |
| `vm.call.tailcall.return` | 14.00 | 14.13 | 13.97 | 3.49 | 16.00 |
| `math.min` | 16.32 | 12.60 | 13.91 | 3.48 | 14.00 |
| `string.format.c` | 19.06 | 15.83 | 13.68 | 3.42 | 13.00 |
| `bit.bxor` | 16.71 | 13.39 | 13.31 | 3.33 | 14.00 |
| `string.find.pattern` | 12.50 | 13.91 | 13.04 | 3.26 | 24.00 |
| `math.max` | 16.34 | 12.86 | 12.93 | 3.23 | 14.00 |
| `vm.arith.neg.not.len.concat` | 11.13 | 11.13 | 12.89 | 3.22 | 23.00 |
| `bit.bor` | 16.52 | 13.62 | 12.86 | 3.21 | 14.00 |
| `compiler.upvalues` | 13.39 | 14.01 | 12.81 | 3.20 | 386.00 |
| `bit.band` | 16.55 | 12.93 | 12.53 | 3.13 | 14.00 |
| `debug.traceback` | 20.00 | 11.88 | 12.50 | 3.12 | 444.00 |
| `string.char` | 12.38 | 12.62 | 12.30 | 3.07 | 18.00 |
| `vm.newcell.getcell.setcell.getupvalue.setupvalue.closure` | 11.22 | 13.58 | 12.10 | 3.02 | 19.00 |
| `setmetatable` | 12.27 | 14.25 | 12.02 | 3.00 | 13.00 |
| `string.find.plain` | 0.85 | 0.96 | 11.72 | 2.93 | 216.00 |
| `table.clear` | 6.08 | 8.84 | 11.45 | 2.86 | 22.00 |
| `vm.compare.test.jump` | 10.70 | 11.10 | 11.15 | 2.79 | 9.00 |
| `string.match` | 11.55 | 11.34 | 11.14 | 2.79 | 24.00 |
| `vm.move.loadk.loadbool.loadnil` | 9.49 | 10.29 | 10.44 | 2.61 | 9.00 |
| `vm.vararg` | 10.40 | 11.23 | 10.38 | 2.60 | 19.00 |
| `math.fmod` | 25.46 | 9.40 | 9.94 | 2.48 | 15.00 |
| `table.sort` | 15.92 | 9.12 | 9.28 | 2.32 | 273.00 |
| `vm.newtable.setlist.gettable.settable` | 9.07 | 8.56 | 9.26 | 2.31 | 23.00 |
| `table.move` | 5.88 | 6.14 | 6.15 | 1.54 | 519.00 |
| `unpack` | 6.18 | 5.28 | 5.60 | 1.40 | 292.00 |
| `string.byte` | 4.47 | 5.08 | 4.96 | 1.24 | 295.00 |
| `vm.forprep.forloop` | 5.00 | 4.91 | 4.86 | 1.21 | 519.00 |
| `table.insert` | 4.59 | 4.30 | 4.84 | 1.21 | 525.26 |
| `table.remove` | 4.79 | 4.32 | 4.62 | 1.16 | 524.00 |
| `compiler.lexer` | 2.79 | 3.03 | 2.96 | 0.74 | 990.00 |
| `string.reverse` | 1.62 | 1.59 | 1.65 | 0.41 | 425.00 |
| `string.lower` | 1.57 | 1.61 | 1.65 | 0.41 | 425.00 |
| `string.rep` | 65.63 | 1.63 | 1.61 | 0.40 | 521.00 |
| `string.upper` | 1.53 | 1.52 | 1.58 | 0.40 | 425.00 |
| `string.sub` | 1.51 | 1.50 | 1.58 | 0.39 | 425.00 |
