//! Regression tests for P0 security, crash, and GC-accounting bugs.

use std::sync::Arc;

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
    // 49 extra __call hops shifting >= 640 values each at VALUES_PER_FUEL (8) must pay >= 49 * (1 + 640 / 8) = 3969 fuel.
    assert!(
        delta >= 3900,
        "expected >= 3900 extra fuel for 49 __call hops over 640 args, got {delta} (1={one_hop}, 50={fifty_hops})"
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
        .with_fuel_per_tick(40);
    let mut lua = new_lua(limits);
    let err = lua
        .exec("exhaust", b"while true do end")
        .expect_err("must exhaust fuel");
    assert!(matches!(err, Error::Limit(Limit::FuelPerCall)));
    let remaining = lua.tick_fuel_left();

    // After fuel exhaustion, host setup/inspection methods must succeed without refilling tick fuel.
    assert_eq!(lua.global("nonexistent_key").expect("global"), Value::Nil);
    let s = lua.string(b"host setup").expect("string");
    assert_eq!(lua.bytes(s), Some(b"host setup".as_slice()));
    let f = lua
        .function("host_fn", Arc::new(|_, _| Ok(0)))
        .expect("function");
    assert!(matches!(f, Value::Function(_)));
    let u = lua.userdata(Box::new(42u32), None).expect("userdata");
    assert!(matches!(u, Value::Userdata(_)));
    assert_eq!(lua.tick_fuel_left(), remaining);

    // Exhaust the remaining tick fuel too; host setup still works and script execution stays exhausted.
    assert!(matches!(
        lua.exec("exhaust_tick", b"while true do end"),
        Err(Error::Limit(Limit::FuelPerCall))
    ));
    assert_eq!(lua.tick_fuel_left(), 0);
    let s2 = lua.string(b"after tick").expect("string after tick");
    assert_eq!(lua.bytes(s2), Some(b"after tick".as_slice()));
    assert!(matches!(
        lua.exec("still_exhausted", b"return 1"),
        Err(Error::Limit(Limit::FuelPerTick))
    ));
}

