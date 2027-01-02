# Embedding `luagee`

How a host creates an interpreter, configures bounds, executes scripts, and exposes trusted Rust functions and typed userdata. Every fuel price and memory accounting rule is documented in [fuel.md](fuel.md). For dialect scope and non-goals see [features.md](features.md); for determinism pins see [determinism.md](determinism.md). For alternative embedding layers, see [`luagee_mlua`](../crates/luagee_mlua/README.md) (`mlua` 0.10–0.12 compatible `Send + Sync` facade, MSRV Rust 1.101) and [`luagee_capi`](../crates/luagee_capi/README.md) (Lua 5.1 C API `cdylib` + `staticlib`, MSRV Rust 1.101 + C89 compiler). Core `luagee` builds on Rust 1.101 with zero runtime dependencies and implements `Send`.

## Limits, errors, and `MathMode`

`Limits` is `#[non_exhaustive]`, so adding new bounds (`function_upvalues`, `math_mode`, etc.) preserves semver compatibility. Start from `Limits::DEFAULT` and override only what differs via `const` `with_*` builders or field assignment:

```rust
use luagee::Limits;

const LIMITS: Limits = Limits::DEFAULT.with_memory(64 << 20).with_function_upvalues(120);
let mut limits = LIMITS;
limits.fuel_per_call = 1_000_000;
assert_eq!(limits.fuel_per_call, 1_000_000);
```

- **Uncatchable vs catchable bounds**: crossing fuel (`fuel_per_call`, `fuel_per_tick`), tracked `memory`, or `module_size` / `modules` budgets aborts execution immediately with an uncatchable `Error::Limit` (`pcall` and `xpcall` cannot catch it). Structural bounds (`call_depth`, `syntax_depth`, `pattern_depth`, `string_length`, `function_upvalues`) raise catchable Lua errors.
- **Deterministic math default**: `Limits::math_mode` defaults to `MathMode::Deterministic` for bit-exact IEEE-754 binary64 transcendentals across `x86-64`, `aarch64`, and `wasm32`. Hosts that do not require cross-platform transcendental bit parity may opt into `MathMode::Native`.
- **Exhaustiveness**: `Error`, `Limit`, `LimitsError`, and `ModuleNameError` are `#[non_exhaustive]` (always include a wildcard match arm and treat unknown variants as a failed call). `Value` (Lua's eight types), `LuaError` (catchable error or uncatchable limit), and `GcStress` are closed by design.
- **Validation**: `Lua::new` rejects configurations too small to initialize an interpreter with `Error::InvalidLimits` (`memory < Limits::MIN_MEMORY` [64 KiB] or `string_length < Limits::MIN_STRING_LENGTH` [16]). `Limits::validate` checks limits without constructing a VM.

## Host callbacks, pinning, and userdata

Callbacks receive `&mut Vm` and `Args`, exposing zero-based argument inspection (`Args::len`, `Args::is_empty`, `Vm::arg`, `check_*`, `opt_integer`, `opt_string`, `arg_error`), value creation (`results`, `new_string`, `bytes`, empty tables, raw field reads/writes, metatables, typed userdata), reentrant `Vm::call`, and explicit `Vm::charge_fuel` to bill host work before performing it.

```rust
use std::sync::Arc;
use luagee::{Keys, Limits, Lua, Value};

let mut lua = Lua::new(Limits::DEFAULT, Keys { hash: [1, 2], random: 3 })?;
let echo = lua.function("echo", Arc::new(|vm, args| {
    let value = vm.check_any(args, 0)?;
    vm.results(&[value])
}))?;
lua.set_global("echo", echo)?;
assert_eq!(lua.exec("example", b"return echo(7)")?, vec![Value::Number(7.0)]);
Ok::<(), luagee::Error>(())
```

- **Trusted callback discipline**: bound host-side work, call `Vm::charge_fuel` before scans or copies, and propagate `LuaError::Limit` unchanged. The VM validates host result counts rather than letting callbacks inspect caller stack slots. Callback arguments are valid only for the duration of that callback.
- **Rooting with `pin` / `unpin`**: every heap handle must belong to the active interpreter and remain live. Pin values via `Vm::pin` / `Lua::pin` before reentry whenever Lua cannot reach them (including callback captures and fresh allocations). Nested `Vm::call` results and runtime error objects remain rooted automatically until the enclosing callback returns; pin them to retain them longer, and release explicit pins on error paths too (`unpin` returns `Result<bool, Error>`; duplicate pins require matching releases). Outside script calls, `Lua::pin` / `Lua::unpin` work even after tick fuel is exhausted. Allocation alone never triggers GC; calling into Lua can. Never cache unpinned handles across calls or interpreters.
- **Initial host setup collection**: installing a large host API runs no Lua instructions, so the collector never triggers during setup and starts with a 1 MiB threshold. Call `Lua::collect` once after host setup finishes: it runs outside script fuel and calibrates the next GC threshold from live bytes so the first script call is not billed for tracing the host API (`tests/host_collect.rs`).
- **Typed userdata and mutable borrows**: `Vm::userdata(data, metatable, retained_bytes)` charges both the payload's inline Rust size and any declared owned heap capacity (such as a `Vec`'s capacity) before allocation and refunds it on collection. Bound owned payload sizes before constructing them and declare retained storage accurately. Lua handles stored inside userdata payloads are not traced automatically — root them separately. `userdata_ref::<T>` checks the concrete Rust type regardless of metatable; seal private metatables with `__metatable` so scripts cannot forge or replace them. `Lua::userdata_mut` and `Vm::userdata_mut` provide generation-checked mutable borrows without `RefCell` (end the Rust borrow before reentry, do not exceed declared retained bytes, and do not store unrooted handles).

