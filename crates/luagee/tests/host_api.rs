//! External embedding contracts, also run by the single-threaded wasm runner.

use std::sync::Arc;

use luagee::{Error, GcStress, Keys, Limit, Limits, Lua};

#[path = "support/host_api.rs"]
mod callbacks;

fn interpreter(limits: Limits) -> Lua {
    let mut lua = Lua::new(
        limits,
        Keys {
            hash: [1, 2],
            random: 3,
        },
    )
    .expect("interpreter");
    callbacks::install(&mut lua).expect("host callbacks");
    lua
}

#[cfg(not(test))]
pub fn contracts() {
    callbacks_preserve_values_and_protect_userdata();
    callbacks_keep_roots_across_nested_collection();
    nested_calls_keep_limits_and_the_interpreter_recovers();
    host_allocations_and_roots_are_bounded();
    invalid_result_counts_are_errors();
    userdata_and_root_storage_stay_charged_after_collection();
    nested_runtime_errors_can_be_handled_inside_a_callback();
    metatable_writes_and_duplicate_roots_survive_collection();
    deepest_host_reentry_keeps_stack_margin();
    stale_handles_are_rejected_after_collection_and_slot_reuse();
    script_owned_tables_support_raw_operations_with_script_keys();
    typed_callback_payloads_and_invalid_result_counts_are_checked();
    callback_hash_churn_and_migration_preserve_table_state();
    callback_fuzzer_fixture_retries_modules_on_the_next_tick();
    foreign_interpreter_probe_rejects_payloads_and_argument_contexts();
    call_with_budget_tracks_fuel_tick_charging_and_memory_cap();
    with_budget_tracks_fuel_exhaustion_and_tick_accounting();
    set_env_and_env_switch_environments_under_gc_stress();
    raw_next_walks_tables_and_enforces_fuel_boundary();
    raw_field_helpers_match_new_string_and_raw_access_exactly();
    instantiate_chunk_isolates_environments_and_checks_caps();
    exported_det_sin_cos_matches_det_sin_and_cos();
}

#[cfg_attr(test, test)]
fn callbacks_preserve_values_and_protect_userdata() {
    let mut lua = interpreter(Limits::DEFAULT);
    lua.exec(
        "embedding",
        br#"
        local n, empty, missing = host.arity()
        assert(n == 0 and empty and missing == nil)
        n, empty, missing = host.arity(nil, false)
        assert(n == 2 and not empty and missing == nil)
        assert(host.string('hello') == 'hello')
        assert(host.invoke(function(a, b) return a + b end, 3, 4) == 7)
        local t = host.make(42)
        assert(host.read(t) == 42)
        assert(host.convert('8.9', nil, 123, {}) == 8)
        assert(host.optional() == 7)
        local u = host.object(9)
        assert(host.object_value(u) == 9)
        assert(getmetatable(u) == 'sealed')
        assert(not pcall(setmetatable, u, {}))
        assert(not pcall(host.object_value, setmetatable({}, {})))
        assert(not pcall(host.object_value, {}))
        assert(not pcall(host.read, 1))
        assert(not pcall(host.convert, {}))
        assert(not pcall(host.bad_key, 0/0))
        assert(not pcall(host.bad_key, nil))
        local a, b, c = host.invoke(function() return 1, nil, 3 end)
        assert(a == 1 and b == nil and c == 3)
        local co = coroutine.create(function()
            local ok, message = pcall(host.invoke, coroutine.yield)
            assert(not ok and message:find('C-call boundary', 1, true))
            coroutine.yield(5)
            return host.optional()
        end)
        local ok, v = coroutine.resume(co)
        assert(ok and v == 5)
        ok, v = coroutine.resume(co)
        assert(ok and v == 7)
        local ok, message = pcall(host.invoke, function() error('nested failure') end)
        assert(not ok and message:find('nested failure', 1, true))
        assert(host.invoke(function() return 19 end) == 19)
        local ok, message = pcall(host.convert, false)
        assert(not ok and message:find("number expected, got boolean", 1, true))
    "#,
    )
    .expect("callbacks run");
}

#[cfg_attr(test, test)]
fn callbacks_keep_roots_across_nested_collection() {
    for stress in [GcStress::Full, GcStress::Incremental] {
        let mut lua = interpreter(
            Limits::DEFAULT
                .with_fuel_per_call(5_000_000)
                .with_fuel_per_tick(20_000_000),
        );
        lua.set_gc_stress(stress);
        lua.exec(
            "roots",
            br#"
            for i = 1, 100 do
                local t = host.collect(function() collectgarbage() end, i)
                assert(host.read(t) == i)
            end
            host.remember(host.make(71))
            collectgarbage()
            assert(host.read(host.recall()) == 71)
            host.forget()
            collectgarbage()
            assert(host.recall() == nil)
            local r = host.retain_results(function() return {value = 71} end, function() collectgarbage() end)
            assert(r.value == 71)
        "#,
        )
        .expect("rooted handles survive");
    }
}