#[test]
fn suspended_coroutine_resume_limit_leaves_coroutine_dead_and_clean() {
    // Resume with 400 unpacked args under tight fuel so `prepare_coroutine` hits `Limit::FuelPerCall` after taking `pending`.
    let mut hit_dead = false;
    for fuel in 405..=460 {
        let mut lua = new_lua(
            Limits::DEFAULT
                .with_fuel_per_call(fuel)
                .with_fuel_per_tick(fuel),
        );
        let t = lua.vm().new_table().expect("table");
        for i in 1..=400 {
            lua.vm()
                .raw_set(t, Value::Number(f64::from(i)), Value::Number(f64::from(i)))
                .expect("set");
        }
        lua.set_global("t", Value::Table(t)).expect("global");
        lua.exec(
            "setup",
            b"co = coroutine.create(function() coroutine.yield(1) return 2 end); assert(coroutine.resume(co))",
        )
        .expect("yields");
        let f = lua
            .load("resume_fail", b"return coroutine.resume(co, unpack(t))")
            .expect("load");
        lua.begin_tick();
        if matches!(lua.call(f, &[]), Err(Error::Limit(Limit::FuelPerCall))) {
            lua.begin_tick();
            let out = lua
                .exec("status", b"return coroutine.status(co)")
                .expect("status");
            if lua.bytes(out[0]) == Some(b"dead".as_slice()) {
                hit_dead = true;
                break;
            }
        }
    }
    assert!(
        hit_dead,
        "expected fuel limit inside prepare_coroutine to leave coroutine dead"
    );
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

#[test]
fn coroutine_ping_pong_during_thread_sweep_accounts_accurately() {
    // HIGH-1: Switching coroutines during `SweepArena::Threads` must neither double-count (false
    // Limit::Memory) nor undercount (escaping Limits::memory).
    let cap = 320 * 1024;
    let limits = Limits::DEFAULT
        .with_memory(cap)
        .with_call_depth(200)
        .with_fuel_per_call(20_000_000)
        .with_fuel_per_tick(20_000_000);
    let mut lua = new_lua(limits);
    lua.set_gc_stress(GcStress::Incremental);
    let script = br#"
        local function worker(depth)
            local a, b, c, d, e, f, g, h = 1, 2, 3, 4, 5, 6, 7, 8
            if depth > 0 then
                return worker(depth - 1)
            end
            for i = 1, 80 do
                coroutine.yield(a + b + c + d + e + f + g + h + i)
            end
        end
        -- Create enough coroutines that `SweepArena::Threads` spans multiple incremental steps.
        local cos = {}
        for i = 1, 24 do
            cos[i] = coroutine.create(function() worker(20) end)
        end
        for round = 1, 80 do
            for i = 1, #cos do
                local ok = coroutine.resume(cos[i])
                assert(ok)
            end
        end
        return #cos
    "#;
    let out = lua
        .exec("co_sweep", script)
        .expect("coroutine ping-pong during incremental sweep must not hit false Limit::Memory");
    assert_eq!(out, vec![Value::Number(24.0)]);

    // Undercount check: live memory reported after incremental sweep must match a full collection
    // (within small stack/frame variance from the call boundary).
    let after_exec = lua.memory();
    lua.collect().expect("full collect");
    let after_full = lua.memory();
    assert!(
        after_exec + 32 * 1024 >= after_full,
        "incremental sweep undercounted coroutine stacks: after_exec={after_exec}, after_full={after_full}"
    );
}

#[test]
fn swept_arena_refill_does_not_overcount_slot_size() {
    // MEDIUM-2: Refilling already-counted empty slots in an earlier swept arena (e.g. Tables)
    // while later arenas are sweeping must not overcount SLOT_SIZE into `swept_delta`.
    let cap = 512 * 1024;
    let limits = Limits::DEFAULT
        .with_memory(cap)
        .with_fuel_per_call(20_000_000)
        .with_fuel_per_tick(20_000_000);
    let mut lua = new_lua(limits);
    lua.set_gc_stress(GcStress::Incremental);
    let script = br#"
        -- Create closures+cells so `SweepArena::Cells` runs after `Tables` finishes sweeping,
        -- and create/drop tables so `Tables` has hundreds of already-counted free slots.
        local cells = {}
        for i = 1, 800 do
            local x = i
            cells[i] = function() return x end
        end
        local keep = {}
        for i = 1, 1200 do
            keep[i] = {}
        end
        for i = 1, 1200, 2 do
            keep[i] = nil
        end
        collectgarbage("collect")
        -- Churn table allocations in free slots across many incremental sweep cycles.
        for round = 1, 60 do
            for i = 1, 1200, 2 do
                keep[i] = {}
            end
            for i = 1, 1200, 2 do
                keep[i] = nil
            end
        end
        return #cells
    "#;
    let out = lua
        .exec("refill_slots", script)
        .expect("refilling already-counted empty slots must not trigger spurious Limit::Memory");
    assert_eq!(out, vec![Value::Number(800.0)]);
}

#[test]
fn compile_failure_does_not_leak_proto_memory() {
    // MEDIUM-3: Failed compilations that already compiled inner functions must refund their
    // charged `Proto` bytes from `heap.memory` and never add them to `swept_delta`.
    let mut lua = new_lua(Limits::DEFAULT);
    // 20 inner functions with long local names (~5 KiB of Proto bytes), followed by a compile error
    // (`break` outside loop).
    let mut src = String::new();
    let long_var = "v".repeat(200);
    for i in 0..20 {
        src.push_str(&format!(
            "local function f{i}() local {long_var}{i} = {i} return {long_var}{i} end\n"
        ));
    }
    src.push_str("break\n");

    lua.collect().expect("initial collect");
    let before = lua.memory();
    for _ in 0..80 {
        let err = lua
            .load("bad", src.as_bytes())
            .expect_err("break outside loop must fail to compile");
        assert!(matches!(err, Error::Syntax { .. }), "unexpected: {err:?}");
    }
    let after = lua.memory();
    let leaked = after.saturating_sub(before);
    // Without refunding `charged_protos`, 80 failed loads leak > 400 KiB of phantom memory.
    assert!(
        leaked < 32 * 1024,
        "failed compilations leaked {leaked} bytes into heap.memory (before={before}, after={after})"
    );
}

#[test]
fn arith_metamethod_does_not_double_charge_string_coercion() {
    // LOW-5: `Op::Arith` must not coerce `x` a second time when `self.arith` succeeded.
    let limits = Limits::DEFAULT
        .with_fuel_per_call(1_000_000)
        .with_fuel_per_tick(1_000_000);
    let mut lua = new_lua(limits);
    lua.exec(
        "setup",
        br#"
        s = string.rep(" ", 16000) .. "1"
        t = setmetatable({}, { __add = function() return 42 end })
        "#,
    )
    .expect("setup");

    let run = lua.load("run", b"return s + t").expect("load");
    lua.begin_tick();
    let before = lua.tick_fuel_left();
    let out = lua.call(run, &[]).expect("call");
    let spent = before - lua.tick_fuel_left();
    assert_eq!(out, vec![Value::Number(42.0)]);
    // Coercing a 16,001-byte string costs 1000 fuel once; double-coercing it costs >= 2000 fuel.
    assert!(
        spent < 1500,
        "Op::Arith double-coerced left operand on success: spent={spent} fuel"
    );
}

#[test]
fn dead_coroutine_reclaims_stack_capacity() {
    // LOW-6: A dead coroutine must drop its stack and frame Vec capacities and refund `heap.memory`.
    let mut lua = new_lua(Limits::DEFAULT);
    lua.exec(
        "setup",
        br#"
        local function deep(n)
            local a, b, c, d, e, f, g, h = 1, 2, 3, 4, 5, 6, 7, 8
            if n > 0 then
                return deep(n - 1) + a - a
            end
            return b + c + d + e + f + g + h
        end
        dead_co = coroutine.create(function() return deep(120) end)
        "#,
    )
    .expect("setup");
    lua.collect().expect("baseline collect");
    let before = lua.memory();

    lua.exec("run", b"assert(coroutine.resume(dead_co))")
        .expect("resume");
    let after = lua.memory();
    // 120 frames (~23 KiB) + stack (~15 KiB) would remain retained if Vec capacities weren't dropped.
    assert!(
        after < before + 8 * 1024,
        "dead coroutine retained Vec capacities: before={before}, after={after}"
    );
}

#[test]
fn dead_coroutine_during_thread_sweep_refunds_gc_kept_and_swept_delta() {
    // Keeping >16 idle coroutines alive forces `SweepArena::Threads` to span multiple incremental
    // steps. Repeatedly creating/running/finishing deep coroutines in low reused thread slots near
    // the memory cap must not resurrect dead stack bytes in `gc_kept + swept_delta` at `gc_end_sweep`.
    let cap = 320 * 1024;
    let limits = Limits::DEFAULT
        .with_memory(cap)
        .with_call_depth(200)
        .with_fuel_per_call(20_000_000)
        .with_fuel_per_tick(20_000_000);
    let mut lua = new_lua(limits);
    lua.set_gc_stress(GcStress::Incremental);
    let script = br#"
        local function deep(n)
            local a, b, c, d, e, f, g, h = 1, 2, 3, 4, 5, 6, 7, 8
            if n > 0 then
                return deep(n - 1) + a - a
            end
            coroutine.yield(b + c + d + e + f + g + h)
            return n
        end
        -- Occupy >16 thread slots so `SweepArena::Threads` takes multiple incremental steps,
        -- and reserve low slots that will be freed and reused.
        local recycled = {}
        for i = 1, 6 do
            recycled[i] = coroutine.create(function() end)
        end
        local idle = {}
        for i = 1, 24 do
            idle[i] = coroutine.create(function() coroutine.yield() end)
            assert(coroutine.resume(idle[i]))
        end
        -- Hold live payload so total live memory stays near ~70% of cap.
        local pad = {}
        local chunk = string.rep("p", 1024)
        for i = 1, 140 do
            pad[i] = chunk .. tostring(i)
        end
        recycled = nil
        collectgarbage("collect")

        for round = 1, 40 do
            local co = coroutine.create(function() return deep(100) end)
            assert(coroutine.resume(co))
            -- Yielding in the middle lets `SweepArena::Threads` sweep `co` while it holds ~35 KiB
            -- of stack/frames, then resuming finishes it before `gc_end_sweep`.
            assert(coroutine.resume(co))
        end
        return #idle + #pad
    "#;
    let out = lua
        .exec("dead_co_sweep", script)
        .expect("dead coroutine during thread sweep must not resurrect dead stack bytes");
    assert_eq!(out, vec![Value::Number(164.0)]);
}

#[test]
fn string_rep_huge_count_under_max_string_length_returns_limit_without_panic() {
    let mut lua = new_lua(Limits::DEFAULT.with_string_length(usize::MAX));
    let err = lua
        .exec("rep_huge", b"return string.rep('xx', 5000000000000000000)")
        .expect_err("huge string.rep must hit a limit without panicking");
    assert!(matches!(err, Error::Limit(_)), "unexpected error: {err:?}");
}

#[test]
fn coroutine_stack_growth_limit_during_sweep_keeps_memory_exact() {
    let cap = 256 * 1024;
    let limits = Limits::DEFAULT
        .with_memory(cap)
        .with_call_depth(500)
        .with_fuel_per_call(20_000_000)
        .with_fuel_per_tick(20_000_000);
    let mut lua = new_lua(limits);
    lua.set_gc_stress(GcStress::Incremental);
    // Keep >16 idle coroutines alive so `SweepArena::Threads` spans incremental steps, then launch
    // a deep coroutine that hits `Limit::Memory` on stack/frame growth during sweep.
    lua.exec(
        "setup",
        br#"
        idle = {}
        for i = 1, 24 do
            idle[i] = coroutine.create(function() coroutine.yield() end)
            assert(coroutine.resume(idle[i]))
        end
        pad = {}
        local chunk = string.rep("a", 1024)
        for i = 1, 140 do
            pad[i] = chunk .. tostring(i)
        end
        function deep(n)
            local a1,a2,a3,a4,a5,a6,a7,a8,a9,a10,a11,a12,a13,a14,a15,a16 = 1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16
            if n > 0 then return deep(n - 1) + a1 - a1 end
            return a2 + a3 + a4 + a5 + a6 + a7 + a8 + a9 + a10 + a11 + a12 + a13 + a14 + a15 + a16
        end
        "#,
    )
    .expect("setup");

    let ended = lua.exec(
        "oom_co",
        b"local co = coroutine.create(function() return deep(400) end); return coroutine.resume(co)",
    );
    assert!(
        matches!(ended, Err(Error::Limit(Limit::Memory))),
        "expected Limit::Memory on deep coroutine stack growth, got {ended:?}"
    );
    // Subsequent collection and execution must succeed with accurate memory accounting.
    lua.begin_tick();
    let before_collect = lua.memory();
    lua.collect().expect("collect after failed coroutine");
    let after_collect = lua.memory();
    assert!(
        before_collect + 16 * 1024 >= after_collect,
        "release_dead_stack undercounted memory during sweep: before={before_collect}, after={after_collect}"
    );
}

#[test]
fn debug_traceback_charges_fuel_for_large_message_copies() {
    let limits = Limits::DEFAULT
        .with_string_length(200_000)
        .with_fuel_per_call(20_000)
        .with_fuel_per_tick(20_000);
    let mut lua = new_lua(limits);
    let big = lua.string(&vec![b'x'; 200_000]).expect("big string");
    lua.set_global("big", big).expect("set_global");
    lua.begin_tick();
    // Each call copies 200 KB into VmBuf before hitting string_length overflow on "\nstack traceback:",
    // which must pay 200_000 / 16 = 12_500 fuel and exhaust the 20_000 budget by the second iteration.
    let ended = lua.exec(
        "tb_loop",
        b"for i = 1, 50 do pcall(debug.traceback, big) end",
    );
    assert!(
        matches!(ended, Err(Error::Limit(Limit::FuelPerCall))),
        "expected Limit::FuelPerCall for repeated large debug.traceback copies, got {ended:?}"
    );
}

/// L-4: `ipairs_step` must use checked addition and return `nil` on `i64::MAX` overflow
/// instead of panicking in debug/test-release or wrapping to `i64::MIN` in release.
#[test]
fn ipairs_step_does_not_overflow_at_i64_max() {
    let mut lua = new_lua(Limits::DEFAULT);
    let out = lua
        .exec(
            "ipairs_overflow",
            b"local step = ipairs({})
              local t = { [-9223372036854775808] = 'WRAPPED' }
              return step(t, math.huge), step(t, 2^63)",
        )
        .expect("ipairs_step must not panic on i64::MAX + 1");
    assert_eq!(out, vec![Value::Nil, Value::Nil]);
}

/// L-4: Assigning a multi-valued expression to >= 255 targets (or past `MAX_REGISTERS`)
/// must fail cleanly with a syntax error instead of overflowing `Want::Fixed(255).encode()`.
#[test]
fn compiler_rejects_assignment_with_255_targets_from_multi_without_overflow() {
    let mut lua = new_lua(Limits::DEFAULT);
    let out = lua
        .exec(
            "want_encode_overflow",
            b"local cases = {
                  string.rep('a,', 254) .. 'a = f()',
                  string.rep('a,', 255) .. 'a = f()',
                  string.rep('a,', 254) .. 'a = ...',
                  'local x; ' .. string.rep('a,', 249) .. 'a = f()',
              }
              for i, src in ipairs(cases) do
                  local fn, err = loadstring(src)
                  assert(fn == nil, 'case ' .. i .. ' must fail compilation')
                  assert(string.find(err, 'too complex', 1, true), 'case ' .. i .. ': ' .. tostring(err))
              end
              return true",
        )
        .expect("compiler must not panic on Want::encode overflow");
    assert_eq!(out, vec![Value::Boolean(true)]);
}