## Handle liveness and interpreter isolation

Heap handles carry both a slot generation and an independent process-local interpreter tag. Reclaiming and reusing an arena slot never aliases an older handle. As soon as incremental marking finishes, handles to unreachable objects expire immediately — even before sweeping visits their arena slots — so condemned objects cannot be read, mutated, pinned, or resurrected while their children are being swept.

Host reads of expired strings or userdata return `None`; writes, rooting, calls, and ingress of expired handles return a Lua error before stale references can enter the VM. Foreign handles from another `Lua` instance are rejected even when both interpreters share identical `Keys`. The interpreter tag uses a single monotonic process-local atomic counter that never wraps (exhaustion fails construction with `interpreter identity space exhausted`) and is never exposed through hashing, `pairs()`, or `tostring`.

## Callback scope, host boundaries, and fuel prepayment

- **Top-level vs callback execution**: `Vm::call` is available only inside host callbacks. Top-level execution always goes through `Lua::call` / `Lua::exec`, which enforces `fuel_per_tick`; `Lua::vm()` provides a fresh setup budget for trusted host initialization and cannot invoke Lua or consume/refill script tick fuel. `Lua::begin_tick` refreshes both script tick fuel and host setup fuel. `Lua::string`, `Lua::pin`, `Lua::load`, and `Lua::collect` run outside script fuel (subject to memory and string-length limits) even after a tick runs out of fuel.
- **Invocation serials and stack lifetimes**: `Args` carries an invocation serial so expired callback contexts produce `nil` from `arg` and errors from checked readers rather than reading another frame. Repeated `Vm::call` results inside one callback stay rooted on charged stack storage until that callback returns; split long independent host loops into separate callbacks if that retention could hit the memory cap.
- **Prepaid fuel across operations**: every script-sized operation (VM instructions, table migrations/rebuilds, stdlib scans, pattern matching, decimal formatting, error location/export, compilation tokens/upvalue captures, and incremental GC steps) charges fuel and memory **before** doing the work, refusing immediately if the budget cannot cover it. Table writes pay proportionally for lookup, migration, and rebuild work through one mutation path that checks budgets before structural mutation so exhaustion leaves tables intact. At host boundaries, `Lua::call` charges `1 + args / 8` to enter (plus 1 for a native callee, so an empty native call and an empty Lua return both cost 2), and `Vm::call` adds `1 + results / 8` on return. See [fuel.md](fuel.md) for the complete audited table and 149-probe release calibration.

## Native stack bounds, panic boundaries, and memory layout

- **Native recursion and WASM stack safety**: native reentry (host callbacks, `Vm::call`, nested coroutine resumes, `load`, `string.format`, `__gc` finalizers) stops at 200 levels; a callback reentering Lua consumes two levels. Keep host callback frames compact and bound any Rust recursion inside them. Regression gates verify combined callback reentry and deep parsing under 1 MiB native stacks and under pinned `wasmtime` with 448 KiB engine stacks and 512 KiB WASM linear stacks.
- **Panic retirement**: call cleanup restores callback depth and invocation context even across Rust unwinding. Any Rust panic crossing an interpreter boundary (including inside a resumed coroutine or explicit collection) permanently retires that `Lua` instance — catching the panic in an outer callback cannot resume execution. Discard a retired interpreter and create a fresh one; subsequent calls, loads, or collections return an error. Normal Lua errors and `Error::Limit` exhaustion never retire the interpreter.
- **Fixed cross-platform layout accounting**: opaque tags keep host-boundary `Value` at **24 bytes**, internal VM register slots (`SlotVal`) at **16 bytes**, table entries (`Entry`) at **40 bytes**, bytecode instructions (`Op`) at **8 bytes**, and compiled prototype headers (`PROTO_OVERHEAD`) at **256 bytes** (covering the native Rust header and `Arc` counters across all supported targets). Every arena grows through a single bounded reservation checked against `Limits::memory` before backing storage is allocated, with compile-time size assertions keeping accounting deterministic across targets.
