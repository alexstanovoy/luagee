use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use luagee_mlua::{
    AnyUserData, Error, FromLua, Function, GcStress, Limit, Limits, Lua, MetaMethod, Result, Table,
    UserData, UserDataMethods, Value,
};

const STRESS_MODES: [GcStress; 3] = [GcStress::Off, GcStress::Incremental, GcStress::Full];

struct DropWatch(Arc<AtomicBool>);

impl Drop for DropWatch {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

#[test]
fn callback_captures_release_on_last_lua_drop() -> Result<()> {
    for stress in STRESS_MODES {
        let dropped = Arc::new(AtomicBool::new(false));
        let lua = Lua::new();
        lua.set_gc_stress(stress);
        lua.set_app_data(DropWatch(Arc::clone(&dropped)));
        let table = lua.create_table_from([("x", 7)])?;
        let key = lua.create_registry_value(11)?;
        let add = lua
            .load("return function(a,b) return a+b end")
            .eval::<Function>()?;
        let captured = table.clone();
        let callback = lua.create_function(move |lua, ()| {
            let x: i64 = captured.get("x")?;
            let y: i64 = lua.registry_value(&key)?;
            add.call::<i64>((x, y))
        })?;
        lua.globals().set("callback", callback.clone())?;

        let owner = lua.clone();
        drop(lua);
        assert_eq!(callback.call::<i64>(())?, 18);
        assert!(!dropped.load(Ordering::Relaxed));
        drop(owner);

        assert!(
            dropped.load(Ordering::Relaxed),
            "callback kept the VM alive"
        );
        let error = callback.call::<i64>(()).unwrap_err();
        assert!(matches!(error, Error::RuntimeError(msg) if msg.contains("dropped")));
        let error = table.get::<_, i64>("x").unwrap_err();
        assert!(matches!(error, Error::RuntimeError(msg) if msg.contains("dropped")));
    }
    Ok(())
}

#[test]
fn userdata_and_app_data_captures_release_on_lua_drop() -> Result<()> {
    for stress in STRESS_MODES {
        let lua = Lua::new();
        lua.set_gc_stress(stress);
        let userdata_dropped = Arc::new(AtomicBool::new(false));
        let app_data_dropped = Arc::new(AtomicBool::new(false));
        let ud = lua.create_any_userdata((
            DropWatch(Arc::clone(&userdata_dropped)),
            lua.create_table()?,
        ))?;
        lua.globals().set("captured", ud.clone())?;
        lua.set_app_data((
            DropWatch(Arc::clone(&app_data_dropped)),
            lua.create_registry_value(lua.load("return 1").into_function()?)?,
        ));
        drop(lua);
        assert!(app_data_dropped.load(Ordering::Relaxed));
        assert!(userdata_dropped.load(Ordering::Relaxed));
        assert!(matches!(
            ud.borrow::<(DropWatch, Table)>(),
            Err(Error::RuntimeError(msg)) if msg.contains("dropped")
        ));
    }
    Ok(())
}

#[test]
fn table_emptiness_reports_active_scan_fuel_limit() -> Result<()> {
    let lua = Lua::new_with_limits(Limits::DEFAULT.with_fuel_per_call(64))?;
    let table = lua.create_sequence_from(1..=512)?;
    for index in 1..512 {
        table.raw_set(index, Value::Nil)?;
    }
    assert!(!table.is_empty()?);
    let check = lua.create_function(move |_, ()| {
        assert!(
            !table.is_empty()?,
            "fuel exhaustion reported an empty table"
        );
        Ok(())
    })?;
    assert!(matches!(
        check.call::<()>(()),
        Err(Error::Limit(Limit::FuelPerCall))
    ));
    Ok(())
}

#[test]
fn pairs_converts_value_only_after_key_succeeds() -> Result<()> {
    static VALUE_CONVERSIONS: AtomicUsize = AtomicUsize::new(0);
    struct ExhaustFuel;
    impl FromLua for ExhaustFuel {
        fn from_lua(_: Value, _: &Lua) -> Result<Self> {
            VALUE_CONVERSIONS.fetch_add(1, Ordering::Relaxed);
            Err(Error::Limit(Limit::FuelPerCall))
        }
    }

    let lua = Lua::new();
    let table = lua.create_table_from([(lua.create_table()?, true)])?;
    assert!(matches!(
        table.pairs::<i64, ExhaustFuel>().next(),
        Some(Err(Error::FromLuaConversionError { from: "table", .. }))
    ));
    assert_eq!(VALUE_CONVERSIONS.load(Ordering::Relaxed), 0);
    assert!(matches!(
        table.pairs::<Table, ExhaustFuel>().next(),
        Some(Err(Error::Limit(Limit::FuelPerCall)))
    ));
    Ok(())
}

#[test]
fn callback_memory_error_is_uncatchable_even_as_a_cause() -> Result<()> {
    let lua = Lua::new();
    let oom = lua.create_function(|_, wrap: bool| -> Result<()> {
        let cause = Error::MemoryError("allocation refused".to_owned());
        if wrap {
            return Err(Error::BadArgument {
                to: Some("oom".to_owned()),
                pos: 1,
                name: None,
                cause: Arc::new(cause),
            });
        }
        Err(cause)
    })?;
    let protected = lua
        .load("local f, wrap = ...; return pcall(f, wrap)")
        .into_function()?;
    for wrap in [false, true] {
        let result = protected.call::<(bool, String)>((oom.clone(), wrap));
        assert!(
            matches!(result, Err(Error::Limit(Limit::Memory))),
            "{result:?}"
        );
    }
    Ok(())
}

#[test]
fn top_level_len_matches_raw_len_without_call_fuel() -> Result<()> {
    let lua = Lua::new_with_limits(Limits::DEFAULT.with_fuel_per_call(0))?;
    let t = lua.create_sequence_from([1, 2, 3])?;
    assert_eq!(t.len()?, t.raw_len() as i64);
    t.set_metatable(Some(
        lua.create_table_from([("__len", lua.create_function(|_, ()| Ok(99))?)])?,
    ))?;
    // Lua 5.1 uses the table's raw border even when __len is set.
    assert_eq!(t.len()?, 3);
    assert_eq!(lua.tick_fuel_left(), lua.limits().fuel_per_tick);
    Ok(())
}

struct Finalized(Arc<AtomicUsize>);

impl UserData for Finalized {
    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_meta_method(MetaMethod::Gc, |_, this, ()| {
            this.0.fetch_add(1, Ordering::Relaxed);
            Ok(())
        });
    }
}

