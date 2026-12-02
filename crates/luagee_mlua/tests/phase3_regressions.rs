use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use luagee_mlua::{Error, FromLua, Function, GcStress, Limit, Limits, Lua, Result, Table, Value};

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
