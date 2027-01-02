use std::borrow::Cow;
use std::sync::Arc;

use luagee::{
    Error, GcStress, Keys, Limit, Limits, Loader, Lua, ModuleName, ModuleSource, ResumeOutcome,
    Value,
};

const KEYS: Keys = Keys {
    hash: [17, 19],
    random: 23,
};

fn ample_limits() -> Limits {
    Limits::DEFAULT
        .with_fuel_per_call(10_000_000)
        .with_fuel_per_tick(10_000_000)
}

fn total_profile_fuel(entries: &[(String, u32, u32, u64)]) -> u64 {
    entries.iter().map(|&(_, _, _, fuel)| fuel).sum()
}

fn assert_sorted(entries: &[(String, u32, u32, u64)]) {
    for pair in entries.windows(2) {
        let (sa, la, ea, fa) = &pair[0];
        let (sb, lb, eb, fb) = &pair[1];
        assert!(
            (*fa > *fb) || (*fa == *fb && (sa, la, ea) < (sb, lb, eb)),
            "profile entries not deterministically sorted: {:?} before {:?}",
            pair[0],
            pair[1]
        );
    }
    for entry in entries {
        assert!(entry.3 > 0, "zero-fuel entry should be omitted: {entry:?}");
    }
}

fn fuel_of(entries: &[(String, u32, u32, u64)], source: &str, line: u32, last_line: u32) -> u64 {
    entries
        .iter()
        .find(|(s, l, e, _)| s == source && *l == line && *e == last_line)
        .map_or(0, |&(_, _, _, fuel)| fuel)
}

#[test]
fn straight_line_loops_and_recursion_sum_matches_total_fuel() {
    let script = br#"
local function sum_loop(n)
    local s = 0
    for i = 1, n do
        s = s + i
    end
    return s
end

local function fib(n)
    if n < 2 then return n end
    return fib(n - 1) + fib(n - 2)
end

local function tail_sum(n, acc)
    if n == 0 then return acc end
    return tail_sum(n - 1, acc + n)
end

local a = 1 + 2 * 3
return a + sum_loop(200) + fib(12) + tail_sum(150, 0)
"#;

    let mut profiles = Vec::new();
    for stress in [GcStress::Off, GcStress::Incremental] {
        let mut lua = Lua::new(ample_limits(), KEYS).unwrap();
        lua.set_gc_stress(stress);
        let chunk = lua.load("math_work", script).unwrap();
        assert!(
            lua.vm_ref().fuel_by_function().is_empty(),
            "loading outside script fuel must not record profile entries"
        );
        lua.begin_tick();
        let before = lua.tick_fuel_left();
        let out = lua.call(chunk, &[]).unwrap();
        let spent = before - lua.tick_fuel_left();
        assert_eq!(out, vec![Value::Number((7 + 20100 + 144 + 11325) as f64)]);

        let profile = lua.vm_ref().fuel_by_function();
        assert_sorted(&profile);
        assert_eq!(
            total_profile_fuel(&profile),
            spent,
            "sum of per-function fuel must equal total executed fuel under {stress:?}: {profile:?}"
        );
        assert!(fuel_of(&profile, "math_work", 0, 22) > 0);
        assert!(fuel_of(&profile, "math_work", 2, 8) > 0);
        assert!(fuel_of(&profile, "math_work", 10, 13) > 0);
        assert!(fuel_of(&profile, "math_work", 15, 18) > 0);
        profiles.push(profile);
    }
    assert_eq!(
        profiles[0], profiles[1],
        "hot-loop and slow-loop profiling must match identically"
    );
}

#[test]
fn closures_and_multiple_instances_aggregate_by_definition_span() {
    let script = br#"
local function unused_helper(x)
    return x * 999
end

local function make_adder(base)
    local a, b, c, d, e, f, g, h, i = 1, 2, 3, 4, 5, 6, 7, 8, base
    return function(delta)
        i = i + delta
        return a + b + c + d + e + f + g + h + i
    end
end

local f1 = make_adder(10)
local f2 = make_adder(100)
local total = 0
for k = 1, 20 do
    total = total + f1(k) + f2(k)
end
return total
"#;

    let mut lua = Lua::new(ample_limits(), KEYS).unwrap();
    let chunk = lua.load("closures", script).unwrap();
    lua.begin_tick();
    let before = lua.tick_fuel_left();
    let _ = lua.call(chunk, &[]).unwrap();
    let spent = before - lua.tick_fuel_left();

    let profile = lua.vm_ref().fuel_by_function();
    assert_sorted(&profile);
    assert_eq!(total_profile_fuel(&profile), spent);
    assert_eq!(
        fuel_of(&profile, "closures", 2, 4),
        0,
        "unused function must not appear"
    );
    assert!(fuel_of(&profile, "closures", 6, 12) > 0);
    assert!(fuel_of(&profile, "closures", 8, 11) > 0);
    assert_eq!(
        profile
            .iter()
            .filter(|(s, l, e, _)| s == "closures" && *l == 8 && *e == 11)
            .count(),
        1,
        "multiple closure instances must aggregate into one span entry"
    );
}

#[test]
fn pcall_xpcall_and_error_handlers_attribute_all_fuel() {
    let script = br#"
local function ok_fn(n)
    local s = 0
    for i = 1, n do s = s + i end
    return s
end

local function boom_fn()
    local pad = string.rep("x", 120)
    error("boom:" .. pad)
end

local function lua_handler(err)
    local tb = debug.traceback(tostring(err), 2)
    return #tb
end

local function bad_handler()
    error("handler_failed")
end

local ok1, v1 = pcall(ok_fn, 50)
assert(ok1 and v1 == 1275)
local ok2, e2 = pcall(boom_fn)
assert(not ok2 and string.find(e2, "boom:", 1, true))
local ok3, n3 = xpcall(boom_fn, lua_handler)
assert(not ok3 and n3 > 120)
local ok4, tb4 = xpcall(boom_fn, debug.traceback)
assert(not ok4 and string.find(tb4, "stack traceback:", 1, true))
local ok5, e5 = xpcall(boom_fn, bad_handler)
assert(not ok5 and e5 == "error in error handling")
return true
"#;

    let mut profiles = Vec::new();
    for stress in [GcStress::Off, GcStress::Incremental] {
        let mut lua = Lua::new(ample_limits(), KEYS).unwrap();
        lua.set_gc_stress(stress);
        let chunk = lua.load("protected", script).unwrap();
        lua.begin_tick();
        let before = lua.tick_fuel_left();
        let out = lua.call(chunk, &[]).unwrap();
        let spent = before - lua.tick_fuel_left();
        assert_eq!(out, vec![Value::Boolean(true)]);

        let profile = lua.vm_ref().fuel_by_function();
        assert_sorted(&profile);
        assert_eq!(
            total_profile_fuel(&profile),
            spent,
            "pcall/xpcall profile mismatch under {stress:?}: {profile:?}"
        );
        assert!(fuel_of(&profile, "protected", 2, 6) > 0);
        assert!(fuel_of(&profile, "protected", 8, 11) > 0);
        assert!(fuel_of(&profile, "protected", 13, 16) > 0);
        assert!(fuel_of(&profile, "protected", 18, 20) > 0);
        profiles.push(profile);
    }
    assert_eq!(profiles[0], profiles[1]);
}

