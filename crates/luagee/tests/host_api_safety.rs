//! Security regressions at the public embedding boundary.

#[cfg(not(target_arch = "wasm32"))]
use std::panic::{AssertUnwindSafe, catch_unwind};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use luagee::{Args, Error, GcStress, Keys, Limits, Lua, Value};

fn interpreter() -> Lua {
    Lua::new(
        Limits::DEFAULT
            .with_fuel_per_call(20_000)
            .with_fuel_per_tick(40_000),
        Keys {
            hash: [17, 19],
            random: 23,
        },
    )
    .expect("interpreter")
}

fn register(lua: &mut Lua, name: &'static str, callback: luagee::HostFunction) {
    let value = lua.function(name, callback).expect("callback");
    lua.set_global(name, value).expect("global");
}

#[cfg(not(target_arch = "wasm32"))]
struct PanicOnDrop;

#[cfg(not(target_arch = "wasm32"))]
impl Drop for PanicOnDrop {
    fn drop(&mut self) {
        panic!("payload drop panic");
    }
}

#[cfg(not(test))]
pub fn contracts() {
    #[cfg(not(target_arch = "wasm32"))]
    payload_drop_panics_retire_the_interpreter();
    top_level_vm_calls_cannot_bypass_tick_accounting();
    host_raw_set_growth_overwrite_and_migration_stay_linear();
    saved_argument_contexts_cannot_read_a_later_callback();
    typed_userdata_mutation_rejects_other_types_and_stale_handles();
    hash_churn_pays_for_rebuilding_without_storage_growth();
    interrupted_migration_leaves_the_original_table_valid();
    require_retries_after_fuel_exhaustion_during_cache_commit();
    foreign_handles_are_rejected_even_with_identical_keys();
    top_level_vm_setup_uses_a_fresh_budget();
    callback_loop_results_remain_charged_until_return();
    new_boundary_apis_reject_stale_and_foreign_handles();
    syntax_error_line_survives_colons_in_chunk_name();
    public_vm_lua_entering_methods_unwind_frames_on_caught_error();
    finalizer_guard_does_not_amplify_fuel_and_with_host_op_clamps_lua_ops();
    hostile_nan_payloads_never_forge_tagged_values_across_host_and_buffer_boundaries();
    #[cfg(not(target_arch = "wasm32"))]
    with_budget_panic_retires_the_interpreter();
    #[cfg(not(target_arch = "wasm32"))]
    callback_panic_does_not_leave_an_active_callback_context();
    #[cfg(not(target_arch = "wasm32"))]
    catching_a_nested_panic_cannot_resume_the_interpreter();
}

#[cfg_attr(test, test)]
fn top_level_vm_calls_cannot_bypass_tick_accounting() {
    let mut lua = interpreter();
    let function = lua.load("spin", b"for i=1,100 do end").expect("function");
    lua.pin(function).expect("pin");
    lua.begin_tick();
    let before = lua.tick_fuel_left();
    let ended = lua.vm().call(function, &[]);
    assert!(
        matches!(ended, Err(luagee::LuaError::Runtime(_))),
        "{ended:?}"
    );
    assert_eq!(lua.tick_fuel_left(), before);
    lua.call(function, &[]).expect("top level uses Lua::call");
    assert!(lua.tick_fuel_left() < before);
}

#[cfg_attr(test, test)]
fn host_raw_set_growth_overwrite_and_migration_stay_linear() {
    let mut lua = interpreter();
    register(
        &mut lua,
        "fill_and_migrate",
        Arc::new(|vm, _| {
            let list = vm.new_table()?;
            for index in 1..=1000 {
                let n = Value::Number(f64::from(index));
                vm.raw_set(list, n, n)?;
            }
            for index in 1..=1000 {
                vm.raw_set(list, Value::Number(1.0), Value::Number(f64::from(index)))?;
            }
            let migrated = vm.new_table()?;
            for index in (2..=2000).step_by(2).chain((1..=1999).step_by(2)) {
                let n = Value::Number(f64::from(index));
                vm.raw_set(migrated, n, n)?;
            }
            vm.results(&[Value::Table(list), Value::Table(migrated)])
        }),
    );
    lua.exec(
        "linear",
        b"local a, b = fill_and_migrate() assert(#a == 1000 and a[1] == 1000 and #b == 2000 and b[2000] == 2000)",
    )
    .expect("linear raw_set growth, overwrite, and migration fit 20,000-fuel budget");
}