#[test]
fn taken_userdata_is_skipped_by_gc() -> Result<()> {
    for stress in STRESS_MODES {
        let lua = Lua::new();
        lua.set_gc_stress(stress);
        let finalized = Arc::new(AtomicUsize::new(0));
        let taken = lua.create_userdata(Finalized(Arc::clone(&finalized)))?;
        let live = lua.create_userdata(Finalized(Arc::clone(&finalized)))?;
        drop(taken.take::<Finalized>()?);
        drop(taken);
        drop(live);
        lua.gc_collect()?;
        assert_eq!(finalized.load(Ordering::Relaxed), 1);
    }
    Ok(())
}

#[test]
fn lua_close_finalizes_live_userdata_and_skips_taken_userdata() -> Result<()> {
    for stress in STRESS_MODES {
        let lua = Lua::new();
        lua.set_gc_stress(stress);
        let finalized = Arc::new(AtomicUsize::new(0));
        let _live = lua.create_userdata(Finalized(Arc::clone(&finalized)))?;
        let taken = lua.create_userdata(Finalized(Arc::clone(&finalized)))?;
        drop(taken.take::<Finalized>()?);
        lua.close()?;
        assert_eq!(finalized.load(Ordering::Relaxed), 1);
        lua.close()?;
        assert_eq!(finalized.load(Ordering::Relaxed), 1);
    }
    Ok(())
}

#[test]
fn foreign_userdata_round_trips_through_rust_under_gc_stress() -> Result<()> {
    for stress in STRESS_MODES {
        let lua = Lua::new();
        lua.set_gc_stress(stress);
        lua.globals().set(
            "echo",
            lua.create_function(|_, value: Value| {
                let ud = value.as_userdata().expect("Lua userdata");
                assert!(matches!(
                    ud.borrow::<u32>(),
                    Err(Error::UserDataTypeMismatch)
                ));
                assert!(!ud.is::<u32>());
                Ok(ud.clone())
            })?,
        )?;
        let (buffer, proxy, plain): (AnyUserData, AnyUserData, AnyUserData) = lua
            .load(
                "local b = require('string.buffer').new():put('abc')
             local p = newproxy(true)
             getmetatable(p).label = 42
             assert(rawequal(b, echo(b)))
             assert(rawequal(p, echo(p)))
             return b, p, echo(newproxy())",
            )
            .eval()?;
        lua.globals().set("buffer", buffer.clone())?;
        assert_eq!(
            lua.load("return buffer:tostring()").eval::<String>()?,
            "abc"
        );
        assert!(buffer.metatable()?.is_some());
        assert_eq!(proxy.metatable()?.unwrap().get::<_, i64>("label")?, 42);
        assert!(plain.metatable()?.is_none());
    }
    Ok(())
}