#[test]
fn coroutines_yield_resume_and_wrap_attribute_fuel_per_function() {
    let script = br#"
local function inner_step(x)
    local s = 0
    for i = 1, 10 do s = s + x + i end
    return s
end

local function coro_body(a, b, c, d, e, f, g, h, i, j)
    local sum = a + b + c + d + e + f + g + h + i + j
    local ok, v = pcall(function()
        local y = coroutine.yield(inner_step(sum), 1, 2, 3, 4, 5, 6, 7, 8, 9)
        return inner_step(y)
    end)
    assert(ok)
    return v + 1
end

local co = coroutine.create(coro_body)
local ok1, r1 = coroutine.resume(co, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10)
assert(ok1 and r1 == 605)
local ok2, r2 = coroutine.resume(co, 5)
assert(ok2 and r2 == 106)

local wrapped = coroutine.wrap(function(n)
    for k = 1, n do
        coroutine.yield(k * k)
    end
    return 99
end)
assert(wrapped(3) == 1)
assert(wrapped() == 4)
assert(wrapped() == 9)
assert(wrapped() == 99)
return true
"#;

    let mut profiles = Vec::new();
    for stress in [GcStress::Off, GcStress::Incremental] {
        let mut lua = Lua::new(ample_limits(), KEYS).unwrap();
        lua.set_gc_stress(stress);
        let chunk = lua.load("coros", script).unwrap();
        lua.begin_tick();
        let before = lua.tick_fuel_left();
        let out = lua.call(chunk, &[]).unwrap();
        let spent = before - lua.tick_fuel_left();
        assert_eq!(out, vec![Value::Boolean(true)]);

        let profile = lua.vm_ref().fuel_by_function();
        assert_sorted(&profile);
        assert_eq!(
            total_profile_fuel(&profile),
            spent,
            "coroutine profile mismatch under {stress:?}: {profile:?}"
        );
        assert!(fuel_of(&profile, "coros", 2, 6) > 0);
        assert!(fuel_of(&profile, "coros", 8, 16) > 0);
        assert!(fuel_of(&profile, "coros", 24, 29) > 0);
        profiles.push(profile);
    }
    assert_eq!(profiles[0], profiles[1]);

    // Host-driven coroutine resume across yields and completion.
    let mut lua = Lua::new(ample_limits(), KEYS).unwrap();
    let coro_fn = lua
        .load(
            "host_coro",
            br#"
local a, b = ...
local c = coroutine.yield(a + b)
return c * 2
"#,
        )
        .unwrap();
    let thread = lua.create_thread(coro_fn).unwrap();
    lua.begin_tick();
    let before = lua.tick_fuel_left();
    let (r1, s1) = lua.resume_thread(thread, None, &[Value::Number(3.0), Value::Number(4.0)]);
    assert!(matches!(r1, Ok(ResumeOutcome::Yielded(v)) if v == [Value::Number(7.0)]));
    let (r2, s2) = lua.resume_thread(thread, None, &[Value::Number(21.0)]);
    assert!(matches!(r2, Ok(ResumeOutcome::Returned(v)) if v == [Value::Number(42.0)]));
    let spent = before - lua.tick_fuel_left();
    assert_eq!(spent, s1 + s2);
    let profile = lua.vm_ref().fuel_by_function();
    assert_sorted(&profile);
    assert_eq!(total_profile_fuel(&profile), spent);
    assert_eq!(fuel_of(&profile, "host_coro", 0, 5), spent);
}

#[test]
fn mid_call_fuel_limit_and_uncaught_runtime_error_preserve_exact_fuel() {
    let loop_script = br#"
local function step(x)
    return x * 3 + 1
end
local s = 0
for i = 1, 1000000 do
    s = s + step(i)
end
return s
"#;

    for stress in [GcStress::Off, GcStress::Incremental] {
        for budget in [1u64, 2, 10, 35, 100, 500, 2500] {
            let limits = Limits::DEFAULT
                .with_fuel_per_call(budget)
                .with_fuel_per_tick(budget);
            let mut lua = Lua::new(limits, KEYS).unwrap();
            lua.set_gc_stress(stress);
            let chunk = lua.load("fuel_stop", loop_script).unwrap();
            lua.begin_tick();
            let before = lua.tick_fuel_left();
            let err = lua.call(chunk, &[]).unwrap_err();
            let spent = before - lua.tick_fuel_left();
            assert!(
                matches!(err, Error::Limit(Limit::FuelPerCall)),
                "budget={budget} stress={stress:?}: {err:?}"
            );
            assert_eq!(spent, budget);
            let profile = lua.vm_ref().fuel_by_function();
            assert_sorted(&profile);
            assert_eq!(
                total_profile_fuel(&profile),
                spent,
                "budget={budget} stress={stress:?}: {profile:?}"
            );
        }
    }

    // Mid-call fuel exhaustion inside a dynamic stdlib pattern search.
    let pat_script = br#"
local s = string.rep("a", 500) .. "b"
local function search(str)
    return string.find(str, "a*a*a*a*c")
end
return search(s)
"#;
    let limits = Limits::DEFAULT
        .with_fuel_per_call(120)
        .with_fuel_per_tick(120);
    let mut lua = Lua::new(limits, KEYS).unwrap();
    let chunk = lua.load("pat_stop", pat_script).unwrap();
    lua.begin_tick();
    let before = lua.tick_fuel_left();
    let err = lua.call(chunk, &[]).unwrap_err();
    let spent = before - lua.tick_fuel_left();
    assert!(matches!(err, Error::Limit(Limit::FuelPerCall)));
    let profile = lua.vm_ref().fuel_by_function();
    assert_sorted(&profile);
    assert_eq!(total_profile_fuel(&profile), spent);

    // Mid-call uncaught runtime error with a long error message (includes export fuel).
    let err_script = br#"
local function fail_hard()
    local sum = 0
    for i = 1, 25 do sum = sum + i end
    error(string.rep("E", 400) .. tostring(sum))
end
fail_hard()
"#;
    let mut lua = Lua::new(ample_limits(), KEYS).unwrap();
    let chunk = lua.load("err_stop", err_script).unwrap();
    lua.begin_tick();
    let before = lua.tick_fuel_left();
    let err = lua.call(chunk, &[]).unwrap_err();
    let spent = before - lua.tick_fuel_left();
    assert!(matches!(err, Error::Runtime { .. }));
    let profile = lua.vm_ref().fuel_by_function();
    assert_sorted(&profile);
    assert_eq!(total_profile_fuel(&profile), spent);
    assert!(fuel_of(&profile, "err_stop", 2, 6) > 0);
}