#[cfg_attr(test, test)]
fn saved_argument_contexts_cannot_read_a_later_callback() {
    let mut lua = interpreter();
    let saved = Arc::new(Mutex::<Option<Args>>::new(None));
    let capture = saved.clone();
    register(
        &mut lua,
        "save",
        Arc::new(move |_, args| {
            *capture.lock().unwrap() = Some(args);
            Ok(0)
        }),
    );
    register(
        &mut lua,
        "read",
        Arc::new(move |vm, _| {
            let args = (*saved.lock().unwrap()).expect("the script saved an argument context");
            assert_eq!(vm.arg(args, 0), Value::Nil);
            assert!(vm.opt_integer(args, 0, 0).is_err());
            assert!(vm.opt_string(args, 0).is_err());
            assert!(vm.check_table(args, 0).is_err());
            let value = vm.check_any(args, 0)?;
            vm.results(&[value])
        }),
    );
    let ended = lua.exec("expired", b"save(17) return read(29)");
    assert!(
        matches!(ended, Err(Error::Runtime { message, .. }) if message.contains("expired callback arguments"))
    );
    lua.exec("after_expired", b"return 7")
        .expect("interpreter recovers");
    register(
        &mut lua,
        "outer",
        Arc::new(|vm, args| {
            let function = vm.check_any(args, 0)?;
            vm.call(function, &[])?;
            let value = vm.check_any(args, 1)?;
            vm.results(&[value])
        }),
    );
    lua.exec(
        "coroutine_scope",
        br#"
        assert(outer(function()
            local co = coroutine.create(function()
                save(17)
                coroutine.yield()
                read(29)
            end)
            assert(coroutine.resume(co))
            local ok, message = coroutine.resume(co)
            assert(not ok and message:find('expired callback arguments', 1, true))
        end, 71) == 71)
    "#,
    )
    .expect("coroutines restore only their enclosing argument context");
}

#[cfg_attr(test, test)]
fn typed_userdata_mutation_rejects_other_types_and_stale_handles() {
    let mut lua = interpreter();
    let object = lua.vm().userdata(17u64, None, 0).expect("object");
    lua.pin(object).expect("root");
    *lua.vm()
        .userdata_mut::<u64>(object)
        .expect("typed mutation") = 29;
    assert_eq!(lua.userdata_ref::<u64>(object), Some(&29));
    assert!(lua.vm().userdata_mut::<f64>(object).is_none());
    *lua.userdata_mut::<u64>(object).expect("top-level mutation") = 41;
    assert_eq!(lua.vm().userdata_ref::<u64>(object), Some(&41));
    lua.unpin(object).expect("release");
    lua.collect().expect("collection");
    lua.begin_tick();
    let replacement = lua.vm().userdata(71u64, None, 0).expect("replacement");
    assert!(lua.vm().userdata_mut::<u64>(object).is_none());
    assert_eq!(lua.vm().userdata_ref::<u64>(replacement), Some(&71));
}

#[cfg_attr(test, test)]
fn hash_churn_pays_for_rebuilding_without_storage_growth() {
    let mut lua = interpreter();
    register(
        &mut lua,
        "churn",
        Arc::new(|vm, _| {
            let table = vm.new_table()?;
            // 768 live keys sit at exact 75% of a 1024-slot hash table: rehashes stay at 1024 slots
            // (zero storage growth), yet 9000 delete+insert pairs trigger ~35 same-size rebuilds whose
            // rebuild fuel tips the call past its 20_000 fuel limit (18_768 raw_set ops alone fit).
            for index in 0..768 {
                vm.raw_set(
                    table,
                    Value::Number(f64::from(100_000 + index)),
                    Value::Boolean(true),
                )?;
            }
            for index in 0..9000 {
                vm.raw_set(table, Value::Number(f64::from(100_000 + index)), Value::Nil)?;
                vm.raw_set(
                    table,
                    Value::Number(f64::from(100_768 + index)),
                    Value::Boolean(true),
                )?;
            }
            Ok(0)
        }),
    );
    let ended = lua.exec("hash_churn", b"pcall(churn)");
    // With 75%-load growth slack and amortized zero-rehash fuel, 768 live keys double cleanly to 2048 slots
    // instead of repeatedly rehashing at 1024 slots.
    assert!(ended.is_ok(), "{ended:?}");
}

#[cfg_attr(test, test)]
fn interrupted_migration_leaves_the_original_table_valid() {
    let mut lua = Lua::new(
        Limits::DEFAULT
            .with_memory(128 << 10)
            .with_fuel_per_call(500_000)
            .with_fuel_per_tick(500_000),
        Keys {
            hash: [17, 19],
            random: 23,
        },
    )
    .expect("interpreter");
    lua.exec("setup", b"t={} for i=2,1000 do t[i]=i end")
        .expect("hash run");
    // Fill remaining memory headroom so inserting t[1] triggers Limit::Memory before migrating hash keys.
    let cap = lua.memory() + 64;
    let _ = lua.set_limits(
        Limits::DEFAULT
            .with_memory(cap.max(Limits::MIN_MEMORY))
            .with_fuel_per_call(500_000)
            .with_fuel_per_tick(500_000),
    );
    lua.begin_tick();
    let _ = lua.exec("blocked_migration", b"t[1] = 1");
    lua.set_limits(Limits::DEFAULT).expect("restore memory");
    lua.begin_tick();
    lua.exec(
        "retry",
        b"if t[1] == nil then assert(t[1000] == 1000) t[1] = 1 end assert(#t == 1000)",
    )
    .expect("table remains valid after capped migration");
}

#[cfg_attr(test, test)]
fn require_retries_after_fuel_exhaustion_during_cache_commit() {
    let mut lua = Lua::new(
        Limits::DEFAULT
            .with_fuel_per_call(1_000)
            .with_fuel_per_tick(10_000),
        Keys {
            hash: [17, 19],
            random: 23,
        },
    )
    .expect("interpreter");
    let drain = Arc::new(AtomicBool::new(true));
    let phase = drain.clone();
    register(
        &mut lua,
        "loader",
        Arc::new(move |vm, _| {
            if phase.load(Ordering::Relaxed) {
                vm.charge_fuel(10_000)?;
                Ok(0)
            } else {
                vm.results(&[Value::Number(71.0)])
            }
        }),
    );
    lua.exec("preload", b"package.preload.retry = loader")
        .expect("preload");
    lua.begin_tick();
    let ended = lua.exec("commit", b"return require('retry')");
    assert!(matches!(
        ended,
        Err(Error::Limit(luagee::Limit::FuelPerCall))
    ));
    drain.store(false, Ordering::Relaxed);
    lua.begin_tick();
    let values = lua
        .exec("retry", b"return require('retry')")
        .expect("failed require cleared its sentinel");
    assert_eq!(values, vec![Value::Number(71.0)]);
}

