//! Expanded real-world integration tests for `luagee_mlua`:
//! rich `UserData` (fields, methods, metamethods, borrow guards, `take`, deterministic `__gc`),
//! Rust callbacks and error propagation (`pcall`/`xpcall`/non-string errors/reentrancy),
//! fuel & memory limits with recovery and hash-key determinism, and coroutine scheduling
//! (nested yields across `pcall`/metamethods/stdlib, userdata exchange, fuel exhaustion, and `Send`).

#![forbid(unsafe_code)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use luagee_mlua::{
    AnyUserData, Error, Function, GcStress, Keys, Limit, Limits, Lua, MetaMethod, Result, Thread,
    ThreadStatus, UserData, UserDataFields, UserDataMethods, Value, Variadic,
};

#[derive(Clone, Debug, PartialEq, Eq)]
struct GridPoint {
    x: i64,
    y: i64,
    label: String,
}

impl UserData for GridPoint {
    fn add_fields<F: UserDataFields<Self>>(fields: &mut F) {
        fields.add_field_method_get("x", |_, this| Ok(this.x));
        fields.add_field_method_set("x", |_, this, v: i64| {
            this.x = v;
            Ok(())
        });
        fields.add_field_method_get("y", |_, this| Ok(this.y));
        fields.add_field_method_set("y", |_, this, v: i64| {
            this.y = v;
            Ok(())
        });
        fields.add_field_method_get("label", |_, this| Ok(this.label.clone()));
    }

    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_method("manhattan", |_, this, ()| {
            Ok(this.x.saturating_abs() + this.y.saturating_abs())
        });
        methods.add_method_mut("translate", |_, this, (dx, dy): (i64, i64)| {
            this.x += dx;
            this.y += dy;
            Ok((this.x, this.y))
        });
        methods.add_meta_method(MetaMethod::Add, |lua, this, other: AnyUserData| {
            let rhs = other.borrow::<GridPoint>()?;
            lua.create_userdata(GridPoint {
                x: this.x + rhs.x,
                y: this.y + rhs.y,
                label: format!("{}+{}", this.label, rhs.label),
            })
        });
        methods.add_meta_method(MetaMethod::Sub, |lua, this, other: AnyUserData| {
            let rhs = other.borrow::<GridPoint>()?;
            lua.create_userdata(GridPoint {
                x: this.x - rhs.x,
                y: this.y - rhs.y,
                label: format!("{}-{}", this.label, rhs.label),
            })
        });
        methods.add_meta_method(MetaMethod::Eq, |_, this, other: AnyUserData| {
            let rhs = other.borrow::<GridPoint>()?;
            Ok(this.x == rhs.x && this.y == rhs.y)
        });
        methods.add_meta_method(MetaMethod::Lt, |_, this, other: AnyUserData| {
            let rhs = other.borrow::<GridPoint>()?;
            let a = this.x.saturating_abs() + this.y.saturating_abs();
            let b = rhs.x.saturating_abs() + rhs.y.saturating_abs();
            Ok(a < b)
        });
        methods.add_meta_method(MetaMethod::Len, |_, this, ()| {
            Ok(this.x.saturating_abs() + this.y.saturating_abs())
        });
        methods.add_meta_method(MetaMethod::ToString, |_, this, ()| {
            Ok(format!("{}({},{})", this.label, this.x, this.y))
        });
        methods.add_meta_method(MetaMethod::Call, |_, this, scale: i64| {
            Ok((this.x * scale, this.y * scale))
        });
    }
}