#[test]
fn host_callbacks_reentering_lua_and_dynamic_ops_attribute_exact_fuel() {
    let mut profiles = Vec::new();
    for stress in [GcStress::Off, GcStress::Incremental, GcStress::Full] {
        let mut lua = Lua::new(ample_limits(), KEYS).unwrap();
        lua.set_gc_stress(stress);

        let bridge = lua
            .function(
                "bridge",
                Arc::new(|vm, args| {
                    let cb = vm.arg(args, 0);
                    let x = vm.arg(args, 1);
                    let str_find = vm.arg(args, 2);
                    vm.charge_fuel(7)?;
                    let s = vm.new_string(b"hello world 1234567890")?;
                    let pat = vm.new_string(b"%d+")?;
                    let _ = vm.call(str_find, &[s, pat])?;
                    let res = vm.call(cb, &[x, s])?;
                    vm.results(&res)
                }),
            )
            .unwrap();
        lua.set_global("bridge", bridge).unwrap();

        let script = br#"
local function cb(n, text)
    local a, b = string.find(text, "%d+")
    return n + (b - a)
end

local function cmp(a, b)
    return a > b
end

local function repl(w)
    return string.upper(w)
end

local mt = { __index = { extra = 9 }, __mode = "kv" }
local obj = setmetatable({}, mt)
local t = { 5, 1, 9, 3, 7, 2, 8, 4, 6 }
table.sort(t, cmp)
local s = string.gsub("alpha beta gamma delta", "%a+", repl)
local ksum = 0
for k, v in pairs({ a = 1, b = 2, c = 3, d = 4 }) do
    ksum = ksum + v
end
local m = math.min(10, 4, 8, 2, 9, 1, 7, 3) + bit.band(0xff, 0x3f, 0x1f, 0x0f, 0x07)
local c = bridge(cb, obj.extra + m + ksum, string.find)
local long_a = string.rep("z", 80)
local long_b = string.rep("z", 80)
assert(long_a == long_b)
local bad, err = loadstring("local =")
assert(bad == nil and type(err) == "string")
return c, #s, t[1]
"#;

        let chunk = lua.load("dynamic_mix", script).unwrap();
        lua.begin_tick();
        let before = lua.tick_fuel_left();
        let out = lua.call(chunk, &[]).unwrap();
        let spent = before - lua.tick_fuel_left();
        assert_eq!(
            out,
            vec![Value::Number(36.0), Value::Number(22.0), Value::Number(9.0),]
        );

        let profile = lua.vm_ref().fuel_by_function();
        assert_sorted(&profile);
        assert_eq!(
            total_profile_fuel(&profile),
            spent,
            "dynamic ops + host callback mismatch under {stress:?}: {profile:?}"
        );
        assert!(fuel_of(&profile, "dynamic_mix", 2, 5) > 0);
        assert!(fuel_of(&profile, "dynamic_mix", 7, 9) > 0);
        assert!(fuel_of(&profile, "dynamic_mix", 11, 13) > 0);
        profiles.push(profile);

        // Explicit collectgarbage() also stays in exact sum parity (even though heap size varies by GC mode).
        let gc_chunk = lua.load("gc_call", b"collectgarbage()").unwrap();
        let before_gc = lua.tick_fuel_left();
        lua.call(gc_chunk, &[]).unwrap();
        let spent_gc = before_gc - lua.tick_fuel_left();
        let profile_after_gc = lua.vm_ref().fuel_by_function();
        assert_sorted(&profile_after_gc);
        assert_eq!(total_profile_fuel(&profile_after_gc), spent + spent_gc);
        assert_eq!(fuel_of(&profile_after_gc, "gc_call", 0, 1), spent_gc);
    }
    assert_eq!(
        profiles[0], profiles[1],
        "GcStress::Off and GcStress::Incremental must produce identical profiles"
    );
}

#[test]
fn exact_source_line_and_last_line_spans_including_anonymous_loadstring_and_modules() {
    struct MapLoader;
    const LONG_MOD: &str =
        "nested/deep/module_with_a_very_long_name_exceeding_sixty_characters_total";
    impl Loader for MapLoader {
        fn load(&mut self, _: &ModuleName) -> Option<Vec<u8>> {
            None
        }
        fn load_source(&mut self, name: &ModuleName) -> Option<ModuleSource<'static>> {
            if name.to_string() == LONG_MOD {
                Some(ModuleSource::Source(Cow::Borrowed(
                    b"local function mod_fn(x)\n    return x * 2\nend\nreturn mod_fn\n",
                )))
            } else {
                None
            }
        }
    }

    let script = br#"local function named(x)
    local function nested(y)
        return y + 1
    end
    return nested(x)
end

local anon = function(z)
    return z * 3
end

local dyn_named = assert(loadstring([[
local function d1(v)
    return v + 10
end
return d1(5)
]], "=dyn_chunk"))

local unnamed_src = "local function inner()\n  return 42\nend\nreturn inner()"
local dyn_unnamed = assert(loadstring(unnamed_src))