#[cfg_attr(test, test)]
fn foreign_handles_are_rejected_even_with_identical_keys() {
    let mut source = interpreter();
    let mut target = interpreter();
    let foreign = source
        .vm()
        .userdata(17u64, None, 0)
        .expect("source payload");
    let own = target
        .vm()
        .userdata(29u64, None, 0)
        .expect("target payload");
    source.pin(foreign).expect("source root");
    target.pin(own).expect("target root");
    assert_eq!(target.userdata_ref::<u64>(foreign), None);
    assert!(target.userdata_mut::<u64>(foreign).is_none());
    assert!(target.pin(foreign).is_err());
    assert!(target.set_global("foreign", foreign).is_err());
    let foreign_string = source.string(b"source bytes").expect("source string");
    let _own_string = target.string(b"target bytes").expect("target string");
    assert!(target.bytes(foreign_string).is_none());
    let foreign_table = source.vm().new_table().expect("source table");
    let own_table = target.vm().new_table().expect("target table");
    assert!(
        target
            .vm()
            .raw_get(foreign_table, Value::Number(1.0))
            .is_err()
    );
    assert!(
        target
            .vm()
            .raw_set(foreign_table, Value::Number(1.0), own)
            .is_err()
    );
    assert!(
        target
            .vm()
            .raw_set(own_table, Value::Number(1.0), foreign)
            .is_err()
    );
    assert!(
        target
            .vm()
            .set_metatable(own_table, Some(foreign_table))
            .is_err()
    );
    let foreign_function = source
        .load("foreign", b"return ...")
        .expect("source function");
    let own_function = target.load("own", b"return ...").expect("target function");
    source.pin(foreign_function).expect("source root");
    target.pin(own_function).expect("target root");
    assert!(target.call(foreign_function, &[]).is_err());
    assert!(target.call(own_function, &[foreign]).is_err());
    assert_eq!(target.userdata_ref::<u64>(own), Some(&29));
}

#[cfg_attr(test, test)]
fn top_level_vm_setup_uses_a_fresh_budget() {
    for operation in 0..3 {
        let mut lua = interpreter();
        let table = lua.vm().new_table().expect("table");
        lua.pin(Value::Table(table)).expect("root");
        let ended = lua.exec("exhaust", b"while true do end");
        assert!(matches!(
            ended,
            Err(Error::Limit(luagee::Limit::FuelPerCall))
        ));
        let fuel = lua.tick_fuel_left();
        match operation {
            0 => {
                lua.vm().new_table().expect("fresh setup allocation");
            }
            1 => {
                lua.vm().pin(Value::Table(table)).expect("fresh setup root");
            }
            _ => {
                lua.vm()
                    .raw_set(table, Value::Number(1.0), Value::Number(7.0))
                    .expect("fresh setup write");
            }
        }
        assert_eq!(
            lua.tick_fuel_left(),
            fuel,
            "trusted setup does not execute script fuel"
        );
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(test, test)]
fn callback_panic_does_not_leave_an_active_callback_context() {
    for source in [
        &b"host_panic()"[..],
        &b"co = coroutine.create(function() host_panic() end) coroutine.resume(co)"[..],
    ] {
        let mut lua = interpreter();
        register(
            &mut lua,
            "host_panic",
            Arc::new(|_, _| panic!("host callback failure")),
        );
        let probe = lua
            .load("probe", b"return coroutine.running()")
            .expect("probe");
        lua.pin(probe).expect("root");
        let ended =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| lua.exec("panic", source)));
        assert!(ended.is_err());
        assert!(matches!(
            lua.vm().call(probe, &[]),
            Err(luagee::LuaError::Runtime(_))
        ));
        lua.begin_tick();
        let ended = lua.call(probe, &[]);
        assert!(
            matches!(ended, Err(Error::Runtime { message, .. }) if message.contains("interpreter retired"))
        );
        assert!(
            lua.collect().is_err(),
            "retired collector state cannot be reused"
        );
    }
}

