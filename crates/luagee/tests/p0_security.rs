//! Regression tests for P0 security, crash, and GC-accounting bugs.

use std::rc::Rc;

use luagee::{Error, GcStress, Keys, Limit, Limits, Lua, Value};

const KEYS: Keys = Keys {
    hash: [101, 211],
    random: 7,
};

fn new_lua(limits: Limits) -> Lua {
    Lua::new(limits, KEYS).expect("valid limits")
}

#[test]
fn xpcall_native_callback_gc_does_not_uaf_handler() {
    let mut lua = new_lua(Limits::DEFAULT);
    let script = br#"
        local ok, err = xpcall(
            table.foreach,
            function(e) return "caught:" .. tostring(e) end,
            { a = 1 },
            function()
                collectgarbage("collect")
                error("boom")
            end
        )
        assert(ok == false, "expected error")
        assert(string.find(err, "caught:", 1, true) == 1, tostring(err))
        assert(string.find(err, "boom", 1, true) ~= nil, tostring(err))
    "#;
    lua.exec("uaf1", script).expect("no UAF panic");
}

#[test]
fn table_foreach_deleting_key_and_gc_does_not_uaf_key() {
    let mut lua = new_lua(Limits::DEFAULT);
    let script = br#"
        local t = {}
        t["k" .. "ey_one"] = 1
        t["k" .. "ey_two"] = 2
        local visited = 0
        table.foreach(t, function(k)
            visited = visited + 1
            t[k] = nil
            k = nil
            collectgarbage("collect")
        end)
        assert(visited >= 1)
    "#;
    lua.exec("uaf2", script).expect("no UAF panic");
}

#[test]
fn load_reader_numeric_chunkname_gc_does_not_uaf() {
    let mut lua = new_lua(Limits::DEFAULT);
    let script = br#"
        local done = false
        local fn, err = load(function()
            if done then return nil end
            done = true
            collectgarbage("collect")
            return "return 42"
        end, 123456789)
        assert(fn, err)
        assert(fn() == 42)
    "#;
    lua.exec("uaf_load", script).expect("no UAF panic");
}

#[test]
fn require_numeric_name_clearing_loaded_gc_does_not_uaf() {
    let mut lua = new_lua(Limits::DEFAULT);
    let script = br#"
        package.preload[tostring(987654321)] = function(modname)
            package.loaded[modname] = nil
            package.preload[modname] = nil
            modname = nil
            collectgarbage("collect")
            return "ok"
        end
        assert(require(987654321) == "ok")
    "#;
    lua.exec("uaf_require", script).expect("no UAF panic");
}

#[test]
fn string_gsub_replacement_dos_charges_fuel_incrementally() {
    let limits = Limits::DEFAULT
        .with_string_length(50_000)
        .with_fuel_per_call(1_000_000)
        .with_fuel_per_tick(1_000_000);
    let mut lua = new_lua(limits);
    let prep = lua
        .load("prep", b"repl = string.rep('a', 40000)")
        .expect("load prep");
    lua.call(prep, &[]).expect("prep");

    let attack = lua
        .load(
            "attack",
            b"local ok = pcall(string.gsub, 'xx', '.', repl) assert(not ok)",
        )
        .expect("load attack");
    lua.begin_tick();
    let before = lua.tick_fuel_left();
    lua.call(attack, &[])
        .expect("pcall catches string overflow");
    let spent = before - lua.tick_fuel_left();
    // Copying 40,000 bytes before hitting the 50,000 string_length cap must pay at least 40_000 / 16 = 2500 fuel.
    assert!(
        spent >= 2500,
        "expected >= 2500 fuel for 40KB replacement copy before overflow, got {spent}"
    );
}

#[test]
fn string_gsub_unclosed_capture_errors_when_referenced() {
    // LuaJIT 2.1 allows `string.gsub("x", "(", "")` when no capture is referenced (pinned in
    // `tests/conformance/errors_wording.lua:99`), and raises "unfinished capture" when a capture is used.
    let mut lua = new_lua(Limits::DEFAULT);
    for script in [
        &b"return string.gsub('abc', '(a', '%1')"[..],
        &b"return string.gsub('abc', '(a', function(x) return x end)"[..],
        &b"return string.gsub('abc', '(a', {})"[..],
    ] {
        let err = lua
            .exec("unclosed", script)
            .expect_err("referenced unclosed capture must error");
        match err {
            Error::Runtime { message, .. } => {
                assert!(
                    message.contains("unfinished capture"),
                    "unexpected message: {message}"
                );
            }
            other => panic!("expected runtime error, got {other:?}"),
        }
    }
}

#[test]
fn callable_call_chain_charges_fuel_proportionally_to_stack_slice() {
    let limits = Limits::DEFAULT
        .with_fuel_per_call(1_000_000)
        .with_fuel_per_tick(1_000_000);
    let measure = |hops: usize| -> u64 {
        let mut lua = new_lua(limits);
        let setup = format!(
            r#"
            local args = {{}}
            for i = 1, 640 do args[i] = i end
            local fn = function() return 1 end
            for _ = 1, {hops} do
                local prev = fn
                fn = setmetatable({{}}, {{ __call = prev }})
            end
            target = fn
            pack = args
            "#
        );
        lua.exec("setup", setup.as_bytes()).expect("setup");
        let run = lua
            .load("run", b"return target(unpack(pack))")
            .expect("load run");
        lua.begin_tick();
        let before = lua.tick_fuel_left();
        lua.call(run, &[]).expect("call");
        before - lua.tick_fuel_left()
    };
    let one_hop = measure(1);
    let fifty_hops = measure(50);
    let delta = fifty_hops.saturating_sub(one_hop);
    // 49 extra __call hops shifting >= 640 values each must pay >= 49 * (1 + 640 / 64) = 539 fuel.
    assert!(
        delta >= 500,
        "expected >= 500 extra fuel for 49 __call hops over 640 args, got {delta} (1={one_hop}, 50={fifty_hops})"
    );
}