local mod_fn = require("nested.deep.module_with_a_very_long_name_exceeding_sixty_characters_total")
return named(4) + anon(5) + dyn_named() + dyn_unnamed() + mod_fn(6)
"#;

    let mut lua = Lua::new(ample_limits(), KEYS).unwrap();
    lua.set_loader(MapLoader);
    let chunk = lua.load("spans.lua", script).unwrap();
    lua.begin_tick();
    let before = lua.tick_fuel_left();
    let out = lua.call(chunk, &[]).unwrap();
    let spent = before - lua.tick_fuel_left();
    assert_eq!(out, vec![Value::Number((5 + 15 + 15 + 42 + 12) as f64)]);

    let profile = lua.vm_ref().fuel_by_function();
    assert_sorted(&profile);
    assert_eq!(total_profile_fuel(&profile), spent);

    let unnamed_src = "local function inner()\n  return 42\nend\nreturn inner()";
    for (source, line, last_line) in [
        ("spans.lua", 0, 24),
        ("spans.lua", 1, 6),
        ("spans.lua", 2, 4),
        ("spans.lua", 8, 10),
        ("=dyn_chunk", 0, 5),
        ("=dyn_chunk", 1, 3),
        (unnamed_src, 0, 4),
        (unnamed_src, 1, 3),
        (LONG_MOD, 0, 5),
        (LONG_MOD, 1, 3),
    ] {
        assert!(
            fuel_of(&profile, source, line, last_line) > 0,
            "missing expected span ({source:?}, {line}, {last_line}) in {profile:?}"
        );
    }
}

#[test]
fn survives_gc_cumulates_across_calls_and_supports_reset() {
    let mut lua = Lua::new(ample_limits(), KEYS).unwrap();

    // Run a one-shot chunk that becomes unreachable and gets garbage collected.
    lua.begin_tick();
    let before1 = lua.tick_fuel_left();
    let r1 = lua
        .exec(
            "ephemeral",
            b"local function tmp(n) local s = 0 for i = 1, n do s = s + i end return s end return tmp(30)",
        )
        .unwrap();
    let spent1 = before1 - lua.tick_fuel_left();
    assert_eq!(r1, vec![Value::Number(465.0)]);

    lua.collect().unwrap();
    let after_gc = lua.vm_ref().fuel_by_function();
    assert_eq!(total_profile_fuel(&after_gc), spent1);
    assert!(fuel_of(&after_gc, "ephemeral", 1, 1) > 0);

    // Cumulate across multiple ticks on a retained function.
    let kept = lua
        .exec(
            "retained",
            b"return function(n) local s = 0 for i = 1, n do s = s + i end return s end",
        )
        .unwrap()[0];
    lua.pin(kept).unwrap();
    let mut total_spent = spent1 + (ample_limits().fuel_per_tick - lua.tick_fuel_left() - spent1);

    for n in [10.0, 20.0, 30.0] {
        lua.begin_tick();
        let before = lua.tick_fuel_left();
        let _ = lua.call(kept, &[Value::Number(n)]).unwrap();
        total_spent += before - lua.tick_fuel_left();
    }
    let cumulative = lua.vm_ref().fuel_by_function();
    assert_sorted(&cumulative);
    assert_eq!(total_profile_fuel(&cumulative), total_spent);
    assert!(fuel_of(&cumulative, "ephemeral", 1, 1) > 0);
    assert!(fuel_of(&cumulative, "retained", 1, 1) > 0);

    // Reset clears accumulated counts without breaking already-registered prototypes.
    lua.vm().reset_fuel_profile();
    assert!(lua.vm_ref().fuel_by_function().is_empty());

    lua.begin_tick();
    let before_after_reset = lua.tick_fuel_left();
    let _ = lua.call(kept, &[Value::Number(15.0)]).unwrap();
    let spent_after_reset = before_after_reset - lua.tick_fuel_left();
    let after_reset = lua.vm_ref().fuel_by_function();
    assert_sorted(&after_reset);
    assert_eq!(total_profile_fuel(&after_reset), spent_after_reset);
    assert_eq!(fuel_of(&after_reset, "ephemeral", 1, 1), 0);
    assert_eq!(fuel_of(&after_reset, "retained", 1, 1), spent_after_reset);
}

#[test]
fn deterministic_output_and_vm_isolation_across_hash_seeds() {
    let script = br#"
local function f_a(x) return x + 1 end
local function f_b(x) return x + 1 end

local t = {}
for i = 1, 30 do
    t["k" .. i] = i
end
local sum = 0
for k, v in pairs(t) do
    sum = sum + f_a(v) + f_b(v)
end
local co = coroutine.create(function(n)
    coroutine.yield(n * 2)
    return n * 3
end)
local _, y1 = coroutine.resume(co, sum)
local _, y2 = coroutine.resume(co)
local ok, err = pcall(function() error("det") end)
assert(not ok and string.find(err, "det", 1, true))
local dyn = assert(loadstring("local function g(z) return z + 5 end return g(10)", "=det_dyn"))
return y1 + y2 + dyn()
"#;

    let seeds = [
        Keys {
            hash: [0, 0],
            random: 0,
        },
        Keys {
            hash: [1, 2],
            random: 0,
        },
        Keys {
            hash: [0xdead_beef_cafe_babe, 0x1234_5678_9abc_def0],
            random: 0,
        },
        Keys {
            hash: [u64::MAX, 0x5555_aaaa_3333_cccc],
            random: 0,
        },
    ];

    let mut baseline: Option<Vec<(String, u32, u32, u64)>> = None;
    for keys in seeds {
        let mut lua = Lua::new(ample_limits(), keys).unwrap();
        let chunk = lua.load("det", script).unwrap();
        lua.begin_tick();
        let before = lua.tick_fuel_left();
        let _ = lua.call(chunk, &[]).unwrap();
        let spent = before - lua.tick_fuel_left();
        let profile = lua.vm_ref().fuel_by_function();
        assert_sorted(&profile);
        assert_eq!(total_profile_fuel(&profile), spent);
        // f_a (line 2) and f_b (line 3) have identical fuel; deterministic tie-break puts line 2 first.
        let pos_a = profile
            .iter()
            .position(|(s, l, _, _)| s == "det" && *l == 2)
            .unwrap();
        let pos_b = profile
            .iter()
            .position(|(s, l, _, _)| s == "det" && *l == 3)
            .unwrap();
        assert_eq!(profile[pos_a].3, profile[pos_b].3);
        assert!(pos_a < pos_b);

        match &baseline {
            None => baseline = Some(profile),
            Some(expected) => assert_eq!(
                &profile, expected,
                "profile differed for hash keys {:?}",
                keys.hash
            ),
        }
    }

    // Two VMs remain strictly isolated.
    let mut vm_a = Lua::new(ample_limits(), seeds[0]).unwrap();
    let mut vm_b = Lua::new(ample_limits(), seeds[1]).unwrap();
    vm_a.exec("only_a", b"return 1 + 2").unwrap();
    vm_b.exec("only_b", b"return 3 + 4").unwrap();
    assert!(
        vm_a.vm_ref()
            .fuel_by_function()
            .iter()
            .all(|(s, _, _, _)| s == "only_a")
    );
    assert!(
        vm_b.vm_ref()
            .fuel_by_function()
            .iter()
            .all(|(s, _, _, _)| s == "only_b")
    );
}

