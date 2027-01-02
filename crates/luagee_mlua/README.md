# `luagee_mlua`

A safe, `Send + Sync`, `mlua`-compatible Rust facade over [`luagee`](https://crates.io/crates/luagee), the zero-dependency, deterministic, sandboxed Lua 5.1 + LuaJIT 2.1 interpreter.

## Key Properties

- **100% safe Rust (`#![forbid(unsafe_code)]`)** and **0 external runtime dependencies** (only `std` and `luagee`). MSRV: Rust 1.101.
- **Unconditionally `Send` and `Sync`:** no feature flags required; live `Lua` instances, handles, and `RegistryKey` caches migrate across OS threads with bit-identical results and fuel accounting (verified by the `kividb` and `bevy_mod_scripting` suites). Rust functions and userdata callbacks can reenter the VM on their owning thread.
- **Safe VM lifetime:** handles root Lua values for garbage collection while any owning `Lua` clone is alive; fallible operations on detached handles return an error cleanly once the last owner drops.
- **Full `luagee` sandbox & determinism:** `Limits::fuel_per_call`, `Limits::fuel_per_tick`, `Limits::memory`, and source budgets propagate as uncatchable `Error::Limit` (never catchable by Lua `pcall`). Call depth, syntax depth, pattern depth, string length, and `function_upvalues` raise catchable Lua errors (`Error::RuntimeError` / `Error::SyntaxError`). Insertion-ordered `Table::pairs()` and bit-exact `MathMode::Deterministic` are enabled by default. For untrusted scripts, pass a secret host-generated SipHash key via `Lua::new_with_keys` or `Lua::new_with_limits_and_keys`.
- **WebAssembly ready:** builds warning-free for `wasm32-unknown-unknown` with `--no-default-features` (optional `fs` feature enables `FolderLoader`).

## Quick Example

```rust
use luagee_mlua::prelude::*;
use luagee_mlua::{Limits, Lua, MathMode};

fn main() -> LuaResult<()> {
    let limits = Limits::DEFAULT
        .with_fuel_per_call(1_000_000)
        .with_math_mode(MathMode::Deterministic);
    let lua = Lua::new_with_limits(limits)?;

    let add = lua.create_function(|lua, (a, b): (i64, i64)| {
        let report = lua.create_table()?;
        report.set("sum", a + b)?;
        Ok(report)
    })?;
    lua.globals().set("add", add)?;

    let sum: i64 = lua.load("return add(20, 22).sum").eval()?;
    assert_eq!(sum, 42);
    Ok(())
}
```

## Supported API Surface (`mlua` 0.10–0.12 Subset)

- **`Lua`**: `new`, `new_with_limits`, `new_with_keys`, `new_with_limits_and_keys`, `limits`, `begin_tick`, `tick_fuel_left`, `globals`, `load`, `create_table`, `create_table_with_capacity`, `create_sequence_from`, `create_table_from`, `create_string`, `create_function`, `create_function_mut`, `create_userdata`, `create_any_userdata`, `create_thread`, `create_registry_value`, `registry_value`, `remove_registry_value`, `used_memory`, `gc_collect`, `close`, `set_gc_stress`, `set_app_data`, `app_data_ref`, `app_data_mut`, `remove_app_data`, `pack`, `pack_multi`, `unpack`, `unpack_multi`, `set_loader`, `set_print`.
- **`Chunk`**: `set_name`, `set_environment`, `exec`, `eval`, `into_function`.
- **Values & Handles**: `Value` (`Nil`, `Boolean`, `Integer`, `Number`, `String`, `Table`, `Function`, `Thread`, `UserData`, `Error`), `MultiValue`, `Variadic`, `LuaString` (`as_bytes`, `to_str`, `to_string_lossy`, `len`, `is_empty`), `Table` (`get`, `set`, `raw_get`, `raw_set`, `raw_len`, `len`, `push`, `pop`, `contains_key`, `pairs`, `sequence_values`, `for_each`, `set_metatable`, `metatable`, `clear`, `is_empty`, `equals`), `Function` (`call`, `environment`, `set_environment`), `Thread` (`resume`, `status`), `RegistryKey`.
- **`UserData`**: `AnyUserData` (`is`, `borrow`, `borrow_mut`, `take`, `metatable`, `equals`), `UserData`, `UserDataMethods`, `UserDataFields`, `MetaMethod` (`Add`, `Sub`, `Mul`, `Div`, `Mod`, `Pow`, `Unm`, `Concat`, `Len`, `Eq`, `Lt`, `Le`, `Index`, `NewIndex`, `Call`, `ToString`, `Gc`).
- **Conversions & Errors**: `FromLua`, `IntoLua`, `FromLuaMulti`, `IntoLuaMulti`, `Error`, `Result`, `prelude::*`.

## Lua 5.1 Dialect Notes

- Lua numbers inside the VM are IEEE 754 binary64 `f64` doubles. The facade accepts Rust integers as Lua numbers when binary64 represents them exactly; use `Lua::pack` and `Lua::unpack` for Rust-side `i64` values. Integer conversion from Lua checks range and exactness and parses plain decimal strings directly.
- `Table::is_empty()` returns `Result<bool>`, and `Table::metatable()`, `Function::environment()`, and `AnyUserData::metatable()` return `Result<Option<Table>>` so pinning and limit errors reach the caller cleanly.
- Lua-created userdata (`string.buffer`, `newproxy`) round-trip as opaque `AnyUserData`. `Lua::close()` runs remaining userdata `__gc` finalizers deterministically.
- Structured Rust callback errors round-trip as `Value::Error` across Lua `pcall` and format via Lua `tostring`.
