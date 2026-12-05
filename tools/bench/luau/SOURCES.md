# Luau Benchmark Suite

- **Upstream repository:** `https://github.com/luau-lang/luau`
- **Upstream commit:** `b12d1db` (`bench/`)
- **License:** MIT (see `LICENSE.txt` and per-file headers)

Of **175** top-level upstream scripts across `tests/`, `micro_tests/`, `gc/`, and `other/`:
- **75** included (**33** in `tests/` + `gc/`, **42** in `micro_tests/`; **6** mechanically ported from Luau syntax to Lua 5.1).
- **100** skipped (documented completely below).

## Harness Normalization (Applied Uniformly, Zero Work Change)

1. Replaced the 2-line Roblox/CLI `bench_support` lookup with `local bench = require("bench_support")` and provided a deterministic `bench_support.lua` that runs each benchmark once without `os.clock()` and prints `bench: <description>`.
2. Removed internal `os.clock()` timing lines (`local ts0 = os.clock()`, `local ts1 = os.clock()`, `return ts1 - ts0`, and `Time: %.3fs` in `tests/vibemark67/zef.lua`) so sandboxed runtimes without `os` run identically and stdout is fully deterministic.
3. Added a single deterministic checksum `print(...)` after the work loop on benchmarks that previously printed/asserted nothing (`tests/life.lua`, `tests/sieve.lua`, `tests/shootout/fixpoint-fact.lua`, `tests/shootout/qt.lua`, `tests/shootout/queen.lua`, `gc/test_GC_hashtable_Keyval.lua`, and silent `micro_tests/` sum/loop kernels).
4. In `tests/vibemark67/git.lua`, added `elseif bit32 ~= nil` alongside `rawget(_G, "bit32")` (matching upstream `tests/zefbench/basic.lua`) so sandboxed Luau VMs resolve `bit32`.

## Mechanically Ported Benchmarks (6)

| Benchmark | Mechanical Port |
|---|---|
| `micro_tests/test_MT_OOP_constructor.lua` | Mechanically replaced Luau numeric separator `1_000_000` with `1000000`; identical work. |
| `micro_tests/test_MT_OOP_field_access.lua` | Mechanically replaced Luau numeric separator `10_000_000` with `10000000`; identical work. |
| `micro_tests/test_MT_OOP_method_call.lua` | Mechanically replaced Luau numeric separator `10_000_000` with `10000000`; identical work. |
| `micro_tests/test_UpvalueCapture.lua` | Mechanically replaced Luau numeric separator `1_000_000` with `1000000`; identical work, added final closure call print. |
| `micro_tests/test_VariadicSelect.lua` | Mechanically expanded `res += item` to `res = res + item` and `100_000` to `100000`; identical work, added total checksum print. |
| `tests/sunspider/n-body-oop.lua` | Mechanically expanded 9 Luau compound assignments (`-=`, `+=`, `*=`) to Lua 5.1 assignments; identical work and exact IEEE-754 expected value preserved. |

## Included Pure Lua 5.1 Benchmarks (69)