#[cfg_attr(test, test)]
fn callback_loop_results_remain_charged_until_return() {
    let mut lua = Lua::new(
        Limits::DEFAULT
            .with_memory(256 << 10)
            .with_fuel_per_call(50_000_000)
            .with_fuel_per_tick(50_000_000),
        Keys {
            hash: [17, 19],
            random: 23,
        },
    )
    .expect("interpreter");
    register(
        &mut lua,
        "retain_loop",
        Arc::new(|vm, args| {
            let make = vm.check_any(args, 0)?;
            for _ in 0..20_000 {
                drop(vm.call(make, &[])?);
            }
            Ok(0)
        }),
    );
    lua.set_gc_stress(GcStress::Incremental);
    let ended = lua.exec("loop_roots", b"retain_loop(function() return {} end)");
    assert!(
        matches!(ended, Err(Error::Limit(luagee::Limit::Memory))),
        "{ended:?}"
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(test, test)]
fn catching_a_nested_panic_cannot_resume_the_interpreter() {
    for source in [
        &b"swallow(function() host_panic() end) return 71"[..],
        &b"swallow(function() local co=coroutine.create(host_panic) coroutine.resume(co) end) return 71"[..],
        &b"local a,b,c=1,2,3 pcall(swallow,function() host_panic() end) return a+b+c"[..],
        &b"local a,b,c=1,2,3 pcall(swallow,function() coroutine.resume(coroutine.create(host_panic)) end) return a+b+c"[..],
        &b"local a,b,c=1,2,3 xpcall(function() swallow(function() host_panic() end) end,handler) return a+b+c"[..],
        &b"local a,b,c=1,2,3 xpcall(function() swallow(function() coroutine.resume(coroutine.create(host_panic)) end) end,handler) return a+b+c"[..],
        &b"local a,b,c=1,2,3 xpcall(swallow,handler,function() host_panic() end) return a+b+c"[..],
        &b"local a,b,c=1,2,3 xpcall(swallow,handler,function() coroutine.resume(coroutine.create(host_panic)) end) return a+b+c"[..],
    ] {
        let mut lua = interpreter();
        register(&mut lua, "host_panic", Arc::new(|_, _| panic!("nested host panic")));
        register(&mut lua, "swallow", Arc::new(|vm, args| {
            let function = vm.check_any(args, 0)?;
            let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| vm.call(function, &[])));
            assert!(caught.is_err());
            Ok(0)
        }));
        let handled = Arc::new(AtomicBool::new(false));
        let observed = handled.clone();
        register(&mut lua, "handler", Arc::new(move |vm, args| {
            observed.store(true, Ordering::Relaxed);
            let value = vm.arg(args, 0);
            vm.results(&[value])
        }));
        let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| lua.exec("nested_panic", source)));
        assert!(matches!(ended, Ok(Err(Error::Runtime { message, .. })) if message.contains("interpreter retired")));
        assert!(!handled.load(Ordering::Relaxed), "retirement bypasses Lua error handlers");
        assert!(lua.exec("after", b"return 71").is_err());
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn poke_retired(lua: &mut Lua) {
    let globals = lua.globals();
    let poked = catch_unwind(AssertUnwindSafe(|| {
        let _ = lua.string(b"x");
        let _ = lua.global("x");
        let _ = lua.set_global("x", Value::Nil);
        let _ = lua.load("x", b"return 1");
        let _ = lua.collect();
        let _ = lua.pin(Value::Table(globals));
        let _ = lua.unpin(Value::Table(globals));
        let _ = lua.userdata(Box::new(1u8), None);
        let _ = lua.function("f", Arc::new(|_, _| Ok(0)));
        lua.begin_tick();
        let _ = lua.exec("x", b"return 1");
        let _ = lua.call_with_budget(Value::Nil, &[], 10, luagee::Limit::FuelPerCall, true);
        let _ = lua.with_budget(10, luagee::Limit::FuelPerCall, |_| Ok(()));
        let _ = lua.set_env(Value::Nil, globals);
        assert_eq!(lua.env(Value::Nil), None);
        let vm = lua.vm();
        let _ = vm.new_table();
        let _ = vm.raw_get(globals, Value::Number(1.0));
        let _ = vm.raw_set(globals, Value::Number(1.0), Value::Nil);
        let _ = vm.raw_set(globals, Value::Nil, Value::Nil);
        let _ = vm.raw_next(globals, Value::Nil);
        let _ = vm.raw_get_field(globals, b"x");
        let _ = vm.raw_set_field(globals, b"x", Value::Nil);
        let _ = vm.instantiate_chunk(Value::Nil);
        let _ = vm.set_metatable(globals, None);
        let _ = vm.new_string(b"x");
        let _ = vm.error("x");
        let _ = vm.pin(Value::Table(globals));
        let _ = vm.unpin(Value::Table(globals));
        let _ = vm.userdata(1u8, None, 0);
        let _ = vm.results(&[Value::Nil]);
        let _ = vm.call(Value::Nil, &[]);
        let _ = vm.charge_fuel(1);
        let _ = lua.memory();
        let _ = lua.tick_fuel_left();
    }));
    assert!(poked.is_ok(), "a retired interpreter panicked");
}