/// L-6: `require` and `dofile` must accept valid module names up to `ModuleName::MAX_LENGTH` (256 bytes)
/// and reject invalid UTF-8 names before calling `Loader::load`.
#[test]
fn require_and_dofile_handle_long_names_and_reject_invalid_utf8() {
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    struct RecordingLoader {
        modules: BTreeMap<String, Vec<u8>>,
        seen: Arc<Mutex<Vec<String>>>,
    }
    impl luagee::Loader for RecordingLoader {
        fn load(&mut self, name: &luagee::ModuleName) -> Option<Vec<u8>> {
            let key = name.to_string();
            self.seen.lock().unwrap().push(key.clone());
            self.modules.get(&key).cloned()
        }
    }

    let seen = Arc::new(Mutex::new(Vec::new()));
    let name_100 = "a".repeat(100);
    let name_256 = "b".repeat(256);
    let mut modules = BTreeMap::new();
    modules.insert(name_100.clone(), b"return 100".to_vec());
    modules.insert(name_256.clone(), b"return 256".to_vec());

    let mut lua = new_lua(Limits::DEFAULT);
    lua.set_loader(RecordingLoader {
        modules,
        seen: Arc::clone(&seen),
    });

    let out = lua
        .exec(
            "long_module_names",
            b"local r1 = require(string.rep('a', 100))
              local d1 = dofile(string.rep('a', 100))
              local r2 = require(string.rep('b', 256))
              local d2 = dofile(string.rep('b', 256))
              local ok_long, err_long = pcall(require, string.rep('c', 257))
              assert(not ok_long and string.find(err_long, 'bad module name', 1, true))
              return r1, d1, r2, d2",
        )
        .expect("valid >60-byte module names must load");
    assert_eq!(
        out,
        vec![
            Value::Number(100.0),
            Value::Number(100.0),
            Value::Number(256.0),
            Value::Number(256.0),
        ]
    );

    seen.lock().unwrap().clear();
    let out = lua
        .exec(
            "invalid_utf8_module_names",
            b"local ok1, err1 = pcall(require, '\\255')
              local ok2, err2 = pcall(dofile, '\\255')
              assert(not ok1 and string.find(err1, 'bad module name', 1, true), tostring(err1))
              assert(not ok2 and string.find(err2, 'bad module name', 1, true), tostring(err2))
              return true",
        )
        .expect("invalid UTF-8 module names must error cleanly");
    assert_eq!(out, vec![Value::Boolean(true)]);
    assert!(
        seen.lock().unwrap().is_empty(),
        "Loader::load must not be called for invalid UTF-8 module names, saw: {:?}",
        seen.lock().unwrap()
    );
}