#[cfg_attr(test, test)]
fn nested_calls_keep_limits_and_the_interpreter_recovers() {
    for (fuel_per_call, fuel_per_tick, expected) in [
        (20_000, 40_000, Limit::FuelPerCall),
        (40_000, 20_000, Limit::FuelPerTick),
    ] {
        let mut lua = interpreter(
            Limits::DEFAULT
                .with_fuel_per_call(fuel_per_call)
                .with_fuel_per_tick(fuel_per_tick),
        );
        let ended = lua.exec(
            "fuel",
            b"pcall(host.invoke, function() while true do host.optional() end end)",
        );
        assert!(
            matches!(ended, Err(Error::Limit(limit)) if limit == expected),
            "{ended:?}"
        );
        lua.begin_tick();
        lua.exec(
            "after",
            b"assert(host.invoke(function() return 12 end) == 12)",
        )
        .expect("recovers");
        lua.begin_tick();
        let ended = lua.exec("callback_fuel", b"pcall(host.burn)");
        assert!(
            matches!(ended, Err(Error::Limit(limit)) if limit == expected),
            "{ended:?}"
        );
        lua.begin_tick();
        let ended = lua.exec(
            "recursion",
            b"local function f() return host.invoke(f) end f()",
        );
        assert!(
            matches!(ended, Err(Error::Runtime { message, .. }) if message.contains("C stack overflow"))
        );
        lua.begin_tick();
        lua.exec("after_recursion", b"assert(host.optional() == 7)")
            .expect("recovers");
    }
}

#[cfg_attr(test, test)]
fn host_allocations_and_roots_are_bounded() {
    for source in [
        &b"local t = {} while true do t[#t+1] = host.object(1) end"[..],
        &b"local t = host.make(1) while true do host.remember(t) end"[..],
        &b"while true do host.retain() end"[..],
    ] {
        let mut lua = interpreter(
            Limits::DEFAULT
                .with_memory(256 << 10)
                .with_fuel_per_call(10_000_000)
                .with_fuel_per_tick(10_000_000),
        );
        let ended = lua.exec("memory", source);
        assert!(
            matches!(ended, Err(Error::Limit(Limit::Memory))),
            "{ended:?}"
        );
    }
}

#[cfg_attr(test, test)]
fn invalid_result_counts_are_errors() {
    let mut lua = interpreter(Limits::DEFAULT);
    let bad = lua
        .function("bad", Arc::new(|_, _| Ok(usize::MAX)))
        .expect("callback");
    lua.set_global("bad", bad).expect("global");
    let ended = lua.exec("bad_count", b"bad()");
    assert!(
        matches!(ended, Err(Error::Runtime { message, .. }) if message.contains("invalid host result count"))
    );
    lua.exec("after_bad_count", b"return 1").expect("recovers");
}

#[cfg_attr(test, test)]
fn userdata_and_root_storage_stay_charged_after_collection() {
    let mut lua = interpreter(Limits::DEFAULT);
    lua.collect().expect("baseline collection");
    let before = lua.memory();
    let value = lua.vm().userdata([1u8; 4096], None, 8192).expect("object");
    lua.pin(value).expect("root");
    lua.collect().expect("collection");
    assert!(lua.memory() >= before + 12288);
    lua.unpin(value).expect("release");
    lua.collect().expect("collection");
    assert!(lua.memory() < before + 12288);
    let ended = lua.vm().userdata(0u64, None, usize::MAX);
    assert!(matches!(ended, Err(luagee::LuaError::Limit(Limit::Memory))));
}

#[cfg_attr(test, test)]
fn nested_runtime_errors_can_be_handled_inside_a_callback() {
    let mut lua = interpreter(Limits::DEFAULT);
    let value = lua
        .function(
            "recover",
            Arc::new(|vm, args| {
                let first = vm.check_any(args, 0)?;
                match vm.call(first, &[]) {
                    Err(luagee::LuaError::Runtime(thrown)) => {
                        vm.pin(thrown.value)?;
                        let second = vm.check_any(args, 1)?;
                        let result = vm.call(second, &[]);
                        vm.unpin(thrown.value)?;
                        result?;
                        vm.results(&[thrown.value])
                    }
                    Err(limit) => Err(limit),
                    Ok(values) => vm.results(&values),
                }
            }),
        )
        .expect("callback");
    lua.set_global("recover", value).expect("global");
    for stress in [GcStress::Full, GcStress::Incremental] {
        lua.set_gc_stress(stress);
        lua.exec("catch", b"local e = recover(function() error({message = 'kept'}) end, function() collectgarbage() end) assert(e.message == 'kept')").expect("catches and reenters");
    }
}

#[cfg_attr(test, test)]
fn metatable_writes_and_duplicate_roots_survive_collection() {
    for stress in [GcStress::Full, GcStress::Incremental] {
        let mut lua = interpreter(Limits::DEFAULT);
        lua.pin(luagee::Value::Number(f64::NAN)).expect("NaN root");
        assert!(
            lua.unpin(luagee::Value::Number(f64::NAN))
                .expect("release NaN")
        );
        assert!(
            !lua.unpin(luagee::Value::Number(f64::NAN))
                .expect("NaN absent")
        );
        let table = lua.vm().new_table().expect("table");
        lua.pin(luagee::Value::Table(table)).expect("root");
        lua.pin(luagee::Value::Table(table)).expect("second root");
        lua.unpin(luagee::Value::Table(table))
            .expect("one root remains");
        let meta = lua.vm().new_table().expect("metatable");
        let index = lua.vm().new_string(b"__index").expect("key");
        let fallback = lua.vm().new_table().expect("fallback");
        let key = lua.vm().new_string(b"value").expect("key");
        lua.vm()
            .raw_set(fallback, key, luagee::Value::Number(19.0))
            .expect("field");
        lua.vm()
            .raw_set(meta, index, luagee::Value::Table(fallback))
            .expect("index");
        lua.vm()
            .set_metatable(table, Some(meta))
            .expect("metatable");
        lua.set_gc_stress(stress);
        lua.collect().expect("collection");
        lua.set_global("object", luagee::Value::Table(table))
            .expect("global");
        lua.exec("meta", b"assert(object.value == 19)")
            .expect("metatable survives");
        lua.unpin(luagee::Value::Table(table)).expect("last root");
        assert!(
            !lua.unpin(luagee::Value::Table(table))
                .expect("missing root")
        );
    }
}

