//! Safe, `Send + Sync`, `mlua`-compatible Rust facade over the deterministic, sandboxed `luagee`
//! Lua 5.1 + LuaJIT 2.1 interpreter.
//!
//! # Guarantees
//! - `#![forbid(unsafe_code)]` with zero external runtime dependencies (only `std` and `luagee`).
//! - Unconditionally `Send` and `Sync` without feature flags: live [`Lua`] instances, handles, and
//!   [`RegistryKey`] caches migrate across OS threads while preserving bit-identical `luagee`
//!   determinism.
//! - Same-thread reentry through Rust functions and [`UserData`] callbacks.
//! - Value handles root Lua objects while any owning [`Lua`] clone is alive and fail cleanly on
//!   detached handles once the last owner drops.
//! - Full sandbox enforcement: fuel (`fuel_per_call`, `fuel_per_tick`), memory, and source budgets
//!   propagate as uncatchable [`Error::Limit`]; call depth, syntax depth, pattern depth, string
//!   length, and `function_upvalues` bounds raise catchable Lua errors ([`Error::RuntimeError`] /
//!   [`Error::SyntaxError`]).
//!
//! # Example
//!
//! ```
//! use luagee_mlua::prelude::*;
//!
//! let lua = Lua::new();
//! let double = lua.create_function(|_, x: i64| Ok(x * 2))?;
//! lua.globals().set("double", double)?;
//! let out: i64 = lua.load("return double(21)").eval()?;
//! assert_eq!(out, 42);
//! # Ok::<(), LuaError>(())
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod conversion;
mod data;
mod error;
mod lua;
mod state;
#[path = "../platform/sync.rs"]
mod sync;
mod types;
mod userdata;

pub use conversion::FromLua;
pub use conversion::FromLuaMulti;
pub use conversion::IntoLua;
pub use conversion::IntoLuaMulti;
pub use error::Error;
pub use error::Result;
pub use lua::AsChunk;
pub use lua::Chunk;
pub use lua::Lua;
pub use types::AppDataRef;
pub use types::AppDataRefMut;
pub use types::Function;
pub use types::LuaString;
pub use types::RegistryKey;
pub use types::Table;
pub use types::TablePairs;
pub use types::TableSequence;
pub use types::Thread;
pub use types::ThreadStatus;
pub use userdata::AnyUserData;
pub use userdata::MetaMethod;
pub use userdata::UserData;
pub use userdata::UserDataFields;
pub use userdata::UserDataMethods;
pub use userdata::UserDataRef;
pub use userdata::UserDataRefMut;
pub use value::MultiValue;
pub use value::Nil;
pub use value::Value;
pub use value::Variadic;

mod value;

#[cfg(feature = "fs")]
pub use luagee::FolderLoader;
pub use luagee::GcStress;
pub use luagee::Keys;
pub use luagee::Limit;
pub use luagee::Limits;
pub use luagee::LimitsError;
pub use luagee::Loader;
pub use luagee::MathMode;
pub use luagee::ModuleName;
pub use luagee::ModuleNameError;
pub use luagee::PrintSink;

/// Common traits and types for convenient wildcard import (`use luagee_mlua::prelude::*;`).
pub mod prelude {
    pub use crate::AnyUserData as LuaAnyUserData;
    pub use crate::Chunk as LuaChunk;
    pub use crate::Error as LuaError;
    pub use crate::FromLua;
    pub use crate::FromLuaMulti;
    pub use crate::Function as LuaFunction;
    pub use crate::IntoLua;
    pub use crate::IntoLuaMulti;
    pub use crate::Lua;
    pub use crate::LuaString;
    pub use crate::MetaMethod as LuaMetaMethod;
    pub use crate::MultiValue as LuaMultiValue;
    pub use crate::Nil as LuaNil;
    pub use crate::RegistryKey as LuaRegistryKey;
    pub use crate::Result as LuaResult;
    pub use crate::Table as LuaTable;
    pub use crate::Thread as LuaThread;
    pub use crate::ThreadStatus as LuaThreadStatus;
    pub use crate::UserData as LuaUserData;
    pub use crate::UserDataFields as LuaUserDataFields;
    pub use crate::UserDataMethods as LuaUserDataMethods;
    pub use crate::Value as LuaValue;
    pub use crate::Variadic as LuaVariadic;
}