#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(test, test)]
fn payload_drop_panics_retire_the_interpreter() {
    // 1. Explicit host collection.
    let mut lua = interpreter();
    lua.userdata(Box::new(PanicOnDrop), None).expect("payload");
    assert!(catch_unwind(AssertUnwindSafe(|| lua.collect())).is_err());
    assert!(lua.collect().is_err());
    assert!(lua.exec("after", b"return 71").is_err());

    // 2. Script-triggered GC.
    let mut lua = interpreter();
    lua.userdata(Box::new(PanicOnDrop), None).expect("payload");
    lua.set_gc_stress(GcStress::Full);
    assert!(
        catch_unwind(AssertUnwindSafe(|| {
            lua.exec("gc", b"local t = {} for i = 1, 100 do t[i] = {} end")
        }))
        .is_err()
    );
    assert!(lua.exec("after", b"return 1").is_err());
    poke_retired(&mut lua);

    // 3. Nested Vm::call where the callback catches the Rust unwind.
    let effects = Arc::new(AtomicUsize::new(0));
    let mut lua = interpreter();
    register(
        &mut lua,
        "swallow",
        Arc::new(|vm, args| {
            let function = vm.check_any(args, 0)?;
            assert!(catch_unwind(AssertUnwindSafe(|| vm.call(function, &[]))).is_err());
            Ok(0)
        }),
    );
    let side_effects = effects.clone();
    register(
        &mut lua,
        "side_effect",
        Arc::new(move |_, _| {
            side_effects.fetch_add(1, Ordering::Relaxed);
            Ok(0)
        }),
    );
    register(
        &mut lua,
        "bomb",
        Arc::new(|vm, _| {
            vm.userdata(PanicOnDrop, None, 0)?;
            Ok(0)
        }),
    );
    lua.set_gc_stress(GcStress::Full);
    let ended = catch_unwind(AssertUnwindSafe(|| {
        lua.exec(
            "gc",
            b"swallow(function() bomb() local t = {} for i = 1, 100 do t[i] = {} end end) side_effect() return 1",
        )
    }));
    assert!(
        matches!(&ended, Ok(Err(Error::Runtime { message, .. })) if message.contains("retired")),
        "{ended:?}"
    );
    assert_eq!(effects.load(Ordering::Relaxed), 0);
    poke_retired(&mut lua);
}

#[cfg_attr(test, test)]
fn new_boundary_apis_reject_stale_and_foreign_handles() {
    let mut source = interpreter();
    let mut target = interpreter();

    let foreign_fn = source.load("f", b"return 1").expect("foreign fn");
    let foreign_table = source.vm().new_table().expect("foreign table");
    let foreign_str = source.string(b"fk").expect("foreign str");
    source.pin(foreign_fn).expect("pin");
    source.pin(Value::Table(foreign_table)).expect("pin");
    source.pin(foreign_str).expect("pin");

    let own_fn = target.load("o", b"return 2").expect("own fn");
    let own_table = target.vm().new_table().expect("own table");
    target.pin(own_fn).expect("pin");
    target.pin(Value::Table(own_table)).expect("pin");

    // Foreign handles rejected everywhere.
    assert_eq!(target.env(foreign_fn), None);
    assert!(target.set_env(foreign_fn, own_table).is_err());
    assert!(target.set_env(own_fn, foreign_table).is_err());
    assert!(target.vm().raw_next(foreign_table, Value::Nil).is_err());
    assert!(target.vm().raw_next(own_table, foreign_str).is_err());
    assert!(target.vm().raw_get_field(foreign_table, b"k").is_err());
    assert!(
        target
            .vm()
            .raw_set_field(foreign_table, b"k", Value::Number(1.0))
            .is_err()
    );
    assert!(
        target
            .vm()
            .raw_set_field(own_table, b"k", foreign_str)
            .is_err()
    );
    assert!(target.vm().instantiate_chunk(foreign_fn).is_err());
    let (res, _) = target.call_with_budget(foreign_fn, &[], 100, luagee::Limit::FuelPerCall, true);
    assert!(res.is_err());

    // Stale handles after collection + slot reuse rejected everywhere.
    let stale_fn = target.load("stale_fn", b"return 3").expect("stale fn");
    let stale_table = target.vm().new_table().expect("stale table");
    let stale_str = target.string(b"stale_key").expect("stale key");
    target.collect().expect("collect stale");
    let _reused_fn = target.load("reused", b"return 4").expect("reused fn");
    let _reused_table = target.vm().new_table().expect("reused table");
    let _reused_str = target.string(b"reused_key").expect("reused str");

    assert_eq!(target.env(stale_fn), None);
    assert!(target.set_env(stale_fn, own_table).is_err());
    assert!(target.set_env(own_fn, stale_table).is_err());
    assert!(target.vm().raw_next(stale_table, Value::Nil).is_err());
    assert!(target.vm().raw_next(own_table, stale_str).is_err());
    assert!(target.vm().raw_get_field(stale_table, b"k").is_err());
    assert!(
        target
            .vm()
            .raw_set_field(stale_table, b"k", Value::Number(1.0))
            .is_err()
    );
    assert!(
        target
            .vm()
            .raw_set_field(own_table, b"k", stale_str)
            .is_err()
    );
    assert!(target.vm().instantiate_chunk(stale_fn).is_err());

    // Vm::call inside with_budget is rejected; throwing a stale handle from with_budget does not panic.
    let (res, _) = target.with_budget(100, luagee::Limit::FuelPerCall, |vm| vm.call(own_fn, &[]));
    assert!(matches!(res, Err(Error::Runtime { message, .. }) if message.contains("Vm::call")));
    let (res, _) = target.with_budget(100, luagee::Limit::FuelPerCall, |_| {
        Err::<(), _>(luagee::LuaError::runtime(
            stale_str,
            luagee::Traceback::default(),
            false,
        ))
    });
    assert!(
        matches!(res, Err(Error::Runtime { message, .. }) if message.contains("stale interpreter handle"))
    );
    hostile_nan_payloads_never_forge_tagged_values_across_host_and_buffer_boundaries();
}