#[test]
fn buffer_relocation_near_memory_cap_charges_relocate_fuel() {
    let limits = Limits::DEFAULT
        .with_memory(3 * 1024 * 1024)
        .with_fuel_per_call(5_000_000)
        .with_fuel_per_tick(5_000_000);
    let mut lua = new_lua(limits);
    let setup = lua
        .load(
            "setup",
            br#"
                local buffer = require("string.buffer")
                b = buffer.new()
                local chunk = string.rep("x", 1024)
                for i = 1, 2048 do b:put(chunk) end
                b:skip(262144)
                b:put(string.rep("z", 262144))
            "#,
        )
        .expect("load setup");
    lua.call(setup, &[]).expect("setup buffer near memory cap");

    // Once read_pos >= cap >> 3, a single 1-byte write triggers in-place compaction of ~2 MiB live bytes
    // and must charge `buffer_relocate(live_len)` (~131k fuel) before memmoving.
    let step = lua
        .load(
            "step",
            br#"
                b:skip(262144)
                b:put("y")
            "#,
        )
        .expect("load step");
    lua.begin_tick();
    let before = lua.tick_fuel_left();
    lua.call(step, &[]).expect("compacting put succeeds");
    let spent = before - lua.tick_fuel_left();
    assert!(
        spent >= 100_000,
        "expected >= 100,000 relocate fuel for ~2 MiB in-place buffer compaction, got {spent}"
    );

    // Repeating with insufficient fuel must exhaust without mutating the buffer length.
    let fail_step = lua
        .load(
            "fail_step",
            br#"
                b:skip(262144)
                b:put(string.rep("z", 262143))
                b:skip(262144)
                b:put("y")
            "#,
        )
        .expect("load fail_step");
    let (res, used) = lua.call_with_budget(fail_step, &[], 20_000, Limit::FuelPerCall, false);
    assert!(
        matches!(res, Err(Error::Limit(Limit::FuelPerCall))),
        "tight fuel budget must stop before relocating ~2 MiB buffer: {res:?} (spent={used})"
    );
}