- `gc/test_GC_hashtable_Keyval.lua`
- `micro_tests/test_AbsSum_abs.lua`
- `micro_tests/test_AbsSum_and_or.lua`
- `micro_tests/test_AbsSum_math_abs.lua`
- `micro_tests/test_Assert.lua`
- `micro_tests/test_Factorial.lua`
- `micro_tests/test_Failure_pcall_a_bar.lua`
- `micro_tests/test_Failure_pcall_game_Foo.lua`
- `micro_tests/test_Failure_xpcall_a_bar.lua`
- `micro_tests/test_Failure_xpcall_game_Foo.lua`
- `micro_tests/test_LargeTableCtor_array.lua`
- `micro_tests/test_LargeTableCtor_hash.lua`
- `micro_tests/test_LargeTableSum_loop_index.lua`
- `micro_tests/test_LargeTableSum_loop_ipairs.lua`
- `micro_tests/test_LargeTableSum_loop_pairs.lua`
- `micro_tests/test_MT_OOP_method_access.lua`
- `micro_tests/test_MT_OOP_virtual_constructor.lua`
- `micro_tests/test_MethodCalls.lua`
- `micro_tests/test_Pcall_call_return.lua`
- `micro_tests/test_Pcall_pcall_return.lua`
- `micro_tests/test_Pcall_pcall_yield.lua`
- `micro_tests/test_Pcall_xpcall_return.lua`
- `micro_tests/test_SqrtSum_exponent.lua`
- `micro_tests/test_SqrtSum_math_sqrt.lua`
- `micro_tests/test_SqrtSum_sqrt.lua`
- `micro_tests/test_SqrtSum_sqrt_getfenv.lua`
- `micro_tests/test_SqrtSum_sqrt_roundabout.lua`
- `micro_tests/test_TableFind_loop_ipairs.lua`
- `micro_tests/test_TableInsertion_index_cached.lua`
- `micro_tests/test_TableInsertion_index_len.lua`
- `micro_tests/test_TableInsertion_table_insert.lua`
- `micro_tests/test_TableInsertion_table_insert_index.lua`
- `micro_tests/test_TableIteration.lua`
- `micro_tests/test_TableMarshal_select.lua`
- `micro_tests/test_TableMarshal_varargs.lua`
- `micro_tests/test_ToNumberString.lua`
- `micro_tests/test_string_gsub.lua`
- `micro_tests/test_string_lib.lua`
- `tests/life.lua`
- `tests/shootout/ack.lua`
- `tests/shootout/binary-trees.lua`
- `tests/shootout/fannkuch-redux.lua`
- `tests/shootout/fixpoint-fact.lua`
- `tests/shootout/heapsort.lua`
- `tests/shootout/mandel.lua`
- `tests/shootout/n-body.lua`
- `tests/shootout/qt.lua`
- `tests/shootout/queen.lua`
- `tests/shootout/spectral-norm.lua`
- `tests/sieve.lua`
- `tests/sunspider/3d-cube.lua`
- `tests/sunspider/3d-morph.lua`
- `tests/sunspider/3d-raytrace.lua`
- `tests/sunspider/controlflow-recursive.lua`
- `tests/sunspider/fannkuch.lua`
- `tests/sunspider/math-partial-sums.lua`
- `tests/tictactoe.lua`
- `tests/vibemark67/git.lua`
- `tests/vibemark67/luau_interp.lua`
- `tests/vibemark67/physics.lua`
- `tests/vibemark67/raytrace.lua`
- `tests/vibemark67/regex.lua`
- `tests/vibemark67/sat.lua`
- `tests/vibemark67/typeset.lua`
- `tests/vibemark67/zef.lua`
- `tests/zefbench/air.lua`
- `tests/zefbench/basic.lua`
- `tests/zefbench/cdx.lua`
- `tests/zefbench/richards.lua`

## Skipped Upstream Benchmarks (100)