#[test]
fn app_data_borrows_are_independent_by_type() {
    let lua = Lua::new();
    lua.set_app_data(42u32);
    lua.set_app_data(String::from("draft"));
    let shared = lua.app_data_ref::<u32>().unwrap();
    let mut text = lua.app_data_mut::<String>().unwrap();
    assert_eq!(*shared, 42);
    *text = String::from("updated");
    assert!(lua.app_data_ref::<bool>().is_none());
    lua.set_app_data(true);
    assert_eq!(lua.remove_app_data::<bool>(), Some(true));
    drop(text);
    assert_eq!(lua.remove_app_data::<String>().as_deref(), Some("updated"));
}

#[test]
fn chunk_names_preserve_explicit_source_markers() -> Result<()> {
    let lua = Lua::new();
    for (given, source, short) in [
        ("@foo.lua", "@foo.lua", "foo.lua"),
        ("=example", "=example", "example"),
        ("plain.lua", "@plain.lua", "plain.lua"),
    ] {
        let names = lua
            .load("local d = debug.getinfo(1); return d.source, d.short_src")
            .set_name(given)
            .eval::<(String, String)>()?;
        assert_eq!(names, (source.to_owned(), short.to_owned()));
    }
    Ok(())
}

#[test]
fn integer_and_number_equality_is_exact_and_symmetric() {
    assert_eq!(Value::Integer(42), Value::Number(42.0));
    assert_eq!(Value::Number(-0.0), Value::Integer(0));
    assert_ne!(Value::Number(f64::NAN), Value::Number(f64::NAN));
    assert_ne!(Value::Number(f64::NAN), Value::Integer(0));
    assert_ne!(
        Value::Integer((1i64 << 53) + 1),
        Value::Number((1i64 << 53) as f64)
    );
    assert_ne!(Value::Integer(i64::MAX), Value::Number(i64::MAX as f64));
}

#[test]
fn inexact_integer_is_rejected_at_the_vm_boundary() -> Result<()> {
    let lua = Lua::new();
    let identity = lua.load("return ...").into_function()?;
    assert_eq!(lua.unpack::<i64>(lua.pack(i64::MAX)?)?, i64::MAX);
    assert_eq!(identity.call::<i64>(i64::MIN)?, i64::MIN);
    let error = identity.call::<i64>(i64::MAX).unwrap_err();
    assert!(
        matches!(error, Error::ToLuaConversionError { .. }),
        "{error:?}"
    );
    assert!(matches!(
        identity.call::<Value>(Value::Integer((1i64 << 53) + 1)),
        Err(Error::ToLuaConversionError { .. })
    ));
    Ok(())
}

#[test]
fn wide_integers_round_trip_when_representable_and_reject_overflow() -> Result<()> {
    let lua = Lua::new();
    let identity = lua.load("return ...").into_function()?;
    assert_eq!(identity.call::<i128>(1i128 << 100)?, 1i128 << 100);
    assert_eq!(identity.call::<i128>(i128::MIN)?, i128::MIN);
    assert_eq!(identity.call::<u128>(1u128 << 127)?, 1u128 << 127);
    assert_eq!(
        lua.unpack::<i128>(lua.pack(i128::MAX.to_string())?)?,
        i128::MAX
    );
    assert_eq!(
        lua.unpack::<u128>(lua.pack(u128::MAX.to_string())?)?,
        u128::MAX
    );
    assert!(
        lua.unpack::<i128>(lua.pack("-170141183460469231731687303715884105729")?)
            .is_err()
    );
    assert!(lua.unpack::<i128>(Value::Number(i128::MAX as f64)).is_err());
    assert!(lua.unpack::<u128>(Value::Number(u128::MAX as f64)).is_err());
    assert!(matches!(
        identity.call::<Value>(i128::MAX),
        Err(Error::ToLuaConversionError { .. })
    ));
    assert!(matches!(
        identity.call::<Value>(u128::MAX),
        Err(Error::ToLuaConversionError { .. })
    ));
    Ok(())
}
