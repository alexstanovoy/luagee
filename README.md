# luagee

A standalone sandboxed Lua 5.1 interpreter with LuaJIT 2.1 extensions in safe Rust (`#![forbid(unsafe_code)]`, zero runtime dependencies). Fuel, memory, and source budgets stop execution with an uncatchable `Error::Limit`. Bounds such as string length and call depth raise catchable Lua errors.

`bota` embeds `luagee` via `bota_lua` to run sandboxed Lua bot scripts.

## What works today

- **Safe, dependency-free, portable:** `#![forbid(unsafe_code)]`, zero runtime crates, builds for native targets plus `wasm32-unknown-unknown` and `wasm32-wasip1`.
- **Hard resource bounds:** pre-charged fuel per VM instruction and stdlib operation, interpreter-tracked memory cap, and limits on string length, call depth, syntax/pattern depth, source size, and native recursion.
- **No ambient authority & hash-flooding resistance:** no `io`, `os`, `ffi`, JIT, or bytecode loading (modules load only through the host's `Loader`, or confined `FolderLoader` with default feature `fs`); table keys use host-keyed SipHash-1-3.
- **Deterministic:** execution, iteration order, errors, fuel, and memory depend only on source, host calls, limits, random seed, and crate version; `MathMode::Deterministic` is the default so transcendental math is bit-exact across IEEE 754 binary64 platforms unless a host opts into `MathMode::Native` (see [docs/guarantees.md](docs/guarantees.md)).
- **Conformance and performance.** The gate runs Lua 5.1, LuaJIT 2.1, and Lua 5.1-compatible Luau cases, hostile scripts, differential fuzzing, and WASI corpora. The 15 extended suites cover Rust, mlua, and C embeddings. [Benchmarks](docs/benchmarks.md) · [Extended suites](docs/development.md)
- **Garbage collection and coroutines.** Weak keys use ephemeron semantics, and userdata `__gc` finalizers run in reverse creation order under the resource bounds. Coroutines can yield across Lua metamethods and supported library callbacks. [Language differences](docs/differences.md)

## Embedding crates

- `luagee` exposes the Rust interpreter and host callback API.
- `luagee_mlua` provides an mlua-compatible Rust facade for sandboxed scripts.
- `luagee_capi` provides Lua 5.1-compatible C headers and a library for C hosts.

The workspace version is `0.1.x`. The dialect targets Lua 5.1 with LuaJIT extensions and executes source through the interpreter. [Embedding guide](docs/embedding.md) · [Language differences](docs/differences.md)

## Quick start

Add the crate with `cargo add luagee` (MSRV: Rust 1.85):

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

From a clone, run a Lua file in the sandbox with the `lua` example:

```sh
cargo run --release -p luagee --example lua -- script.lua
```

## Development

- Build & test: `cargo test --profile test-release --all-features` (fast loop: `tools/precheck.sh`)
- Wasm build: `cargo build --release -p luagee --no-default-features --target wasm32-unknown-unknown`
- Lint & full gate: `cargo clippy --all-targets --all-features -- -D warnings`, `cargo fmt --check`, `cargo deny check`, or `tools/gate.sh` (adds wasm audit/corpora and fuzz smoke)

Further docs: [guarantees](docs/guarantees.md), [embedding](docs/embedding.md), [differences](docs/differences.md), [benchmarks](docs/benchmarks.md), [fuel audit](docs/fuel_audit.md), [development](docs/development.md).

## License

MIT, see [LICENSE](LICENSE).
