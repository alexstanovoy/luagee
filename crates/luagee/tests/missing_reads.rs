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
        let mut lua = Lua::new(
            Limits::DEFAULT
                .with_call_depth(8)
                .with_fuel_per_call(10_000_000)
                .with_fuel_per_tick(10_000_000),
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
        lua.exec(
            "=lookup_unwind",
            br#"
            local function at_limit(read, handler)
                setmetatable(_G, {__index = handler})
                -- Fill the 8 + 64 continuation slots while keeping Lua and protected-call depth shallow.
                local one, remaining = {true}, 71
                local function descend()
                    if remaining == 0 then return read() end
                    remaining = remaining - 1
                    return table.foreachi(one, descend)
                end
                local thread = coroutine.create(function() return pcall(descend) end)
                local results = {coroutine.resume(thread)}
                assert(results[1] and results[#results - 1] == false)
                assert(results[#results]:find("stack overflow", 1, true))
            end
            at_limit(function() return LuaBlocked end, function() error("handler ran") end)
            at_limit(function() return BuiltinBlocked end, tostring)
            at_limit(function() return NativeBlocked end, coroutine.yield)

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