#[test]
fn buffer_decode_one_byte_on_large_string_and_buffer_is_bounded() {
    let limits = Limits::DEFAULT
        .with_memory(16 * 1024 * 1024)
        .with_fuel_per_call(2_000_000)
        .with_fuel_per_tick(2_000_000);
    let mut lua = new_lua(limits);
    let setup = lua
        .load(
            "setup",
            br#"
                local buffer = require("string.buffer")
                s = string.rep("\0", 1024 * 1024)
                b_cow = buffer.new():set(s)
                b_own = buffer.new():put(s)
                decode_fn = buffer.decode
            "#,
        )
        .expect("load setup");
    lua.call(setup, &[]).expect("setup");

    let run = lua
        .load(
            "run",
            br#"
                for i = 1, 2000 do
                    local ok = pcall(decode_fn, s)
                    assert(not ok)
                    assert(b_cow:decode() == nil)
                    assert(b_own:decode() == nil)
                end
            "#,
        )
        .expect("load run");
    // Decoding 1 byte per call across a 1 MiB string/buffer must stay O(1) per call (not copying unread bytes).
    lua.begin_tick();
    let before = lua.tick_fuel_left();
    lua.call(run, &[])
        .expect("2000 1-byte decodes stay well within budget");
    let spent = before - lua.tick_fuel_left();
    assert!(
        spent < 200_000,
        "2000 1-byte decodes on 1 MiB inputs should stay O(calls), got {spent} fuel"
    );
}