#[test]
fn incremental_gc_sweep_does_not_double_count_allocations_near_cap() {
    let cap = 512 * 1024;
    let limits = Limits::DEFAULT
        .with_memory(cap)
        .with_fuel_per_call(10_000_000)
        .with_fuel_per_tick(10_000_000);
    for stress in [GcStress::Incremental, GcStress::Off] {
        let mut lua = new_lua(limits);
        lua.set_gc_stress(stress);
        // Hold ~65% of cap live, then churn garbage across many incremental sweep cycles.
        let script = br#"
            local live = {}
            local block = string.rep("x", 1024)
            -- ~300 KiB live strings + tables (~60% of 512 KiB cap)
            for i = 1, 260 do
                live[i] = block .. tostring(i)
            end
            for round = 1, 400 do
                local tmp = { a = round, b = round + 1, c = "g" .. tostring(round) }
                tmp[1] = "s" .. tostring(round) .. "payload_padding_bytes_here"
            end
            return #live
        "#;
        let out = lua
            .exec("sweep_near_cap", script)
            .unwrap_or_else(|e| panic!("spurious limit under {stress:?}: {e}"));
        assert_eq!(out, vec![Value::Number(260.0)]);
    }
}

#[test]
fn proto_bytes_counts_lines_and_locals() {
    let mut lua_short = new_lua(Limits::DEFAULT);
    let mut lua_long = new_lua(Limits::DEFAULT);
    let short_src = b"local a, b, c, d = 1, 2, 3, 4 return a + b + c + d";
    let long_name = "v".repeat(200);
    let long_src = format!(
        "local {0}1, {0}2, {0}3, {0}4 = 1, 2, 3, 4 return {0}1 + {0}2 + {0}3 + {0}4",
        long_name
    );
    let f1 = lua_short.load("short", short_src).expect("load short");
    lua_short.pin(f1).expect("pin");
    lua_short.collect().expect("collect");

    let f2 = lua_long
        .load("long", long_src.as_bytes())
        .expect("load long");
    lua_long.pin(f2).expect("pin");
    lua_long.collect().expect("collect");

    let diff = lua_long.memory().saturating_sub(lua_short.memory());
    assert!(
        diff >= 750,
        "expected Proto::bytes() to count local names (>= 750B diff), got {diff} (short={}, long={})",
        lua_short.memory(),
        lua_long.memory()
    );
}

#[test]
fn dead_coroutine_clears_stack_on_error() {
    let mut lua = new_lua(Limits::DEFAULT);
    let script = br#"
        local co = coroutine.create(function()
            local big = string.rep("z", 200000)
            error("boom")
            return big
        end)
        local ok = coroutine.resume(co)
        assert(not ok)
        assert(coroutine.status(co) == "dead")
        collectgarbage("collect")
        -- Keep `co` alive so only its cleared stack can free `big`.
        return co
    "#;
    let res = lua.exec("dead_co", script).expect("exec");
    lua.pin(res[0]).expect("pin dead coroutine");
    lua.collect().expect("collect");
    assert!(
        lua.memory() < 180_000,
        "dead coroutine retained its 200KB local on the stack: memory={}",
        lua.memory()
    );
}

#[test]
fn host_api_methods_succeed_after_fuel_exhaustion() {
    let limits = Limits::DEFAULT
        .with_fuel_per_call(20)
        .with_fuel_per_tick(20);
    let mut lua = new_lua(limits);
    let err = lua
        .exec("exhaust", b"while true do end")
        .expect_err("must exhaust fuel");
    assert!(matches!(err, Error::Limit(Limit::FuelPerCall)));

    // After fuel exhaustion, host setup/inspection methods must still succeed without begin_tick().
    assert_eq!(lua.global("nonexistent_key").expect("global"), Value::Nil);
    let f = lua
        .function("host_fn", Rc::new(|_, _| Ok(0)))
        .expect("function");
    assert!(matches!(f, Value::Function(_)));
    let u = lua.userdata(Box::new(42u32), None).expect("userdata");
    assert!(matches!(u, Value::Userdata(_)));
}

#[test]
fn large_level_arguments_do_not_wrap_or_panic() {
    let mut lua = new_lua(Limits::DEFAULT);
    let script = br#"
        local big = 4294967297 -- 2^32 + 1
        local ok = pcall(getfenv, big)
        assert(not ok)
        assert(debug.getinfo(big) == nil)
        local tb = debug.traceback("msg", big)
        assert(type(tb) == "string")
        local ok2, err2 = pcall(error, "hi", big)
        assert(not ok2 and err2 == "hi", tostring(err2))
    "#;
    lua.exec("levels", script)
        .expect("large levels handled cleanly");
}

#[test]
fn tailcall_preserves_metamethod_and_caller_frame_on_error() {
    // A metamethod that tail-calls a Lua function must preserve its metamethod attribution
    // so `error("boom", 2)` still locates the Lua instruction that invoked the metamethod.
    let mut lua = new_lua(Limits::DEFAULT);
    let script = br#"
        local function inner()
            error("boom", 2)
        end
        local mt = {
            __add = function()
                return inner()
            end
        }
        local a = setmetatable({}, mt)
        local ok, err = pcall(function() return a + 1 end)
        assert(not ok)
        assert(string.find(err, "tailcall_mm:", 1, true) ~= nil, "lost caller position: " .. tostring(err))
    "#;
    lua.exec("tailcall_mm", script)
        .expect("tail-called metamethod preserves attribution");
}
