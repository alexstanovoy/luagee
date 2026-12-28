use luagee::{Error, GcStress, Keys, Limit, Limits, Lua, Value};
use std::sync::{Arc, Mutex};

fn run(observe: bool) -> (Vec<Value>, u64, Vec<Vec<u8>>) {
    let limits = Limits::DEFAULT;
    let mut lua = Lua::new(
        limits,
        Keys {
            hash: [17, 19],
            random: 23,
        },
    )
    .unwrap();
    let table = lua.globals();
    let seen = Arc::new(Mutex::new(Vec::new()));
    if observe {
        let capture = seen.clone();
        lua.vm()
            .observe_missing_reads(
                &[table],
                Some(Arc::new(move |_, name| {
                    capture.lock().unwrap().push(name.to_vec())
                })),
            )
            .unwrap();
    }
    let script=lua.load("=observation",br#"
 assert(getmetatable(_G)==nil)
 local writes={}
 setmetatable(_G,{__index=function(t,k) if k=='Lazy' then return 42 end end,__newindex=function(t,k,v) writes[k]=v end})
 assert(getmetatable(_G).__index)
 Assigned=17;assert(writes.Assigned==17 and rawget(_G,'Assigned')==nil)
 assert(Lazy==42 and Missing==nil and rawget(_G,'RawMissing')==nil)
 local count=0;for k,v in pairs(_G) do count=count+1 end
 local s=0;for i=1,100 do if Miss==nil then s=s+1 end end
 return s,writes.Assigned,Lazy,count
 "#).unwrap();
    lua.begin_tick();
    let result = lua.call(script, &[]).unwrap();
    let fuel = limits.fuel_per_tick - lua.tick_fuel_left();
    let names = seen.lock().unwrap().clone();
    (result, fuel, names)
}
#[test]
fn missing_read_observation_preserves_metatables_results_and_exact_fuel() {
    let plain = run(false);
    let observed = run(true);
    assert_eq!(plain.0, observed.0);
    assert_eq!(plain.1, observed.1);
    assert!(plain.2.is_empty());
    for name in [b"Assigned".as_slice(), b"Missing", b"RawMissing", b"Miss"] {
        assert!(observed.2.iter().any(|x| x == name));
    }
    assert!(!observed.2.iter().any(|x| x == b"Lazy"));
}

#[test]
fn missing_read_registration_is_bounded_and_validates_table_ownership() {
    let keys = Keys {
        hash: [17, 19],
        random: 23,
    };
    let mut lua = Lua::new(Limits::DEFAULT, keys).unwrap();
    let other = Lua::new(Limits::DEFAULT, keys).unwrap();
    let own = lua.globals();
    assert!(
        lua.vm()
            .observe_missing_reads(&[own; 17], Some(Arc::new(|_, _| {})))
            .is_err()
    );
    assert!(
        lua.vm()
            .observe_missing_reads(&[other.globals()], Some(Arc::new(|_, _| {})))
            .is_err()
    );
    lua.vm()
        .observe_missing_reads(&[own], Some(Arc::new(|_, _| {})))
        .unwrap();
    lua.vm().observe_missing_reads(&[], None).unwrap();
    lua.exec(
        "=removed",
        b"assert(getmetatable(_G)==nil and Missing==nil)",
    )
    .unwrap();
}

#[test]
fn gsub_observes_replacement_table_misses() {
    let mut lua = Lua::new(
        Limits::DEFAULT,
        Keys {
            hash: [17, 19],
            random: 23,
        },
    )
    .unwrap();
    let table = lua.globals();
    let names = Arc::new(Mutex::new(Vec::new()));
    let observed = Arc::clone(&names);
    lua.vm()
        .observe_missing_reads(
            &[table],
            Some(Arc::new(move |_, key| {
                observed.lock().unwrap().push(key.to_vec());
            })),
        )
        .unwrap();

    lua.exec(
        "=observed_gsub",
        br#"
        local replacement = _G
        assert(string.gsub("PlainMissing", "%w+", replacement) == "PlainMissing")
        setmetatable(replacement, {__index = function(_, key)
            if key == "Found" then return "value" end
            return coroutine.yield(key)
        end})
        assert(string.gsub("Found", "%w+", replacement) == "value")
        local thread = coroutine.create(function()
            return string.gsub("YieldMissing", "%w+", replacement)
        end)
        local ok, key = coroutine.resume(thread)
        assert(ok and key == "YieldMissing")
        ok, key = coroutine.resume(thread)
        assert(ok and key == "YieldMissing")
        setmetatable(replacement, {__index = function() error("lookup failed") end})
        assert(not pcall(string.gsub, "ErrorMissing", "%w+", replacement))
        "#,
    )
    .unwrap();
    assert_eq!(
        *names.lock().unwrap(),
        [
            b"PlainMissing".to_vec(),
            b"YieldMissing".to_vec(),
            b"ErrorMissing".to_vec(),
        ]
    );
}

#[test]
fn coroutine_lookup_fuel_failure_reports_the_pending_missing_read() {
    for stress in [GcStress::Off, GcStress::Full, GcStress::Incremental] {
        let mut lua = Lua::new(
            Limits::DEFAULT,
            Keys {
                hash: [17, 19],
                random: 23,
            },
        )
        .unwrap();
        lua.set_gc_stress(stress);
        let entries = lua
            .exec(
                "=lookup_fuel",
                br#"
                local function stall()
                    local sum = 0
                    for i = 1, 20000 do sum = sum + i end
                    return sum
                end
                setmetatable(_G, {__index = stall})
                local function main_lookup() return MainMissing end
                local function coroutine_lookup()
                    local thread = coroutine.create(function() return CoroutineMissing end)
                    return coroutine.resume(thread)
                end
                return main_lookup, coroutine_lookup
                "#,
            )
            .unwrap();
        for &entry in &entries {
            lua.pin(entry).unwrap();
        }
        let seen = Arc::new(Mutex::new(Vec::new()));
        let capture = Arc::clone(&seen);
        let globals = lua.globals();
        lua.vm()
            .observe_missing_reads(
                &[globals],
                Some(Arc::new(move |_, key| {
                    capture.lock().unwrap().push(key.to_vec());
                })),
            )
            .unwrap();
        for entry in entries {
            let (result, _) = lua.call_with_budget(entry, &[], 20_000, Limit::FuelPerCall, false);
            assert!(matches!(result, Err(Error::Limit(Limit::FuelPerCall))));
        }
        assert_eq!(
            *seen.lock().unwrap(),
            [b"MainMissing".to_vec(), b"CoroutineMissing".to_vec()],
            "failed lookups under {stress:?}"
        );
    }
}

#[test]
fn failed_lookup_continuations_report_a_miss_on_dispatch_and_unwind() {
    for stress in [GcStress::Off, GcStress::Full, GcStress::Incremental] {
        let wide_limits = Limits::DEFAULT
            .with_call_depth(80)
            .with_fuel_per_call(10_000_000)
            .with_fuel_per_tick(10_000_000);
        let tight_limits = wide_limits.with_call_depth(8);
        let mut lua = Lua::new(
            wide_limits,
            Keys {
                hash: [17, 19],
                random: 23,
            },
        )
        .unwrap();
        lua.set_gc_stress(stress);
        let globals = lua.globals();
        let reads = Arc::new(Mutex::new(Vec::new()));
        let capture = Arc::clone(&reads);
        lua.vm()
            .observe_missing_reads(
                &[globals],
                Some(Arc::new(move |_, key| {
                    capture.lock().unwrap().push(key.to_vec());
                })),
            )
            .unwrap();
        // Prepare a coroutine whose 72 continuation slots (pcall + 71 tail table.foreachi) are filled
        // under call_depth=80, then pause right before the watched global lookup so lowering call_depth
        // to 8 (max_conts = 8 + 64 = 72) causes push_cont itself to fail on Lua/Resumable/Native dispatch.
        let prep = lua
            .exec(
                "=lookup_prep",
                br#"
                return function(which, handler)
                    setmetatable(_G, {__index = handler})
                    local one, remaining = {true}, 71
                    local function descend()
                        if remaining == 0 then
                            coroutine.yield("ready")
                            if which == 1 then return LuaBlocked
                            elseif which == 2 then return BuiltinBlocked
                            else return NativeBlocked end
                        end
                        remaining = remaining - 1
                        return table.foreachi(one, descend)
                    end
                    return coroutine.create(function() return pcall(descend) end)
                end
                "#,
            )
            .unwrap_or_else(|error| panic!("lookup prep under {stress:?}: {error}"))[0];
        lua.pin(prep).unwrap();
        let handlers = lua
            .exec(
                "=lookup_handlers",
                br#"return function() error("handler ran") end, tostring, coroutine.yield"#,
            )
            .unwrap();
        for &h in &handlers {
            lua.pin(h).unwrap();
        }
        let resume = lua
            .exec("=lookup_resume", br#"return coroutine.resume"#)
            .unwrap()[0];
        lua.pin(resume).unwrap();
        for (idx, handler) in handlers.into_iter().enumerate() {
            lua.set_limits(wide_limits).unwrap();
            let thread = lua
                .call(prep, &[Value::Number((idx + 1) as f64), handler])
                .unwrap()[0];
            lua.pin(thread).unwrap();
            let yielded = lua.call(resume, &[thread]).unwrap();
            assert_eq!(yielded[0], Value::Boolean(true));
            lua.set_limits(tight_limits).unwrap();
            let results = lua.call(resume, &[thread]).unwrap();
            assert_eq!(results[0], Value::Boolean(true));
            assert_eq!(results[results.len() - 2], Value::Boolean(false));
            let err_bytes = lua.bytes(*results.last().unwrap()).unwrap();
            assert!(
                String::from_utf8_lossy(err_bytes).contains("stack overflow"),
                "expected stack overflow under {stress:?}, got {}",
                String::from_utf8_lossy(err_bytes)
            );
        }
        lua.set_limits(tight_limits).unwrap();
        lua.exec(
            "=lookup_unwind",
            br#"
            setmetatable(_G, {__index = setmetatable({}, {__index = function(_, key)
                coroutine.yield(key)
                error("lookup failed", 0)
            end})})
            local thread = coroutine.create(function() return Uncaught end)
            local ok, value = coroutine.resume(thread)
            assert(ok and value == "Uncaught")
            ok, value = coroutine.resume(thread)
            assert(not ok and value == "lookup failed")
            "#,
        )
        .unwrap_or_else(|error| panic!("lookup unwind under {stress:?}: {error}"));
        assert_eq!(
            *reads.lock().unwrap(),
            ["LuaBlocked", "BuiltinBlocked", "NativeBlocked", "Uncaught"]
                .map(|key| key.as_bytes().to_vec()),
            "lookup notifications under {stress:?}"
        );
    }
}

#[test]
fn observed_weak_namespace_collected_during_index_metamethod_does_not_panic() {
    let mut lua = Lua::new(
        Limits::DEFAULT
            .with_fuel_per_call(50_000_000)
            .with_fuel_per_tick(100_000_000),
        Keys {
            hash: [17, 19],
            random: 23,
        },
    )
    .unwrap();
    let watched = lua
        .exec(
            "=setup",
            br#"
            holder = {}
            local mt = {}
            holder.obj = setmetatable({}, mt)
            mt.__index = setmetatable({}, { __index = function(t, k)
                mt.__index = nil
                t = nil
                for i = 1, 3 do collectgarbage() end
                return nil
            end })
            return mt.__index
            "#,
        )
        .unwrap()[0];
    let Value::Table(watched_id) = watched else {
        panic!("expected watched table");
    };
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    lua.vm()
        .observe_missing_reads(
            &[watched_id],
            Some(Arc::new(move |table, key| {
                sink.lock().unwrap().push((table, key.to_vec()));
            })),
        )
        .unwrap();

    let out = lua
        .exec("=read", b"return holder.obj.missing")
        .expect("missing read after collecting watched namespace must not panic");
    assert_eq!(out, vec![Value::Nil]);
    assert_eq!(
        *seen.lock().unwrap(),
        vec![(watched_id, b"missing".to_vec())]
    );
}

#[test]
fn observed_dead_table_does_not_alias_reused_slot_after_65536_wraps() {
    let mut lua = Lua::new(
        Limits::DEFAULT
            .with_fuel_per_call(u64::MAX / 4)
            .with_fuel_per_tick(u64::MAX / 2),
        Keys {
            hash: [17, 19],
            random: 23,
        },
    )
    .unwrap();
    let setup = lua
        .exec(
            "=make_dead",
            b"collectgarbage() collectgarbage() local t = {} dead_ptr = string.format('%p', t) return t",
        )
        .unwrap();
    let Value::Table(dead_id) = setup[0] else {
        panic!("expected table");
    };
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    lua.vm()
        .observe_missing_reads(
            &[dead_id],
            Some(Arc::new(move |table, key| {
                sink.lock().unwrap().push((table, key.to_vec()));
            })),
        )
        .unwrap();

    // Collect `dead` and recycle its arena slot past 65,536 generations until a fresh table wraps
    // onto the exact same truncated `(index, gen16)` identity, then probe missing fields on it.
    let out = lua
        .exec(
            "=wrap_tables",
            br#"
        local fmt, gc = string.format, collectgarbage
        gc()
        gc()
        local wrapped = false
        for i = 1, 70000 do
            do
                local t = {}
                if i > 65000 and fmt("%p", t) == dead_ptr then
                    local _ = t.probe_missing
                    local _ = rawget(t, "probe_raw")
                    wrapped = true
                    break
                end
            end
            gc()
        end
        assert(wrapped, "expected fresh table to wrap onto dead table's 16-bit handle identity")
        return true
        "#,
        )
        .unwrap();
    assert_eq!(out, vec![Value::Boolean(true)]);
    assert!(
        seen.lock().unwrap().is_empty(),
        "dead watched table aliased a freshly allocated table after 65536 reuses: {:?}",
        *seen.lock().unwrap()
    );
}
