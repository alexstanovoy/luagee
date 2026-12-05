# Are We Fast Yet (AWFY) Lua Suite

- **Upstream repository:** `https://github.com/smarr/are-we-fast-yet`
- **Upstream commit:** `23a67e7` (`benchmarks/Lua/`)
- **License:** MIT / Revised BSD (see `LICENSE.md` and per-file headers)

## Benchmarks (14/14 included)

All 14 upstream AWFY Lua benchmarks are included with their original filenames (`bounce.lua`, `cd.lua`, `deltablue.lua`, `havlak.lua`, `json.lua`, `list.lua`, `mandelbrot.lua`, `nbody.lua`, `permute.lua`, `queens.lua`, `richards.lua`, `sieve.lua`, `storage.lua`, `towers.lua`) alongside `benchmark.lua`, `harness.lua`, `som.lua`, `hashindextable.lua`, `hashindextable-53.lua`, `mandelbrot-fn.lua`, and `mandelbrot-fn-53.lua`.

Deterministic entry scripts (`run_<name>.lua` with adjacent golden `<name>.out`) invoke each benchmark's upstream `inner_benchmark_loop(N)` (which executes `verify_result` on every iteration) without ambient `os.clock()` calls:

| Benchmark | `inner_iterations` | Upstream verification check |
|---|---:|---|
| `bounce` | `50` | `verify_result(result) == (result == 1331)` × 50 |
| `cd` | `10` | `verify_result(actual_collisions, 10) == (actual_collisions == 390)` |
| `deltablue` | `500` | `Planner.chain_test(500)` + `Planner.projection_test(500)` internal assertions |
| `havlak` | `1` | `verify_result(result, 1) == (result[1] == 1605 and result[2] == 5213)` |
| `json` | `5` | `verify_result(result)` (`operations:size() == 156`) × 5 |
| `list` | `100` | `verify_result(result) == (result == 10)` × 100 |
| `mandelbrot` | `500` | `verify_result(result, 500) == (result == 191)` |
| `nbody` | `250000` | `verify_result(energy, 250000) == (energy == -0.1690859889909308)` |
| `permute` | `50` | `verify_result(result) == (result == 8660)` × 50 |
| `queens` | `50` | `verify_result(result) == true` × 50 |
| `richards` | `1` | `verify_result(result) == true` × 1 |
| `sieve` | `250` | `verify_result(result) == (result == 669)` × 250 |
| `storage` | `50` | `verify_result(result) == (result == 5461)` × 50 |
| `towers` | `25` | `verify_result(result) == (result == 8191)` × 25 |

## Mechanical Cross-Dialect Compatibility Edits

Zero changes were made to benchmark algorithms or work:

1. **`som.lua`, `richards.lua`, `json.lua`, `mandelbrot.lua`**: changed `if _VERSION < 'Lua 5.3' then` to `if bit32 or (_VERSION and _VERSION < 'Lua 5.3') then`, because Luau-family runtimes report `_VERSION == 'Luau'` (which sorts lexicographically greater than `'Lua 5.3'`) while providing `bit32` and lacking Lua 5.3 bitwise operators.
2. **`som.lua`, `richards.lua`, `hashindextable.lua`, `mandelbrot-fn.lua`**: changed `bit32 or require'bit'` to `bit32 or bit or require'bit'` so engines providing global `bit` work alongside `bit32` and `require'bit'`.
3. **`bit53.lua` (added helper for `som.lua` and `richards.lua`)**: loads native Lua 5.3+ `&`, `~`, `>>` operators via `require'bit53'` instead of dynamic `load(...)`, matching upstream's `hashindextable-53.lua` / `mandelbrot-fn-53.lua` pattern so sandboxes without `load()` can still run native bitwise operators.
4. **`som.lua`**: guarded the optional LuaJIT `pcall(require, 'table.new')` probe with `if pcall then ... end` so runtimes without `pcall` fall back cleanly to `{}`.
5. **`benchmark.lua`**: prints the mismatched value on `verify_result` failure (error path only) for clearer diagnostic diffs.
