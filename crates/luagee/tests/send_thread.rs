//! Verifies that a live `luagee::Lua` interpreter (holding tables, closures, coroutines, userdata,
//! host callbacks, print sinks, loaders, and missing-read observers) can move across OS threads
//! while preserving bit-identical results, printed output, fuel accounting, and memory accounting.
#![cfg(not(target_arch = "wasm32"))]

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use luagee::{Keys, Limits, Lua, MathMode, ModuleName, Value};

#[derive(Debug, PartialEq)]
struct Counter {
    value: i64,
    label: String,
}

#[derive(Debug, PartialEq)]
struct RunSnapshot {
    printed: Vec<u8>,
    missing: Vec<Vec<u8>>,
    host_calls: u64,
    results: Vec<f64>,
    counter: i64,
    fuel_left: u64,
    memory: usize,
}

struct LiveHarness {
    lua: Lua,
    counter_ud: Value,
    printed: Arc<Mutex<Vec<u8>>>,
    missing: Arc<Mutex<Vec<Vec<u8>>>>,
    host_calls: Arc<AtomicU64>,
}

fn build_live_interpreter() -> LiveHarness {
    let limits = Limits::DEFAULT
        .with_fuel_per_call(1_000_000)
        .with_fuel_per_tick(4_000_000)
        .with_math_mode(MathMode::Deterministic);
    let keys = Keys {
        hash: [0x1122_3344_5566_7788, 0x99aa_bbcc_ddee_ff00],
        random: 0x0bad_5eed_1234_5678,
    };
    let mut lua = Lua::new(limits, keys).expect("interpreter");

    let printed = Arc::new(Mutex::new(Vec::new()));
    let print_sink = printed.clone();
    lua.set_print(Box::new(move |bytes| {
        print_sink.lock().unwrap().extend_from_slice(bytes);
    }));

    let missing = Arc::new(Mutex::new(Vec::new()));
    let miss_sink = missing.clone();
    let globals = lua.globals();
    lua.vm()
        .observe_missing_reads(
            &[globals],
            Some(Arc::new(move |_, name| {
                miss_sink.lock().unwrap().push(name.to_vec());
            })),
        )
        .expect("observer");

    lua.set_loader(|module: &ModuleName| match module.file().as_str() {
        "alpha.lua" => {
            Some(b"return { factor = 3, step = function(x) return x * 3 + 1 end }".to_vec())
        }
        _ => None,
    });

    let host_calls = Arc::new(AtomicU64::new(0));
    let calls_ref = host_calls.clone();
    let bump = lua
        .function(
            "bump",
            Arc::new(move |vm, args| {
                calls_ref.fetch_add(1, Ordering::Relaxed);
                let ud = vm.check_any(args, 0)?;
                let delta = vm.check_integer(args, 1)?;
                let next = {
                    let Some(counter) = vm.userdata_mut::<Counter>(ud) else {
                        return Err(vm.arg_error(args, 0, "counter expected"));
                    };
                    counter.value += delta;
                    counter.value
                };
                vm.results(&[Value::Number(next as f64)])
            }),
        )
        .expect("bump fn");
    lua.set_global("bump", bump).expect("set bump");

    let counter_ud = lua
        .userdata(
            Box::new(Counter {
                value: 10,
                label: "shared".to_owned(),
            }),
            None,
        )
        .expect("userdata");
    lua.pin(counter_ud).expect("pin userdata");
    lua.set_global("counter", counter_ud).expect("set counter");

    lua.exec(
        "stage1",
        br#"
        mod = require("alpha")
        state = { acc = 0, items = { a = 1, b = 2, c = 3 } }
        local base = 7
        adder = function(x)
            base = base + x
            return base
        end
        co = coroutine.create(function(start)
            local v = start
            for i = 1, 3 do
                v = mod.step(v) + adder(i)
                coroutine.yield(v)
            end
            return v + bump(counter, 5)
        end)
        local ok, first = coroutine.resume(co, 2)
        assert(ok)
        state.acc = state.acc + first + math.sin(0.5)
        print("stage1", first, bump(counter, 2), unknown_stage1)
        "#,
    )
    .expect("stage1");

    LiveHarness {
        lua,
        counter_ud,
        printed,
        missing,
        host_calls,
    }
}