#[cfg_attr(test, test)]
fn deepest_host_reentry_keeps_stack_margin() {
    let run = || {
        let mut lua = interpreter(
            Limits::DEFAULT
                .with_fuel_per_call(5_000_000)
                .with_fuel_per_tick(5_000_000),
        );
        lua.exec("deep_host", br#"
            local blocks = ('for i=1,1 do '):rep(199) .. ('end '):rep(199)
            local calls = 'return ' .. ('f('):rep(198) .. '1' .. (')'):rep(198)
            local pattern = ('a?'):rep(199) .. 'a'
            local function nest(n)
                if n > 0 then return host.invoke(nest, n - 1) end
                local compiled, message = loadstring(blocks)
                assert(compiled or message:find('function or expression too complex', 1, true))
                assert(loadstring(calls))
                assert(loadstring('return ' .. ('function() return '):rep(66) .. '1' .. (' end'):rep(66)))
                assert(('a'):match(pattern) == 'a')
            end
            nest(98)
        "#).expect("deep host reentry fits");
    };
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::Builder::new()
        .stack_size(1 << 20)
        .spawn(run)
        .expect("thread")
        .join()
        .expect("stack margin");
    #[cfg(target_arch = "wasm32")]
    run();
}

#[cfg_attr(test, test)]
fn stale_handles_are_rejected_after_collection_and_slot_reuse() {
    for stress in [GcStress::Full, GcStress::Incremental] {
        let mut lua = interpreter(Limits::DEFAULT);
        let stale_object = lua.vm().userdata(17u64, None, 0).expect("object");
        let stale_string = lua.vm().new_string(b"unrooted bytes").expect("string");
        let stale_table = lua.vm().new_table().expect("table");
        let stale_function = lua.load("old", b"return 1").expect("function");
        lua.set_gc_stress(stress);
        lua.collect().expect("frees unrooted handles");
        lua.begin_tick();
        let replacement = lua.vm().userdata(29u64, None, 0).expect("replacement");
        lua.pin(replacement).expect("root");
        assert_eq!(lua.vm().userdata_ref::<u64>(stale_object), None);
        assert_eq!(lua.userdata_ref::<u64>(stale_object), None);
        assert_eq!(lua.vm().bytes(stale_string), None);
        assert_eq!(lua.bytes(stale_string), None);
        assert!(lua.pin(stale_object).is_err());
        assert!(
            lua.vm()
                .raw_get(stale_table, luagee::Value::Number(1.0))
                .is_err()
        );
        assert!(
            lua.vm()
                .raw_set(stale_table, luagee::Value::Number(1.0), replacement)
                .is_err()
        );
        assert!(lua.vm().set_metatable(stale_table, None).is_err());
        assert!(lua.set_global("stale", stale_object).is_err());
        let live = lua.vm().new_table().expect("live table");
        assert!(lua.vm().raw_get(live, stale_string).is_err());
        assert!(
            lua.vm()
                .raw_set(live, luagee::Value::Number(1.0), stale_object)
                .is_err()
        );
        assert!(lua.vm().set_metatable(live, Some(stale_table)).is_err());
        assert!(lua.call(stale_function, &[]).is_err());
        assert_eq!(lua.vm().userdata_ref::<u64>(replacement), Some(&29));
        lua.begin_tick();
        lua.exec(
            "stale_callback",
            include_bytes!("host_api/stale_handles.lua"),
        )
        .expect("stale callback handles rejected");
    }
}

#[cfg_attr(test, test)]
fn script_owned_tables_support_raw_operations_with_script_keys() {
    for stress in [GcStress::Off, GcStress::Incremental] {
        let mut lua = interpreter(
            Limits::DEFAULT
                .with_fuel_per_call(5_000_000)
                .with_fuel_per_tick(5_000_000),
        );
        lua.set_gc_stress(stress);
        lua.exec("raw_tables", include_bytes!("host_api/raw_tables.lua"))
            .expect("raw API accepts script-owned tables and validates keys");
    }
}

#[cfg_attr(test, test)]
fn typed_callback_payloads_and_invalid_result_counts_are_checked() {
    for stress in [GcStress::Full, GcStress::Incremental] {
        let mut lua = interpreter(Limits::DEFAULT);
        lua.set_gc_stress(stress);
        lua.exec(
            "typed_objects",
            include_bytes!("host_api/typed_objects.lua"),
        )
        .expect("payload types and result counts checked");
    }
}

#[cfg_attr(test, test)]
fn callback_hash_churn_and_migration_preserve_table_state() {
    let mut lua = interpreter(
        Limits::DEFAULT
            .with_fuel_per_call(5_000_000)
            .with_fuel_per_tick(5_000_000),
    );
    lua.exec("hash_churn", include_bytes!("host_api/hash_churn.lua"))
        .expect("budgeted compaction and migration");
}

#[cfg_attr(test, test)]
fn callback_fuzzer_fixture_retries_modules_on_the_next_tick() {
    for stress in [GcStress::Full, GcStress::Incremental] {
        let mut lua = interpreter(Limits::DEFAULT);
        lua.set_gc_stress(stress);
        let ended = lua.exec("first_attempt", include_bytes!("host_api/retry_module.lua"));
        assert!(
            matches!(ended, Err(Error::Limit(Limit::FuelPerCall))),
            "{ended:?}"
        );
        lua.begin_tick();
        lua.exec("retry_attempt", include_bytes!("host_api/retry_module.lua"))
            .expect("module retries after the limit");
    }
}

#[cfg_attr(test, test)]
fn foreign_interpreter_probe_rejects_payloads_and_argument_contexts() {
    for stress in [GcStress::Full, GcStress::Incremental] {
        let mut lua = interpreter(Limits::DEFAULT);
        lua.set_gc_stress(stress);
        lua.exec(
            "foreign_handles",
            include_bytes!("host_api/foreign_handles.lua"),
        )
        .expect("foreign data never aliases this interpreter");
    }
}

#[cfg_attr(test, test)]
fn call_with_budget_tracks_fuel_tick_charging_and_memory_cap() {
    let mut lua = interpreter(
        Limits::DEFAULT
            .with_fuel_per_call(10_000)
            .with_fuel_per_tick(50_000),
    );
    let add = lua
        .load("add", b"local a, b = ...; return a + b")
        .expect("load add");
    let spin = lua
        .load(
            "spin",
            b"local s = 0; for i = 1, 10000 do s = s + i end; return s",
        )
        .expect("load spin");
    let fail = lua
        .load("fail", b"local x = 1 + 2; error('boom')")
        .expect("load fail");
    for f in [add, spin, fail] {
        lua.pin(f).expect("pin");
    }

    // Normal call with charge_tick = true deducts exact spent fuel from tick_fuel.
    lua.begin_tick();
    let tick_before = lua.tick_fuel_left();
    let (res, spent) = lua.call_with_budget(
        add,
        &[luagee::Value::Number(19.0), luagee::Value::Number(23.0)],
        1_000,
        Limit::FuelPerCall,
        true,
    );
    assert_eq!(res.expect("add ok"), vec![luagee::Value::Number(42.0)]);
    assert!(spent > 0 && spent < 1_000, "spent={spent}");
    assert_eq!(lua.tick_fuel_left(), tick_before - spent);

    // Identical call via Lua::call spends the exact same amount of fuel.
    let tick_before_call = lua.tick_fuel_left();
    let res = lua
        .call(
            add,
            &[luagee::Value::Number(19.0), luagee::Value::Number(23.0)],
        )
        .expect("Lua::call ok");
    assert_eq!(res, vec![luagee::Value::Number(42.0)]);
    assert_eq!(tick_before_call - lua.tick_fuel_left(), spent);

    // charge_tick = false leaves tick_fuel untouched on success and on error.
    let tick_frozen = lua.tick_fuel_left();
    let (res, spent_no_tick) = lua.call_with_budget(
        add,
        &[luagee::Value::Number(1.0), luagee::Value::Number(2.0)],
        1_000,
        Limit::FuelPerCall,
        false,
    );
    assert_eq!(res.expect("add ok"), vec![luagee::Value::Number(3.0)]);
    assert_eq!(spent_no_tick, spent);
    assert_eq!(lua.tick_fuel_left(), tick_frozen);

    // Budget exhaustion reports the passed Limit variant and spent == budget.
    for (limit, charge_tick) in [(Limit::FuelPerCall, false), (Limit::FuelPerTick, true)] {
        let before = lua.tick_fuel_left();
        let (res, spent_exhaust) = lua.call_with_budget(spin, &[], 50, limit, charge_tick);
        assert_eq!(res, Err(Error::Limit(limit)));
        assert_eq!(spent_exhaust, 50);
        if charge_tick {
            assert_eq!(lua.tick_fuel_left(), before - 50);
        } else {
            assert_eq!(lua.tick_fuel_left(), before);
        }
    }

    // Runtime error returns exact spent fuel (non-zero and strictly less than budget).
    let before = lua.tick_fuel_left();
    let (res, err_spent) = lua.call_with_budget(fail, &[], 1_000, Limit::FuelPerCall, true);
    assert!(
        matches!(&res, Err(Error::Runtime { message, .. }) if message.contains("boom")),
        "{res:?}"
    );
    assert!(err_spent > 0 && err_spent < 1_000, "err_spent={err_spent}");
    assert_eq!(lua.tick_fuel_left(), before - err_spent);

    // Zero budget fails immediately with 0 fuel spent.
    let (res, zero_spent) = lua.call_with_budget(add, &[], 0, Limit::FuelPerTick, true);
    assert_eq!(res, Err(Error::Limit(Limit::FuelPerTick)));
    assert_eq!(zero_spent, 0);

    // Memory > cap at return triggers gc_point():
    // 1) Reclaimable unpinned objects are collected and the call succeeds.
    // 2) Live pinned objects above cap fail with Limit::Memory and report spent fuel.
    let cap = 256 << 10;
    let mut mem_lua = interpreter(
        Limits::DEFAULT
            .with_memory(cap)
            .with_fuel_per_call(2_000_000)
            .with_fuel_per_tick(2_000_000),
    );
    let noop = mem_lua.load("noop", b"return 7").expect("noop");
    mem_lua.pin(noop).expect("pin noop");
    mem_lua.collect().expect("baseline");
    let needed = cap.saturating_sub(mem_lua.memory()) + 4096;
    let garbage = mem_lua
        .vm()
        .userdata(0u8, None, needed)
        .expect("overshoot into ceiling slack");
    let _ = garbage;
    assert!(mem_lua.memory() > cap, "must exceed cap before call");
    let (res, gc_spent) = mem_lua.call_with_budget(noop, &[], 1_000_000, Limit::FuelPerCall, true);
    assert_eq!(
        res.expect("GC reclaims garbage"),
        vec![luagee::Value::Number(7.0)]
    );
    assert!(gc_spent > 0);
    assert!(mem_lua.memory() <= cap);

    let needed = cap.saturating_sub(mem_lua.memory()) + 4096;
    let pinned = mem_lua
        .vm()
        .userdata(0u8, None, needed)
        .expect("overshoot with pinned object");
    mem_lua.pin(pinned).expect("pin overshoot");
    assert!(mem_lua.memory() > cap);
    let tick_before_mem = mem_lua.tick_fuel_left();
    let (res, mem_spent) = mem_lua.call_with_budget(noop, &[], 1_000_000, Limit::FuelPerCall, true);
    assert_eq!(res, Err(Error::Limit(Limit::Memory)));
    assert!(mem_spent > 0);
    assert_eq!(mem_lua.tick_fuel_left(), tick_before_mem - mem_spent);

    // Automatic cap-exceeded GC is zero-fuel under Model A+, so even a tight budget reports the true memory limit.
    let (res, short_spent) = mem_lua.call_with_budget(noop, &[], 10, Limit::FuelPerTick, false);
    assert_eq!(res, Err(Error::Limit(Limit::Memory)));
    assert!(short_spent > 0 && short_spent <= 10);
}

#[cfg_attr(test, test)]
fn with_budget_tracks_fuel_exhaustion_and_tick_accounting() {
    let mut lua = interpreter(
        Limits::DEFAULT
            .with_fuel_per_call(10_000)
            .with_fuel_per_tick(500),
    );
    let table = lua.vm().new_table().expect("table");
    lua.pin(luagee::Value::Table(table)).expect("pin table");
    lua.vm()
        .raw_set_field(table, b"answer", luagee::Value::Number(42.0))
        .expect("set field");

    lua.begin_tick();
    assert_eq!(lua.tick_fuel_left(), 500);
    let (res, spent) = lua.with_budget(100, Limit::FuelPerCall, |vm| {
        let v = vm.raw_get_field(table, b"answer")?;
        vm.charge_fuel(15)?;
        Ok(v)
    });
    assert_eq!(res.expect("read ok"), luagee::Value::Number(42.0));
    // raw_get_field("answer"): ALLOCATION_FUEL(4) + len/16(0) + raw_get(1) = 5, plus 15 = 20.
    assert_eq!(spent, 20);
    assert_eq!(lua.tick_fuel_left(), 480);

    // Budget exhaustion reports the passed Limit, spent == budget, and deducts tick_fuel.
    let (res, spent) = lua.with_budget(12, Limit::FuelPerTick, |vm| {
        vm.charge_fuel(10)?;
        vm.charge_fuel(10)?;
        Ok(())
    });
    assert_eq!(res, Err(Error::Limit(Limit::FuelPerTick)));
    assert_eq!(spent, 12);
    assert_eq!(lua.tick_fuel_left(), 468);

    // Saturating tick_fuel when budget exceeds remaining tick_fuel.
    let (res, spent) = lua.with_budget(1_000, Limit::FuelPerCall, |vm| {
        vm.charge_fuel(600)?;
        Ok(99u32)
    });
    assert_eq!(res.expect("ok"), 99);
    assert_eq!(spent, 600);
    assert_eq!(lua.tick_fuel_left(), 0);
}

#[cfg_attr(test, test)]
fn set_env_and_env_switch_environments_under_gc_stress() {
    for stress in [GcStress::Off, GcStress::Full, GcStress::Incremental] {
        let mut lua = interpreter(
            Limits::DEFAULT
                .with_fuel_per_call(5_000_000)
                .with_fuel_per_tick(20_000_000),
        );
        lua.set_gc_stress(stress);
        let func = lua
            .load("env_test", b"count = (count or 0) + 1; return tag, count")
            .expect("load");
        lua.pin(func).expect("pin func");
        assert_eq!(lua.env(func), Some(lua.globals()));

        for step in 0..32 {
            // Advance incremental GC between set_env calls so `func` is already marked in some iterations.
            lua.exec("churn", b"local t = {} for i = 1, 20 do t[i] = {i} end")
                .expect("churn");
            let env = lua.vm().new_table().expect("env table");
            lua.vm()
                .raw_set_field(env, b"tag", luagee::Value::Number(f64::from(step)))
                .expect("set tag");
            // Do NOT pin `env`: it is kept alive solely by `func`'s env slot + write barrier.
            lua.set_env(func, env).expect("set_env");
            assert_eq!(lua.env(func), Some(env));
            // Drive GC cycles so a missing write barrier would sweep `env`.
            lua.exec("drive_gc", b"local a = {} for i = 1, 40 do a[i] = {} end")
                .expect("drive gc");
            let out = lua.call(func, &[]).expect("call with env");
            assert_eq!(
                out,
                vec![
                    luagee::Value::Number(f64::from(step)),
                    luagee::Value::Number(1.0)
                ]
            );
            assert_eq!(lua.env(func), Some(env));
        }

        // Native functions and non-function values are rejected by set_env and return None from env.
        let native_host = lua
            .function("host_noop", Arc::new(|_, _| Ok(0)))
            .expect("host fn");
        let native_builtin = lua.global("print").expect("builtin");
        let tbl = lua.vm().new_table().expect("tbl");
        let s = lua.string(b"not_a_fn").expect("str");
        for bad in [
            native_host,
            native_builtin,
            luagee::Value::Nil,
            luagee::Value::Boolean(true),
            luagee::Value::Number(5.0),
            luagee::Value::Table(tbl),
            s,
        ] {
            assert_eq!(lua.env(bad), None, "env({bad:?}) must be None");
            assert!(lua.set_env(bad, tbl).is_err(), "set_env({bad:?}) must err");
        }
    }
}

#[cfg_attr(test, test)]
fn raw_next_walks_tables_and_enforces_fuel_boundary() {
    let mut lua = interpreter(Limits::DEFAULT);
    // 1. Empty table returns None and spends 1 fuel.
    let empty = lua.vm().new_table().expect("empty");
    lua.pin(luagee::Value::Table(empty)).expect("pin empty");
    let (res, spent) = lua.with_budget(10, Limit::FuelPerCall, |vm| {
        vm.raw_next(empty, luagee::Value::Nil)
    });
    assert_eq!(res.expect("empty next"), None);
    assert_eq!(spent, 1);

    // 2. Full traversal of mixed array + hash keys matches Lua `next` order.
    let tbl_val = lua
        .exec(
            "build",
            b"local t = {10, 20, 30}; t.alpha = 'a'; t.beta = 'b'; t[100] = 'h'; return t",
        )
        .expect("build")[0];
    let luagee::Value::Table(table) = tbl_val else {
        panic!("expected table");
    };
    lua.pin(tbl_val).expect("pin table");
    let mut pairs = Vec::new();
    let mut key = luagee::Value::Nil;
    let (res, _) = lua.with_budget(100, Limit::FuelPerCall, |vm| {
        while let Some((k, v)) = vm.raw_next(table, key)? {
            pairs.push((k, v));
            key = k;
        }
        Ok(())
    });
    res.expect("walk ok");
    assert_eq!(pairs.len(), 6);
    assert_eq!(
        pairs[0],
        (luagee::Value::Number(1.0), luagee::Value::Number(10.0))
    );
    assert_eq!(
        pairs[1],
        (luagee::Value::Number(2.0), luagee::Value::Number(20.0))
    );
    assert_eq!(
        pairs[2],
        (luagee::Value::Number(3.0), luagee::Value::Number(30.0))
    );
    assert_eq!(lua.bytes(pairs[3].0), Some(&b"alpha"[..]));
    assert_eq!(lua.bytes(pairs[3].1), Some(&b"a"[..]));
    assert_eq!(lua.bytes(pairs[4].0), Some(&b"beta"[..]));
    assert_eq!(lua.bytes(pairs[4].1), Some(&b"b"[..]));
    assert_eq!(pairs[5].0, luagee::Value::Number(100.0));
    assert_eq!(lua.bytes(pairs[5].1), Some(&b"h"[..]));

    // Invalid key (absent from table or NaN) raises runtime error.
    let (res, _) = lua.with_budget(10, Limit::FuelPerCall, |vm| {
        vm.raw_next(table, luagee::Value::Number(999.0))
    });
    assert!(
        matches!(&res, Err(Error::Runtime { message, .. }) if message.contains("invalid key to 'next'")),
        "{res:?}"
    );
    let (res, _) = lua.with_budget(10, Limit::FuelPerCall, |vm| {
        vm.raw_next(table, luagee::Value::Number(f64::NAN))
    });
    assert!(
        matches!(&res, Err(Error::Runtime { message, .. }) if message.contains("invalid key to 'next'")),
        "{res:?}"
    );

    // 3. Deleted slots / exact fuel boundary (both leading holes before live slot and trailing holes to end).
    let holey_val = lua
        .exec(
            "holey",
            b"local t = {} for i = 1, 20 do t[i] = i end for i = 1, 15 do t[i] = nil end for i = 17, 20 do t[i] = nil end return t",
        )
        .expect("holey")[0];
    let luagee::Value::Table(holey) = holey_val else {
        panic!("expected table");
    };
    lua.pin(holey_val).expect("pin holey");
    // 15 deleted slots before index 16 => needs 1 (call) + 15 (skipped) = 16 fuel.
    let (res, spent) = lua.with_budget(15, Limit::FuelPerCall, |vm| {
        vm.raw_next(holey, luagee::Value::Nil)
    });
    assert_eq!(res, Err(Error::Limit(Limit::FuelPerCall)));
    assert_eq!(spent, 15);
    let (res, spent) = lua.with_budget(16, Limit::FuelPerCall, |vm| {
        vm.raw_next(holey, luagee::Value::Nil)
    });
    assert_eq!(
        res.expect("exact fuel succeeds"),
        Some((luagee::Value::Number(16.0), luagee::Value::Number(16.0)))
    );
    assert_eq!(spent, 16);

    // After index 16, there are 4 trailing deleted slots (17..=20) => needs 1 + 4 = 5 fuel.
    let (res, spent) = lua.with_budget(4, Limit::FuelPerTick, |vm| {
        vm.raw_next(holey, luagee::Value::Number(16.0))
    });
    assert_eq!(res, Err(Error::Limit(Limit::FuelPerTick)));
    assert_eq!(spent, 4);
    let (res, spent) = lua.with_budget(5, Limit::FuelPerTick, |vm| {
        vm.raw_next(holey, luagee::Value::Number(16.0))
    });
    assert_eq!(res.expect("exact trailing fuel succeeds"), None);
    assert_eq!(spent, 5);
}

#[cfg_attr(test, test)]
fn raw_field_helpers_match_new_string_and_raw_access_exactly() {
    let limits = Limits::DEFAULT
        .with_string_length(64)
        .with_fuel_per_call(100_000)
        .with_fuel_per_tick(100_000);
    let mut lua_a = interpreter(limits);
    let mut lua_b = interpreter(limits);
    let make_table_with_meta = |lua: &mut Lua| -> luagee::TableId {
        let val = lua
            .exec(
                "meta",
                b"local t = setmetatable({}, { __index = function() error('meta get') end, __newindex = function() error('meta set') end }) return t",
            )
            .expect("meta")[0];
        lua.pin(val).expect("pin");
        let luagee::Value::Table(t) = val else {
            panic!("table");
        };
        t
    };
    let ta = make_table_with_meta(&mut lua_a);
    let tb = make_table_with_meta(&mut lua_b);

    let keys: [&[u8]; 6] = [
        b"",
        b"x",
        b"hello_world_field",
        b"a\0embedded_nul",
        b"\xff\xfe\x00binary",
        b"0123456789abcdef0123456789abcdef0123456789abcdef",
    ];
    for (idx, &key) in keys.iter().enumerate() {
        let value = luagee::Value::Number(f64::from(idx as u32 + 1));
        let (ra, sa) = lua_a.with_budget(1_000, Limit::FuelPerCall, |vm| {
            let k = vm.new_string(key)?;
            vm.raw_set(ta, k, value)
        });
        let (rb, sb) = lua_b.with_budget(1_000, Limit::FuelPerCall, |vm| {
            vm.raw_set_field(tb, key, value)
        });
        assert_eq!(ra, rb);
        assert_eq!(sa, sb, "raw_set_field fuel mismatch on key {key:?}");
        assert_eq!(lua_a.memory(), lua_b.memory());

        let (ga, sga) = lua_a.with_budget(1_000, Limit::FuelPerCall, |vm| {
            let k = vm.new_string(key)?;
            vm.raw_get(ta, k)
        });
        let (gb, sgb) =
            lua_b.with_budget(1_000, Limit::FuelPerCall, |vm| vm.raw_get_field(tb, key));
        assert_eq!(ga.expect("get a"), value);
        assert_eq!(gb.expect("get b"), value);
        assert_eq!(sga, sgb, "raw_get_field fuel mismatch on key {key:?}");
        assert_eq!(lua_a.memory(), lua_b.memory());
    }

    // Setting nil deletes the key with identical fuel.
    let (ra, sa) = lua_a.with_budget(1_000, Limit::FuelPerCall, |vm| {
        let k = vm.new_string(b"x")?;
        vm.raw_set(ta, k, luagee::Value::Nil)
    });
    let (rb, sb) = lua_b.with_budget(1_000, Limit::FuelPerCall, |vm| {
        vm.raw_set_field(tb, b"x", luagee::Value::Nil)
    });
    assert_eq!(ra, rb);
    assert_eq!(sa, sb);
    assert_eq!(
        lua_b.vm().raw_get_field(tb, b"x").expect("deleted"),
        luagee::Value::Nil
    );

    // Fuel boundary: key "abc" costs ALLOCATION_FUEL(4) + 1 = 5 for raw_get_field.
    let (res, spent) = lua_b.with_budget(4, Limit::FuelPerCall, |vm| vm.raw_get_field(tb, b"abc"));
    assert_eq!(res, Err(Error::Limit(Limit::FuelPerCall)));
    assert_eq!(spent, 4);

    // Oversized string key hits string_length limit.
    let long_key = [b'z'; 65];
    let (res, _) = lua_b.with_budget(1_000, Limit::FuelPerCall, |vm| {
        vm.raw_get_field(tb, &long_key)
    });
    assert!(
        matches!(&res, Err(Error::Runtime { message, .. }) if message.contains("string length overflow")),
        "{res:?}"
    );
}

#[cfg_attr(test, test)]
fn instantiate_chunk_isolates_environments_and_checks_caps() {
    // 1. Environment isolation between instances and nested closures, including under incremental GC.
    for stress in [GcStress::Off, GcStress::Full, GcStress::Incremental] {
        let mut lua = interpreter(
            Limits::DEFAULT
                .with_fuel_per_call(5_000_000)
                .with_fuel_per_tick(20_000_000),
        );
        lua.set_gc_stress(stress);
        let template = lua
            .load(
                "module_tpl",
                b"counter = (counter or 0) + 1; return 'const-tag', counter, function() return counter end",
            )
            .expect("load template");
        lua.pin(template).expect("pin template");

        // Mutating template's own env does not leak to newly instantiated chunks (they bind to globals).
        let tpl_env = lua.vm().new_table().expect("tpl env");
        lua.set_env(template, tpl_env).expect("set tpl env");

        let (inst1, _) =
            lua.with_budget(100, Limit::FuelPerCall, |vm| vm.instantiate_chunk(template));
        let inst1 = inst1.expect("inst1");
        lua.pin(inst1).expect("pin inst1");
        let (inst2, _) =
            lua.with_budget(100, Limit::FuelPerCall, |vm| vm.instantiate_chunk(template));
        let inst2 = inst2.expect("inst2");
        lua.pin(inst2).expect("pin inst2");
        assert_ne!(inst1, template);
        assert_ne!(inst2, template);
        assert_ne!(inst1, inst2);
        assert_eq!(lua.env(inst1), Some(lua.globals()));
        assert_eq!(lua.env(inst2), Some(lua.globals()));

        let env1 = lua.vm().new_table().expect("env1");
        let env2 = lua.vm().new_table().expect("env2");
        lua.set_env(inst1, env1).expect("set env1");
        lua.set_env(inst2, env2).expect("set env2");

        // Drop the template and force GC under stress: instances must keep prototype constants alive!
        lua.unpin(template).expect("unpin template");
        lua.exec("churn", b"local t = {} for i = 1, 50 do t[i] = {i} end")
            .expect("churn");
        lua.collect().expect("collect");

        let r1 = lua.call(inst1, &[]).expect("call inst1 #1");
        assert_eq!(lua.bytes(r1[0]), Some(&b"const-tag"[..]));
        assert_eq!(r1[1], luagee::Value::Number(1.0));
        lua.pin(r1[2]).expect("pin inst1 closure");
        let r1_again = lua.call(inst1, &[]).expect("call inst1 #2");
        assert_eq!(r1_again[1], luagee::Value::Number(2.0));
        // Nested closure returned by inst1 observes env1.
        let r1_closure = lua.call(r1[2], &[]).expect("call inst1 closure");
        assert_eq!(r1_closure, vec![luagee::Value::Number(2.0)]);
        lua.unpin(r1[2]).expect("unpin inst1 closure");

        // inst2 has an isolated environment.
        let r2 = lua.call(inst2, &[]).expect("call inst2 #1");
        assert_eq!(lua.bytes(r2[0]), Some(&b"const-tag"[..]));
        assert_eq!(r2[1], luagee::Value::Number(1.0));
        let r2_closure = lua.call(r2[2], &[]).expect("call inst2 closure");
        assert_eq!(r2_closure, vec![luagee::Value::Number(1.0)]);

        assert_eq!(
            lua.global("counter").expect("global counter"),
            luagee::Value::Nil
        );

        // Mid-marking barrier test: instantiate from a template reachable only via a table,
        // immediately clear the table slot while incremental marking is active, and verify constants survive.
        let spawn = lua
            .function(
                "spawn_and_drop",
                Arc::new(|vm, args| {
                    let holder = vm.check_table(args, 0)?;
                    let tpl = vm.raw_get_field(holder, b"tpl")?;
                    let inst = vm.instantiate_chunk(tpl)?;
                    vm.raw_set_field(holder, b"tpl", luagee::Value::Nil)?;
                    vm.results(&[inst])
                }),
            )
            .expect("spawn_and_drop");
        lua.set_global("spawn_and_drop", spawn)
            .expect("set spawn_and_drop");
        for i in 0..16 {
            let src = format!("return 'unique-tpl-const-{i}'");
            let tpl = lua
                .load("ephemeral", src.as_bytes())
                .expect("load ephemeral");
            let holder = lua.vm().new_table().expect("holder");
            lua.vm()
                .raw_set_field(holder, b"tpl", tpl)
                .expect("store tpl");
            lua.set_global("holder", luagee::Value::Table(holder))
                .expect("set holder");
            let script = format!(
                "local t = {{}} for j = 1, 15 do t[j] = {{j}} end \
                 local f = spawn_and_drop(holder) \
                 for j = 1, 40 do t[j] = {{j}} end \
                 assert(f() == 'unique-tpl-const-{i}')"
            );
            lua.exec("ephemeral_run", script.as_bytes())
                .expect("ephemeral instance keeps prototype constants alive");
        }
    }

    // 2. Rejects closures with upvalues, native functions, and non-function values.
    let mut lua = interpreter(Limits::DEFAULT);
    let closure = lua
        .exec(
            "upval",
            b"local u = 10; return function() u = u + 1; return u end",
        )
        .expect("upval")[0];
    lua.pin(closure).expect("pin closure");
    let native_host = lua
        .function("host_f", Arc::new(|_, _| Ok(0)))
        .expect("host fn");
    let native_builtin = lua.global("tostring").expect("builtin");
    let tbl = lua.vm().new_table().expect("tbl");
    for bad in [
        closure,
        native_host,
        native_builtin,
        luagee::Value::Nil,
        luagee::Value::Number(1.0),
        luagee::Value::Table(tbl),
    ] {
        assert!(
            lua.vm().instantiate_chunk(bad).is_err(),
            "instantiate_chunk({bad:?}) must fail"
        );
    }

    // 3. Fuel cap: ALLOCATION_FUEL (4) is charged before work.
    let chunk = lua.load("tiny", b"return 1").expect("tiny");
    lua.pin(chunk).expect("pin tiny");
    // Warm up the function arena so a free slot exists and no arena growth interferes.
    let warm = lua.vm().instantiate_chunk(chunk).expect("warm");
    let _ = warm;
    lua.collect().expect("collect warm");
    let (res, spent) = lua.with_budget(3, Limit::FuelPerCall, |vm| vm.instantiate_chunk(chunk));
    assert_eq!(res, Err(Error::Limit(Limit::FuelPerCall)));
    assert_eq!(spent, 3);
    let (res, spent) = lua.with_budget(4, Limit::FuelPerCall, |vm| vm.instantiate_chunk(chunk));
    assert!(res.is_ok(), "{res:?}");
    assert_eq!(spent, 4);

    // 4. Memory cap is enforced before inserting into the function arena.
    let mut tight = interpreter(
        Limits::DEFAULT
            .with_memory(256 << 10)
            .with_fuel_per_call(10_000_000)
            .with_fuel_per_tick(10_000_000),
    );
    let chunk = tight.load("tight", b"return 1").expect("tight chunk");
    tight.pin(chunk).expect("pin tight");
    let (res, _) = tight.with_budget::<()>(5_000_000, Limit::FuelPerCall, |vm| {
        loop {
            let inst = vm.instantiate_chunk(chunk)?;
            vm.pin(inst)?;
        }
    });
    assert_eq!(res, Err(Error::Limit(Limit::Memory)));
}

#[cfg_attr(test, test)]
fn exported_det_sin_cos_matches_det_sin_and_cos() {
    use luagee::number::det;
    for x in [
        0.0,
        -0.0,
        5e-324,
        -5e-324,
        1e-8,
        1.23456789,
        std::f64::consts::FRAC_PI_2,
        std::f64::consts::PI,
        1e20,
        -1e20,
        1e300,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NAN,
    ] {
        let (s, c) = det::sin_cos(x);
        assert_eq!(s.to_bits(), det::sin(x).to_bits(), "sin({x:e})");
        assert_eq!(c.to_bits(), det::cos(x).to_bits(), "cos({x:e})");
    }
}