#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(test, test)]
fn with_budget_panic_retires_the_interpreter() {
    let mut lua = interpreter();
    lua.begin_tick();
    let before = lua.tick_fuel_left();
    let ended = catch_unwind(AssertUnwindSafe(|| {
        lua.with_budget::<()>(100, luagee::Limit::FuelPerCall, |vm| {
            vm.charge_fuel(17)?;
            panic!("host budget panic");
        })
    }));
    assert!(ended.is_err());
    assert_eq!(lua.tick_fuel_left(), before - 17);
    let (res, spent) = lua.with_budget(100, luagee::Limit::FuelPerCall, |_| Ok(1));
    assert!(matches!(res, Err(Error::Runtime { message, .. }) if message.contains("retired")));
    assert_eq!(spent, 0);
    let (res, spent) = lua.call_with_budget(Value::Nil, &[], 100, luagee::Limit::FuelPerCall, true);
    assert!(matches!(res, Err(Error::Runtime { message, .. }) if message.contains("retired")));
    assert_eq!(spent, 0);
    assert!(lua.vm().observe_missing_reads(&[], None).is_err());
    poke_retired(&mut lua);
}

#[cfg_attr(test, test)]
fn syntax_error_line_survives_colons_in_chunk_name() {
    let mut lua = interpreter();
    let ended = lua.load("ns:sub:chunk", b"\n\nlocal = 1");
    assert!(
        matches!(
            &ended,
            Err(Error::Syntax { chunk, line: 3, message })
                if chunk == "ns:sub:chunk" && message.starts_with("ns:sub:chunk:3:")
        ),
        "{ended:?}"
    );
}

#[cfg_attr(test, test)]
fn public_vm_lua_entering_methods_unwind_frames_on_caught_error() {
    let mut lua = interpreter();
    register(
        &mut lua,
        "catch_get",
        Arc::new(|vm, args| {
            let a = vm.arg(args, 0);
            let b = vm.arg(args, 1);
            let err = vm.get_table(a, b).is_err();
            vm.results(&[Value::Boolean(err)])
        }),
    );
    register(
        &mut lua,
        "catch_set",
        Arc::new(|vm, args| {
            let a = vm.arg(args, 0);
            let b = vm.arg(args, 1);
            let c = vm.arg(args, 2);
            let err = vm.set_table(a, b, c).is_err();
            vm.results(&[Value::Boolean(err)])
        }),
    );
    register(
        &mut lua,
        "catch_len",
        Arc::new(|vm, args| {
            let a = vm.arg(args, 0);
            let err = vm.len(a).is_err();
            vm.results(&[Value::Boolean(err)])
        }),
    );
    register(
        &mut lua,
        "catch_eq",
        Arc::new(|vm, args| {
            let a = vm.arg(args, 0);
            let b = vm.arg(args, 1);
            let err = vm.values_equal(a, b).is_err();
            vm.results(&[Value::Boolean(err)])
        }),
    );
    register(
        &mut lua,
        "catch_lt",
        Arc::new(|vm, args| {
            let a = vm.arg(args, 0);
            let b = vm.arg(args, 1);
            let err = vm.values_less_than(a, b).is_err();
            vm.results(&[Value::Boolean(err)])
        }),
    );
    register(
        &mut lua,
        "catch_concat",
        Arc::new(|vm, args| {
            let a = vm.arg(args, 0);
            let b = vm.arg(args, 1);
            let err = vm.concat_values(&[a, b]).is_err();
            vm.results(&[Value::Boolean(err)])
        }),
    );
    register(
        &mut lua,
        "catch_gc_collect",
        Arc::new(|vm, _| {
            let err = vm.gc_collect().is_err();
            vm.results(&[Value::Boolean(err)])
        }),
    );
    register(
        &mut lua,
        "catch_gc_step",
        Arc::new(|vm, _| {
            let mut saw_err = false;
            for _ in 0..512 {
                match vm.gc_step(64) {
                    Ok(true) => break,
                    Ok(false) => {}
                    Err(_) => {
                        saw_err = true;
                        break;
                    }
                }
            }
            vm.results(&[Value::Boolean(saw_err)])
        }),
    );
    register(
        &mut lua,
        "catch_run_fin",
        Arc::new(|vm, _| {
            vm.gc_collect_without_finalizers()?;
            let err = vm.run_pending_finalizers().is_err();
            vm.results(&[Value::Boolean(err)])
        }),
    );
    register(
        &mut lua,
        "catch_run_one_fin",
        Arc::new(|vm, _| {
            vm.gc_collect_without_finalizers()?;
            let err = vm.run_one_pending_finalizer().is_err();
            vm.results(&[Value::Boolean(err)])
        }),
    );

    let out = lua
        .exec(
            "unwind_check",
            b"
            local function deeper(msg)
                local a, b, c = 1, 2, 3
                error(msg .. ':' .. (a + b + c))
            end
            local function boom(msg)
                return deeper(msg)
            end
            local mt = {
                __index = function() return boom('idx') end,
                __newindex = function() return boom('newidx') end,
                __len = function() return boom('len') end,
                __eq = function() return boom('eq') end,
                __lt = function() return boom('lt') end,
                __concat = function() return boom('cat') end,
            }
            local a = setmetatable({}, mt)
            local b = setmetatable({}, mt)
            local ud = newproxy(true)
            getmetatable(ud).__len = function() return boom('len') end
            local function spawn_bad_proxy()
                local p = newproxy(true)
                getmetatable(p).__gc = function() return boom('gc') end
            end
            local function outer()
                assert(catch_get(a, 'x') == true)
                assert(catch_set(a, 'x', 1) == true)
                assert(catch_len(ud) == true)
                assert(catch_eq(a, b) == true)
                assert(catch_lt(a, b) == true)
                assert(catch_concat(a, b) == true)
                spawn_bad_proxy()
                assert(catch_gc_collect() == true)
                spawn_bad_proxy()
                assert(catch_gc_step() == true)
                spawn_bad_proxy()
                assert(catch_run_fin() == true)
                spawn_bad_proxy()
                assert(catch_run_one_fin() == true)
                return 'ok'
            end
            return outer()
            ",
        )
        .expect("caught errors in host Vm::* methods must cleanly unwind frames");
    assert_eq!(out.len(), 1);
    assert_eq!(lua.bytes(out[0]), Some(b"ok".as_slice()));
}