#[derive(Debug)]
struct OtherData(#[allow(dead_code)] i64);
impl UserData for OtherData {}

#[test]
fn userdata_fields_methods_metamethods_borrows_and_take() -> Result<()> {
    let lua = Lua::new();
    let p1 = lua.create_userdata(GridPoint {
        x: 3,
        y: 4,
        label: "A".to_owned(),
    })?;
    let p2 = lua.create_userdata(GridPoint {
        x: 1,
        y: 2,
        label: "B".to_owned(),
    })?;
    let other = lua.create_userdata(OtherData(99))?;
    lua.globals().set("p1", p1.clone())?;
    lua.globals().set("p2", p2.clone())?;
    lua.globals().set("other", other.clone())?;

    let summary: String = lua
        .load(
            r#"
            assert(p1.x == 3 and p1.y == 4 and p1.label == "A")
            p1.x = 5
            local nx, ny = p1:translate(1, -2)
            assert(nx == 6 and ny == 2 and p1:manhattan() == 8 and #p1 == 8)
            local sum = p1 + p2
            local diff = p1 - p2
            assert(sum.x == 7 and sum.y == 4 and sum.label == "A+B")
            assert(diff.x == 5 and diff.y == 0)
            assert(p2 < p1 and not (p1 < p2))
            assert(not (p1 == p2))
            local p3 = p2 + (p1 - p2)
            assert(p3 == p1)
            local sx, sy = p2(10)
            assert(sx == 10 and sy == 20)
            -- Wrong userdata type in metamethod fails cleanly in pcall.
            local ok_bad = pcall(function() return p1 + other end)
            assert(not ok_bad)
            return tostring(sum) .. "|" .. tostring(diff)
            "#,
        )
        .eval()?;
    assert_eq!(summary, "A+B(7,4)|A-B(5,0)");

    // Borrow conflict detection when Rust holds an active mutable borrow.
    {
        let _guard = p1.borrow_mut::<GridPoint>()?;
        assert!(matches!(
            p1.borrow::<GridPoint>(),
            Err(Error::UserDataBorrowError)
        ));
        assert!(matches!(
            p1.borrow_mut::<GridPoint>(),
            Err(Error::UserDataBorrowMutError)
        ));
        // Wrong concrete type fails with mismatch.
        assert!(matches!(
            other.borrow::<GridPoint>(),
            Err(Error::UserDataTypeMismatch)
        ));
    }

    // Take ownership out of userdata and verify subsequent access is rejected.
    let taken = p2.take::<GridPoint>()?;
    assert_eq!(
        taken,
        GridPoint {
            x: 1,
            y: 2,
            label: "B".to_owned()
        }
    );
    assert!(matches!(
        p2.borrow::<GridPoint>(),
        Err(Error::UserDataDestructed)
    ));
    let (ok_dead, _): (bool, String) = lua
        .load("return pcall(function() return p2.x end)")
        .eval()?;
    assert!(!ok_dead);
    Ok(())
}

#[test]
fn callbacks_error_propagation_nonstring_errors_and_reentrant_gc_stress() -> Result<()> {
    for stress in [GcStress::Off, GcStress::Incremental] {
        let lua = Lua::new();
        lua.set_gc_stress(stress);

        // Callback returning runtime error caught by Lua pcall and xpcall.
        let fail_rt = lua.create_function(|_, msg: String| -> Result<i64> {
            Err(Error::RuntimeError(format!("host:{msg}")))
        })?;
        // Callback returning custom io::Error via Error::external.
        let fail_ext = lua.create_function(|_, ()| -> Result<()> {
            Err(Error::external(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "io_denied",
            )))
        })?;
        // Reentrant callback invoking a Lua function that throws, then wrapping the error.
        let call_and_wrap = lua.create_function(|_, (f, arg): (Function, i64)| -> Result<i64> {
            match f.call::<i64>(arg) {
                Ok(v) => Ok(v * 10),
                Err(e) => Err(Error::RuntimeError(format!("wrapped({})", e))),
            }
        })?;
        // Callback allocating tables/strings while returning variadic results.
        let make_batch = lua.create_function(|lua, n: i64| -> Result<Variadic<Value>> {
            let mut out = Vec::new();
            for i in 1..=n {
                let t = lua.create_table()?;
                t.set("idx", i)?;
                t.set("tag", lua.create_string(format!("item_{i}"))?)?;
                out.push(Value::Table(t));
            }
            Ok(Variadic::from(out))
        })?;

        lua.globals().set("fail_rt", fail_rt)?;
        lua.globals().set("fail_ext", fail_ext)?;
        lua.globals().set("call_and_wrap", call_and_wrap)?;
        lua.globals().set("make_batch", make_batch)?;

        let out: (bool, bool, bool, i64, String) = lua
            .load(
                r#"
                local ok1, e1 = pcall(fail_rt, "bad_input")
                assert(not ok1 and tostring(e1):find("host:bad_input", 1, true) ~= nil)

                local ok2, e2 = xpcall(function() fail_ext() end, function(e)
                    return "xp:" .. tostring(e)
                end)
                assert(not ok2 and e2:find("io_denied", 1, true) ~= nil)

                local ok3, e3 = pcall(call_and_wrap, function(x)
                    if x < 0 then error("neg:" .. x, 0) end
                    return x + 2
                end, -5)
                assert(not ok3 and tostring(e3):find("wrapped(", 1, true) ~= nil and tostring(e3):find("neg:-5", 1, true) ~= nil)

                local ok4, v4 = pcall(call_and_wrap, function(x) return x + 2 end, 4)
                assert(ok4 and v4 == 60)

                -- Non-string error objects survive pcall intact.
                local ok5, tbl_err = pcall(function() error({ code = 503, detail = "busy" }) end)
                assert(not ok5 and type(tbl_err) == "table" and tbl_err.code == 503 and tbl_err.detail == "busy")

                local a, b, c = make_batch(3)
                assert(a.idx == 1 and b.tag == "item_2" and c.idx == 3)
                return ok1, ok2, ok3, v4, c.tag
                "#,
            )
            .eval()?;
        assert_eq!(out, (false, false, false, 60, "item_3".to_owned()));
    }
    Ok(())
}

#[test]
fn fuel_and_memory_limits_enforcement_recovery_and_seed_determinism() -> Result<()> {
    // 1. Multi-call tick fuel budget and uncaught Limit::FuelPerCall / Limit::FuelPerTick.
    let limits = Limits::DEFAULT
        .with_fuel_per_call(2_500)
        .with_fuel_per_tick(4_000);
    let lua = Lua::new_with_limits_and_keys(
        limits,
        Keys {
            hash: [11, 22],
            random: 33,
        },
    )?;
    let work: Function = lua
        .load(
            r#"
            return function(n)
                local s = 0
                for i = 1, n do s = s + i end
                return s
            end
            "#,
        )
        .eval()?;

    lua.begin_tick();
    assert_eq!(lua.tick_fuel_left(), 4_000);
    assert_eq!(work.call::<i64>(200)?, 20_100);
    let after_first = lua.tick_fuel_left();
    assert!(after_first < 4_000 && after_first > 0);

    // Exhausting fuel_per_call cannot be caught by Lua pcall or xpcall.
    let endless: Function = lua
        .load("return function() return pcall(function() while true do end end) end")
        .eval()?;
    lua.begin_tick();
    assert!(matches!(
        endless.call::<Value>(()),
        Err(Error::Limit(Limit::FuelPerCall))
    ));

    // Exhausting tick budget across calls hits Limit::FuelPerTick, and begin_tick() restores usability.
    lua.begin_tick();
    let mut hit_tick = false;
    for _ in 0..20 {
        match work.call::<i64>(180) {
            Ok(_) => {}
            Err(Error::Limit(Limit::FuelPerTick)) => {
                hit_tick = true;
                break;
            }
            Err(other) => panic!("unexpected error: {other:?}"),
        }
    }
    assert!(hit_tick, "expected repeated calls to exhaust fuel_per_tick");
    lua.begin_tick();
    assert_eq!(work.call::<i64>(10)?, 55);

    // 2. Memory limit enforcement inside Lua and Rust APIs, followed by clean recovery.
    let mem_lua = Lua::new_with_limits_and_keys(
        Limits::DEFAULT
            .with_memory(256 * 1024)
            .with_fuel_per_call(2_000_000)
            .with_fuel_per_tick(4_000_000),
        Keys {
            hash: [1, 2],
            random: 3,
        },
    )?;
    let oom_res = mem_lua
        .load("local keep = {}; for i = 1, 100000 do keep[i] = string.rep('z', 256) .. i end")
        .exec();
    assert!(
        matches!(oom_res, Err(Error::Limit(Limit::Memory))),
        "expected Limit::Memory, got {oom_res:?}"
    );
    mem_lua.begin_tick();
    mem_lua.gc_collect()?;
    assert_eq!(mem_lua.load("return 1 + 2").eval::<i64>()?, 3);

    // Rust-side allocation exceeding cap also returns Limit::Memory cleanly.
    let big_str = mem_lua.create_string(vec![b'a'; 300 * 1024]);
    assert!(matches!(big_str, Err(Error::Limit(Limit::Memory))));
    assert_eq!(mem_lua.load("return 'alive'").eval::<String>()?, "alive");

    // 3. Hash-key independence for fuel + deterministic userdata/callback workload.
    let run_seed = |hash: [u64; 2]| -> Result<(String, u64)> {
        let l = Lua::new_with_limits_and_keys(
            Limits::DEFAULT
                .with_fuel_per_call(1_000_000)
                .with_fuel_per_tick(1_000_000),
            Keys { hash, random: 7 },
        )?;
        let ctor = l.create_function(|lua, (x, y, name): (i64, i64, String)| {
            lua.create_userdata(GridPoint { x, y, label: name })
        })?;
        l.globals().set("pt", ctor)?;
        let chunk = l
            .load(
                r#"
                local map = {}
                for i = 1, 20 do
                    map["k" .. i] = pt(i, i * 2, "p" .. i)
                end
                local parts = {}
                for k, v in pairs(map) do
                    parts[#parts + 1] = k .. "=" .. tostring(v)
                end
                return table.concat(parts, ";")
                "#,
            )
            .into_function()?;
        l.begin_tick();
        let before = l.tick_fuel_left();
        let out: String = chunk.call(())?;
        let spent = before - l.tick_fuel_left();
        Ok((out, spent))
    };
    let (out_a, fuel_a) = run_seed([0x0102_0304_0506_0708, 0x1112_1314_1516_1718])?;
    let (out_b, fuel_b) = run_seed([0xdead_beef_cafe_babe, 0xfedc_ba98_7654_3210])?;
    assert_eq!(out_a, out_b);
    assert_eq!(fuel_a, fuel_b);
    Ok(())
}

#[test]
fn coroutines_nested_pcall_metamethods_stdlib_userdata_limits_and_send() -> Result<()> {
    let lua = Lua::new_with_limits_and_keys(
        Limits::DEFAULT
            .with_fuel_per_call(500_000)
            .with_fuel_per_tick(2_000_000),
        Keys {
            hash: [42, 84],
            random: 99,
        },
    )?;

    let make_pt = lua.create_function(|lua, (x, y, label): (i64, i64, String)| {
        lua.create_userdata(GridPoint { x, y, label })
    })?;
    lua.globals().set("make_pt", make_pt)?;

    // 1. Coroutine yielding across pcall, metamethod (__add), and stdlib (table.sort & string.gsub),
    // exchanging GridPoint userdata with Rust at each step.
    let worker_fn: Function = lua
        .load(
            r#"
            return function(seed)
                local p = make_pt(seed, seed + 1, "co")
                local delta = coroutine.yield("init", p)
                p:translate(delta.x, delta.y)

                local mt = {
                    __add = function(a, b)
                        local boost = coroutine.yield("mm_add", a.v + b.v)
                        return a.v + b.v + boost
                    end,
                }
                local ok, sum = pcall(function()
                    local a = setmetatable({ v = p.x }, mt)
                    local b = setmetatable({ v = p.y }, mt)
                    return a + b
                end)
                assert(ok)

                local arr = { 4, 1, 3, 2 }
                table.sort(arr, function(x, y)
                    return coroutine.yield("cmp", x < y)
                end)

                local out = string.gsub("ab", "%a", function(ch)
                    return coroutine.yield("gsub", ch:upper())
                end)

                return sum, table.concat(arr, ","), out, p
            end
            "#,
        )
        .eval()?;

    let th: Thread = lua.create_thread(worker_fn)?;
    assert_eq!(th.status(), ThreadStatus::Resumable);

    let (tag1, ud1): (String, AnyUserData) = th.resume(5i64)?;
    assert_eq!(tag1, "init");
    assert_eq!(ud1.borrow::<GridPoint>()?.x, 5);

    let delta = lua.create_userdata(GridPoint {
        x: 3,
        y: 2,
        label: "d".to_owned(),
    })?;
    let (tag2, pre_sum): (String, i64) = th.resume(delta)?;
    assert_eq!((tag2.as_str(), pre_sum), ("mm_add", 16));

    // Drive sort and gsub yields until finished.
    let mut resume_val = Value::Integer(100);
    let final_tuple: (i64, String, String, AnyUserData) = loop {
        let mv: luagee_mlua::MultiValue = th.resume(resume_val)?;
        if th.status() == ThreadStatus::Finished {
            break lua.unpack_multi(mv)?;
        }
        let (kind, payload): (String, Value) = lua.unpack_multi(mv)?;
        assert!(
            kind == "cmp" || kind == "gsub",
            "unexpected yield kind: {kind}"
        );
        resume_val = payload;
    };
    assert_eq!(final_tuple.0, 116);
    assert_eq!(final_tuple.1, "1,2,3,4");
    assert_eq!(final_tuple.2, "AB");
    assert_eq!(final_tuple.3.borrow::<GridPoint>()?.x, 8);
    assert_eq!(th.status(), ThreadStatus::Finished);

    // 2. Interleaved multi-coroutine scheduler with fuel exhaustion on a runaway thread.
    let make_counter: Function = lua
        .load(
            r#"
            return function(id, steps)
                local acc = 0
                for i = 1, steps do
                    acc = acc + id * i
                    coroutine.yield(acc)
                end
                return acc
            end
            "#,
        )
        .eval()?;
    let t1 = lua.create_thread(make_counter.clone())?;
    let t2 = lua.create_thread(make_counter)?;
    let mut trace = Vec::new();
    for step in 0..4 {
        let a: i64 = if step == 0 {
            t1.resume((1i64, 3i64))?
        } else {
            t1.resume(())?
        };
        let b: i64 = if step == 0 {
            t2.resume((10i64, 3i64))?
        } else {
            t2.resume(())?
        };
        trace.push((a, b));
    }
    assert_eq!(trace, vec![(1, 10), (3, 30), (6, 60), (6, 60)]);
    assert_eq!(t1.status(), ThreadStatus::Finished);
    assert_eq!(t2.status(), ThreadStatus::Finished);

    // Runaway coroutine hits Limit::FuelPerCall and transitions to Error/Unresumable.
    let tight = Lua::new_with_limits_and_keys(
        Limits::DEFAULT
            .with_fuel_per_call(1_000)
            .with_fuel_per_tick(5_000),
        Keys {
            hash: [1, 2],
            random: 3,
        },
    )?;
    let spin_fn: Function = tight
        .load("return function() coroutine.yield('ok'); while true do end end")
        .eval()?;
    let spin_th = tight.create_thread(spin_fn)?;
    assert_eq!(spin_th.resume::<String>(())?, "ok");
    assert!(matches!(
        spin_th.resume::<Value>(()),
        Err(Error::Limit(Limit::FuelPerCall))
    ));
    assert_eq!(spin_th.status(), ThreadStatus::Error);
    assert!(matches!(
        spin_th.resume::<Value>(()),
        Err(Error::CoroutineUnresumable)
    ));

    // 3. Cross-thread Send migration of a live suspended coroutine + userdata + callback.
    #[cfg(not(target_arch = "wasm32"))]
    {
        let drop_count = Arc::new(AtomicUsize::new(0));
        let drop_log = Arc::new(Mutex::new(Vec::new()));
        struct Tracked(i64, Arc<AtomicUsize>, Arc<Mutex<Vec<i64>>>);
        impl Drop for Tracked {
            fn drop(&mut self) {
                self.1.fetch_add(1, Ordering::SeqCst);
                self.2.lock().unwrap().push(self.0);
            }
        }
        impl UserData for Tracked {
            fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
                methods.add_method("id", |_, this, ()| Ok(this.0));
            }
        }

        let moved_lua = Lua::new_with_limits_and_keys(
            Limits::DEFAULT
                .with_fuel_per_call(100_000)
                .with_fuel_per_tick(100_000),
            Keys {
                hash: [7, 13],
                random: 19,
            },
        )?;
        let dc = Arc::clone(&drop_count);
        let dl = Arc::clone(&drop_log);
        moved_lua.globals().set(
            "make_tracked",
            moved_lua.create_function(move |lua, id: i64| {
                lua.create_userdata(Tracked(id, Arc::clone(&dc), Arc::clone(&dl)))
            })?,
        )?;
        let co_fn: Function = moved_lua
            .load(
                r#"
                return function()
                    local u = make_tracked(77)
                    local bonus = coroutine.yield(u:id())
                    return u:id() + bonus
                end
                "#,
            )
            .eval()?;
        let co_key = moved_lua.create_registry_value(moved_lua.create_thread(co_fn)?)?;
        let first: i64 = moved_lua.registry_value::<Thread>(&co_key)?.resume(())?;
        assert_eq!(first, 77);

        let moved_lua = std::thread::spawn(move || -> Result<Lua> {
            let th: Thread = moved_lua.registry_value(&co_key)?;
            let second: i64 = th.resume(23i64)?;
            assert_eq!(second, 100);
            moved_lua.remove_registry_value(co_key)?;
            moved_lua.gc_collect()?;
            moved_lua.gc_collect()?;
            Ok(moved_lua)
        })
        .join()
        .expect("worker thread panicked")?;

        drop(moved_lua);
        assert_eq!(drop_count.load(Ordering::SeqCst), 1);
        assert_eq!(*drop_log.lock().unwrap(), vec![77]);
    }

    Ok(())
}