#[test]
fn callable_tables_and_gc_finalizers_attribute_exact_fuel() {
    let mut lua = Lua::new(ample_limits(), KEYS).unwrap();
    let setup = lua
        .load(
            "meta_work",
            br#"
local ran = 0
local function on_gc()
    local s = 0
    for i = 1, 20 do s = s + i end
    ran = ran + s
end

do
    local p = newproxy(true)
    getmetatable(p).__gc = on_gc
end
collectgarbage()
assert(ran == 210)

local callable = setmetatable({ bias = 7 }, {
    __call = function(self, x)
        return self.bias + x * 2
    end,
})
return callable
"#,
        )
        .unwrap();
    lua.begin_tick();
    let before1 = lua.tick_fuel_left();
    let callable = lua.call(setup, &[]).unwrap()[0];
    let spent1 = before1 - lua.tick_fuel_left();

    let before2 = lua.tick_fuel_left();
    let out = lua.call(callable, &[Value::Number(10.0)]).unwrap();
    let spent2 = before2 - lua.tick_fuel_left();
    assert_eq!(out, vec![Value::Number(27.0)]);

    let profile = lua.vm_ref().fuel_by_function();
    assert_sorted(&profile);
    assert_eq!(total_profile_fuel(&profile), spent1 + spent2);
    assert!(fuel_of(&profile, "meta_work", 3, 7) > 0);
    assert_eq!(fuel_of(&profile, "meta_work", 17, 19), spent2);
}

#[test]
fn tail_called_resumable_builtins_bill_worker_not_caller_or_callback() {
    let cases = [
        (
            "table.sort(t)",
            "local t = {} for i = 1, 2000 do t[i] = (i * 7919) % 2003 end",
            "table.sort(t)",
            false,
        ),
        (
            "table.sort(t, cb)",
            "local t = {} for i = 1, 200 do t[i] = (i * 7919) % 203 end\nlocal function cb(a, b) return a < b end",
            "table.sort(t, cb)",
            true,
        ),
        (
            "gsub(s, p, str)",
            "local s = string.rep('ab ', 2000)",
            "string.gsub(s, '%a+', 'xyz')",
            false,
        ),
        (
            "gsub(s, p, tbl)",
            "local s = string.rep('ab ', 2000)\nlocal m = { ab = 'q' }",
            "string.gsub(s, '%a+', m)",
            false,
        ),
        (
            "gsub(s, p, cb)",
            "local s = string.rep('abcdefgh ', 80)\nlocal function cb(w) return 'x' end",
            "string.gsub(s, '%a*%a*%a*%s', cb)",
            true,
        ),
        (
            "table.move",
            "local t = {} for i = 1, 2000 do t[i] = i end",
            "table.move(t, 1, 2000, 1, {})",
            false,
        ),
        (
            "table.move(__eq)",
            "local t1, t2 = {}, {} for i = 1, 400 do t1[i] = i end\nlocal mt = { __eq = function() return false end }\nsetmetatable(t1, mt) setmetatable(t2, mt)",
            "table.move(t1, 1, 400, 1, t2)",
            true,
        ),
        (
            "table.foreach",
            "local t = {} for i = 1, 80 do t['k' .. i] = i end\nlocal function cb(k, v) end",
            "table.foreach(t, cb)",
            true,
        ),
        (
            "table.foreachi",
            "local t = {} for i = 1, 80 do t[i] = i end\nlocal function cb(i, v) end",
            "table.foreachi(t, cb)",
            true,
        ),
    ];

    let limits = Limits::DEFAULT
        .with_fuel_per_call(50_000_000)
        .with_fuel_per_tick(50_000_000);

    for (name, setup, call, has_cb) in cases {
        let setup_lines = setup.lines().count() as u32;
        let worker_line = setup_lines + 1;
        let caller_line = setup_lines + 2;

        let run_case = |body: &str, stress: GcStress| {
            let src = format!(
                "{setup}\nlocal function worker() {body} end\nlocal function caller() local q = worker() return q end\nfor i = 1, 5 do caller() end"
            );
            let mut lua = Lua::new(limits, KEYS).unwrap();
            lua.set_gc_stress(stress);
            let chunk = lua.load("tail_case", src.as_bytes()).unwrap();
            lua.begin_tick();
            let before = lua.tick_fuel_left();
            lua.call(chunk, &[]).unwrap();
            let spent = before - lua.tick_fuel_left();
            let profile = lua.vm_ref().fuel_by_function();
            assert_sorted(&profile);
            assert_eq!(
                total_profile_fuel(&profile),
                spent,
                "{name} {stress:?} sum mismatch: {profile:?}"
            );
            (profile, spent)
        };

        let (tail_off, tail_spent_off) = run_case(&format!("return {call}"), GcStress::Off);
        let (tail_inc, tail_spent_inc) = run_case(&format!("return {call}"), GcStress::Incremental);
        let (plain_off, plain_spent_off) =
            run_case(&format!("local r = {call} return r"), GcStress::Off);
        let (plain_inc, plain_spent_inc) =
            run_case(&format!("local r = {call} return r"), GcStress::Incremental);

        assert_eq!(tail_spent_off, tail_spent_inc, "{name} tail fuel");
        assert_eq!(plain_spent_off, plain_spent_inc, "{name} plain fuel");
        assert_eq!(
            tail_off, tail_inc,
            "{name} tail profile differed across GC stress"
        );
        assert_eq!(
            plain_off, plain_inc,
            "{name} plain profile differed across GC stress"
        );

        let fuel_at_line = |p: &[(String, u32, u32, u64)], line: u32| -> u64 {
            p.iter()
                .filter(|(_, l, _, _)| *l == line)
                .map(|&(_, _, _, f)| f)
                .sum()
        };

        let worker_tail = fuel_at_line(&tail_off, worker_line);
        let worker_plain = fuel_at_line(&plain_off, worker_line);
        let caller_tail = fuel_at_line(&tail_off, caller_line);
        let caller_plain = fuel_at_line(&plain_off, caller_line);

        assert_eq!(
            caller_tail, caller_plain,
            "{name}: tail-called builtin leaked fuel into caller (tail={caller_tail}, plain={caller_plain})"
        );
        assert_eq!(
            worker_plain as i64 - worker_tail as i64,
            plain_spent_off as i64 - tail_spent_off as i64,
            "{name}: worker fuel mismatch (tail={worker_tail}, plain={worker_plain}, spent_diff={})",
            plain_spent_off as i64 - tail_spent_off as i64
        );
        if has_cb {
            // Every callback/metamethod entry outside worker/caller/chunk must match identically.
            let cb_tail: u64 = tail_off
                .iter()
                .filter(|(_, l, _, _)| *l != 0 && *l != worker_line && *l != caller_line)
                .map(|&(_, _, _, f)| f)
                .sum();
            let cb_plain: u64 = plain_off
                .iter()
                .filter(|(_, l, _, _)| *l != 0 && *l != worker_line && *l != caller_line)
                .map(|&(_, _, _, f)| f)
                .sum();
            assert_eq!(
                cb_tail, cb_plain,
                "{name}: callback fuel mismatch (tail={cb_tail}, plain={cb_plain})"
            );
        }
    }

    // Top-level chunk tail-calling string.gsub with a Lua callback must bill gsub's own matching
    // work to the top-level chunk (line 0), never to the callback (line 2).
    let run_top = |src: &[u8]| {
        let mut lua = Lua::new(limits, KEYS).unwrap();
        let chunk = lua.load("top_gsub", src).unwrap();
        lua.begin_tick();
        let before = lua.tick_fuel_left();
        lua.call(chunk, &[]).unwrap();
        let spent = before - lua.tick_fuel_left();
        let profile = lua.vm_ref().fuel_by_function();
        assert_sorted(&profile);
        assert_eq!(total_profile_fuel(&profile), spent);
        (profile, spent)
    };
    let (top_tail, top_tail_spent) = run_top(
        b"local s = string.rep('abcdefgh ', 40)\nlocal function cb(w) return 'x' end\nreturn string.gsub(s, '%a*%a*%a*%s', cb)",
    );
    let (top_plain, top_plain_spent) = run_top(
        b"local s = string.rep('abcdefgh ', 40)\nlocal function cb(w) return 'x' end\nlocal r = string.gsub(s, '%a*%a*%a*%s', cb)\nreturn r",
    );
    let top_cb_tail = fuel_of(&top_tail, "top_gsub", 2, 2);
    let top_cb_plain = fuel_of(&top_plain, "top_gsub", 2, 2);
    assert_eq!(
        top_cb_tail, top_cb_plain,
        "top-level tail-called gsub misattributed continuation fuel to callback: tail={top_tail:?}, plain={top_plain:?}"
    );
    let top_main_tail = fuel_of(&top_tail, "top_gsub", 0, 3);
    let top_main_plain = fuel_of(&top_plain, "top_gsub", 0, 4);
    assert_eq!(
        top_main_plain as i64 - top_main_tail as i64,
        top_plain_spent as i64 - top_tail_spent as i64,
        "top-level chunk fuel mismatch: tail={top_tail:?}, plain={top_plain:?}"
    );

    // A Lua callback inside string.gsub that itself tail-calls a native builtin (string.upper)
    // must still bill gsub's post-return continuation work to the outer owner, not the callback.
    let (cb_tail_nat, cb_tail_nat_spent) = run_top(
        b"local s = string.rep('abcdefgh ', 40)\nlocal function cb(w) return string.upper(w) end\nreturn string.gsub(s, '%a*%a*%a*%s', cb)",
    );
    let (cb_plain_nat, cb_plain_nat_spent) = run_top(
        b"local s = string.rep('abcdefgh ', 40)\nlocal function cb(w) local u = string.upper(w) return u end\nlocal r = string.gsub(s, '%a*%a*%a*%s', cb)\nreturn r",
    );
    let nat_main_tail = fuel_of(&cb_tail_nat, "top_gsub", 0, 3);
    let nat_main_plain = fuel_of(&cb_plain_nat, "top_gsub", 0, 4);
    // Main does identical gsub matching in both cases (diff is at most the 1-instruction plain return in main).
    assert!(
        nat_main_plain.abs_diff(nat_main_tail) <= 2,
        "tail-calling native inside gsub callback stole gsub fuel from owner: tail={cb_tail_nat:?}, plain={cb_plain_nat:?}"
    );
    assert_eq!(total_profile_fuel(&cb_tail_nat), cb_tail_nat_spent);
    assert_eq!(total_profile_fuel(&cb_plain_nat), cb_plain_nat_spent);
}

