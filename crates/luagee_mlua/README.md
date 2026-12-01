# `luagee_mlua`

An `mlua`-style ergonomic Rust facade over [`luagee`](../luagee), the pure-Rust sandboxed deterministic Lua 5.1 (+ LuaJIT 2.1 extensions) interpreter.

## Key Properties

- **100% Safe Rust (`#![forbid(unsafe_code)]`)** and **0 external runtime dependencies** (only `std` and `luagee`).
- **Unconditionally `Send` and `Sync`**: live `Lua` instances and handles (`Table`, `Function`, `LuaString`, `AnyUserData`, `Thread`, `RegistryKey`) move across OS threads cleanly without feature flags or `unsafe`.
- **Deadlock-free, panic-free arbitrary reentrancy**: nested calls (`Rust → Lua → Rust callback → Table/Function/UserData ops → Lua → …`) work cleanly without `BorrowMutError` or `Mutex` deadlocks by lending ownership of the active `luagee::Vm` across callback boundaries via `luagee::Vm::with_owned`.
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

- **`Lua`**: `new`, `new_with_limits`, `new_with_keys`, `new_with_limits_and_keys`, `limits`, `begin_tick`, `tick_fuel_left`, `globals`, `load`, `create_table`, `create_table_with_capacity`, `create_sequence_from`, `create_table_from`, `create_string`, `create_function`, `create_function_mut`, `create_userdata`, `create_any_userdata`, `create_thread`, `create_registry_value`, `registry_value`, `remove_registry_value`, `used_memory`, `gc_collect`, `set_app_data`, `app_data_ref`, `app_data_mut`, `remove_app_data`, `pack`, `pack_multi`, `unpack`, `unpack_multi`, `set_loader`, `set_print`.
- **`Chunk`**: `set_name`, `set_environment`, `exec`, `eval`, `into_function`.
- **Values & Handles**: `Value` (`Nil`, `Boolean`, `Integer`, `Number`, `String`, `Table`, `Function`, `Thread`, `UserData`, `Error`), `MultiValue`, `Variadic`, `LuaString`, `Table` (`get`, `set`, `raw_get`, `raw_set`, `raw_len`, `len`, `push`, `pop`, `contains_key`, `pairs`, `sequence_values`, `for_each`, `set_metatable`, `metatable`, `clear`, `is_empty`), `Function` (`call`, `environment`, `set_environment`), `Thread` (`resume`, `status`), `RegistryKey`.
- **`UserData`**: `AnyUserData` (`is`, `borrow`, `borrow_mut`, `take`, `metatable`), `UserData`, `UserDataMethods`, `UserDataFields`, `MetaMethod` (`Add`, `Sub`, `Mul`, `Div`, `Mod`, `Pow`, `Unm`, `Concat`, `Len`, `Eq`, `Lt`, `Le`, `Index`, `NewIndex`, `Call`, `ToString`).
- **Conversions**: `FromLua`, `IntoLua`, `FromLuaMulti`, `IntoLuaMulti`, `Error`, `Result`, `prelude::*`.

## Notes on Lua 5.1 Dialect

Because `luagee` implements Lua 5.1 (+ LuaJIT 2.1 extensions), all Lua numbers inside the VM are IEEE-754 `f64` doubles. `Value::Integer(i64)` converts to a Lua number on ingress; `FromLua` for integer types (`i8`..`i128`, `u8`..`u128`, `isize`, `usize`) validates exact integer representation without silent precision loss.
