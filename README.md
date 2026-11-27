# luagee

A sandboxed Lua 5.1 interpreter with LuaJIT 2.1's extensions, in safe Rust, for hosts that must run untrusted scripts
safely and get the same result every time.

The host sets the fuel, memory and size bounds; a script that crosses one ends with an error no script can catch, and
the host keeps running.

```rust
use luagee::{Error, Keys, Limits, Lua};

// Draw both from the host's entropy: scripts must never learn the hash key.
let keys = Keys { hash: [0x1234_5678_9abc_def0, 0x0fed_cba9_8765_4321], random: 42 };
let mut lua = Lua::new(Limits::DEFAULT, keys)?;
let results = lua.exec("squares", b"local t = {} for i = 1, 3 do t[i] = i * i end return table.concat(t, ' ')")?;
assert_eq!(lua.bytes(results[0]), Some(&b"1 4 9"[..]));

// A runaway script runs out of fuel; the interpreter is still usable afterwards.
lua.begin_tick();
assert!(matches!(lua.exec("loop", b"while true do end"), Err(Error::Limit(_))));
```

## What you get

- **Safe Rust, no dependencies**: `#![forbid(unsafe_code)]`; builds for `wasm32-unknown-unknown` and `wasm32-wasip1`.
- **Everything bounded**: fuel for every VM instruction and for the work of every library function, paid before the
  work is done; memory by the interpreter's own count; string length, call depth, syntax and pattern depth, source
  size, native recursion.
- **Hash-flooding resistant**: table keys hash with a keyed SipHash-1-3 whose key only the host knows.
- **No ambient authority**: no IO, OS, FFI, JIT or bytecode; modules load only through the host's `Loader`.
- **Deterministic**: results, errors, iteration order, fuel spent and memory counted depend on the source, the host's
  calls, the limits and the random seed, and not on the platform, addresses, time, threads or the hash key.
  Transcendental math defaults to fast platform `f64` (`MathMode::Native`) and can be switched at runtime to pure-Rust
  bit-exact IEEE 754 (`Limits::with_math_mode(MathMode::Deterministic)`).
- **Checked against references**: 81 conformance scripts print what LuaJIT 2.1 prints, byte for byte; 161 hostile
  scripts attack the bounds; the PUC-Rio Lua 5.1 tests (16 files), LuaJIT's test cleanup (378 cases) and Luau's
  Lua-5.1 conformance scripts (15 files) run, with every skip listed with its reason; seven fuzz targets cover the
  parser, the VM, the standard library, the host API, determinism and a differential check.

## Performance and sandbox comparison

Measured single-threaded (pinned to one core, 9-workload geometric mean relative to PUC-Rio C Lua 5.1, plus 11
adversarial sandbox stress tests covering infinite loops, ReDoS backtracking, string/table OOM bombs, deep recursion,
syntax depth, nested coroutines, tight-cap GC churn, and `pcall` limit-swallowing). Full methodology, per-workload
medians, and stress matrix live in [docs/benchmarks.md](docs/benchmarks.md).

| Engine | Speed vs C Lua 5.1 (9-workload geomean) | Hostile Stress | `unsafe` | External Deps | Notes |
| --- | ---: | :---: | :---: | :---: | --- |
| **luagee** (this repo) | **1.15×** | **11 / 11** | **0** | **0** | Full sandbox always on; VM recovers cleanly after OOM |
| C Lua 5.1 (`mlua`) | 1.00× | — | C | C | Reference C interpreter (no built-in fuel/memory sandbox) |
| LuaJIT 2.1 (interp / JIT) | 0.42× / 0.19× | — | C/asm | C/asm | Reference C/JIT engine (no sandbox) |
| `luars` 0.26.3 | 0.64× | 3/11 (9/11 `execute_sandboxed`) | yes | many | Fast unsandboxed; `execute_sandboxed` hangs on ReDoS, poisons on deep recursion |
| `remedy-lua` 0.1.2 | 0.91× | 10 / 11 | 0 | 0 | Clean fuel/memory limits; `deep_syntax` (5000 parens) accepted unbounded |
| `dellingr` 0.7.1 | 0.94× | 4 / 7 (4 N/A) | 0 | 0 | Subset (no `pcall`/`coro`/`string.rep`); hangs on empty `while true`, OOM-aborts on table bomb |
| `omnilua` 0.7.4 (unsandboxed / sandboxed) | 1.35× / 1.91× | 11 / 11 | 0 | many | Passes 11/11 in strict sandbox mode at 1.91× C Lua 5.1 |
| `rilua` 0.1.27 | 1.77× | — | 0 | few | Unsandboxed PUC Lua 5.1 port |
| `moonseed` 0.2.0 | 2.01× | 11 / 11 | 0 | `libm` | Passes 11/11 with `MemoryErrorPolicy::Terminal`; checkpoint/restore VM |
| `piccolo` 0.3.3 | 2.90× (8/9) | 7 / 9 (2 N/A) | `gc-arena` | several | Stackless VM; omits `string.find`/`rep`; OOM-aborts on concat bomb |
| `lunita` 0.1.3 | 3.59× | 10 / 11 | `gc-arena` | several | Hardened `piccolo` fork; stackless coroutines allow 500-deep `deep_coro` |

Among engines that pass all **11/11** adversarial sandbox tests, **luagee is the fastest** (`1.15×` C Lua 5.1 vs
`1.91×` for `omnilua` sandboxed and `2.01×` for `moonseed`), beats C Lua 5.1 outright on arithmetic loops (`1.35×`
faster), hash-field entity loops (`1.00×`), and GC allocation churn (`1.56×` faster), and keeps `#![forbid(unsafe_code)]`
with zero external crates.

## What it is not

A Lua 5.1 and LuaJIT-flavoured language, not Lua 5.2+. No JIT, no C API and no `io`, `os` or `ffi`, so it does not
replace PUC Lua or LuaJIT for code that needs them; weak tables and `__gc` have no effect.

## Install and read more

`cargo add luagee`, Rust 1.85 or newer.

- [Guarantees](https://github.com/alexstanovoy/luagee/blob/main/docs/guarantees.md): the safety bounds and the determinism contract.
- [Benchmarks](https://github.com/alexstanovoy/luagee/blob/main/docs/benchmarks.md): full 9-workload performance table and 11-test hostile sandbox matrix.
- [Embedding](https://github.com/alexstanovoy/luagee/blob/main/docs/embedding.md): keys, limits, fuel, handles, userdata.
- [Differences](https://github.com/alexstanovoy/luagee/blob/main/docs/differences.md): from Lua 5.1 and LuaJIT.
- [Fuel audit](https://github.com/alexstanovoy/luagee/blob/main/docs/fuel_audit.md), [development](https://github.com/alexstanovoy/luagee/blob/main/docs/development.md), [changelog](https://github.com/alexstanovoy/luagee/blob/main/crates/luagee/CHANGELOG.md).

Version 0.1: the API may still change before 1.0. MIT licence, see [LICENSE](https://github.com/alexstanovoy/luagee/blob/main/LICENSE).