#[test]
fn deep_stack_introspection_is_bounded() {
    let cases = [
        (
            "getinfo",
            r#"
                local function deep(n)
                    if n == 0 then
                        for i = 1, 20000 do assert(debug.getinfo(20000) == nil) end
                        return 1
                    end
                    local r = deep(n - 1)
                    return r
                end
                return deep(9600)
            "#,
        ),
        (
            "traceback",
            r#"
                local function deep(n)
                    if n == 0 then
                        for i = 1, 15000 do
                            assert(debug.traceback("", 20000) == "\nstack traceback:")
                        end
                        return 1
                    end
                    local r = deep(n - 1)
                    return r
                end
                return deep(9600)
            "#,
        ),
        (
            "getfenv_setfenv",
            r#"
                local function deep(n)
                    if n == 0 then
                        local env = getfenv(9000)
                        for i = 1, 15000 do
                            assert(getfenv(9000) == env)
                            setfenv(9000, env)
                        end
                        return 1
                    end
                    local r = deep(n - 1)
                    return r
                end
                return deep(9600)
            "#,
        ),
        (
            "error_level",
            r#"
                local function deep(n)
                    if n == 0 then
                        for i = 1, 10000 do
                            local ok, msg = pcall(error, "x", 9000)
                            assert(not ok and msg:find(": x", 1, true) ~= nil)
                        end
                        return 1
                    end
                    local r = deep(n - 1)
                    return r
                end
                return deep(9600)
            "#,
        ),
    ];

    for (name, src) in cases {
        let limits = Limits::DEFAULT
            .with_fuel_per_call(500_000)
            .with_fuel_per_tick(500_000);
        let mut lua = new_lua(limits);
        let chunk = lua.load(name, src.as_bytes()).expect("load");
        let started = std::time::Instant::now();
        let (res, spent) = lua.call_with_budget(chunk, &[], 500_000, Limit::FuelPerCall, false);
        let elapsed = started.elapsed();
        assert!(
            matches!(res, Ok(_) | Err(Error::Limit(Limit::FuelPerCall))),
            "{name}: unexpected result {res:?}"
        );
        assert!(
            elapsed < std::time::Duration::from_secs(1),
            "{name}: 9600-frame introspection took {elapsed:?} for {spent} fuel"
        );
    }
}

