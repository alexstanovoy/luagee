# `luagee_mlua`

An `mlua`-style ergonomic Rust facade over [`luagee`](../luagee), the pure-Rust sandboxed deterministic Lua 5.1 (+ LuaJIT 2.1 extensions) interpreter.

## Key Properties

- **100% Safe Rust (`#![forbid(unsafe_code)]`)** and **0 external runtime dependencies** (only `std` and `luagee`).
- **Unconditionally `Send` and `Sync`**. Each interpreter serializes VM access across host threads. Rust functions and userdata callbacks registered with this facade can reenter the VM on their owning thread.
- **VM lifetime**. Keep a `Lua` instance or clone alive while using its handles. Handles root Lua values for garbage collection. Fallible operations on detached handles return an error after the last owning `Lua` drops.
- **Full `luagee` sandbox & determinism**: fuel limits (`Limits::fuel_per_call`, `Limits::fuel_per_tick`), memory caps (`Limits::memory`), recursion depth bounds, deterministic insertion-ordered `Table::pairs()`, and cross-platform IEEE-754 determinism (`MathMode::Deterministic`) remain intact. Uncatchable sandbox bounds propagate as `Error::Limit`.
- **WebAssembly ready**: builds cleanly for `wasm32-unknown-unknown` with `--no-default-features` (optional `fs` feature enables `FolderLoader`).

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

## Supported API Surface (`mlua` 0.10–0.12 subset)

- **`Lua`**: `new`, `new_with_limits`, `new_with_keys`, `new_with_limits_and_keys`, `limits`, `begin_tick`, `tick_fuel_left`, `globals`, `load`, `create_table`, `create_table_with_capacity`, `create_sequence_from`, `create_table_from`, `create_string`, `create_function`, `create_function_mut`, `create_userdata`, `create_any_userdata`, `create_thread`, `create_registry_value`, `registry_value`, `remove_registry_value`, `used_memory`, `gc_collect`, `close`, `set_app_data`, `app_data_ref`, `app_data_mut`, `remove_app_data`, `pack`, `pack_multi`, `unpack`, `unpack_multi`, `set_loader`, `set_print`.
- **`Chunk`**: `set_name`, `set_environment`, `exec`, `eval`, `into_function`.
- **Values & Handles**: `Value` (`Nil`, `Boolean`, `Integer`, `Number`, `String`, `Table`, `Function`, `Thread`, `UserData`, `Error`), `MultiValue`, `Variadic`, `LuaString`, `Table` (`get`, `set`, `raw_get`, `raw_set`, `raw_len`, `len`, `push`, `pop`, `contains_key`, `pairs`, `sequence_values`, `for_each`, `set_metatable`, `metatable`, `clear`, `is_empty`), `Function` (`call`, `environment`, `set_environment`), `Thread` (`resume`, `status`), `RegistryKey`.
- **`UserData`**: `AnyUserData` (`is`, `borrow`, `borrow_mut`, `take`, `metatable`), `UserData`, `UserDataMethods`, `UserDataFields`, `MetaMethod` (`Add`, `Sub`, `Mul`, `Div`, `Mod`, `Pow`, `Unm`, `Concat`, `Len`, `Eq`, `Lt`, `Le`, `Index`, `NewIndex`, `Call`, `ToString`, `Gc`).
- **Conversions**: `FromLua`, `IntoLua`, `FromLuaMulti`, `IntoLuaMulti`, `Error`, `Result`, `prelude::*`.

## Notes on Lua 5.1 Dialect

Lua numbers inside the VM are IEEE-754 `f64` doubles. The facade accepts Rust integers as Lua numbers when binary64 can represent them exactly. Use `Lua::pack` and `Lua::unpack` to represent any signed 64-bit integer on the Rust side. Integer conversion from Lua checks range and exactness, and parses plain decimal strings directly.

`Table::is_empty()` returns `Result<bool>`. `Table::metatable()`, `Function::environment()`, and `AnyUserData::metatable()` return `Result<Option<Table>>` so pinning failures can reach the caller.

Lua-created userdata such as `string.buffer` and `newproxy` round-trip as opaque `AnyUserData`. `Lua::close()` explicitly runs remaining userdata finalizers. Structured Rust callback errors round-trip as `Value::Error` after Lua `pcall`. Use Lua `tostring` to display them.