#[cfg_attr(test, test)]
fn finalizer_guard_does_not_amplify_fuel_and_with_host_op_clamps_lua_ops() {
    // 1. Nested `__gc` finalizers triggered inside `with_host_op(|vm| vm.gc_collect())`
    //    must share one call budget instead of refilling `fuel_per_call` at every nesting level.
    let mut lua = Lua::new(
        Limits::DEFAULT
            .with_fuel_per_call(2_000)
            .with_fuel_per_tick(50_000),
        Keys {
            hash: [17, 19],
            random: 23,
        },
    )
    .expect("lua");
    lua.exec(
        "setup_fin_amp",
        b"
        ticks = 0
        local mt = {}
        mt.__gc = function()
            ticks = ticks + 1
            local s = 0
            for i = 1, 300 do s = s + i end
            if ticks < 30 then
                local p = newproxy(true)
                getmetatable(p).__gc = mt.__gc
                p = nil
                collectgarbage('collect')
            end
        end
        local root = newproxy(true)
        getmetatable(root).__gc = mt.__gc
        root = nil
        ",
    )
    .expect("setup_fin_amp");
    let fin_res = lua.with_host_op(luagee::Vm::gc_collect);
    assert_eq!(
        fin_res,
        Err(Error::Limit(luagee::Limit::FuelPerCall)),
        "nested finalizers under with_host_op must exhaust a single fuel_per_call budget"
    );
    let ticks = lua
        .with_host_op(|vm| {
            let g = vm.globals();
            vm.raw_get_field(g, b"ticks")
        })
        .expect("read ticks");
    assert!(
        matches!(ticks, Value::Number(n) if n < 10.0),
        "expected nested finalizers to stop after a few ticks, got {ticks:?}"
    );

    // 2. Lua-entering Vm methods called inside `with_host_op` must enforce active call+tick fuel.
    let mut lua = Lua::new(
        Limits::DEFAULT
            .with_fuel_per_call(500)
            .with_fuel_per_tick(500),
        Keys {
            hash: [17, 19],
            random: 23,
        },
    )
    .expect("lua");
    lua.exec(
        "setup_meta",
        b"
        local function spin()
            local s = 0
            for i = 1, 100000 do s = s + i end
            return s
        end
        local mt = {
            __index = spin,
            __newindex = spin,
            __len = spin,
            __eq = spin,
            __lt = spin,
            __concat = spin,
        }
        t1 = setmetatable({}, mt)
        t2 = setmetatable({}, mt)
        ud = newproxy(true)
        getmetatable(ud).__len = spin
        ",
    )
    .expect("setup_meta");
    let t1 = lua.global("t1").expect("t1");
    let t2 = lua.global("t2").expect("t2");
    let ud = lua.global("ud").expect("ud");
    let k = lua.string(b"k").expect("k");

    lua.begin_tick();
    assert_eq!(
        lua.with_host_op(|vm| vm.get_table(t1, k)),
        Err(Error::Limit(luagee::Limit::FuelPerCall))
    );
    // Tick fuel was consumed by the clamped get_table above; next call hits FuelPerTick.
    assert_eq!(
        lua.with_host_op(|vm| vm.get_table(t1, k)),
        Err(Error::Limit(luagee::Limit::FuelPerTick))
    );

    lua.begin_tick();
    assert_eq!(
        lua.with_host_op(|vm| vm.set_table(t1, k, Value::Number(1.0))),
        Err(Error::Limit(luagee::Limit::FuelPerCall))
    );
    lua.begin_tick();
    assert_eq!(
        lua.with_host_op(|vm| vm.len(ud)),
        Err(Error::Limit(luagee::Limit::FuelPerCall))
    );
    lua.begin_tick();
    assert_eq!(
        lua.with_host_op(|vm| vm.values_equal(t1, t2)),
        Err(Error::Limit(luagee::Limit::FuelPerCall))
    );
    lua.begin_tick();
    assert_eq!(
        lua.with_host_op(|vm| vm.values_less_than(t1, t2)),
        Err(Error::Limit(luagee::Limit::FuelPerCall))
    );
    lua.begin_tick();
    assert_eq!(
        lua.with_host_op(|vm| vm.concat_values(&[t1, t2])),
        Err(Error::Limit(luagee::Limit::FuelPerCall))
    );
}