#[test]
fn getfenv_setfenv_level_indexing_across_mixed_frames() {
    let mut lua = new_lua(Limits::DEFAULT);
    let out = lua
        .exec(
            "env_levels",
            br#"
                local getfenv, setfenv, assert, pcall, tostring, table, coroutine =
                    getfenv, setfenv, assert, pcall, tostring, table, coroutine
                local e1, e2, e3 = { tag = "e1" }, { tag = "e2" }, { tag = "e3" }
                local function with_env(env, fn)
                    setfenv(fn, env)
                    return fn
                end

                local f3 = with_env(e3, function()
                    assert(getfenv(1) == e3)
                    assert(getfenv(2) == e2)
                    assert(getfenv(3) == e1)
                    -- Non-tail getfenv through pcall (C boundary): level 1 = inner fn, level 2 = pcall (C), level 3 = f3
                    local ok_p, res = pcall(function()
                        local env = getfenv(3)
                        return env
                    end)
                    assert(ok_p and res == e3)
                    -- Tail getfenv skips inner fn: level 1 = pcall (C), level 2 = f3, level 3 = f2
                    local ok_pt, r2, r3 = pcall(function()
                        return getfenv(2)
                    end)
                    assert(ok_pt and r2 == e3)
                    local ok_pt3, r3_val = pcall(function()
                        return getfenv(3)
                    end)
                    assert(ok_pt3 and r3_val == e2)
                    -- setfenv on a C frame (pcall at level 2) must fail
                    local ok_c, err_c = pcall(function()
                        setfenv(2, {})
                    end)
                    assert(not ok_c and tostring(err_c):find("cannot change environment", 1, true))
                    -- setfenv past top of stack must fail with invalid level
                    local ok_hi, err_hi = pcall(getfenv, 50)
                    assert(not ok_hi and tostring(err_hi):find("invalid level", 1, true))
                    -- Tail call replaces caller frame without adding an extra level
                    local tail = with_env(e3, function()
                        local env = getfenv(2)
                        return env
                    end)
                    local function via_tail() return tail() end
                    setfenv(via_tail, { tag = "skipped" })
                    assert(via_tail() == e3)
                    -- Inside table.foreachi (resumable native continuation): level 1 = cb, level 2 = foreachi (C), level 3 = f3
                    local seen
                    table.foreachi({ 1 }, function()
                        seen = getfenv(3)
                        -- inside pcall(setfenv, n, {}): level 1 = pcall (C), level 2 = cb (Lua), level 3 = foreachi (C)
                        local ok_pcall_c = pcall(setfenv, 1, {})
                        assert(not ok_pcall_c)
                        local ok_foreach_c = pcall(setfenv, 3, {})
                        assert(not ok_foreach_c)
                    end)
                    assert(seen == e3)
                    -- Inside a coroutine: levels stop at coroutine stack boundary
                    -- (inside pcall(getfenv, n): level 1 = pcall, level 2 = coroutine entry fn, level 3 = invalid)
                    local co = coroutine.create(with_env(e2, function()
                        assert(getfenv(1) == e2)
                        local ok_in, val_in = pcall(getfenv, 2)
                        assert(ok_in and val_in == e2)
                        local ok_out = pcall(getfenv, 3)
                        assert(not ok_out)
                        return "co_ok"
                    end))
                    local ok_co, val_co = coroutine.resume(co)
                    assert(ok_co and val_co == "co_ok")
                    return "ok"
                end)

                local f2 = with_env(e2, function()
                    local r = f3()
                    return r
                end)
                local f1 = with_env(e1, function()
                    local r = f2()
                    return r
                end)
                return f1()
            "#,
        )
        .expect("mixed env level checks");
    assert_eq!(out.len(), 1);
    assert_eq!(lua.bytes(out[0]), Some(b"ok".as_slice()));
}