fn run_stage2(lua: &mut Lua) {
    lua.exec(
        "stage2",
        br#"
        local ok, second = coroutine.resume(co)
        assert(ok)
        local order = {}
        for k, v in pairs(state.items) do
            order[#order + 1] = k .. "=" .. tostring(v)
        end
        state.items.d = second
        state.acc = state.acc + second + math.cos(0.75) + math.random(1, 1000)
        print("stage2", table.concat(order, ","), bump(counter, 3), unknown_stage2)
        "#,
    )
    .expect("stage2");
}

fn run_stage3(lua: &mut Lua) -> Vec<f64> {
    let out = lua
        .exec(
            "stage3",
            br#"
            local ok3, third = coroutine.resume(co)
            assert(ok3)
            local ok4, done = coroutine.resume(co)
            assert(ok4)
            state.acc = state.acc + third + done + math.exp(0.25)
            print("stage3", third, done, state.acc)
            return third, done, state.acc, adder(10)
            "#,
        )
        .expect("stage3");
    out.into_iter()
        .map(|v| match v {
            Value::Number(n) => n,
            other => panic!("expected number, got {other:?}"),
        })
        .collect()
}

fn snapshot(
    lua: &Lua,
    counter_ud: Value,
    printed: &Arc<Mutex<Vec<u8>>>,
    missing: &Arc<Mutex<Vec<Vec<u8>>>>,
    host_calls: &Arc<AtomicU64>,
    results: Vec<f64>,
) -> RunSnapshot {
    RunSnapshot {
        printed: printed.lock().unwrap().clone(),
        missing: missing.lock().unwrap().clone(),
        host_calls: host_calls.load(Ordering::Relaxed),
        results,
        counter: lua
            .userdata_ref::<Counter>(counter_ud)
            .expect("counter")
            .value,
        fuel_left: lua.tick_fuel_left(),
        memory: lua.memory(),
    }
}

#[test]
fn live_lua_moves_across_threads_with_exact_determinism() {
    // Reference: all three stages on one thread.
    let mut single = build_live_interpreter();
    run_stage2(&mut single.lua);
    let s_results = run_stage3(&mut single.lua);
    let expected = snapshot(
        &single.lua,
        single.counter_ud,
        &single.printed,
        &single.missing,
        &single.host_calls,
        s_results,
    );

    // Cross-thread: stage1 on main -> move to thread 1 for stage2 -> move to thread 2 for stage3 -> return to main.
    let LiveHarness {
        lua,
        counter_ud: ud,
        printed,
        missing,
        host_calls,
    } = build_live_interpreter();
    let lua = std::thread::spawn(move || {
        let mut lua = lua;
        run_stage2(&mut lua);
        lua
    })
    .join()
    .expect("thread 1");

    let (lua, results) = std::thread::spawn(move || {
        let mut lua = lua;
        let results = run_stage3(&mut lua);
        (lua, results)
    })
    .join()
    .expect("thread 2");

    let actual = snapshot(&lua, ud, &printed, &missing, &host_calls, results);
    assert_eq!(actual.printed, expected.printed);
    assert_eq!(actual.missing, expected.missing);
    assert_eq!(actual.host_calls, expected.host_calls);
    assert_eq!(actual.counter, expected.counter);
    assert_eq!(actual.fuel_left, expected.fuel_left);
    assert_eq!(actual.memory, expected.memory);
    assert_eq!(actual.results.len(), expected.results.len());
    for (a, b) in actual.results.iter().zip(expected.results.iter()) {
        assert_eq!(a.to_bits(), b.to_bits(), "bit-identical numeric result");
    }
}

#[test]
fn with_owned_retirement_in_coroutine_and_pcall_never_panics() {
    let limits = Limits::DEFAULT;
    let keys = Keys {
        hash: [11, 22],
        random: 33,
    };

    // Case 1: callback drops owned Lua (returns None) inside a resumed coroutine wrapped in pcall.
    let mut lua = Lua::new(limits, keys).expect("lua");
    let drop_vm = lua
        .function(
            "drop_vm",
            Arc::new(|vm, _| {
                vm.with_owned(|_owned| (None, ()));
                Ok(0)
            }),
        )
        .expect("drop_vm");
    lua.set_global("drop_vm", drop_vm).expect("set");
    let err = lua
        .exec(
            "co_retire",
            b"local co = coroutine.create(function() return pcall(drop_vm) end)
              return coroutine.resume(co)",
        )
        .expect_err("retiring inside coroutine must fail cleanly");
    assert!(
        err.to_string().contains("retired"),
        "expected retired error, got: {err}"
    );
    assert!(lua.vm_ref().is_retired());

    // Case 2: callback returns a different Lua interpreter -> treated as retired, never swaps VMs.
    let mut lua = Lua::new(limits, keys).expect("lua");
    let swap_vm = lua
        .function(
            "swap_vm",
            Arc::new(move |vm, _| {
                vm.with_owned(|_owned| {
                    let other = Lua::new(limits, keys).expect("other");
                    (Some(other), ())
                });
                Ok(0)
            }),
        )
        .expect("swap_vm");
    lua.set_global("swap_vm", swap_vm).expect("set");
    let err = lua
        .exec("swap_retire", b"return pcall(swap_vm)")
        .expect_err("swapping foreign interpreter must retire cleanly");
    assert!(
        err.to_string().contains("retired"),
        "expected retired error, got: {err}"
    );
    assert!(lua.vm_ref().is_retired());
}

#[test]
fn with_owned_enforces_active_call_fuel_and_forbids_budget_replacement() {
    use luagee::{Error, Limit};

    let limits = Limits::DEFAULT
        .with_fuel_per_call(2_000)
        .with_fuel_per_tick(4_000);
    let keys = Keys {
        hash: [101, 202],
        random: 303,
    };
    let mut lua = Lua::new(limits, keys).expect("lua");

    // 1. Calling Lua::with_budget inside an active callback must fail without corrupting active frames.
    let try_replace_budget = lua
        .function(
            "try_replace_budget",
            Arc::new(|vm, _| {
                let err = vm.with_owned(|mut owned| {
                    let (res, _) = owned.with_budget(1_000_000, Limit::FuelPerCall, |_| Ok(()));
                    (Some(owned), res)
                });
                assert!(
                    err.is_err(),
                    "with_budget inside callback must be refused without corrupting frames"
                );
                vm.results(&[Value::Number(99.0)])
            }),
        )
        .expect("fn");
    lua.set_global("try_replace_budget", try_replace_budget)
        .expect("set");
    let out = lua
        .exec(
            "nested",
            b"local function f() return try_replace_budget() + 1 end return f()",
        )
        .expect("outer frames intact");
    assert_eq!(out, vec![Value::Number(100.0)]);

    // 2. Lua::string / new_table / begin_tick / global inside with_owned must spend active call fuel, never refill.
    let spend_via_lua_api = lua
        .function(
            "spend_via_lua_api",
            Arc::new(|vm, _| {
                let res = vm.with_owned(|mut owned| {
                    owned.begin_tick();
                    let mut outcome = Ok(());
                    for _ in 0..500 {
                        if let Err(e) = owned.string(b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa") {
                            outcome = Err(e);
                            break;
                        }
                        if let Err(e) = owned.new_table() {
                            outcome = Err(e);
                            break;
                        }
                    }
                    (Some(owned), outcome)
                });
                match res {
                    Ok(()) => Ok(0),
                    Err(Error::Limit(limit)) => Err(luagee::LuaError::Limit(limit)),
                    Err(other) => Err(vm.error(other.to_string())),
                }
            }),
        )
        .expect("fn");
    lua.set_global("spend_via_lua_api", spend_via_lua_api)
        .expect("set");
    lua.begin_tick();
    let err = lua
        .exec("fuel_check", b"return pcall(spend_via_lua_api)")
        .expect_err("must exhaust active fuel_per_call despite begin_tick and Lua setup methods");
    assert_eq!(err, Error::Limit(Limit::FuelPerCall));
}

#[test]
fn host_clear_table_on_weak_metatable_during_marking_reconciles_weak_mode() {
    let mut lua = Lua::new(
        Limits::DEFAULT,
        Keys {
            hash: [7, 13],
            random: 19,
        },
    )
    .expect("lua");
    let clear_mt = lua
        .function(
            "clear_mt",
            Arc::new(|vm, args| {
                let Value::Table(mt) = vm.arg(args, 0) else {
                    return Err(vm.error("table expected"));
                };
                vm.clear_table(mt)?;
                Ok(0)
            }),
        )
        .expect("clear_mt");
    lua.set_global("clear_mt", clear_mt).expect("set");
    lua.set_gc_stress(luagee::GcStress::Incremental);

    // Build a weak-value table, clear its metatable (removing `__mode = "v"`) mid-execution under
    // incremental GC stress, and verify values written thereafter stay strongly rooted across GC!
    let out = lua
        .exec(
            "weak_clear",
            b"local mt = { __mode = 'v' }
              local t = setmetatable({}, mt)
              for i = 1, 50 do local _ = { i } end
              clear_mt(mt)
              t.kept = { 42 }
              collectgarbage('collect')
              collectgarbage('collect')
              return t.kept ~= nil and t.kept[1] == 42",
        )
        .expect("weak clear");
    assert_eq!(out, vec![Value::Boolean(true)]);
}

#[test]
fn run_cache_releases_collected_host_functions_after_gc() {
    struct DropCounter(Arc<AtomicUsize>);
    impl Drop for DropCounter {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    let drops = Arc::new(AtomicUsize::new(0));
    let mut lua = Lua::new(
        Limits::DEFAULT,
        Keys {
            hash: [7, 8],
            random: 9,
        },
    )
    .expect("lua");

    let guard = DropCounter(Arc::clone(&drops));
    let ephemeral = lua
        .function(
            "ephemeral",
            Arc::new(move |vm, _| {
                let _keep = &guard;
                vm.results(&[Value::Number(123.0)])
            }),
        )
        .expect("ephemeral");
    lua.set_global("ephemeral", ephemeral).expect("set");

    // Warm RunCache by invoking the host callback from Lua.
    let out = lua
        .exec("warm", b"return ephemeral() + ephemeral()")
        .expect("warm");
    assert_eq!(out, vec![Value::Number(246.0)]);
    assert_eq!(drops.load(Ordering::Relaxed), 0);

    // Unlink and run GC: RunCache must drop its cached Arc<HostFn> so the closure drops promptly.
    lua.set_global("ephemeral", Value::Nil).expect("clear");
    lua.collect().expect("collect");
    assert_eq!(drops.load(Ordering::Relaxed), 1);

    // Also verify inline GC inside `exec` releases cached Arc<HostFn> upon return.
    let drops2 = Arc::new(AtomicUsize::new(0));
    let guard2 = DropCounter(Arc::clone(&drops2));
    let ephemeral2 = lua
        .function(
            "ephemeral2",
            Arc::new(move |vm, _| {
                let _keep = &guard2;
                vm.results(&[Value::Number(7.0)])
            }),
        )
        .expect("ephemeral2");
    lua.set_global("ephemeral2", ephemeral2).expect("set2");
    let out2 = lua
        .exec(
            "inline_gc",
            b"local r = ephemeral2(); ephemeral2 = nil; collectgarbage('collect'); return r",
        )
        .expect("inline_gc");
    assert_eq!(out2, vec![Value::Number(7.0)]);
    assert_eq!(drops2.load(Ordering::Relaxed), 1);
}
