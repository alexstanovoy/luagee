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
- **Deterministic**: results, errors, iteration order, fuel and memory depend on the source, host calls, limits,
  random seed and crate version. Transcendental math is platform-independent under `MathMode::Deterministic`,
  with results reproducible bit-for-bit across IEEE 754 binary64 targets. The default `MathMode::Native` uses
  platform libm. See the [determinism contract](docs/guarantees.md).
- **Checked against references**: 81 conformance scripts print what LuaJIT 2.1 prints, byte for byte; 161 hostile
  scripts attack the bounds; the PUC-Rio Lua 5.1 tests (16 files), LuaJIT's test cleanup (378 cases) and Luau's
  Lua-5.1 conformance scripts (15 files) run, with every skip listed with its reason; seven fuzz targets cover the
  parser, the VM, the standard library, the host API, determinism and a differential check.

## Performance and sandbox comparison

Our single-threaded runs covered 16 configurations across 11 engines and 11 external stress tests. Time ratios are
geometric means across nine workloads, with exceptions shown in the table. The luagee measurements are from
`f35af37`. See the [workloads and stress matrix](docs/benchmarks.md).

| Engine | Time vs C Lua 5.1 (lower is faster) | External Stress Tests | `unsafe` | External Deps | Notes |
| --- | ---: | :---: | :---: | :---: | --- |
| **luagee** (`f35af37`) | **1.15×** | **11 / 11** | **0** | **0** | Recovered after OOM in these runs |
| C Lua 5.1 (`mlua`) | 1.00× | — | C | C | Reference C interpreter |
| LuaJIT 2.1 (interp / JIT) | 0.42× / 0.19× | — | C/asm | C/asm | Reference interpreter and JIT modes |
| `luars` 0.26.3 | 0.64× | 3/11 (9/11 `execute_sandboxed`) | yes | many | `execute_sandboxed` timed out on patterns and poisoned the VM on deep recursion |
| `remedy-lua` 0.1.2 | 0.91× | 10 / 11 | 0 | 0 | Accepted 5,000 nested parentheses in the syntax stress test |
| `dellingr` 0.7.1 | 0.94× | 4 / 7 (4 N/A) | 0 | 0 | Timed out on the empty loop and aborted on the table allocation test |
| `omnilua` 0.7.4 (unsandboxed / sandboxed) | 1.35× / 1.91× | 11 / 11 | 0 | many | Stress score is for strict sandbox mode |
| `rilua` 0.1.27 | 1.77× | — | 0 | few | Unsandboxed PUC Lua 5.1 port |
| `moonseed` 0.2.0 | 2.01× | 11 / 11 | 0 | `libm` | Stress score uses `MemoryErrorPolicy::Terminal` |
| `piccolo` 0.3.3 | 2.90× (8/9) | 7 / 9 (2 N/A) | `gc-arena` | several | Omitted `string.find` and `string.rep` in the tested version |
| `lunita` 0.1.3 | 3.59× | 10 / 11 | `gc-arena` | several | Completed 500 nested coroutines in the depth test |

In our runs, luagee had the lowest geometric-mean time among configurations that passed all 11 external stress
tests. On the arithmetic and allocation-churn workloads it was 1.35× and 1.57× faster than C Lua 5.1,
respectively. Their hash-field loop and host callback times were effectively tied.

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