#[test]
fn gc_stress_off_and_incremental_match_on_pattern_workloads() {
    let script = br#"
local function replace(str, what, with)
    what = string.gsub(what, "[%(%)%.%+%-%*%?%[%]%^%$%%]", "%%%1")
    with = string.gsub(with, "[%%]", "%%%%")
    return string.gsub(str, what, with)
end

local function count_matches(s, pat)
    local n = 0
    for _ in string.gmatch(s, pat) do
        n = n + 1
    end
    return n
end

local log = "[2026-05-05 12:34:56] WARN request_id=req-7Fa2 method=GET status=200 path=/api/v1/users size=1532b"
local total = 0
for i = 1, 200 do
    local out = replace(log, "request_id=req-7Fa2", "request_id=ANON")
    total = total + #out
    total = total + count_matches(log, "%a+%d*")
    local _ = string.rep("x", 64) .. i
end
return total
"#;

    let limits = Limits::DEFAULT
        .with_fuel_per_call(50_000_000)
        .with_fuel_per_tick(50_000_000);
    let mut results = Vec::new();
    for stress in [GcStress::Off, GcStress::Incremental] {
        let mut lua = Lua::new(limits, KEYS).unwrap();
        lua.set_gc_stress(stress);
        let chunk = lua.load("patterns_gc", script).unwrap();
        lua.begin_tick();
        let before = lua.tick_fuel_left();
        let _ = lua.call(chunk, &[]).unwrap();
        let spent = before - lua.tick_fuel_left();
        let profile = lua.vm_ref().fuel_by_function();
        assert_sorted(&profile);
        assert_eq!(total_profile_fuel(&profile), spent);
        results.push((spent, profile));
    }
    assert_eq!(results[0].0, results[1].0);
    assert_eq!(
        results[0].1, results[1].1,
        "GcStress::Off and Incremental must produce identical profiles on pattern workloads"
    );
}