| Upstream Path | Reason |
|---|---|
| `tests/base64.lua` | Requires Luau/Lua 5.2 `bit32` library (plus `table.create`/`table.move` in `chess.lua`) |
| `tests/chess-classes.luau` | Luau-only `.luau` syntax (classes / type annotations) |
| `tests/chess.lua` | Requires Luau/Lua 5.2 `bit32` library (plus `table.create`/`table.move` in `chess.lua`) |
| `tests/integers/blake2b_bit32.lua` | Requires Luau `bit32` + `buffer` + `//` / compound assignment |
| `tests/integers/murmur128_bit32.lua` | Requires Luau `bit32` + `buffer` + `//` / compound assignment |
| `tests/integers/pollard_rho_bit32.lua` | Requires Luau `bit32` + `buffer` + `//` / compound assignment |
| `tests/integers/sha3_bit32.lua` | Requires Luau `bit32` + `buffer` + `//` / compound assignment |
| `tests/integers/sha512_bit32.lua` | Requires Luau `bit32` + `buffer` + `//` / compound assignment |
| `tests/integers/xxh64_bit32.lua` | Requires Luau `bit32` + `buffer` + `//` / compound assignment |
| `tests/matrixmult.lua` | Requires Luau `table.create` library function |
| `tests/mesh-normal-scalar.lua` | Uses Luau type annotations and/or native `vector` type |
| `tests/mesh-normal-vector.lua` | Uses Luau type annotations and/or native `vector` type |
| `tests/pcmmix.lua` | Requires Luau `buffer` library |
| `tests/qsort.lua` | Requires Luau `table.clone` library function |
| `tests/sha256.lua` | Requires Luau/Lua 5.2 `bit32` library (plus `table.create`/`table.move` in `chess.lua`) |
| `tests/shootout/n-body-vector.lua` | Uses Luau type annotations and/or native `vector` type |
| `tests/shootout/scimark.lua` | Wall-clock adaptive (`MIN_TIME = 0.2` via `os.clock()`) and branches to LuaJIT FFI arrays |
| `tests/sunspider/crypto-aes.lua` | Requires `bit32` library and uses `os.clock()` as encryption nonce |
| `tests/sunspider/math-cordic.lua` | Requires Luau/Lua 5.2 `bit32` library (plus `table.create`/`table.move` in `chess.lua`) |
| `tests/sunspider/n-body-oop-classes.lua` | Uses Luau type annotations / class syntax |
| `tests/tictactoe-classes.luau` | Luau-only `.luau` syntax (classes / type annotations) |
| `tests/trig.lua` | Requires Luau `table.create` library function |
| `tests/vector-math.lua` | Uses Luau type annotations and/or native `vector` type |
| `tests/vibemark67/charonvg-rgba.lua` | Loads `.luau` resource modules (Luau type annotations, compound assignment, `buffer`/`bit32`) |
| `tests/vibemark67/charonvg-scene.lua` | Loads `.luau` resource modules (Luau type annotations, compound assignment, `buffer`/`bit32`) |
| `tests/vibemark67/compiler-physics.lua` | Uses Luau type annotations, compound assignment, `continue`, string interpolation, `buffer`/`bit32`, or `vector` |
| `tests/vibemark67/deflate.lua` | Uses Luau type annotations, compound assignment, `continue`, string interpolation, `buffer`/`bit32`, or `vector` |
| `tests/vibemark67/erosion.lua` | Loads `.luau` resource modules (Luau type annotations, compound assignment, `buffer`/`bit32`) |
| `tests/vibemark67/http.lua` | Wall-clock dependent (`cache_get` expires entries via `entry.expires < os.clock()`, changing checksum) |
| `tests/vibemark67/markdown.lua` | Uses Luau type annotations, compound assignment, `continue`, string interpolation, `buffer`/`bit32`, or `vector` |
| `tests/vibemark67/neural.lua` | Uses Luau type annotations, compound assignment, `continue`, string interpolation, `buffer`/`bit32`, or `vector` |
| `tests/vibemark67/noise.lua` | Uses Luau type annotations, compound assignment, `continue`, string interpolation, `buffer`/`bit32`, or `vector` |
| `tests/vibemark67/ppm.lua` | Uses Luau type annotations, compound assignment, `continue`, string interpolation, `buffer`/`bit32`, or `vector` |
| `tests/vibemark67/qoi.luau` | Luau-only `.luau` syntax (classes / type annotations) |
| `tests/vibemark67/sarcasm-med-x64.lua` | Loads `.luau` resource modules (Luau type annotations, compound assignment, `buffer`/`bit32`) |
| `tests/vibemark67/sql.lua` | Requires Luau/Lua 5.2 `bit32` library (plus `table.create`/`table.move` in `chess.lua`) |
| `tests/vibemark67/stinky-n-body.lua` | Uses Lua 5.2+/Luau `\xNN` hex string escapes and `bit32` resource modules |
| `tests/vibemark67/stinky-richards.lua` | Uses Lua 5.2+/Luau `\xNN` hex string escapes and `bit32` resource modules |
| `tests/vibemark67/vibechess.lua` | Uses Luau type annotations, compound assignment, `continue`, string interpolation, `buffer`/`bit32`, or `vector` |
| `tests/vibemark67/xz.lua` | Uses Luau type annotations, compound assignment, `continue`, string interpolation, `buffer`/`bit32`, or `vector` |
| `tests/voxelgen.lua` | Requires Roblox `math.noise` extension |
| `micro_tests/test_LargeTableSum_loop_iter.lua` | Uses Luau generalized iteration (`for k, v in t do`) |
| `micro_tests/test_MT_OOP_field_access_random.lua` | Uses Luau `100_000` literal and 10M unseeded `math.random(100)` calls (PRNG-dependent work; deterministic field access covered by `test_MT_OOP_field_access.lua`) |
| `micro_tests/test_MethodCalls_classes.luau` | Luau-only `.luau` syntax (classes / type annotations) |
| `micro_tests/test_OOP_constructor_classes.luau` | Luau-only `.luau` syntax (classes / type annotations) |
| `micro_tests/test_OOP_constructor_classes_direct.luau` | Luau-only `.luau` syntax (classes / type annotations) |
| `micro_tests/test_OOP_constructor_inherited.luau` | Luau-only `.luau` syntax (classes / type annotations) |
| `micro_tests/test_OOP_constructor_inherited_direct.luau` | Luau-only `.luau` syntax (classes / type annotations) |
| `micro_tests/test_OOP_constructor_private.luau` | Luau-only `.luau` syntax (classes / type annotations) |
| `micro_tests/test_OOP_field_access_classes.luau` | Luau-only `.luau` syntax (classes / type annotations) |
| `micro_tests/test_OOP_field_access_inherited.luau` | Luau-only `.luau` syntax (classes / type annotations) |
| `micro_tests/test_OOP_field_access_private.luau` | Luau-only `.luau` syntax (classes / type annotations) |
| `micro_tests/test_OOP_field_access_random.luau` | Luau-only `.luau` syntax (classes / type annotations) |
| `micro_tests/test_OOP_method_access.luau` | Luau-only `.luau` syntax (classes / type annotations) |
| `micro_tests/test_OOP_method_call.luau` | Luau-only `.luau` syntax (classes / type annotations) |
| `micro_tests/test_OOP_method_call_inherited.luau` | Luau-only `.luau` syntax (classes / type annotations) |
| `micro_tests/test_OOP_method_call_private.luau` | Luau-only `.luau` syntax (classes / type annotations) |
| `micro_tests/test_StringInterp.lua` | Uses Luau string interpolation (`` `...` ``) |
| `micro_tests/test_TableCreate_nil.lua` | Requires Luau/Lua 5.2+ stdlib (`table.create`) |
| `micro_tests/test_TableCreate_number.lua` | Requires Luau/Lua 5.2+ stdlib (`table.create`) |
| `micro_tests/test_TableCreate_zerofill.lua` | Requires Luau/Lua 5.2+ stdlib (`table.create`) |
| `micro_tests/test_TableFind_table_find.lua` | Requires Luau/Lua 5.2+ stdlib (`table.find`) |
| `micro_tests/test_TableMarshal_table_pack.lua` | Requires Luau/Lua 5.2+ stdlib (`table.pack`) |
| `micro_tests/test_TableMarshal_table_unpack_array.lua` | Requires Luau/Lua 5.2+ stdlib (`table.unpack`) |
| `micro_tests/test_TableMarshal_table_unpack_range.lua` | Requires Luau/Lua 5.2+ stdlib (`table.unpack`) |
| `micro_tests/test_TableMove_empty_table.lua` | Requires Luau/Lua 5.2+ stdlib (`table.create`, `table.move`) |
| `micro_tests/test_TableMove_same_table.lua` | Requires Luau/Lua 5.2+ stdlib (`table.create`, `table.move`) |
| `micro_tests/test_TableMove_table_create.lua` | Requires Luau/Lua 5.2+ stdlib (`table.create`, `table.move`) |
| `micro_tests/test_TableRemoval_table_remove.lua` | Requires Luau/Lua 5.2+ stdlib (`table.create`) |
| `micro_tests/test_TableSort.lua` | Requires Luau/Lua 5.2+ stdlib (`table.create`, `table.move`) |
| `micro_tests/test_metatable_lookups.lua` | Uses Luau `table.freeze`, `__namecall`, and `+=` |
| `micro_tests/test_string_split.lua` | Requires Luau `string.split` library function |
| `micro_tests/test_table_concat.lua` | Requires Luau/Lua 5.2+ stdlib (`table.create`) |
| `micro_tests/test_table_find_types.lua` | Requires Luau/Lua 5.2+ stdlib (`table.create`, `table.find`, `vector`) |
| `micro_tests/test_table_lookup_types.lua` | Requires Luau/Lua 5.2+ stdlib (`table.create`, `vector`) |
| `micro_tests/test_table_rehash.lua` | Requires Luau/Lua 5.2+ stdlib (`table.create`) |
| `micro_tests/test_table_set_types.lua` | Requires Luau/Lua 5.2+ stdlib (`table.create`, `vector`) |
| `micro_tests/test_vector_lib.lua` | Requires Luau `vector` library |
| `gc/test_BinaryTree.lua` | Duplicate of benchmark already included in `tests/` or `micro_tests/` |
| `gc/test_GC_Boehm_Trees.lua` | Requires Luau/Lua 5.2 `bit32` library (plus `table.create`/`table.move` in `chess.lua`) |
| `gc/test_GC_Tree_Pruning_Eager.lua` | Nondeterministic unseeded `math.random()` pruning (work and tree shape vary by engine PRNG) |
| `gc/test_GC_Tree_Pruning_Gen.lua` | Nondeterministic unseeded `math.random()` pruning (work and tree shape vary by engine PRNG) |
| `gc/test_GC_Tree_Pruning_Lazy.lua` | Nondeterministic unseeded `math.random()` pruning (work and tree shape vary by engine PRNG) |
| `gc/test_LB_mandel.lua` | Duplicate of benchmark already included in `tests/` or `micro_tests/` |
| `gc/test_LB_mandel_classes.luau` | Luau-only `.luau` syntax (classes / type annotations) |
| `gc/test_LargeTableCtor_array.lua` | Duplicate of benchmark already included in `tests/` or `micro_tests/` |
| `gc/test_LargeTableCtor_hash.lua` | Duplicate of benchmark already included in `tests/` or `micro_tests/` |
| `gc/test_Pcall_pcall_yield.lua` | Duplicate of benchmark already included in `tests/` or `micro_tests/` |
| `gc/test_SunSpider_3d-raytrace.lua` | Duplicate of benchmark already included in `tests/` or `micro_tests/` |
| `gc/test_TableCreate_nil.lua` | Requires Luau `table.create` library function |
| `gc/test_TableCreate_number.lua` | Requires Luau `table.create` library function |
| `gc/test_TableCreate_zerofill.lua` | Requires Luau `table.create` library function |
| `gc/test_TableMarshal_select.lua` | Duplicate of benchmark already included in `tests/` or `micro_tests/` |
| `gc/test_TableMarshal_table_pack.lua` | Requires Lua 5.2+/Luau `table.pack` library function |
| `gc/test_TableMarshal_varargs.lua` | Duplicate of benchmark already included in `tests/` or `micro_tests/` |
| `other/LuauPolyfillMap.lua` | Not a `bench_support` benchmark (library/spec using Luau types/libs or Roblox `script`) |
| `other/boatbomber-HashLib/Base64.lua` | Not a `bench_support` benchmark (library/spec using Luau types/libs or Roblox `script`) |
| `other/boatbomber-HashLib/HashLib.spec.lua` | Not a `bench_support` benchmark (library/spec using Luau types/libs or Roblox `script`) |
| `other/boatbomber-HashLib/init.lua` | Not a `bench_support` benchmark (library/spec using Luau types/libs or Roblox `script`) |
| `other/regex.lua` | Not a `bench_support` benchmark (library/spec using Luau types/libs or Roblox `script`) |