#[test]
fn next_invalid_key_and_captured_locals_charge_fuel() {
    let limits = Limits::DEFAULT
        .with_fuel_per_call(500_000)
        .with_fuel_per_tick(500_000);
    let mut lua = new_lua(limits);

    let ok_chunk = lua
        .load(
            "next_ok",
            b"local t = { a = 1 }; return pcall(next, t, 'a')",
        )
        .expect("load ok");
    let bad_chunk = lua
        .load(
            "next_bad",
            b"local t = { a = 1 }; return pcall(next, t, 'missing')",
        )
        .expect("load bad");
    let (_, ok_fuel) = lua.call_with_budget(ok_chunk, &[], 500_000, Limit::FuelPerCall, false);
    let (_, bad_fuel) = lua.call_with_budget(bad_chunk, &[], 500_000, Limit::FuelPerCall, false);
    assert!(
        bad_fuel >= ok_fuel + luagee_core::fuel::ERROR_COST,
        "invalid next key must charge ERROR_COST: ok={ok_fuel}, bad={bad_fuel}"
    );

    let plain = lua
        .load(
            "plain_locals",
            b"local s = 0; for i = 1, 100 do local a, b, c, d = i, i, i, i; s = s + a + b + c + d end; return s",
        )
        .expect("load plain");
    let captured = lua
        .load(
            "captured_locals",
            b"local s = 0; for i = 1, 100 do local a, b, c, d = i, i, i, i; if false then return function() return a+b+c+d end end; s = s + a + b + c + d end; return s",
        )
        .expect("load captured");
    let (_, plain_fuel) = lua.call_with_budget(plain, &[], 500_000, Limit::FuelPerCall, false);
    let (_, cap_fuel) = lua.call_with_budget(captured, &[], 500_000, Limit::FuelPerCall, false);
    assert!(
        cap_fuel >= plain_fuel + 400 * luagee_core::fuel::CELL_COST,
        "captured locals must charge CELL_COST per binding: plain={plain_fuel}, captured={cap_fuel}"
    );
}