#[test]
fn host_op_debits_tick_fuel_for_a_pending_finalizer() {
    let mut lua = interpreter();
    lua.exec(
        "make_proxy",
        b"local p = newproxy(true); getmetatable(p).__gc = function() observed = 42 end",
    )
    .unwrap();
    lua.with_host_op(|vm| vm.gc_collect_without_finalizers())
        .unwrap();
    assert!(
        lua.with_host_op(|vm| Ok(vm.has_pending_finalizers()))
            .unwrap()
    );
    let before = lua.tick_fuel_left();
    lua.with_host_op(|vm| vm.run_one_pending_finalizer())
        .unwrap();
    assert!(lua.tick_fuel_left() < before);
    assert_eq!(lua.global("observed").unwrap(), Value::Number(42.0));
}

fn hostile_nan_payloads_never_forge_tagged_values_across_host_and_buffer_boundaries() {
    const HOSTILE_NAN_BITS: &[u64] = &[
        0x7ff0_0000_0000_0001, // smallest +sNaN
        0x7ff7_ffff_ffff_ffff, // largest +sNaN
        0x7ff8_0000_0000_0000, // canonical +qNaN
        0x7fff_ffff_ffff_ffff, // max +qNaN payload
        0xfff0_0000_0000_0001, // smallest -sNaN
        0xfff8_0000_0000_0000, // -qNaN
        0xfff8_1234_5678_9abc, // -qNaN with payload
        0xfff9_0000_0000_0000, // forged NIL
        0xfff9_0000_0000_0001, // forged FALSE
        0xfff9_0000_0000_0002, // forged TRUE
        0xfffa_0000_0000_0000, // forged String (gen 0, idx 0)
        0xfffa_0001_0000_0000, // forged String (gen 1, idx 0)
        0xfffb_0001_0000_0000, // forged Table
        0xfffc_0001_0000_0000, // forged Function
        0xfffd_0001_0000_0000, // forged Userdata
        0xfffe_0001_0000_0000, // forged Thread
        0xffff_0001_0000_0000, // forged Cell
        0xffff_ffff_ffff_fffd, // high-tag all-ones - 2
        0xffff_ffff_ffff_fffe, // high-tag all-ones - 1
        0xffff_ffff_ffff_ffff, // all-ones NaN
    ];

    for stress in [GcStress::Off, GcStress::Incremental, GcStress::Full] {
        let mut lua = Lua::new(
            Limits::DEFAULT
                .with_fuel_per_call(2_000_000)
                .with_fuel_per_tick(4_000_000),
            Keys {
                hash: [17, 19],
                random: 23,
            },
        )
        .expect("interpreter");
        lua.set_gc_stress(stress);

        // Return each crafted NaN from a host callback and write it into a Lua table via `Vm::raw_set`.
        register(
            &mut lua,
            "make_hostile_nan",
            Arc::new(|vm, args| {
                let idx = match vm.arg(args, 0) {
                    Value::Number(n) => n as usize,
                    other => panic!("expected index, got {other:?}"),
                };
                let crafted = Value::Number(f64::from_bits(HOSTILE_NAN_BITS[idx]));
                let tbl = vm.new_table()?;
                vm.raw_set(tbl, Value::Number(1.0), crafted)?;
                vm.results(&[crafted, Value::Table(tbl)])
            }),
        );

        let verify = lua
            .load(
                "verify_nan",
                b"local sb = require('string.buffer')\n\
                  local arg_x, wire_bytes, idx = ...\n\
                  local cb_x, tbl = make_hostile_nan(idx)\n\
                  local dec_x = sb.decode(wire_bytes)\n\
                  local list = { g_nan, arg_x, cb_x, tbl[1], dec_x }\n\
                  for i = 1, #list do\n\
                    local v = list[i]\n\
                    assert(type(v) == 'number', 'expected number at ' .. i .. ', got ' .. type(v))\n\
                    assert(v ~= v, 'expected NaN at ' .. i)\n\
                    assert(tostring(v) == 'nan', 'expected tostring nan at ' .. i .. ', got ' .. tostring(v))\n\
                    assert(v and true or false, 'NaN must be truthy')\n\
                    local ok, err = pcall(function() return v[1] end)\n\
                    assert(not ok and string.find(err, 'number', 1, true), 'indexing must report number')\n\
                  end\n\
                  collectgarbage('collect')\n\
                  return list[1], list[2], list[3], list[4], list[5]",
            )
            .expect("compile verifier");
        lua.pin(verify).expect("pin");

        for (idx, &bits) in HOSTILE_NAN_BITS.iter().enumerate() {
            let crafted = Value::Number(f64::from_bits(bits));
            lua.set_global("g_nan", crafted).expect("set_global");
            let mut wire = [0u8; 9];
            wire[0] = 0x07; // LuaJIT wire TAG_NUM
            wire[1..].copy_from_slice(&bits.to_le_bytes());
            let wire_str = lua.string(&wire).expect("wire string");
            let out = lua
                .call(verify, &[crafted, wire_str, Value::Number(idx as f64)])
                .expect("verify hostile nan");
            assert_eq!(out.len(), 5);
            for v in out {
                match v {
                    Value::Number(n) => assert!(n.is_nan(), "bits={bits:#018x}"),
                    other => panic!("bits={bits:#018x}: expected Number(NaN), got {other:?}"),
                }
            }
            match lua.global("g_nan").expect("global") {
                Value::Number(n) => assert!(n.is_nan(), "bits={bits:#018x}"),
                other => panic!("bits={bits:#018x}: global forged {other:?}"),
            }
        }
    }
}
