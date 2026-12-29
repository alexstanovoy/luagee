use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use luagee_mlua::{
    AnyUserData, Error, FromLua, Function, GcStress, Limit, Limits, Lua, MetaMethod, Result, Table,
    UserData, UserDataMethods, Value,
};

const STRESS_MODES: [GcStress; 3] = [GcStress::Off, GcStress::Incremental, GcStress::Full];

#[derive(Debug)]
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
fn live_userdata_borrows_keep_payloads_alive_after_lua_drops() -> Result<()> {
    let lua = Lua::new();
    let owner_dropped = Arc::new(AtomicBool::new(false));
    let shared_dropped = Arc::new(AtomicBool::new(false));
    let exclusive_dropped = Arc::new(AtomicBool::new(false));
    lua.set_app_data(DropWatch(Arc::clone(&owner_dropped)));
    let shared = lua.create_any_userdata((DropWatch(Arc::clone(&shared_dropped)), 1u8))?;
    let exclusive = lua.create_any_userdata((DropWatch(Arc::clone(&exclusive_dropped)), 2u8))?;
    let read = shared.borrow::<(DropWatch, u8)>()?;
    let mut write = exclusive.borrow_mut::<(DropWatch, u8)>()?;

    drop(lua);
    assert!(owner_dropped.load(Ordering::Relaxed));
    assert_eq!(read.1, 1);
    write.1 += 1;
    assert_eq!(write.1, 3);
    assert!(!shared_dropped.load(Ordering::Relaxed));
    assert!(!exclusive_dropped.load(Ordering::Relaxed));

    drop(read);
    drop(write);
    assert!(shared_dropped.load(Ordering::Relaxed));
    assert!(exclusive_dropped.load(Ordering::Relaxed));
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
    let oom = lua.create_function(|_, wrapper: u8| -> Result<()> {
        let memory = Error::MemoryError("allocation refused".to_owned());
        Err(match wrapper {
            0 => memory,
            1 => Error::BadArgument {
                to: Some("oom".to_owned()),
                pos: 1,
                name: None,
                cause: Arc::new(memory),
            },
            2 => Error::CallbackError {
                traceback: String::new(),
                cause: Arc::new(memory),
            },
            _ => Error::external(memory),
        })
    })?;
    let protected = lua
        .load("local f, wrap = ...; return pcall(f, wrap)")
        .into_function()?;
    for wrapper in 0..4u8 {
        let result = protected.call::<(bool, String)>((oom.clone(), wrapper));
        assert!(
            matches!(result, Err(Error::Limit(Limit::Memory))),
            "wrapper {wrapper}: {result:?}"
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

#[cfg(not(target_family = "wasm"))]
#[test]
fn app_data_recovers_after_rejecting_borrows_of_the_same_type() {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    let lua = Lua::new();
    lua.set_app_data(42u32);
    let shared = lua.app_data_ref::<u32>().unwrap();
    assert!(catch_unwind(AssertUnwindSafe(|| lua.app_data_mut::<u32>())).is_err());
    assert!(catch_unwind(AssertUnwindSafe(|| lua.set_app_data(0u32))).is_err());
    assert!(catch_unwind(AssertUnwindSafe(|| lua.remove_app_data::<u32>())).is_err());
    assert_eq!(*shared, 42);
    drop(shared);

    let mut exclusive = lua.app_data_mut::<u32>().unwrap();
    assert!(catch_unwind(AssertUnwindSafe(|| lua.app_data_ref::<u32>())).is_err());
    *exclusive += 1;
    drop(exclusive);
    assert_eq!(lua.remove_app_data::<u32>(), Some(43));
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

#[derive(Debug)]
struct External {
    _watch: Option<DropWatch>,
}

impl std::fmt::Display for External {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("callback failed externally")
    }
}

impl std::error::Error for External {}

#[test]
fn structured_callback_errors_survive_pcall_rethrow_and_gc() -> Result<()> {
    for stress in STRESS_MODES {
        let lua = Lua::new();
        lua.set_gc_stress(stress);
        let dropped = Arc::new(AtomicBool::new(false));
        let watched = Arc::clone(&dropped);
        lua.globals().set(
            "fail",
            lua.create_function(move |_, ()| -> Result<()> {
                Err(Error::external(External {
                    _watch: Some(DropWatch(Arc::clone(&watched))),
                }))
            })?,
        )?;
        let (ok, text, caught): (bool, String, Value) = lua
            .load(
                "local ok, e = pcall(fail); assert(getmetatable(e) == false); \
                 saved = e; return ok, tostring(e), e",
            )
            .eval()?;
        assert!(!ok);
        assert!(text.contains("callback failed externally"));
        assert!(matches!(caught, Value::Error(err) if matches!(*err, Error::ExternalError(_))));
        lua.gc_collect()?;
        assert!(!dropped.load(Ordering::Relaxed));
        let error = lua
            .load("local function again() error(saved) end; again()")
            .exec()
            .unwrap_err();
        assert!(
            matches!(&error, Error::ExternalError(err) if err.is::<External>()),
            "{error:?}"
        );
        drop(error);
        lua.globals().set("saved", Value::Nil)?;
        lua.gc_collect()?;
        assert!(dropped.load(Ordering::Relaxed));
    }
    Ok(())
}

#[test]
fn pairs_keeps_iterating_after_a_structured_error_key() -> Result<()> {
    for stress in STRESS_MODES {
        let lua = Lua::new();
        lua.set_gc_stress(stress);
        let fail =
            lua.create_function(|_, ()| -> Result<()> { Err(Error::CoroutineUnresumable) })?;
        let table: Table = lua
            .load(
                "local _, err = pcall(...); saved_error = err; \
                 local t = setmetatable({}, {__mode = 'k'}); \
                 t[err] = 1; t.tail = 2; return t",
            )
            .into_function()?
            .call(fail)?;
        let mut entries = table.pairs::<Value, u8>();
        let (key, value) = entries.next().expect("error key")?;
        assert!(
            matches!(key, Value::Error(error) if matches!(*error, Error::CoroutineUnresumable))
        );
        assert_eq!(value, 1);
        lua.globals().raw_set("saved_error", Value::Nil)?;
        lua.gc_collect()?;
        let (key, value) = entries.next().expect("second key")?;
        assert_eq!(String::from_lua(key, &lua)?, "tail");
        assert_eq!(value, 2);
        assert!(entries.next().is_none());
    }
    Ok(())
}

#[test]
fn structured_arguments_and_causes_survive_table_and_coroutine_frames() -> Result<()> {
    let lua = Lua::new();
    let fail = lua.create_function(|_, _: Value| -> Result<()> {
        Err(Error::BadArgument {
            to: Some("bad".to_owned()),
            pos: 2,
            name: Some("name".to_owned()),
            cause: Arc::new(Error::CallbackError {
                traceback: "callback trace".to_owned(),
                cause: Arc::new(Error::external(External { _watch: None })),
            }),
        })
    })?;
    let table = lua.create_table()?;
    table.set_metatable(Some(lua.create_table_from([("__index", fail.clone())])?))?;
    let thread = lua.create_thread(fail)?;
    for error in [
        table.get::<_, Value>(1).unwrap_err(),
        thread.resume::<()>(()).unwrap_err(),
    ] {
        let Error::BadArgument {
            to,
            pos,
            name,
            cause,
        } = error
        else {
            panic!("expected BadArgument, got {error:?}");
        };
        assert_eq!(to.as_deref(), Some("bad"));
        assert_eq!(pos, 2);
        assert_eq!(name.as_deref(), Some("name"));
        let Error::CallbackError { traceback, cause } = cause.as_ref() else {
            panic!("expected CallbackError, got {cause:?}");
        };
        assert_eq!(traceback, "callback trace");
        assert!(matches!(cause.as_ref(), Error::ExternalError(err) if err.is::<External>()));
    }
    Ok(())
}

#[test]
fn ordinary_lua_errors_keep_their_tracebacks() {
    let lua = Lua::new();
    let error = lua
        .load("local function inner() error('plain') end\nlocal function outer() inner() end\nouter()")
        .set_name("@trace.lua")
        .exec()
        .unwrap_err();
    let Error::RuntimeError(message) = error else {
        panic!("expected a plain Lua runtime error, got {error:?}");
    };
    assert!(message.starts_with("trace.lua:1: plain"), "{message}");
    assert!(message.contains("\n\tin trace.lua:2"), "{message}");
    assert!(message.contains("\n\tin trace.lua:3"), "{message}");
}

#[test]
fn hostile_nan_payloads_stay_canonical_numbers_across_mlua_boundary() -> Result<()> {
    const HOSTILE_NAN_BITS: &[u64] = &[
        0x7ff0_0000_0000_0001,
        0x7ff7_ffff_ffff_ffff,
        0x7ff8_0000_0000_0000,
        0x7fff_ffff_ffff_ffff,
        0xfff0_0000_0000_0001,
        0xfff8_0000_0000_0000,
        0xfff8_1234_5678_9abc,
        0xfff9_0000_0000_0000,
        0xfff9_0000_0000_0001,
        0xfff9_0000_0000_0002,
        0xfffa_0001_0000_0000,
        0xfffb_0001_0000_0000,
        0xfffc_0001_0000_0000,
        0xfffd_0001_0000_0000,
        0xfffe_0001_0000_0000,
        0xffff_0001_0000_0000,
        0xffff_ffff_ffff_fffd,
        0xffff_ffff_ffff_fffe,
        0xffff_ffff_ffff_ffff,
    ];

    for stress in STRESS_MODES {
        let lua = Lua::new();
        lua.set_gc_stress(stress);
        let cb = lua.create_function(|_, idx: usize| {
            Ok(Value::Number(f64::from_bits(HOSTILE_NAN_BITS[idx])))
        })?;
        lua.globals().set("from_cb", cb)?;
        let verify: Function = lua
            .load(
                "return function(a, t, idx)\n\
                   local c = from_cb(idx)\n\
                   for _, v in ipairs({ g_nan, a, t[1], c }) do\n\
                     assert(type(v) == 'number')\n\
                     assert(v ~= v)\n\
                     assert(tostring(v) == 'nan')\n\
                   end\n\
                   collectgarbage('collect')\n\
                   return a, c\n\
                 end",
            )
            .eval()?;

        for (idx, &bits) in HOSTILE_NAN_BITS.iter().enumerate() {
            let crafted = Value::Number(f64::from_bits(bits));
            lua.globals().set("g_nan", crafted.clone())?;
            let tbl = lua.create_table()?;
            tbl.raw_set(1, crafted.clone())?;
            let (r1, r2): (Value, Value) = verify.call((crafted, tbl, idx))?;
            assert!(matches!(r1, Value::Number(n) if n.is_nan()));
            assert!(matches!(r2, Value::Number(n) if n.is_nan()));
            let g: Value = lua.globals().get("g_nan")?;
            assert!(matches!(g, Value::Number(n) if n.is_nan()));
        }
    }
    Ok(())
}

#[test]
fn container_from_lua_bounds_host_materialization_by_memory_limit() -> Result<()> {
    use luagee_mlua::Variadic;
    use std::collections::BTreeMap;

    // 512 KiB VM cap, generous fuel so fuel does not mask unbounded host allocation.
    let limits = Limits::DEFAULT
        .with_memory(512 * 1024)
        .with_fuel_per_call(5_000_000)
        .with_fuel_per_tick(20_000_000);
    let lua = Lua::new_with_limits(limits)?;

    // 1. Vec<String> on an __index table returning the same 64 KiB string must hit Limit::Memory
    //    well before cloning gigabytes into Rust host memory.
    let vec_calls = Arc::new(AtomicUsize::new(0));
    let vec_calls_c = Arc::clone(&vec_calls);
    let take_vec_str = lua.create_function(move |_, items: Vec<String>| {
        vec_calls_c.fetch_add(items.len(), Ordering::Relaxed);
        Ok(items.len())
    })?;
    lua.globals().set("take_vec_str", take_vec_str)?;
    let err = lua
        .load(
            "local big = string.rep('a', 65536)\n\
             local n = 0\n\
             local t = setmetatable({}, { __index = function()\n\
                 n = n + 1\n\
                 if n > 200 then return nil end\n\
                 return big\n\
             end })\n\
             return take_vec_str(t)",
        )
        .eval::<usize>()
        .expect_err("200 * 64 KiB = 12.8 MiB Vec<String> must exceed 512 KiB memory limit");
    assert_eq!(err.limit(), Some(Limit::Memory), "got {err:?}");
    assert_eq!(vec_calls.load(Ordering::Relaxed), 0);

    // 2. BTreeMap<i64, String> aliasing one 64 KiB string across 64 keys (= 4 MiB) must hit Limit::Memory.
    let take_map = lua.create_function(|_, m: BTreeMap<i64, String>| Ok(m.len()))?;
    lua.globals().set("take_map", take_map)?;
    let err = lua
        .load(
            "local big = string.rep('b', 65536)\n\
             local t = {}\n\
             for i = 1, 64 do t[i] = big end\n\
             return take_map(t)",
        )
        .eval::<usize>()
        .expect_err("64 * 64 KiB = 4 MiB BTreeMap<i64, String> must exceed 512 KiB memory limit");
    assert_eq!(err.limit(), Some(Limit::Memory), "got {err:?}");

    // 3. Variadic<String> aliasing one 64 KiB string across 64 unpacked args (= 4 MiB) must hit Limit::Memory.
    let take_var = lua.create_function(|_, v: Variadic<String>| Ok(v.len()))?;
    lua.globals().set("take_var", take_var)?;
    let err = lua
        .load(
            "local big = string.rep('c', 65536)\n\
             local t = {}\n\
             for i = 1, 64 do t[i] = big end\n\
             return take_var(unpack(t))",
        )
        .eval::<usize>()
        .expect_err("64 * 64 KiB = 4 MiB Variadic<String> must exceed 512 KiB memory limit");
    assert_eq!(err.limit(), Some(Limit::Memory), "got {err:?}");

    // 4. Infinite __index returning scalars into Vec<i64> must hit Limit::Memory before exhausting fuel.
    let take_vec_i64 = lua.create_function(|_, items: Vec<i64>| Ok(items.len()))?;
    lua.globals().set("take_vec_i64", take_vec_i64)?;
    let err = lua
        .load(
            "local t = setmetatable({}, { __index = function() return 1 end })\n\
             return take_vec_i64(t)",
        )
        .eval::<usize>()
        .expect_err("infinite __index Vec<i64> must stop at Limit::Memory");
    assert_eq!(err.limit(), Some(Limit::Memory), "got {err:?}");

    // 5. Legitimate small Vec<String>, BTreeMap<i64, String>, and Variadic<String> within the limit succeed.
    let ok_v: Vec<String> = lua.load("return { 'alpha', 'beta' }").eval()?;
    assert_eq!(ok_v, vec!["alpha", "beta"]);
    let ok_m: BTreeMap<i64, String> = lua.load("return { [1] = 'x', [2] = 'y' }").eval()?;
    assert_eq!(ok_m.len(), 2);
    let ok_var: usize = lua.load("return take_var('p', 'q', 'r')").eval()?;
    assert_eq!(ok_var, 3);
    Ok(())
}

#[test]
fn nested_containers_share_outer_memory_budget() -> Result<()> {
    use std::collections::BTreeMap;

    let lua = Lua::new_with_limits(
        Limits::DEFAULT
            .with_memory(512 * 1024)
            .with_fuel_per_call(50_000_000)
            .with_fuel_per_tick(50_000_000),
    )?;

    // Custom struct whose FromLua reads a String field via Table::get.
    struct NamedRow {
        _text: String,
    }
    impl FromLua for NamedRow {
        fn from_lua(value: Value, _lua: &Lua) -> Result<Self> {
            let Value::Table(t) = value else {
                return Err(Error::from_lua_conversion(
                    value.type_name(),
                    "NamedRow",
                    None,
                ));
            };
            Ok(Self {
                _text: t.get::<_, String>("text")?,
            })
        }
    }

    lua.globals().set(
        "take_nested_vec",
        lua.create_function(|_, items: Vec<Vec<String>>| Ok(items.len()))?,
    )?;
    lua.globals().set(
        "take_map_of_vecs",
        lua.create_function(|_, m: BTreeMap<String, Vec<String>>| Ok(m.len()))?,
    )?;
    lua.globals().set(
        "take_vec_of_maps",
        lua.create_function(|_, items: Vec<BTreeMap<i64, String>>| Ok(items.len()))?,
    )?;
    lua.globals().set(
        "take_vec_of_structs",
        lua.create_function(|_, items: Vec<NamedRow>| Ok(items.len()))?,
    )?;
    lua.globals().set(
        "take_triple_vec",
        lua.create_function(|_, items: Vec<Vec<Vec<String>>>| Ok(items.len()))?,
    )?;
    lua.globals().set(
        "take_tuple_vecs",
        lua.create_function(|_, (a, b): (Vec<String>, Vec<String>)| Ok(a.len() + b.len()))?,
    )?;

    // 1. Vec<Vec<String>> plain nesting (6 * 64 KiB inner, repeated 16x = 6 MiB > 512 KiB).
    let err = lua
        .load(
            "local big = string.rep('a', 65536)\n\
             local inner = { big, big, big, big, big, big }\n\
             local outer = {}\n\
             for i = 1, 16 do outer[i] = inner end\n\
             return take_nested_vec(outer)",
        )
        .eval::<usize>()
        .expect_err("nested Vec<Vec<String>> must fail at Limit::Memory");
    assert_eq!(err.limit(), Some(Limit::Memory), "got {err:?}");

    // 2. Vec<Vec<String>> via hostile __index metatable returning inner tables.
    let err = lua
        .load(
            "local big = string.rep('b', 65536)\n\
             local inner = { big, big, big, big, big, big }\n\
             local outer = setmetatable({}, { __index = function(_, k) if k <= 32 then return inner end end })\n\
             return take_nested_vec(outer)",
        )
        .eval::<usize>()
        .expect_err("nested __index Vec<Vec<String>> must fail at Limit::Memory");
    assert_eq!(err.limit(), Some(Limit::Memory), "got {err:?}");

    // 3. BTreeMap<String, Vec<String>>.
    let err = lua
        .load(
            "local big = string.rep('c', 65536)\n\
             local inner = { big, big, big, big, big, big }\n\
             local m = {}\n\
             for i = 1, 16 do m['k' .. i] = inner end\n\
             return take_map_of_vecs(m)",
        )
        .eval::<usize>()
        .expect_err("BTreeMap<String, Vec<String>> must fail at Limit::Memory");
    assert_eq!(err.limit(), Some(Limit::Memory), "got {err:?}");

    // 4. Vec<BTreeMap<i64, String>>.
    let err = lua
        .load(
            "local big = string.rep('d', 65536)\n\
             local inner = { [1]=big, [2]=big, [3]=big, [4]=big, [5]=big, [6]=big }\n\
             local outer = {}\n\
             for i = 1, 16 do outer[i] = inner end\n\
             return take_vec_of_maps(outer)",
        )
        .eval::<usize>()
        .expect_err("Vec<BTreeMap<i64, String>> must fail at Limit::Memory");
    assert_eq!(err.limit(), Some(Limit::Memory), "got {err:?}");

    // 5. Vec<NamedRow> where NamedRow::from_lua reads a String field.
    let err = lua
        .load(
            "local big = string.rep('e', 65536)\n\
             local row = { text = big }\n\
             local outer = {}\n\
             for i = 1, 16 do outer[i] = row end\n\
             return take_vec_of_structs(outer)",
        )
        .eval::<usize>()
        .expect_err("Vec<NamedRow> reading String field must fail at Limit::Memory");
    assert_eq!(err.limit(), Some(Limit::Memory), "got {err:?}");

    // 6. Vec<Vec<Vec<String>>> triple nesting.
    let err = lua
        .load(
            "local big = string.rep('f', 65536)\n\
             local lvl1 = { big, big, big }\n\
             local lvl2 = { lvl1, lvl1, lvl1 }\n\
             local lvl3 = { lvl2, lvl2, lvl2 }\n\
             return take_triple_vec(lvl3)",
        )
        .eval::<usize>()
        .expect_err("Vec<Vec<Vec<String>>> must fail at Limit::Memory");
    assert_eq!(err.limit(), Some(Limit::Memory), "got {err:?}");

    // 7. Tuple of containers (Vec<String>, Vec<String>) shares one outermost budget (each 5 * 64 KiB = 320 KiB, combined 640 KiB > 512 KiB).
    let err = lua
        .load(
            "local big = string.rep('g', 65536)\n\
             local half = { big, big, big, big, big }\n\
             return take_tuple_vecs(half, half)",
        )
        .eval::<usize>()
        .expect_err("(Vec<String>, Vec<String>) must share one budget and fail at Limit::Memory");
    assert_eq!(err.limit(), Some(Limit::Memory), "got {err:?}");

    // 8. Independent Lua instance on the same thread has its own conversion budget even while
    //    another Lua instance on the same thread is mid-conversion near its own cap.
    struct CrossLuaRow {
        _text: String,
    }
    impl FromLua for CrossLuaRow {
        fn from_lua(value: Value, _lua: &Lua) -> Result<Self> {
            let Value::Table(t) = value else {
                return Err(Error::from_lua_conversion(
                    value.type_name(),
                    "CrossLuaRow",
                    None,
                ));
            };
            let text = t.get::<_, String>("text")?;
            let other = Lua::new_with_limits(Limits::DEFAULT.with_memory(512 * 1024))?;
            let other_items: Vec<String> = other
                .load(
                    "local s = string.rep('q', 65536)\n\
                     return { s, s, s, s, s }",
                )
                .eval()?;
            assert_eq!(other_items.len(), 5);
            Ok(Self { _text: text })
        }
    }
    lua.globals().set(
        "take_cross_lua_rows",
        lua.create_function(|_, items: Vec<CrossLuaRow>| Ok(items.len()))?,
    )?;
    let cross_len: usize = lua
        .load(
            "local s = string.rep('p', 65536)\n\
             return take_cross_lua_rows({ { text = s }, { text = s }, { text = s }, { text = s }, { text = s } })",
        )
        .eval()?;
    assert_eq!(cross_len, 5);
    Ok(())
}

#[test]
fn zero_copy_handle_containers_do_not_charge_referenced_string_bytes() -> Result<()> {
    use luagee_mlua::{LuaString, Variadic};
    use std::collections::BTreeMap;

    let lua = Lua::new_with_limits(
        Limits::DEFAULT
            .with_memory(512 * 1024)
            .with_fuel_per_call(50_000_000)
            .with_fuel_per_tick(50_000_000),
    )?;

    lua.globals().set(
        "take_vec_lstr",
        lua.create_function(|_, items: Vec<LuaString>| Ok(items.len()))?,
    )?;
    lua.globals().set(
        "take_vec_val",
        lua.create_function(|_, items: Vec<Value>| Ok(items.len()))?,
    )?;
    lua.globals().set(
        "take_map_lstr",
        lua.create_function(|_, m: BTreeMap<i64, LuaString>| Ok(m.len()))?,
    )?;
    lua.globals().set(
        "take_vec_bool",
        lua.create_function(|_, items: Vec<bool>| Ok(items.len()))?,
    )?;
    lua.globals().set(
        "take_var_val",
        lua.create_function(|_, items: Variadic<Value>| Ok(items.len()))?,
    )?;
    lua.globals().set(
        "take_var_lstr",
        lua.create_function(|_, items: Variadic<LuaString>| Ok(items.len()))?,
    )?;

    // 100 references to a single 64 KiB string (~6.4 MiB if copied, but <= ~6 KiB as zero-copy handles).
    let (n1, n2, n3, n4, n5, n6): (usize, usize, usize, usize, usize, usize) = lua
        .load(
            "local big = string.rep('z', 65536)\n\
             local t = {}\n\
             for i = 1, 100 do t[i] = big end\n\
             return take_vec_lstr(t), take_vec_val(t), take_map_lstr(t), take_vec_bool(t), take_var_val(unpack(t)), take_var_lstr(unpack(t))",
        )
        .eval()?;
    assert_eq!((n1, n2, n3, n4, n5, n6), (100, 100, 100, 100, 100, 100));
    Ok(())
}

#[test]
fn integer_from_lua_uses_exact_lua_ascii_whitespace() -> Result<()> {
    let lua = Lua::new();

    // Lua ASCII whitespace includes vertical tab (\x0b) and form feed (\x0c):
    // 2^53 + 1 must parse as an exact 64-bit integer instead of rounding through f64 to 2^53.
    let exact: i64 = 9_007_199_254_740_993;
    let vtab = lua.create_string(b"\x0b9007199254740993\x0c")?;
    assert_eq!(i64::from_lua(Value::String(vtab), &lua)?, exact);

    // Non-ASCII Unicode whitespace (NBSP U+00A0, IDEOGRAPHIC SPACE U+3000) is NOT Lua whitespace.
    let nbsp = lua.create_string("\u{00A0}42")?;
    assert!(
        matches!(
            i64::from_lua(Value::String(nbsp), &lua),
            Err(Error::FromLuaConversionError { from: "string", .. })
        ),
        "Unicode NBSP must not be accepted as Lua whitespace"
    );
    let ideographic = lua.create_string("\u{3000}42")?;
    assert!(
        matches!(
            i64::from_lua(Value::String(ideographic), &lua),
            Err(Error::FromLuaConversionError { from: "string", .. })
        ),
        "Unicode ideographic space must not be accepted as Lua whitespace"
    );
    Ok(())
}