#[test]
fn coroutine_yield_inside_gsub_bills_post_resume_matching_to_owner() {
    let limits = Limits::DEFAULT
        .with_fuel_per_call(10_000_000)
        .with_fuel_per_tick(10_000_000);

    let run = |src: &str, stress: GcStress| {
        let mut lua = Lua::new(limits, KEYS).unwrap();
        lua.set_gc_stress(stress);
        let chunk = lua.load("gsub_yield", src.as_bytes()).unwrap();
        lua.begin_tick();
        let before = lua.tick_fuel_left();
        lua.call(chunk, &[]).unwrap();
        let spent = before - lua.tick_fuel_left();
        let profile = lua.vm_ref().fuel_by_function();
        assert_sorted(&profile);
        assert_eq!(total_profile_fuel(&profile), spent);
        (profile, spent)
    };

    let direct_plain = "\
local s = string.rep('abcdefgh ', 40)
local co = coroutine.wrap(function() local r = string.gsub(s, '%a*%a*%a*%s', coroutine.yield) return r end)
local v = co()
for i = 1, 39 do v = co('x') end
return co('x')";

    let direct_tail = "\
local s = string.rep('abcdefgh ', 40)
local co = coroutine.wrap(function() return string.gsub(s, '%a*%a*%a*%s', coroutine.yield) end)
local v = co()
for i = 1, 39 do v = co('x') end
return co('x')";

    let wrapped_plain = "\
local s = string.rep('abcdefgh ', 40)
local co = coroutine.wrap(function() local r = string.gsub(s, '%a*%a*%a*%s', function(w) return coroutine.yield(w) end) return r end)
local v = co()
for i = 1, 39 do v = co('x') end
return co('x')";

    for stress in [GcStress::Off, GcStress::Incremental] {
        let (p_direct_plain, _) = run(direct_plain, stress);
        let (p_direct_tail, _) = run(direct_tail, stress);
        let (p_wrapped, _) = run(wrapped_plain, stress);

        let resumer_direct_plain = fuel_of(&p_direct_plain, "gsub_yield", 0, 5);
        let resumer_direct_tail = fuel_of(&p_direct_tail, "gsub_yield", 0, 5);
        let resumer_wrapped = fuel_of(&p_wrapped, "gsub_yield", 0, 5);

        let owner_direct_plain = fuel_of(&p_direct_plain, "gsub_yield", 2, 2);
        let owner_direct_tail = fuel_of(&p_direct_tail, "gsub_yield", 2, 2);

        assert_eq!(
            resumer_direct_plain, resumer_wrapped,
            "post-resume gsub matching leaked into resumer under {stress:?}: direct={p_direct_plain:?}, wrapped={p_wrapped:?}"
        );
        assert_eq!(
            resumer_direct_tail, resumer_wrapped,
            "post-resume tail-called gsub matching leaked into resumer under {stress:?}: tail={p_direct_tail:?}, wrapped={p_wrapped:?}"
        );
        assert!(
            owner_direct_plain > resumer_direct_plain * 2,
            "coroutine owner should bear the heavy gsub matching work: {p_direct_plain:?}"
        );
        assert!(
            owner_direct_tail > resumer_direct_tail * 2,
            "tail-called coroutine owner should bear the heavy gsub matching work: {p_direct_tail:?}"
        );
        assert!(
            owner_direct_plain.abs_diff(owner_direct_tail) <= 2,
            "plain vs tail gsub inside yielding coroutine should bill owner equally: plain={owner_direct_plain}, tail={owner_direct_tail}"
        );
    }

    // Host-driven resume of a coroutine suspended inside tail-called gsub(s, p, coroutine.yield).
    let mut lua = Lua::new(limits, KEYS).unwrap();
    let coro_fn = lua
        .load(
            "host_gsub_coro",
            b"local s = string.rep('abcdefgh ', 20)\nreturn string.gsub(s, '%a*%a*%a*%s', coroutine.yield)",
        )
        .unwrap();
    let thread = lua.create_thread(coro_fn).unwrap();
    lua.begin_tick();
    let before = lua.tick_fuel_left();
    let (mut outcome, mut sum_spent) = lua.resume_thread(thread, None, &[]);
    let mut yields = 0;
    while matches!(outcome, Ok(ResumeOutcome::Yielded(_))) {
        yields += 1;
        let repl = lua.string(b"x").unwrap();
        let (next, s) = lua.resume_thread(thread, None, &[repl]);
        sum_spent += s;
        outcome = next;
    }
    assert_eq!(yields, 20);
    assert!(matches!(outcome, Ok(ResumeOutcome::Returned(_))));
    let spent = before - lua.tick_fuel_left();
    assert_eq!(spent, sum_spent);
    let profile = lua.vm_ref().fuel_by_function();
    assert_sorted(&profile);
    assert_eq!(total_profile_fuel(&profile), spent);
    assert_eq!(fuel_of(&profile, "host_gsub_coro", 0, 2), spent);
}