const _: () = {
    const fn assert_send<T: Send>() {}
    const fn assert_send_sync<T: Send + Sync>() {}

    assert_send::<Lua>();
    assert_send_sync::<Lua>();
    assert_send_sync::<Error>();
    assert_send_sync::<Value>();
    assert_send_sync::<MultiValue>();
    assert_send_sync::<Variadic<Value>>();
    assert_send_sync::<LuaString>();
    assert_send_sync::<Table>();
    assert_send_sync::<Function>();
    assert_send_sync::<Thread>();
    assert_send_sync::<ThreadStatus>();
    assert_send_sync::<AnyUserData>();
    assert_send_sync::<RegistryKey>();
    assert_send_sync::<MetaMethod>();
};

#[cfg(test)]
mod tests {
    use std::fmt;

    use crate::Error;
    use crate::Function;
    use crate::Limit;
    use crate::Limits;
    use crate::Lua;
    use crate::Result;
    use crate::Table;
    use crate::ThreadStatus;

    #[derive(Debug)]
    struct SampleErr;

    impl fmt::Display for SampleErr {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("sample external error")
        }
    }

    impl std::error::Error for SampleErr {}

    #[test]
    fn zero_fuel_interpreter_allows_host_setup_and_fails_on_exec() -> Result<()> {
        let lua = Lua::new_with_limits(Limits::DEFAULT.with_fuel_per_call(0))?;
        let t = lua.create_table()?;
        t.raw_set("k", 1i64)?;
        lua.globals().set("t", t)?;
        let err = lua.load("return t.k").eval::<i64>().unwrap_err();
        assert!(matches!(err, Error::Limit(Limit::FuelPerCall)));
        Ok(())
    }

    #[test]
    fn reentrant_index_metamethod_and_coroutine_resume_inside_callback() -> Result<()> {
        let lua = Lua::new();
        let worker: Function = lua
            .load("return function(x) local y = coroutine.yield(x + 1); return y * 3 end")
            .eval()?;
        let th = lua.create_thread(worker)?;

        let mt = lua.create_table()?;
        let th_cb = th.clone();
        mt.raw_set(
            "__index",
            lua.create_function(move |_lua, (_t, key): (Table, String)| -> Result<i64> {
                if key == "first" {
                    th_cb.resume::<i64>(10)
                } else {
                    th_cb.resume::<i64>(20)
                }
            })?,
        )?;
        let proxy = lua.create_table()?;
        proxy.set_metatable(Some(mt))?;

        let a: i64 = proxy.get("first")?;
        assert_eq!(a, 11);
        assert_eq!(th.status(), ThreadStatus::Resumable);
        let b: i64 = proxy.get("second")?;
        assert_eq!(b, 60);
        assert_eq!(th.status(), ThreadStatus::Finished);
        Ok(())
    }

    #[test]
    fn external_error_roundtrips_through_pcall() -> Result<()> {
        let lua = Lua::new();
        let fail =
            lua.create_function(|_, ()| -> Result<()> { Err(Error::external(SampleErr)) })?;
        lua.globals().set("fail", fail)?;
        let (ok, msg): (bool, String) = lua.load("return pcall(fail)").eval()?;
        assert!(!ok);
        assert!(msg.contains("sample external error"));
        let ext = Error::external(SampleErr);
        assert!(std::error::Error::source(&ext).is_some());
        Ok(())
    }

    #[test]
    fn gc_stress_incremental_matches_off() -> Result<()> {
        let run = |stress: crate::GcStress| -> Result<String> {
            let lua = Lua::new_with_limits(
                Limits::DEFAULT
                    .with_fuel_per_call(2_000_000)
                    .with_fuel_per_tick(4_000_000),
            )?;
            lua.set_gc_stress(stress);
            lua.load(
                r#"
                local out = {}
                for i = 1, 64 do
                    local t = { k = "item_" .. i, v = i * i }
                    out[i] = t.k .. "=" .. t.v
                end
                return table.concat(out, ",")
                "#,
            )
            .eval()
        };
        let off = run(crate::GcStress::Off)?;
        let inc = run(crate::GcStress::Incremental)?;
        assert_eq!(off, inc);
        Ok(())
    }

    #[test]
    fn registry_removal_while_vm_is_busy_releases_the_consumed_key() -> Result<()> {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        struct DropProbe(Arc<AtomicBool>);
        impl Drop for DropProbe {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Relaxed);
            }
        }

        let lua = Lua::new();
        let dropped = Arc::new(AtomicBool::new(false));
        let userdata = lua.create_any_userdata(DropProbe(Arc::clone(&dropped)))?;
        let key = lua.create_registry_value(userdata)?;
        lua.inner().with_lua(|_| {
            assert!(matches!(
                lua.remove_registry_value(key),
                Err(Error::RuntimeError(message)) if message.contains("currently busy")
            ));
            Ok(())
        })?;
        lua.gc_collect()?;
        assert!(dropped.load(Ordering::Relaxed));
        Ok(())
    }
}
