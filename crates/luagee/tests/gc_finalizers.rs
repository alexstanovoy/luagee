//! End-to-end, hostile, and determinism tests for deterministic userdata `__gc` finalizers and `newproxy`.

use std::sync::{Arc, Mutex};

use luagee::{Error, GcStress, Keys, Limit, Limits, Lua, Value};

const KEYS_A: Keys = Keys {
    hash: [0x243f_6a88_85a3_08d3, 0x1319_8a2e_0370_7344],
    random: 42,
};

const KEYS_B: Keys = Keys {
    hash: [0xa409_3822_299f_31d0, 0x082e_fa98_ec4e_6c89],
    random: 42,
};

fn make_lua(limits: Limits, keys: Keys) -> (Lua, Arc<Mutex<Vec<u8>>>) {
    let output = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&output);
    let mut lua = Lua::new(limits, keys).expect("valid interpreter");
    lua.set_print(Box::new(move |bytes| {
        sink.lock().unwrap().extend_from_slice(bytes);
    }));
    (lua, output)
}

#[test]
fn reverse_creation_order_across_hundreds_of_userdata_and_stress_modes() {
    for stress in [GcStress::Off, GcStress::Incremental, GcStress::Full] {
        let (mut lua, _) = make_lua(
            Limits::DEFAULT
                .with_fuel_per_call(20_000_000)
                .with_fuel_per_tick(40_000_000),
            KEYS_A,
        );
        lua.set_gc_stress(stress);

        let host_log = Arc::new(Mutex::new(Vec::<i64>::new()));
        let host_log_gc = Arc::clone(&host_log);

        // Register a host userdata factory with a host `__gc` function to mix with `newproxy`.
        let host_mt = lua.new_table().expect("host_mt");
        let gc_fn = lua
            .function(
                "host_gc",
                Arc::new(move |vm, args| {
                    let ud = vm.arg(args, 0);
                    let id = *vm.userdata_ref::<i64>(ud).expect("host userdata id");
                    host_log_gc.lock().unwrap().push(id);
                    Ok(0)
                }),
            )
            .expect("host_gc");
        let gc_key = lua.string(b"__gc").expect("gc_key");
        lua.raw_set_unmetered(host_mt, gc_key, gc_fn)
            .expect("set __gc");
        lua.pin(Value::Table(host_mt)).expect("pin host_mt");

        let make_host = lua
            .function(
                "make_host",
                Arc::new(move |vm, args| {
                    let id = vm.check_integer(args, 0)?;
                    let ud = vm.userdata(id, Some(host_mt), 0)?;
                    vm.results(&[ud])
                }),
            )
            .expect("make_host");
        lua.set_global("make_host", make_host)
            .expect("set make_host");

        let res = lua
            .exec(
                "lifo_300",
                br#"
                local log = {}
                local ids = setmetatable({}, { __mode = "k" })
                local function build_batches()
                    local base = newproxy(true)
                    getmetatable(base).__gc = function(o)
                        log[#log + 1] = ids[o]
                    end
                    local live = { base }
                    local dead_batch = {}
                    for i = 1, 250 do
                        if i % 5 == 0 then
                            local h = make_host(i)
                            if i <= 150 then live[#live + 1] = h else dead_batch[#dead_batch + 1] = h end
                        else
                            local p = newproxy(base)
                            ids[p] = i
                            if i <= 150 then live[#live + 1] = p else dead_batch[#dead_batch + 1] = p end
                        end
                    end
                    ids[base] = 0
                    return live, dead_batch
                end
                local live, dead_batch = build_batches()

                -- First collect: release dead_batch atomically so 250 down to 151 finalize in strict LIFO order.
                dead_batch = nil
                collectgarbage()
                local expected_first = {}
                for i = 250, 151, -1 do
                    if i % 5 ~= 0 then expected_first[#expected_first + 1] = i end
                end
                assert(#log == #expected_first, "first count: " .. #log .. " vs " .. #expected_first)
                for idx = 1, #expected_first do
                    assert(log[idx] == expected_first[idx], "first mismatch at " .. idx)
                end

                -- Second collect: release live items 150 down to 1, plus base (0).
                live = nil
                collectgarbage()
                local expected_all = {}
                for i = 250, 151, -1 do
                    if i % 5 ~= 0 then expected_all[#expected_all + 1] = i end
                end
                for i = 150, 1, -1 do
                    if i % 5 ~= 0 then expected_all[#expected_all + 1] = i end
                end
                expected_all[#expected_all + 1] = 0
                assert(#log == #expected_all, "total count: " .. #log .. " vs " .. #expected_all)
                for idx = 1, #expected_all do
                    assert(log[idx] == expected_all[idx], "total mismatch at " .. idx)
                end
                return true
                "#,
            )
            .unwrap_or_else(|e| panic!("{stress:?}: {e}"));
        assert_eq!(res, vec![Value::Boolean(true)]);

        let mut expected_host: Vec<i64> = (151..=250).rev().filter(|x| x % 5 == 0).collect();
        expected_host.extend((1..=150).rev().filter(|x| x % 5 == 0));
        assert_eq!(*host_log.lock().unwrap(), expected_host, "{stress:?}");
    }
}

#[test]
fn resurrection_runs_gc_once_and_finalized_userdata_is_cleared_from_weak_values() {
    for stress in [GcStress::Off, GcStress::Incremental, GcStress::Full] {
        let (mut lua, _) = make_lua(Limits::DEFAULT, KEYS_A);
        lua.set_gc_stress(stress);
        let out = lua
            .exec(
                "resurrect",
                br#"
                local saved
                local count = 0
                local u = newproxy(true)
                getmetatable(u).__gc = function(o)
                    count = count + 1
                    saved = o
                end
                u = nil
                collectgarbage()
                assert(count == 1 and saved ~= nil)

                -- Finalized userdata stored in a weak-value table is cleared even while strongly rooted
                -- (matches PUC Lua 5.1 `iscleared` and LuaJIT `gc_mayclear`).
                local wv = setmetatable({}, { __mode = "v" })
                wv[1] = saved
                collectgarbage()
                assert(wv[1] == nil, "finalized userdata must be cleared from weak values")
                assert(count == 1)

                -- Dropping the resurrected reference does NOT invoke `__gc` a second time.
                saved = nil
                collectgarbage()
                collectgarbage()
                assert(count == 1)
                return true
                "#,
            )
            .unwrap_or_else(|e| panic!("{stress:?}: {e}"));
        assert_eq!(out, vec![Value::Boolean(true)]);
    }
}

#[test]
fn weak_keys_weak_values_and_ephemerons_interact_precisely_with_finalizers() {
    for stress in [GcStress::Off, GcStress::Incremental, GcStress::Full] {
        let (mut lua, _) = make_lua(Limits::DEFAULT, KEYS_A);
        lua.set_gc_stress(stress);
        let out = lua
            .exec(
                "weak_gc",
                br#"
                -- 1. Weak-key ephemeron value stays alive and readable inside `__gc`, cleared on next cycle.
                local wk = setmetatable({}, { __mode = "k" })
                local wv = setmetatable({}, { __mode = "v" })
                local wkv = setmetatable({}, { __mode = "kv" })

                local u = newproxy(true)
                wk[u] = { secret = 777, nested = { tag = "alive" } }
                wv[1] = u
                wkv[u] = 42
                wkv[99] = u
                wkv.self_entry = u

                local seen_secret, seen_nested, seen_wv, seen_wkv_key, seen_wkv_val
                getmetatable(u).__gc = function(o)
                    seen_secret = wk[o] and wk[o].secret or -1
                    seen_nested = wk[o] and wk[o].nested and wk[o].nested.tag or "missing"
                    seen_wv = wv[1]
                    seen_wkv_key = wkv[o]
                    seen_wkv_val = wkv[99]
                end
                u = nil
                collectgarbage()
                assert(seen_secret == 777, "ephemeron value must survive for __gc")
                assert(seen_nested == "alive", "transitive ephemeron value must survive for __gc")
                assert(seen_wv == nil, "weak value must be cleared before __gc")
                assert(seen_wkv_key == 42, "weak-kv key with primitive value must survive for __gc")
                assert(seen_wkv_val == nil, "weak-kv value must be cleared before __gc")
                assert(wkv.self_entry == nil)

                -- Next cycle removes the finalized key from both wk and wkv.
                collectgarbage()
                assert(next(wk) == nil, "finalized key removed from wk on cycle 2")
                assert(next(wkv) == nil, "finalized key removed from wkv on cycle 2")

                -- 2. Ephemeron chain: key u1 (finalizable) -> { child = u2 (finalizable) }
                local eph = setmetatable({}, { __mode = "k" })
                local order = {}
                local u1 = newproxy(true)
                local u2 = newproxy(true)
                eph[u1] = { child = u2, mark = "chain_ok" }
                getmetatable(u1).__gc = function(o)
                    order[#order + 1] = "u1:" .. eph[o].mark .. ":" .. tostring(eph[o].child ~= nil)
                end
                getmetatable(u2).__gc = function(o)
                    order[#order + 1] = "u2"
                end
                u1, u2 = nil
                collectgarbage()
                assert(#order == 2 and order[1] == "u2" and order[2] == "u1:chain_ok:true")
                collectgarbage()
                assert(next(eph) == nil)

                -- 3. Weak-value metatable clears `__gc` before finalizer runs (even when userdata dies).
                local ran_weak_mt = false
                do
                    local function arm_weak_mt()
                        local uw = newproxy(true)
                        setmetatable(getmetatable(uw), { __mode = "v" })
                        getmetatable(uw).__gc = function() ran_weak_mt = true end
                        return uw
                    end
                    local uw = arm_weak_mt()
                    uw = nil
                end
                collectgarbage()
                assert(not ran_weak_mt, "weak-value metatable must clear __gc")

                -- 4. Tables with `__gc` are NOT finalized in Lua 5.1 / LuaJIT 2.1 dialect.
                local table_gc_ran = false
                local t = setmetatable({}, { __gc = function() table_gc_ran = true end })
                t = nil
                collectgarbage()
                assert(not table_gc_ran, "Lua 5.1 does not finalize tables")

                return true
                "#,
            )
            .unwrap_or_else(|e| panic!("{stress:?}: {e}"));
        assert_eq!(out, vec![Value::Boolean(true)]);
    }
}

#[test]
fn newproxy_validation_protected_metatable_and_host_userdata_rejection() {
    let (mut lua, _) = make_lua(Limits::DEFAULT, KEYS_A);
    let host_mt = lua.new_table().expect("host_mt");
    let host_ud = lua
        .userdata(Box::new(123u32), Some(host_mt))
        .expect("host_ud");
    lua.set_global("host_ud", host_ud).expect("set host_ud");

    let out = lua
        .exec(
            "newproxy_checks",
            br#"
            assert(type(newproxy()) == "userdata" and getmetatable(newproxy()) == nil)
            assert(type(newproxy(nil)) == "userdata" and getmetatable(newproxy(nil)) == nil)
            assert(type(newproxy(false)) == "userdata" and getmetatable(newproxy(false)) == nil)

            local p = newproxy(true)
            assert(type(p) == "userdata" and type(getmetatable(p)) == "table")
            local p2 = newproxy(p)
            assert(p ~= p2 and getmetatable(p) == getmetatable(p2))

            -- Protected __metatable still allows newproxy(p) sharing the raw metatable.
            local mt = getmetatable(p)
            mt.__metatable = "locked"
            local p3 = newproxy(p)
            assert(getmetatable(p3) == "locked")

            -- A table sharing a proxy metatable is accepted, matching PUC Lua 5.1 / LuaJIT 2.1.
            local t = setmetatable({}, mt)
            local p4 = newproxy(t)
            assert(getmetatable(p4) == "locked")

            -- Invalid arguments all raise the exact Lua 5.1 / LuaJIT error message.
            local bad_args = { 1, "hello", {}, newproxy(false), host_ud, function() end }
            for _, arg in ipairs(bad_args) do
                local ok, err = pcall(function() local _ = newproxy(arg) end)
                assert(not ok, "expected error for " .. type(arg))
                assert(err:find("bad argument #1 to 'newproxy' %(boolean or proxy expected%)", 1),
                    "unexpected error: " .. tostring(err))
            end
            return true
            "#,
        )
        .expect("newproxy checks");
    assert_eq!(out, vec![Value::Boolean(true)]);
}

#[test]
fn gc_errors_live_lookup_reentrancy_and_yield_rejection() {
    for stress in [GcStress::Off, GcStress::Incremental, GcStress::Full] {
        let (mut lua, _) = make_lua(Limits::DEFAULT, KEYS_A);
        lua.set_gc_stress(stress);
        let out = lua
            .exec(
                "gc_semantics",
                br#"
                -- 1. Late __gc attachment, clearing, and live mutation by earlier finalizer.
                local log = {}
                local u1 = newproxy(true)
                collectgarbage() -- survived without __gc
                local m1 = getmetatable(u1)
                m1.__gc = function() log[#log + 1] = "old_u1" end

                local u2 = newproxy(true)
                local m2 = getmetatable(u2)
                m2.__gc = function() log[#log + 1] = "cleared_u2" end

                local u3 = newproxy(true)
                getmetatable(u3).__gc = function()
                    log[#log + 1] = "u3"
                    m2.__gc = nil
                    m1.__gc = function() log[#log + 1] = "new_u1" end
                end
                u1, u2, u3 = nil
                collectgarbage()
                assert(table.concat(log, ",") == "u3,new_u1", "got " .. table.concat(log, ","))

                -- 2. Callable table as __gc; non-callable __gc raises an error caught by pcall.
                local called_tbl = false
                local ut = newproxy(true)
                getmetatable(ut).__gc = setmetatable({}, {
                    __call = function(self, o) called_tbl = (type(o) == "userdata") end
                })
                ut = nil
                collectgarbage()
                assert(called_tbl)

                for _, bad in ipairs({ false, 42, "nope" }) do
                    local ok, err = pcall(function()
                        local ub = newproxy(true)
                        getmetatable(ub).__gc = bad
                        ub = nil
                        collectgarbage()
                    end)
                    assert(not ok and err:find("attempt to call"), "expected call error, got " .. tostring(err))
                end

                -- 3. Error inside __gc stops remaining finalizers and keeps them queued for next collectgarbage().
                local err_log = {}
                local map = setmetatable({}, { __mode = "k" })
                local p1 = newproxy(true)
                getmetatable(p1).__gc = function(o)
                    local id = map[o]
                    err_log[#err_log + 1] = id
                    if id == 2 then error("boom2") end
                end
                map[p1] = 1
                local p2 = newproxy(p1); map[p2] = 2
                local p3 = newproxy(p1); map[p3] = 3
                local batch = { p1, p2, p3 }
                p1, p2, p3 = nil
                local ok1, err1 = pcall(function()
                    batch = nil
                    collectgarbage()
                end)
                assert(not ok1 and err1:find("boom2"))
                -- Under GcStress::Full, `p1` (queued after `p2` errored) may run on the next automatic GC point
                -- before `pcall(collectgarbage)`, whereas under `Off` it stays queued until `pcall(collectgarbage)`.
                assert(err_log[1] == 3 and err_log[2] == 2, "got " .. table.concat(err_log, ","))
                local ok2 = pcall(collectgarbage)
                assert(ok2)
                assert(table.concat(err_log, ",") == "3,2,1", "got " .. table.concat(err_log, ","))

                -- 4. Reentrant collectgarbage() inside __gc runs remaining finalizers without double-firing.
                local re_log = {}
                local function make_reentrant()
                    local r1 = newproxy(true)
                    getmetatable(r1).__gc = function() re_log[#re_log + 1] = "r1" end
                    local r2 = newproxy(true)
                    getmetatable(r2).__gc = function()
                        re_log[#re_log + 1] = "r2_start"
                        collectgarbage()
                        re_log[#re_log + 1] = "r2_end"
                    end
                    return { r1, r2 }
                end
                local rbatch = make_reentrant()
                rbatch = nil
                collectgarbage()
                assert(table.concat(re_log, ",") == "r2_start,r1,r2_end",
                    "got " .. table.concat(re_log, ","))

                -- 5. Yield inside __gc (both Lua closure and direct coroutine.yield metamethod) is rejected cleanly.
                for _, direct in ipairs({ false, true }) do
                    local co = coroutine.create(function()
                        local uy = newproxy(true)
                        getmetatable(uy).__gc = direct and coroutine.yield or function() coroutine.yield(1) end
                        uy = nil
                        collectgarbage()
                    end)
                    local ok, err = coroutine.resume(co)
                    assert(not ok and err:find("attempt to yield"),
                        "direct=" .. tostring(direct) .. " err=" .. tostring(err))
                end

                return true
                "#,
            )
            .unwrap_or_else(|e| panic!("{stress:?}: {e}"));
        assert_eq!(out, vec![Value::Boolean(true)]);
    }
}

#[test]
fn hostile_infinite_loop_gc_hits_fuel_limit_and_preserves_remaining_finalizers() {
    // 1. Triggered via Lua `collectgarbage()` (hits FuelPerCall).
    let (mut lua, _) = make_lua(
        Limits::DEFAULT
            .with_fuel_per_call(25_000)
            .with_fuel_per_tick(100_000),
        KEYS_A,
    );
    lua.exec(
        "setup",
        br#"
        survived_log = {}
        local good = newproxy(true)
        getmetatable(good).__gc = function() survived_log[#survived_log + 1] = "good" end
        local evil = newproxy(true)
        getmetatable(evil).__gc = function()
            survived_log[#survived_log + 1] = "evil"
            while true do end
        end
        good, evil = nil
        "#,
    )
    .expect("setup");

    let err = lua
        .exec("trigger", b"collectgarbage()")
        .expect_err("evil finalizer must hit FuelPerCall");
    assert_eq!(err, Error::Limit(Limit::FuelPerCall));

    // VM remains consistent: `evil` ran once (not re-queued), `good` remained rooted and runs next!
    lua.begin_tick();
    let out = lua
        .exec(
            "recover",
            b"collectgarbage(); return table.concat(survived_log, ',')",
        )
        .expect("VM recovers and drains remaining finalizers");
    assert_eq!(lua.bytes(out[0]), Some(&b"evil,good"[..]));

    // 2. Triggered via host `Lua::collect()` (must ALSO respect fuel limits, never run unmetered!).
    let (mut lua2, _) = make_lua(
        Limits::DEFAULT
            .with_fuel_per_call(10_000)
            .with_fuel_per_tick(10_000),
        KEYS_A,
    );
    lua2.exec(
        "arm",
        b"local p = newproxy(true); getmetatable(p).__gc = function() while true do end end; p = nil",
    )
    .expect("arm");
    let err2 = lua2
        .collect()
        .expect_err("host Lua::collect() must bound finalizer fuel");
    assert!(
        matches!(err2, Error::Limit(Limit::FuelPerCall | Limit::FuelPerTick)),
        "expected fuel limit, got {err2:?}"
    );
    lua2.begin_tick();
    assert_eq!(
        lua2.exec("alive", b"return 2 + 2").expect("still usable"),
        vec![Value::Number(4.0)]
    );
}

#[test]
fn hostile_oom_allocating_gc_hits_memory_limit_and_recovers() {
    let (mut lua, _) = make_lua(
        Limits::DEFAULT
            .with_memory(512 << 10)
            .with_fuel_per_call(5_000_000)
            .with_fuel_per_tick(10_000_000),
        KEYS_A,
    );
    let err = lua
        .exec(
            "oom_gc",
            br#"
            hoard = {}
            local p = newproxy(true)
            getmetatable(p).__gc = function()
                local i = 1
                while true do
                    hoard[i] = string.rep("A", 1024) .. i
                    i = i + 1
                end
            end
            p = nil
            collectgarbage()
            "#,
        )
        .expect_err("OOM inside __gc must hit Limit::Memory");
    assert_eq!(err, Error::Limit(Limit::Memory));

    lua.begin_tick();
    lua.exec("clear", b"hoard = nil; collectgarbage()")
        .expect("recovers after OOM");
    assert_eq!(
        lua.exec("probe", b"return 40 + 2").expect("usable"),
        vec![Value::Number(42.0)]
    );
}

#[test]
fn lua_close_finalizes_all_live_userdata_lifo_ignores_errors_and_bounds_spawns_and_fuel() {
    let (mut lua, output) = make_lua(Limits::DEFAULT, KEYS_A);
    lua.exec(
        "setup_close",
        br#"
        close_log = {}
        local p1 = newproxy(true)
        local tt = getmetatable(p1)
        tt.__gc = function(o)
            close_log[#close_log + 1] = "p1"
            print("closing_p1")
            ___Glob = o -- resurrect
            newproxy(o) -- spawn a new finalizable proxy during close (bounded by MAX_CLOSE_PASSES)
        end
        ___Glob = { p1 }

        local err_base = newproxy(true)
        getmetatable(err_base).__gc = function(o)
            close_log[#close_log + 1] = "err"
            return o + 1 -- runtime error inside close finalizer
        end
        table.insert(___Glob, err_base)
        for i = 1, 5 do
            table.insert(___Glob, newproxy(err_base))
        end
        "#,
    )
    .expect("setup_close");

    lua.close().expect("close succeeds cleanly");
    let printed = String::from_utf8(output.lock().unwrap().clone()).unwrap();
    // Bounded at 10 close passes: p1 runs on pass 1, spawned copies run on passes 2..10.
    assert_eq!(printed.matches("closing_p1").count(), 10);

    // Inspect close_log: 6 error proxies ran FIRST (LIFO), followed by 10 p1 passes.
    let summary = lua
        .exec("inspect", b"return table.concat(close_log, ',')")
        .expect("inspect");
    let expected = [vec!["err"; 6], vec!["p1"; 10]].concat().join(",");
    assert_eq!(lua.bytes(summary[0]), Some(expected.as_bytes()));

    // Hostile infinite-loop finalizer during Lua::close hits FuelPerCall cleanly.
    let (mut hostile_lua, _) = make_lua(
        Limits::DEFAULT
            .with_fuel_per_call(10_000)
            .with_fuel_per_tick(10_000),
        KEYS_A,
    );
    hostile_lua
        .exec(
            "arm_close",
            b"hold = newproxy(true); getmetatable(hold).__gc = function() while true do end end",
        )
        .expect("arm");
    assert_eq!(hostile_lua.close(), Err(Error::Limit(Limit::FuelPerCall)));
}

#[test]
fn cross_seed_and_gc_stress_determinism() {
    // 1. Clean explicit-checkpoint program: bit-for-bit identical across hash seeds AND across
    // `GcStress::{Off, Incremental, Full}`.
    let checkpoint_script = br#"
        local out = {}
        local wk = setmetatable({}, { __mode = "k" })
        local wv = setmetatable({}, { __mode = "v" })
        local saved

        local function build_live()
            local base = newproxy(true)
            getmetatable(base).__gc = function(o)
                local info = wk[o]
                table.insert(out, string.format("%d:%s:%s", info.id, info.tag, tostring(wv[info.id] == nil)))
                if info.id == 5 then
                    saved = o
                elseif info.id == 18 then
                    collectgarbage()
                end
            end
            local live = {}
            for i = 1, 20 do
                local p = newproxy(base)
                wk[p] = { id = i, tag = "item" .. i }
                wv[i] = p
                live[i] = p
            end
            wk[base] = { id = 0, tag = "base" }
            wv[0] = base
            live[21] = base
            return live
        end
        local live = build_live()

        live = nil
        collectgarbage()
        table.insert(out, "saved=" .. tostring(saved ~= nil))
        saved = nil
        collectgarbage()
        collectgarbage()
        table.insert(out, "wk_empty=" .. tostring(next(wk) == nil))
        print(table.concat(out, "|"))
    "#;

    // 2. Error-interrupted finalizer queue: bit-for-bit identical output AND fuel across hash seeds
    // under every stress mode, and identical finalized-ID sequence (`20..0`) across all stress modes.
    let error_resume_script = br#"
        local gc_ids = {}
        local events = {}
        local wk = setmetatable({}, { __mode = "k" })
        local wv = setmetatable({}, { __mode = "v" })
        local saved

        local function build_live()
            local base = newproxy(true)
            getmetatable(base).__gc = function(o)
                local info = wk[o]
                local entry = string.format("%d:%s:%s", info.id, info.tag, tostring(wv[info.id] == nil))
                table.insert(gc_ids, entry)
                table.insert(events, entry)
                if info.id == 5 then
                    saved = o
                elseif info.id == 12 then
                    error("expected_err_12")
                elseif info.id == 18 then
                    collectgarbage()
                end
            end
            local live = {}
            for i = 1, 20 do
                local p = newproxy(base)
                wk[p] = { id = i, tag = "item" .. i }
                wv[i] = p
                live[i] = p
            end
            wk[base] = { id = 0, tag = "base" }
            wv[0] = base
            live[21] = base
            return live
        end
        local live = build_live()

        local ok1, err1 = pcall(function()
            live = nil
            collectgarbage()
        end)
        local p1_msg = "pcall1:" .. tostring(ok1) .. ":" .. tostring(err1 and err1:find("expected_err_12") ~= nil)
        table.insert(events, p1_msg)
        local ok2 = pcall(collectgarbage)
        table.insert(events, "pcall2:" .. tostring(ok2) .. ":saved=" .. tostring(saved ~= nil))
        saved = nil
        collectgarbage()
        collectgarbage()
        print("IDS=" .. table.concat(gc_ids, "|"))
        print("EVENTS=" .. table.concat(events, "|"))
        print("WK_EMPTY=" .. tostring(next(wk) == nil))
    "#;

    let run = |script: &[u8], keys: Keys, stress: GcStress| -> (Vec<u8>, u64) {
        let limits = Limits::DEFAULT
            .with_fuel_per_call(20_000_000)
            .with_fuel_per_tick(20_000_000);
        let (mut lua, output) = make_lua(limits, keys);
        lua.set_gc_stress(stress);
        lua.exec("det", script).expect("runs cleanly");
        let spent = limits.fuel_per_tick - lua.tick_fuel_left();
        let bytes = output.lock().unwrap().clone();
        (bytes, spent)
    };

    // Checkpoint script: identical across seeds (output + fuel) AND identical across all stress modes.
    let (cp_a_off, cp_fuel_a_off) = run(checkpoint_script, KEYS_A, GcStress::Off);
    let (cp_b_off, cp_fuel_b_off) = run(checkpoint_script, KEYS_B, GcStress::Off);
    assert_eq!(cp_a_off, cp_b_off, "checkpoint seed A vs B output (Off)");
    assert_eq!(
        cp_fuel_a_off, cp_fuel_b_off,
        "checkpoint seed A vs B fuel (Off)"
    );

    for stress in [GcStress::Incremental, GcStress::Full] {
        let (out_a, fuel_a) = run(checkpoint_script, KEYS_A, stress);
        let (out_b, fuel_b) = run(checkpoint_script, KEYS_B, stress);
        assert_eq!(out_a, out_b, "checkpoint seed A vs B output ({stress:?})");
        assert_eq!(fuel_a, fuel_b, "checkpoint seed A vs B fuel ({stress:?})");
        assert_eq!(
            cp_a_off, out_a,
            "checkpoint Off vs {stress:?} output must match bit-for-bit"
        );
    }

    // Error-resume script: identical across seeds (output + fuel) under every stress mode,
    // and identical finalized-ID sequence (`IDS=...`) and `WK_EMPTY=true` across all stress modes.
    let first_line = |bytes: &[u8]| bytes.split(|&b| b == b'\n').next().unwrap().to_vec();
    let (err_a_off, err_fuel_a_off) = run(error_resume_script, KEYS_A, GcStress::Off);
    let (err_b_off, err_fuel_b_off) = run(error_resume_script, KEYS_B, GcStress::Off);
    assert_eq!(
        err_a_off, err_b_off,
        "error-resume seed A vs B output (Off)"
    );
    assert_eq!(
        err_fuel_a_off, err_fuel_b_off,
        "error-resume seed A vs B fuel (Off)"
    );
    let ids_off = first_line(&err_a_off);
    assert!(err_a_off.ends_with(b"WK_EMPTY=true\n"));

    for stress in [GcStress::Incremental, GcStress::Full] {
        let (out_a, fuel_a) = run(error_resume_script, KEYS_A, stress);
        let (out_b, fuel_b) = run(error_resume_script, KEYS_B, stress);
        assert_eq!(out_a, out_b, "error-resume seed A vs B output ({stress:?})");
        assert_eq!(fuel_a, fuel_b, "error-resume seed A vs B fuel ({stress:?})");
        assert_eq!(
            ids_off,
            first_line(&out_a),
            "finalized ID order must match across Off vs {stress:?}"
        );
        assert!(out_a.ends_with(b"WK_EMPTY=true\n"));
    }
}

#[test]
fn string_buffer_and_gc_finalizers_memory_accounting_and_incremental_stress() {
    let script = br#"
        local buffer = require("string.buffer")

        -- 1. `newproxy(string.buffer)` MUST be rejected (`proxy_meta == false`), even though
        -- `string.buffer` has a protected metatable (`__metatable == "buffer"`).
        local sample_buf = buffer.new(64)
        assert(getmetatable(sample_buf) == "buffer")
        local ok_np, err_np = pcall(function() return newproxy(sample_buf) end)
        assert(not ok_np and err_np:find("boolean or proxy expected", 1, true),
            "newproxy(string.buffer) must fail, got: " .. tostring(err_np))
        sample_buf:free()
        sample_buf = nil

        -- 2. Interleave `string.buffer` userdata (growing, shrinking via `:free()`, COW `:set()`,
        --    and dict/metatable options) with finalizable `newproxy` userdata across GC cycles.
        local fin_out = buffer.new()
        local ids = setmetatable({}, { __mode = "k" })
        local bufs = setmetatable({}, { __mode = "k" })

        local function build_round(round)
            local base = newproxy(true)
            getmetatable(base).__gc = function(o)
                local id = ids[o]
                local b = bufs[o]
                if id ~= nil then
                    -- Mutate, grow, encode, and free a `string.buffer` from inside `__gc`!
                    fin_out:putf("%d:%d:%s|", round, id, b and tostring(b) or "-")
                    local tmp = buffer.new(256)
                    tmp:put(string.rep("z", 1024))
                    local enc = buffer.encode({ r = round, id = id, s = tostring(tmp):sub(1, 4) })
                    local dec = buffer.decode(enc)
                    assert(dec.r == round and dec.id == id and dec.s == "zzzz")
                    tmp:free()
                    if b then b:free() end
                end
            end

            local dict = { "alpha", "beta", "gamma" }
            local hold = { base }
            for i = 1, 24 do
                local b = buffer.new(128, { dict = dict })
                b:put(string.rep("A", 512 + i * 32))
                if i % 3 == 0 then
                    b:free()
                    b:set("cow_" .. round .. "_" .. i)
                elseif i % 3 == 1 then
                    local raw = b:get(4)
                    assert(raw == "AAAA")
                end
                local p = newproxy(base)
                ids[p] = i
                bufs[p] = b
                hold[#hold + 1] = p
                -- Interleave unreferenced buffers that must be swept cleanly (without `__gc`).
                local ephem = buffer.new(512)
                ephem:put(string.rep("B", 2048))
                if i % 2 == 0 then
                    ephem:free()
                end
            end
            return hold
        end

        for r = 1, 5 do
            local hold = build_round(r)
            hold = nil
            collectgarbage()
            collectgarbage()
        end
        assert(next(ids) == nil, "weak-key ids cleared after 2nd collect")
        assert(next(bufs) == nil, "weak-key bufs cleared after 2nd collect")

        -- 3. Live `string.buffer` + live finalizable proxy kept until `Lua::close()`.
        close_buf = buffer.new(128)
        close_buf:put("before_close:")
        close_proxy = newproxy(true)
        getmetatable(close_proxy).__gc = function()
            -- Grow and shrink `close_buf` during `Lua::close()` and trigger incremental GC churn.
            close_buf:put(string.rep("C", 4096))
            local pad = {}
            for i = 1, 300 do pad[i] = buffer.new(64):put("p" .. i) end
            assert(#close_buf == 13 + 4096)
            close_buf:free()
            close_buf:put("closed_ok")
        end

        return tostring(fin_out)
    "#;

    let run = |keys: Keys, stress: GcStress| -> (Vec<u8>, usize, usize) {
        let limits = Limits::DEFAULT
            .with_fuel_per_call(40_000_000)
            .with_fuel_per_tick(80_000_000);
        let (mut lua, _) = make_lua(limits, keys);
        lua.set_gc_stress(stress);

        // Baseline memory after warming `string.buffer` require + clean collection.
        lua.exec("warm", b"local _ = require('string.buffer')")
            .expect("warm");
        lua.collect().expect("warm collect");
        let base_mem = lua.memory();

        let res = lua
            .exec("buf_gc", script)
            .unwrap_or_else(|e| panic!("{stress:?}: {e}"));
        let digest = lua.bytes(res[0]).expect("string result").to_vec();

        // Exercise `Lua::close()` with live `string.buffer`s and incremental GC churn inside `__gc`.
        lua.close()
            .unwrap_or_else(|e| panic!("close {stress:?}: {e}"));
        let closed = lua
            .exec(
                "check_close",
                b"local s = tostring(close_buf); close_buf = nil; close_proxy = nil; return s",
            )
            .expect("check_close");
        assert_eq!(lua.bytes(closed[0]), Some(&b"closed_ok"[..]));

        lua.collect().expect("final collect 1");
        lua.collect().expect("final collect 2");
        let after_mem = lua.memory();
        (digest, base_mem, after_mem)
    };

    let (digest_off_a, base_off, after_off) = run(KEYS_A, GcStress::Off);
    let (digest_off_b, _, _) = run(KEYS_B, GcStress::Off);
    assert_eq!(digest_off_a, digest_off_b, "seed determinism (Off)");
    // Memory after dropping all buffers/proxies must return near baseline (no buffer byte leak or underflow).
    assert!(
        after_off <= base_off + 64 * 1024,
        "memory leaked after string.buffer + __gc churn (Off): base={base_off}, after={after_off}"
    );

    for stress in [GcStress::Incremental, GcStress::Full] {
        let (digest_a, base_mem, after_mem) = run(KEYS_A, stress);
        let (digest_b, _, _) = run(KEYS_B, stress);
        assert_eq!(digest_a, digest_b, "seed determinism ({stress:?})");
        assert_eq!(
            digest_off_a, digest_a,
            "string.buffer + __gc output must match across Off vs {stress:?}"
        );
        assert!(
            after_mem <= base_mem + 64 * 1024,
            "memory leaked after string.buffer + __gc churn ({stress:?}): base={base_mem}, after={after_mem}"
        );
    }
}