#[test]
fn profile_metadata_memory_is_bounded_for_large_chunks_and_long_names() {
    #[cfg(target_os = "linux")]
    fn rss_kib() -> usize {
        let status = std::fs::read_to_string("/proc/self/status").unwrap();
        status
            .lines()
            .find(|l| l.starts_with("VmRSS:"))
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(0)
    }

    // 1. 2,000 functions in a single 64 KB unnamed loadstring (both unused and executed).
    for (label, line) in [
        ("unused_2000", "f=function()end --0123456789012\\n"),
        ("executed_2000", "(function()end)(); --012345678\\n"),
    ] {
        let limits = Limits::DEFAULT
            .with_memory(8 << 20)
            .with_fuel_per_call(2_000_000)
            .with_fuel_per_tick(2_000_000);
        let mut lua = Lua::new(limits, KEYS).unwrap();
        let src = format!(
            "local s = string.rep('{line}', 2000)\nlocal f = assert(loadstring(s))\nf()\nreturn #s"
        );
        let chunk = lua.load("nested_chunk", src.as_bytes()).unwrap();
        #[cfg(target_os = "linux")]
        let before_rss = rss_kib();
        lua.begin_tick();
        let before = lua.tick_fuel_left();
        let out = lua.call(chunk, &[]).unwrap();
        let spent = before - lua.tick_fuel_left();
        assert!(matches!(out.as_slice(), [Value::Number(n)] if *n > 60_000.0));
        let profile = lua.vm_ref().fuel_by_function();
        assert_sorted(&profile);
        assert_eq!(total_profile_fuel(&profile), spent, "{label}");
        assert!(
            profile.iter().all(|(s, _, _, _)| s.len() <= 1024),
            "{label}: stored source name exceeded bound"
        );
        #[cfg(target_os = "linux")]
        {
            let rss_growth_mib = rss_kib().saturating_sub(before_rss) / 1024;
            assert!(
                rss_growth_mib < 24,
                "{label}: quadratic RSS blowup detected ({rss_growth_mib} MiB)"
            );
        }
    }

    // 2. Repeated 1 MB explicit chunk names (both identical-prefix and distinct-prefix).
    for (label, name_expr) in [
        ("same_prefix_1mb", "pad .. i"),
        ("distinct_prefix_1mb", "i .. pad"),
    ] {
        let limits = Limits::DEFAULT
            .with_memory(8 << 20)
            .with_fuel_per_call(10_000_000)
            .with_fuel_per_tick(10_000_000);
        let mut lua = Lua::new(limits, KEYS).unwrap();
        let src = format!(
            "local pad = string.rep('n', 1000000)\nfor i = 1, 60 do assert(loadstring('return 1', {name_expr}))() end"
        );
        let chunk = lua.load("long_names", src.as_bytes()).unwrap();
        #[cfg(target_os = "linux")]
        let before_rss = rss_kib();
        lua.begin_tick();
        let before = lua.tick_fuel_left();
        lua.call(chunk, &[]).unwrap();
        let spent = before - lua.tick_fuel_left();
        let profile = lua.vm_ref().fuel_by_function();
        assert_sorted(&profile);
        assert_eq!(total_profile_fuel(&profile), spent, "{label}");
        let total_name_bytes: usize = profile.iter().map(|(s, _, _, _)| s.len()).sum();
        assert!(
            total_name_bytes <= 128 * 1024,
            "{label}: retained source bytes too large: {total_name_bytes}"
        );
        #[cfg(target_os = "linux")]
        {
            let rss_growth_mib = rss_kib().saturating_sub(before_rss) / 1024;
            assert!(
                rss_growth_mib < 24,
                "{label}: long chunk names blew up RSS ({rss_growth_mib} MiB)"
            );
        }
    }

    // 3. Sustained churn of thousands of distinct chunk names across ticks stays strictly bounded
    //    and never misattributes capped chunks' fuel to their tracked caller.
    let limits = Limits::DEFAULT
        .with_memory(8 << 20)
        .with_module_count(20_000)
        .with_fuel_per_call(5_000_000)
        .with_fuel_per_tick(5_000_000);
    let mut lua = Lua::new(limits, KEYS).unwrap();
    let churn = lua
        .load(
            "churn",
            br#"
local base = ...
local pad = string.rep("x", 1024)
local function run_one(id)
    local f = assert(loadstring("local s = 0 for k = 1, 40 do s = s + k end return s", id .. ":" .. pad))
    return f()
end
local total = 0
for i = 1, 1000 do
    total = total + run_one(base + i)
end
return total
"#,
        )
        .unwrap();
    lua.pin(churn).unwrap();
    let mut run_one_fuels = Vec::new();
    for tick in 0..6 {
        lua.begin_tick();
        lua.vm().reset_fuel_profile();
        let out = lua
            .call(churn, &[Value::Number((tick * 1000) as f64)])
            .unwrap();
        assert_eq!(out, vec![Value::Number(820_000.0)]);
        let profile = lua.vm_ref().fuel_by_function();
        assert_sorted(&profile);
        run_one_fuels.push(fuel_of(&profile, "churn", 4, 7));
        let total_name_bytes: usize = profile.iter().map(|(s, _, _, _)| s.len()).sum();
        assert!(
            total_name_bytes <= 4 << 20,
            "tick {tick}: retained source bytes exceeded metadata cap: {total_name_bytes}"
        );
        if tick == 5 {
            assert!(
                profile.len() <= 4,
                "tick 5 should not allocate new entries after hitting metadata cap: len={}",
                profile.len()
            );
        }
    }
    // `run_one` runs identical work on tick 0 (before cap) and tick 5 (after cap); capped dynamic
    // chunks must not spill their loop fuel onto `run_one`.
    assert_eq!(
        run_one_fuels[0], run_one_fuels[5],
        "capped dynamic chunks polluted caller fuel: {run_one_fuels:?}"
    );
}

#[test]
fn host_pcall_native_handler_tail_error_export_and_host_collect_contract() {
    let mut lua = Lua::new(ample_limits(), KEYS).unwrap();
    let boom = lua
        .load("boom_pwh", b"error(string.rep('e', 400))")
        .unwrap();
    let debug_tbl = lua.global("debug").unwrap();
    let tb_key = lua.string(b"traceback").unwrap();
    let traceback = lua.index(debug_tbl, tb_key).unwrap();
    lua.begin_tick();
    let (res, spent) = lua.pcall_with_handler(boom, &[], traceback);
    assert!(matches!(res, Ok(luagee::PcallOutcome::Err(_))));
    let profile = lua.vm_ref().fuel_by_function();
    assert_sorted(&profile);
    assert_eq!(total_profile_fuel(&profile), spent);

    // Uncaught long runtime error from a top-level tail call to a resumable builtin.
    let mut lua = Lua::new(ample_limits(), KEYS).unwrap();
    let bad_gsub = lua
        .load(
            "bad_gsub",
            b"return string.gsub(string.rep('a', 100), '%1', 'x')",
        )
        .unwrap();
    lua.begin_tick();
    let before = lua.tick_fuel_left();
    let err = lua.call(bad_gsub, &[]).unwrap_err();
    let spent = before - lua.tick_fuel_left();
    assert!(matches!(err, Error::Runtime { .. }));
    let profile = lua.vm_ref().fuel_by_function();
    assert_sorted(&profile);
    assert_eq!(total_profile_fuel(&profile), spent);
    assert_eq!(fuel_of(&profile, "bad_gsub", 0, 1), spent);

    // Host-triggered Lua::collect runs finalizer body under per-function attribution while
    // excluding the non-Lua host entry charge.
    let mut lua = Lua::new(ample_limits(), KEYS).unwrap();
    let setup = lua
        .load(
            "host_fin",
            b"do local p = newproxy(true) getmetatable(p).__gc = function() local s = 0 for i = 1, 15 do s = s + i end end end",
        )
        .unwrap();
    lua.begin_tick();
    lua.call(setup, &[]).unwrap();
    lua.vm().reset_fuel_profile();
    let before_collect = lua.tick_fuel_left();
    lua.collect().unwrap();
    let collect_spent = before_collect - lua.tick_fuel_left();
    let profile = lua.vm_ref().fuel_by_function();
    assert_sorted(&profile);
    let attributed = total_profile_fuel(&profile);
    assert!(fuel_of(&profile, "host_fin", 1, 1) > 0);
    assert!(
        attributed < collect_spent && collect_spent - attributed <= 8,
        "expected only host finalizer entry charge unattributed: attributed={attributed}, spent={collect_spent}"
    );
}
