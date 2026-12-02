use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use luagee_mlua::{Error, Function, GcStress, Lua, Result, Table};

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
