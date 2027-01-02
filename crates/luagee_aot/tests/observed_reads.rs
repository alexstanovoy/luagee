//! End-to-end adversarial regression tests for `observe_missing_reads` across both the
//! interpreter (`luagee`) and compiled AOT (`luagee_aot_rt`, closed and open modes).
//!
//! Covers:
//! 1. Nested large-key `__index` memory containment (stack-rooted keys, zero per-frame byte copies,
//!    strict OS resident/virtual memory bounds, GC stress survival, and exact observer/fuel parity).
//! 2. Exact observer neutrality (identical script results, `collectgarbage("count")`, and `u64`
//!    fuel with vs without `observe_missing_reads`).
//! 3. Zero memory leak when an intermediate host callback catches a panic unwinding out of
//!    `__index`, plus parked-coroutine miss delivery surviving an unrelated top-level caught panic
//!    without misreporting when a collected watched table's slot is reused.
//! 4. Parked coroutines without upvalues holding the key, and coroutines resurrected by a `__gc`
//!    finalizer while suspended inside `__index`.
//! 5. Linear GC sweep with dead tables/coroutines and O(1) oldest-first coroutine resume completion.

#![forbid(unsafe_code)]
#![cfg(feature = "compiler")]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use luagee_aot::compile::emit::Options;
use luagee_aot::compile::{Entry, Folders, Given, Host, Source, compile_hosted};

const OBSERVED_SCRIPT: &str = r#"
function RunNestedLargeKey(depth_limit, key_len)
  local depth, most = 0, 0
  local key = ("k"):rep(key_len)
  setmetatable(_G, {
    __index = function(t, k)
      depth = depth + 1
      if depth > most then most = depth end
      if depth < depth_limit then
        local _ = t[k]
      end
      depth = depth - 1
      return nil
    end,
  })
  local v = _G[key]
  setmetatable(_G, nil)
  return most, v == nil
end

function RunNestedDistinctKeys(depth_limit, key_len)
  local depth, most = 0, 0
  setmetatable(_G, {
    __index = function(t, k)
      depth = depth + 1
      if depth > most then most = depth end
      local len = #k
      k = nil
      if depth < depth_limit then
        local next_key = string.char(65 + (depth % 26)):rep(len)
        local _ = t[next_key]
      end
      depth = depth - 1
      return nil
    end,
  })
  local v = _G[("A"):rep(key_len)]
  setmetatable(_G, nil)
  return most, v == nil
end

function RunNestedForceCollect(depth_limit, key_len)
  local depth, most = 0, 0
  setmetatable(_G, {
    __index = function(t, k)
      depth = depth + 1
      if depth > most then most = depth end
      local len = #k
      k = nil
      collectgarbage("collect")
      if depth < depth_limit then
        local next_key = string.char(65 + (depth % 26)):rep(len)
        local _ = t[next_key]
      end
      depth = depth - 1
      return nil
    end,
  })
  local v = _G[("A"):rep(key_len)]
  setmetatable(_G, nil)
  return most, v == nil
end

function RunObserverNeutrality(key_len)
  local count_inside = 0
  setmetatable(_G, {
    __index = function(t, k)
      k = nil
      collectgarbage("collect")
      collectgarbage("collect")
      count_inside = collectgarbage("count")
      return nil
    end,
  })
  local v = _G[("N"):rep(key_len)]
  setmetatable(_G, nil)
  collectgarbage("collect")
  local count_after = collectgarbage("count")
  return count_inside, count_after, v == nil
end

function RunCaughtPanicOnce(i, key_len)
  setmetatable(_G, {
    __index = function(t, k)
      HostPanic()
      return nil
    end,
  })
  local prefix = tostring(i) .. "_"
  local key = prefix .. ("p"):rep(key_len - #prefix)
  HostCatch(function()
    local _ = _G[key]
  end)
  setmetatable(_G, nil)
  return true
end

function ProbeAfterPanic(key_len)
  setmetatable(_G, {
    __index = function(t, k)
      return nil
    end,
  })
  local v = _G[("Q"):rep(key_len)]
  setmetatable(_G, nil)
  return v == nil
end

function StartParkedForPanic(key_len)
  setmetatable(_G, {
    __index = function(t, k)
      k = nil
      coroutine.yield()
      return nil
    end,
  })
  local co = coroutine.create(function()
    return _G[("S"):rep(key_len)]
  end)
  local ok = coroutine.resume(co)
  assert(ok)
  ParkedAfterPanic = co
  return true
end

function TriggerTopLevelPanic()
  HostPanic()
end

function ResumeParkedDuringNestedIndex(outer_key_len)
  local co = ParkedAfterPanic
  ParkedAfterPanic = nil
  setmetatable(_G, {
    __index = function(t, k)
      k = nil
      local ok, val = coroutine.resume(co)
      assert(ok and val == nil)
      return nil
    end,
  })
  local v = _G[("O"):rep(outer_key_len)]
  setmetatable(_G, nil)
  return v == nil
end

function StartParkedOnWatchedTable(t)
  local inner = setmetatable({}, {
    __index = function(_, k)
      k = nil
      coroutine.yield()
      return nil
    end,
  })
  setmetatable(t, { __index = inner })
  TempWatched = t
  local co = coroutine.create(function()
    return TempWatched[("W"):rep(4096)]
  end)
  t = nil
  local ok = coroutine.resume(co)
  assert(ok)
  TempWatched = nil
  ParkedOnWatched = co
  return true
end

function ResumeParkedOnWatchedTable()
  local co = ParkedOnWatched
  ParkedOnWatched = nil
  local ok, val = coroutine.resume(co)
  assert(ok and val == nil)
  return true
end

function ProbeWatchedTable(t)
  return t.fresh_miss == nil
end

function RunParkedNoUpvalue(key_len)
  setmetatable(_G, {
    __index = function(t, k)
      k = nil
      collectgarbage("collect")
      coroutine.yield()
      collectgarbage("collect")
      return nil
    end,
  })
  local co = coroutine.create(function()
    return _G[("U"):rep(key_len)]
  end)
  local ok = coroutine.resume(co)
  assert(ok)
  collectgarbage("collect")
  collectgarbage("collect")
  local ok2, val = coroutine.resume(co)
  setmetatable(_G, nil)
  assert(ok2 and val == nil)
  return true
end

function RunResurrectedCoroutine(key_len)
  local revived = nil
  setmetatable(_G, {
    __index = function(t, k)
      k = nil
      coroutine.yield()
      return nil
    end,
  })
  do
    local co = coroutine.create(function()
      return _G[("R"):rep(key_len)]
    end)
    local ok = coroutine.resume(co)
    assert(ok)
    local p = newproxy(true)
    getmetatable(p).__gc = function()
      revived = co
    end
  end
  collectgarbage("collect")
  assert(revived ~= nil, "finalizer did not resurrect coroutine")
  local ok2, val = coroutine.resume(revived)
  revived = nil
  setmetatable(_G, nil)
  assert(ok2 and val == nil)
  return true
end

function RunParkedSweep(parked_count, dead_tables, resume_count)
  setmetatable(_G, {
    __index = function(t, k)
      coroutine.yield(k)
      return nil
    end,
  })
  local parked = {}
  for i = 1, parked_count do
    local key = "missing_key_" .. (i % 64)
    local co = coroutine.create(function()
      return _G[key]
    end)
    local ok = coroutine.resume(co)
    assert(ok)
    parked[i] = co
  end
  for i = 1, dead_tables do
    local dead = { i }
  end
  local resumed = 0
  for i = 1, resume_count do
    local ok, val = coroutine.resume(parked[i])
    assert(ok and val == nil)
    resumed = resumed + 1
  end
  parked = nil
  setmetatable(_G, nil)
  return resumed
end

function ParkOldestFirst(parked_count)
  setmetatable(_G, {
    __index = function(t, k)
      coroutine.yield()
      return nil
    end,
  })
  local parked = {}
  local keys = {}
  for i = 0, 63 do
    keys[i] = "oldest_key_" .. i
  end
  for i = 1, parked_count do
    local k = keys[i % 64]
    local co = coroutine.create(function()
      return _G[k]
    end)
    local ok = coroutine.resume(co)
    assert(ok)
    parked[i] = co
  end
  OldestParked = parked
  return #parked
end

function ResumeOldestFirst(resume_count)
  local parked = OldestParked
  OldestParked = nil
  local resumed = 0
  for i = 1, resume_count do
    local ok, val = coroutine.resume(parked[i])
    assert(ok and val == nil)
    resumed = resumed + 1
  end
  parked = nil
  setmetatable(_G, nil)
  return resumed
end
"#;

const RUNNER_MAIN: &str = r##"
#![forbid(unsafe_code)]

mod closed_prog;
mod half_even_prog;
mod half_odd_prog;
mod open_prog;

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const SCRIPT: &str = include_str!("scripts/observed.lua");
const HASH: [u64; 2] = [0x1122_3344_5566_7788, 0x99aa_bbcc_ddee_ff00];
const BUDGET: u64 = 500_000_000;
const NESTED_DEPTH: i64 = 1_500;
const LARGE_KEY_LEN: i64 = 262_144;
const STRESS_DEPTH: i64 = 24;
const STRESS_KEY_LEN: i64 = 8_192;
const NEUTRALITY_KEY_LEN: i64 = 1_048_576;
const LEAK_ITERS: i64 = 256;
const LEAK_KEY_LEN: i64 = 65_536;
const PARKED_COUNT: i64 = 16_000;
const DEAD_TABLES: i64 = 400_000;
const RESUME_COUNT: i64 = 64;
const OLDEST_PARKED: i64 = 80_000;
const OLDEST_RESUMED: i64 = 40_000;

#[derive(Debug, PartialEq, Eq)]
struct NestedOutcome {
    depth: i64,
    was_nil: bool,
    fuel: u64,
    memory: usize,
    misses: Vec<(usize, u8, u8)>,
}

#[derive(Debug, PartialEq)]
struct NeutralityOutcome {
    count_inside: f64,
    count_after: f64,
    was_nil: bool,
    fuel: u64,
    misses: Vec<(usize, u8, u8)>,
}

#[derive(Debug, PartialEq, Eq)]
struct SimpleOutcome {
    ok: bool,
    fuel: u64,
    misses: Vec<(usize, u8, u8)>,
}

#[derive(Debug, PartialEq, Eq)]
struct ParkedOutcome {
    resumed: i64,
    fuel: u64,
    misses: Vec<Vec<u8>>,
    wall: Duration,
    collect_wall: Duration,
}

macro_rules! install_uniform_observer {
    ($lua:expr, $misses:expr) => {{
        let globals = $lua.globals();
        let cap = Arc::clone(&$misses);
        $lua.vm()
            .observe_missing_reads(
                &[globals],
                Some(Arc::new(move |table, key| {
                    assert_eq!(table, globals, "unexpected table in observer");
                    let first = key.first().copied().unwrap_or(0);
                    let last = key.last().copied().unwrap_or(0);
                    assert!(
                        key.iter().all(|&b| b == first),
                        "observed key bytes corrupted (len={})",
                        key.len()
                    );
                    cap.lock().expect("lock").push((key.len(), first, last));
                })),
            )
            .expect("observe_missing_reads");
    }};
}

macro_rules! run_nested_engine {
    ($engine:path, $lua_expr:expr, $func:expr, $depth:expr, $key_len:expr, $observe:expr, $stress:expr) => {{
        use $engine as engine;
        let mut lua: engine::Lua = $lua_expr;
        lua.set_gc_stress($stress);
        let misses: Arc<Mutex<Vec<(usize, u8, u8)>>> = Arc::new(Mutex::new(Vec::new()));
        if $observe {
            install_uniform_observer!(lua, misses);
        }
        let chunk = lua.load("observed", SCRIPT.as_bytes()).expect("load");
        lua.call(chunk, &[]).expect("init");
        let func = lua.global($func).expect("func");
        lua.begin_tick();
        let before = lua.tick_fuel_left();
        let out = lua
            .call(
                func,
                &[
                    engine::Value::Number($depth as f64),
                    engine::Value::Number($key_len as f64),
                ],
            )
            .expect("call nested");
        let fuel = before - lua.tick_fuel_left();
        let memory = lua.memory();
        let depth = match out[0] {
            engine::Value::Number(n) => n as i64,
            other => panic!("expected depth number, got {other:?}"),
        };
        let was_nil = out[1] == engine::Value::Boolean(true);
        let misses = std::mem::take(&mut *misses.lock().expect("lock"));
        NestedOutcome {
            depth,
            was_nil,
            fuel,
            memory,
            misses,
        }
    }};
}

macro_rules! run_neutrality_engine {
    ($engine:path, $lua_expr:expr, $key_len:expr, $observe:expr) => {{
        use $engine as engine;
        let mut lua: engine::Lua = $lua_expr;
        let misses: Arc<Mutex<Vec<(usize, u8, u8)>>> = Arc::new(Mutex::new(Vec::new()));
        if $observe {
            install_uniform_observer!(lua, misses);
        }
        let chunk = lua.load("observed", SCRIPT.as_bytes()).expect("load");
        lua.call(chunk, &[]).expect("init");
        let func = lua.global("RunObserverNeutrality").expect("func");
        lua.begin_tick();
        let before = lua.tick_fuel_left();
        let out = lua
            .call(func, &[engine::Value::Number($key_len as f64)])
            .expect("call neutrality");
        let fuel = before - lua.tick_fuel_left();
        let count_inside = match out[0] {
            engine::Value::Number(n) => n,
            other => panic!("expected count_inside number, got {other:?}"),
        };
        let count_after = match out[1] {
            engine::Value::Number(n) => n,
            other => panic!("expected count_after number, got {other:?}"),
        };
        let was_nil = out[2] == engine::Value::Boolean(true);
        let misses = std::mem::take(&mut *misses.lock().expect("lock"));
        NeutralityOutcome {
            count_inside,
            count_after,
            was_nil,
            fuel,
            misses,
        }
    }};
}

macro_rules! run_simple_engine {
    ($engine:path, $lua_expr:expr, $func:expr, $key_len:expr, $observe:expr, $stress:expr) => {{
        use $engine as engine;
        let mut lua: engine::Lua = $lua_expr;
        lua.set_gc_stress($stress);
        let misses: Arc<Mutex<Vec<(usize, u8, u8)>>> = Arc::new(Mutex::new(Vec::new()));
        if $observe {
            install_uniform_observer!(lua, misses);
        }
        let chunk = lua.load("observed", SCRIPT.as_bytes()).expect("load");
        lua.call(chunk, &[]).expect("init");
        let func = lua.global($func).expect("func");
        lua.begin_tick();
        let before = lua.tick_fuel_left();
        let out = lua
            .call(func, &[engine::Value::Number($key_len as f64)])
            .expect("call simple");
        let fuel = before - lua.tick_fuel_left();
        let ok = out[0] == engine::Value::Boolean(true);
        let misses = std::mem::take(&mut *misses.lock().expect("lock"));
        SimpleOutcome { ok, fuel, misses }
    }};
}

macro_rules! run_parked_engine {
    ($engine:path, $lua_expr:expr, $func:expr, $args:expr, $observe:expr) => {{
        use $engine as engine;
        let mut lua: engine::Lua = $lua_expr;
        let misses: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));
        let globals = lua.globals();
        if $observe {
            let cap = Arc::clone(&misses);
            lua.vm()
                .observe_missing_reads(
                    &[globals],
                    Some(Arc::new(move |table, key| {
                        assert_eq!(table, globals, "unexpected table in observer");
                        cap.lock().expect("lock").push(key.to_vec());
                    })),
                )
                .expect("observe_missing_reads");
        }
        let chunk = lua.load("observed", SCRIPT.as_bytes()).expect("load");
        lua.call(chunk, &[]).expect("init");
        let func = lua.global($func).expect($func);
        let call_args: Vec<engine::Value> = $args
            .iter()
            .map(|&n| engine::Value::Number(n as f64))
            .collect();
        lua.begin_tick();
        let before = lua.tick_fuel_left();
        let start = Instant::now();
        let out = lua.call(func, &call_args).expect($func);
        let wall = start.elapsed();
        let fuel = before - lua.tick_fuel_left();
        let collect_start = Instant::now();
        lua.collect().expect("final collect");
        let collect_wall = collect_start.elapsed();
        let resumed = match out[0] {
            engine::Value::Number(n) => n as i64,
            other => panic!("expected resumed number, got {other:?}"),
        };
        let misses = std::mem::take(&mut *misses.lock().expect("lock"));
        ParkedOutcome {
            resumed,
            fuel,
            misses,
            wall,
            collect_wall,
        }
    }};
}

fn interp_limits(memory: usize) -> luagee::Limits {
    luagee::Limits::DEFAULT
        .with_memory(memory)
        .with_fuel_per_call(BUDGET)
        .with_fuel_per_tick(BUDGET)
}

fn aot_limits(memory: usize) -> luagee_aot_rt::host::Limits {
    luagee_aot_rt::host::Limits::DEFAULT
        .with_memory(memory)
        .with_fuel_per_call(BUDGET)
        .with_fuel_per_tick(BUDGET)
}

fn make_interp(memory: usize) -> luagee::Lua {
    luagee::Lua::new(
        interp_limits(memory),
        luagee::Keys {
            hash: HASH,
            random: 0,
        },
    )
    .expect("interp")
}

fn make_aot(
    prog: &'static luagee_aot_rt::rt::Program,
    memory: usize,
    stack_bytes: usize,
) -> luagee_aot_rt::host::Lua {
    let mut lua = luagee_aot_rt::host::Lua::open(
        prog,
        aot_limits(memory),
        luagee_aot_rt::host::Keys {
            hash: HASH,
            random: 0,
        },
    );
    lua.set_stack_bytes(stack_bytes);
    install_panic_helpers_aot(&mut lua, Arc::new(AtomicUsize::new(0)));
    lua
}

fn install_panic_helpers_aot(lua: &mut luagee_aot_rt::host::Lua, caught_count: Arc<AtomicUsize>) {
    let catch_fn = lua
        .function(
            "HostCatch",
            Arc::new(move |vm, args| {
                let f = vm.arg(args, 0);
                let unwound = catch_unwind(AssertUnwindSafe(|| vm.call(f, &[])));
                assert!(unwound.is_err(), "expected HostPanic to unwind");
                caught_count.fetch_add(1, Ordering::SeqCst);
                Ok(0)
            }),
        )
        .expect("HostCatch");
    lua.set_global("HostCatch", catch_fn).expect("set HostCatch");
    let panic_fn = lua
        .function(
            "HostPanic",
            Arc::new(|_, _| panic!("intentional host panic during __index")),
        )
        .expect("HostPanic");
    lua.set_global("HostPanic", panic_fn).expect("set HostPanic");
}

fn vm_hwm_kib() -> Option<usize> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    status.lines().find_map(|line| {
        let rest = line.strip_prefix("VmHWM:")?;
        rest.split_whitespace().next()?.parse().ok()
    })
}

fn check_nested_memory_aot(
    prog: &'static luagee_aot_rt::rt::Program,
    mem_limit: usize,
    stack: usize,
) -> (NestedOutcome, usize) {
    let (aot_obs, aot_plain) = std::thread::Builder::new()
        .stack_size(stack)
        .spawn(move || {
            let obs = run_nested_engine!(
                luagee_aot_rt::host,
                make_aot(prog, mem_limit, stack),
                "RunNestedLargeKey",
                NESTED_DEPTH,
                LARGE_KEY_LEN,
                true,
                luagee_aot_rt::host::GcStress::Off
            );
            let plain = run_nested_engine!(
                luagee_aot_rt::host,
                make_aot(prog, mem_limit, stack),
                "RunNestedLargeKey",
                NESTED_DEPTH,
                LARGE_KEY_LEN,
                false,
                luagee_aot_rt::host::GcStress::Off
            );
            (obs, plain)
        })
        .expect("spawn")
        .join()
        .expect("join");

    assert_eq!(aot_obs.depth, NESTED_DEPTH);
    assert!(aot_obs.was_nil);
    assert_eq!(aot_obs.misses.len(), NESTED_DEPTH as usize);
    assert!(aot_obs.misses.iter().all(|&(len, first, last)| {
        len == LARGE_KEY_LEN as usize && first == b'k' && last == b'k'
    }));
    assert_eq!(aot_obs.fuel, aot_plain.fuel, "observer changed AOT fuel");
    assert!(
        aot_obs.memory < 4 << 20,
        "AOT reported memory too high: {}",
        aot_obs.memory
    );
    let hwm_kib = vm_hwm_kib().unwrap_or(0);
    if hwm_kib > 0 {
        assert!(
            hwm_kib < 96 * 1024,
            "AOT VmHWM grew to {hwm_kib} KiB (nested key copies bypassed memory containment)"
        );
    }
    (aot_obs, hwm_kib)
}

fn run_nested_memory(mode: &str) {
    let mem_limit = 8 << 20;
    let stack = 16 << 20;
    let prog = match mode {
        "closed" => &closed_prog::PROGRAM,
        "open" => &open_prog::PROGRAM,
        "half_odd" => &half_odd_prog::PROGRAM,
        "half_even" => &half_even_prog::PROGRAM,
        other => panic!("unknown mode: {other}"),
    };
    let (aot_obs, hwm_kib) = check_nested_memory_aot(prog, mem_limit, stack);
    let interp_obs = run_nested_engine!(
        luagee,
        make_interp(mem_limit),
        "RunNestedLargeKey",
        NESTED_DEPTH,
        LARGE_KEY_LEN,
        true,
        luagee::GcStress::Off
    );
    let interp_plain = run_nested_engine!(
        luagee,
        make_interp(mem_limit),
        "RunNestedLargeKey",
        NESTED_DEPTH,
        LARGE_KEY_LEN,
        false,
        luagee::GcStress::Off
    );
    assert_eq!(interp_obs.fuel, interp_plain.fuel);
    assert_eq!(aot_obs.fuel, interp_obs.fuel, "AOT vs interpreter fuel drift");
    assert_eq!(aot_obs.misses, interp_obs.misses);
    println!(
        "NESTED_MEMORY_OK:{mode}:fuel={}:mem={}:hwm_kib={hwm_kib}",
        aot_obs.fuel, aot_obs.memory
    );
}

fn expected_distinct_misses(depth: i64, key_len: i64) -> Vec<(usize, u8, u8)> {
    (0..depth)
        .rev()
        .map(|d| {
            let byte = b'A' + (d % 26) as u8;
            (key_len as usize, byte, byte)
        })
        .collect()
}

fn run_aot_nested_pair(
    prog: &'static luagee_aot_rt::rt::Program,
    func: &'static str,
    a_stress: luagee_aot_rt::host::GcStress,
) -> (NestedOutcome, NestedOutcome) {
    let (mem_limit, stack) = (32 << 20, 16 << 20);
    std::thread::Builder::new()
        .stack_size(stack)
        .spawn(move || {
            let obs = run_nested_engine!(
                luagee_aot_rt::host,
                make_aot(prog, mem_limit, stack),
                func,
                STRESS_DEPTH,
                STRESS_KEY_LEN,
                true,
                a_stress
            );
            let plain = run_nested_engine!(
                luagee_aot_rt::host,
                make_aot(prog, mem_limit, stack),
                func,
                STRESS_DEPTH,
                STRESS_KEY_LEN,
                false,
                a_stress
            );
            (obs, plain)
        })
        .expect("spawn")
        .join()
        .expect("join")
}

fn check_aot_gc_stress_mode(
    mode: &str,
    label: &str,
    prog: &'static luagee_aot_rt::rt::Program,
    a_stress: luagee_aot_rt::host::GcStress,
    baseline_fuel: u64,
    want_misses: &[(usize, u8, u8)],
) {
    let (obs, plain) = run_aot_nested_pair(prog, "RunNestedDistinctKeys", a_stress);
    let (forced_obs, forced_plain) = run_aot_nested_pair(prog, "RunNestedForceCollect", a_stress);
    assert_eq!(obs.depth, STRESS_DEPTH, "{mode}/{label}");
    assert!(obs.was_nil, "{mode}/{label}");
    assert_eq!(obs.misses, want_misses, "{mode}/{label} distinct misses");
    assert_eq!(obs.fuel, plain.fuel, "{mode}/{label} observer fuel drift");
    assert_eq!(
        obs.fuel, baseline_fuel,
        "{mode}/{label} vs interp baseline fuel drift"
    );
    assert_eq!(forced_obs.depth, STRESS_DEPTH, "{mode}/{label} forced");
    assert!(forced_obs.was_nil, "{mode}/{label} forced");
    assert_eq!(
        forced_obs.misses, want_misses,
        "{mode}/{label} forced misses"
    );
    assert_eq!(
        forced_obs.fuel, forced_plain.fuel,
        "{mode}/{label} forced observer fuel drift"
    );
}

fn run_interp_distinct(
    mem_limit: usize,
    observe: bool,
    stress: luagee::GcStress,
) -> NestedOutcome {
    run_nested_engine!(
        luagee,
        make_interp(mem_limit),
        "RunNestedDistinctKeys",
        STRESS_DEPTH,
        STRESS_KEY_LEN,
        observe,
        stress
    )
}

fn run_nested_gc_stress() {
    let mem_limit = 32 << 20;
    let want_misses = expected_distinct_misses(STRESS_DEPTH, STRESS_KEY_LEN);
    let interp_base = run_interp_distinct(mem_limit, true, luagee::GcStress::Off);
    assert_eq!(interp_base.misses, want_misses, "interp off misses");
    for (label, i_stress, a_stress, check_interp_fuel) in [
        (
            "incremental",
            luagee::GcStress::Incremental,
            luagee_aot_rt::host::GcStress::Incremental,
            true,
        ),
        (
            "full",
            luagee::GcStress::Full,
            luagee_aot_rt::host::GcStress::Full,
            false,
        ),
    ] {
        let interp_obs = run_interp_distinct(mem_limit, true, i_stress);
        let interp_plain = run_interp_distinct(mem_limit, false, i_stress);
        assert_eq!(interp_obs.misses, want_misses, "interp {label} misses");
        assert_eq!(
            interp_obs.fuel, interp_plain.fuel,
            "interp {label} observer fuel drift"
        );
        if check_interp_fuel {
            assert_eq!(
                interp_obs.fuel, interp_base.fuel,
                "interp {label} vs off fuel drift"
            );
        }
        for (mode, prog) in [
            ("closed", &closed_prog::PROGRAM),
            ("open", &open_prog::PROGRAM),
            ("half_odd", &half_odd_prog::PROGRAM),
            ("half_even", &half_even_prog::PROGRAM),
        ] {
            check_aot_gc_stress_mode(mode, label, prog, a_stress, interp_base.fuel, &want_misses);
        }
    }
    println!("NESTED_GC_STRESS_OK");
}

fn assert_neutral_pair(label: &str, obs: &NeutralityOutcome, plain: &NeutralityOutcome) {
    assert!(obs.was_nil && plain.was_nil, "{label}: expected nil");
    assert_eq!(
        obs.count_inside.to_bits(),
        plain.count_inside.to_bits(),
        "{label}: observer changed collectgarbage('count') inside __index ({} vs {})",
        obs.count_inside,
        plain.count_inside
    );
    assert_eq!(
        obs.count_after.to_bits(),
        plain.count_after.to_bits(),
        "{label}: observer changed collectgarbage('count') after __index ({} vs {})",
        obs.count_after,
        plain.count_after
    );
    assert_eq!(
        obs.fuel, plain.fuel,
        "{label}: observer changed fuel ({} vs {})",
        obs.fuel, plain.fuel
    );
    assert!(
        obs.count_inside >= 1024.0,
        "{label}: 1 MiB key was not kept alive inside __index ({})",
        obs.count_inside
    );
    assert!(
        obs.count_after < 512.0,
        "{label}: 1 MiB key was not collected after __index ({})",
        obs.count_after
    );
    assert_eq!(
        obs.misses,
        vec![(NEUTRALITY_KEY_LEN as usize, b'N', b'N')],
        "{label}: unexpected misses"
    );
    assert!(plain.misses.is_empty());
}

fn run_observer_neutrality() {
    let mem_limit = 32 << 20;
    let stack = 16 << 20;
    let interp_obs = run_neutrality_engine!(luagee, make_interp(mem_limit), NEUTRALITY_KEY_LEN, true);
    let interp_plain =
        run_neutrality_engine!(luagee, make_interp(mem_limit), NEUTRALITY_KEY_LEN, false);
    assert_neutral_pair("interp", &interp_obs, &interp_plain);

    for (mode, prog) in [
        ("closed", &closed_prog::PROGRAM),
        ("open", &open_prog::PROGRAM),
        ("half_odd", &half_odd_prog::PROGRAM),
        ("half_even", &half_even_prog::PROGRAM),
    ] {
        let (obs, plain) = std::thread::Builder::new()
            .stack_size(stack)
            .spawn(move || {
                let obs = run_neutrality_engine!(
                    luagee_aot_rt::host,
                    make_aot(prog, mem_limit, stack),
                    NEUTRALITY_KEY_LEN,
                    true
                );
                let plain = run_neutrality_engine!(
                    luagee_aot_rt::host,
                    make_aot(prog, mem_limit, stack),
                    NEUTRALITY_KEY_LEN,
                    false
                );
                (obs, plain)
            })
            .expect("spawn")
            .join()
            .expect("join");
        assert_neutral_pair(mode, &obs, &plain);
        println!(
            "OBSERVER_NEUTRALITY_OK:{mode}:fuel={}:count_inside={:.1}",
            obs.fuel, obs.count_inside
        );
    }
}

fn check_caught_panic_leak_mode(mode: &'static str, prog: &'static luagee_aot_rt::rt::Program) {
    let mem_limit = 32 << 20;
    let stack = 16 << 20;
    let (baseline, after, caught, probe_misses) = std::thread::Builder::new()
        .stack_size(stack)
        .spawn(move || {
            let mut lua = make_aot(prog, mem_limit, stack);
            let caught_count = Arc::new(AtomicUsize::new(0));
            install_panic_helpers_aot(&mut lua, Arc::clone(&caught_count));
            let misses: Arc<Mutex<Vec<(usize, u8, u8)>>> = Arc::new(Mutex::new(Vec::new()));
            install_uniform_observer!(lua, misses);
            let chunk = lua.load("observed", SCRIPT.as_bytes()).expect("load");
            lua.call(chunk, &[]).expect("init");
            lua.collect().expect("base collect 1");
            lua.collect().expect("base collect 2");
            let baseline = lua.memory();

            let leak_fn = lua.global("RunCaughtPanicOnce").expect("RunCaughtPanicOnce");
            for i in 1..=LEAK_ITERS {
                lua.begin_tick();
                let out = lua
                    .call(
                        leak_fn,
                        &[
                            luagee_aot_rt::host::Value::Number(i as f64),
                            luagee_aot_rt::host::Value::Number(LEAK_KEY_LEN as f64),
                        ],
                    )
                    .expect("call RunCaughtPanicOnce");
                assert_eq!(out[0], luagee_aot_rt::host::Value::Boolean(true));
            }
            lua.collect().expect("after collect 1");
            lua.collect().expect("after collect 2");
            let after = lua.memory();
            assert!(
                misses.lock().expect("lock").is_empty(),
                "{mode}: panicked __index calls must not fire observer"
            );

            let probe = lua.global("ProbeAfterPanic").expect("ProbeAfterPanic");
            let out = lua
                .call(probe, &[luagee_aot_rt::host::Value::Number(4_096.0)])
                .expect("probe");
            assert_eq!(out[0], luagee_aot_rt::host::Value::Boolean(true));
            let probe_misses = std::mem::take(&mut *misses.lock().expect("lock"));
            (baseline, after, caught_count.load(Ordering::SeqCst), probe_misses)
        })
        .expect("spawn")
        .join()
        .expect("join");

    assert_eq!(caught, LEAK_ITERS as usize, "{mode}: caught count");
    assert!(
        after <= baseline + 64 * 1024,
        "{mode}: caught panics leaked memory (baseline={baseline}, after={after})"
    );
    assert_eq!(probe_misses, vec![(4_096, b'Q', b'Q')], "{mode}: probe miss");
    println!("CAUGHT_PANIC_LEAK_OK:{mode}:baseline={baseline}:after={after}");
}

fn run_caught_panic_leak() {
    for (mode, prog) in [
        ("closed", &closed_prog::PROGRAM),
        ("open", &open_prog::PROGRAM),
        ("half_odd", &half_odd_prog::PROGRAM),
        ("half_even", &half_even_prog::PROGRAM),
    ] {
        check_caught_panic_leak_mode(mode, prog);
    }
}

fn check_parked_survives_panic_mode(mode: &'static str, prog: &'static luagee_aot_rt::rt::Program) {
    let mem_limit = 32 << 20;
    let stack = 16 << 20;
    let reported = std::thread::Builder::new()
        .stack_size(stack)
        .spawn(move || {
            let mut lua = make_aot(prog, mem_limit, stack);
            let caught_count = Arc::new(AtomicUsize::new(0));
            install_panic_helpers_aot(&mut lua, caught_count);
            let misses: Arc<Mutex<Vec<(usize, u8, u8)>>> = Arc::new(Mutex::new(Vec::new()));
            install_uniform_observer!(lua, misses);
            let chunk = lua.load("observed", SCRIPT.as_bytes()).expect("load");
            lua.call(chunk, &[]).expect("init");

            let start = lua
                .global("StartParkedForPanic")
                .expect("StartParkedForPanic");
            let out = lua
                .call(start, &[luagee_aot_rt::host::Value::Number(16_384.0)])
                .expect("start parked");
            assert_eq!(out[0], luagee_aot_rt::host::Value::Boolean(true));

            let trigger = lua
                .global("TriggerTopLevelPanic")
                .expect("TriggerTopLevelPanic");
            let unwound = catch_unwind(AssertUnwindSafe(|| lua.call(trigger, &[])));
            assert!(unwound.is_err(), "{mode}: top-level panic must unwind");

            lua.collect().expect("collect 1 after panic");
            lua.collect().expect("collect 2 after panic");

            let resume = lua
                .global("ResumeParkedDuringNestedIndex")
                .expect("ResumeParkedDuringNestedIndex");
            let out2 = lua
                .call(resume, &[luagee_aot_rt::host::Value::Number(8_192.0)])
                .expect("resume parked");
            assert_eq!(out2[0], luagee_aot_rt::host::Value::Boolean(true));
            std::mem::take(&mut *misses.lock().expect("lock"))
        })
        .expect("spawn")
        .join()
        .expect("join");

    assert_eq!(
        reported,
        vec![(16_384, b'S', b'S'), (8_192, b'O', b'O')],
        "{mode}: parked coroutine report lost or slot reuse collided after top-level panic"
    );
    println!("PARKED_SURVIVES_PANIC_OK:{mode}");
}

fn run_parked_survives_panic() {
    for (mode, prog) in [
        ("closed", &closed_prog::PROGRAM),
        ("open", &open_prog::PROGRAM),
        ("half_odd", &half_odd_prog::PROGRAM),
        ("half_even", &half_even_prog::PROGRAM),
    ] {
        check_parked_survives_panic_mode(mode, prog);
    }
}

fn run_table_slot_reuse_once(
    mode: &'static str,
    prog: &'static luagee_aot_rt::rt::Program,
    mem_limit: usize,
    stack: usize,
) -> (Vec<Vec<u8>>, Vec<Vec<u8>>) {
    let mut lua = make_aot(prog, mem_limit, stack);
    install_panic_helpers_aot(&mut lua, Arc::new(AtomicUsize::new(0)));
    let chunk = lua.load("observed", SCRIPT.as_bytes()).expect("load");
    lua.call(chunk, &[]).expect("init");

    let old_table = lua.vm().new_table().expect("old watched table");
    lua.vm()
        .observe_missing_reads(&[old_table], Some(Arc::new(|_, _| {})))
        .expect("watch old table");
    let start = lua
        .global("StartParkedOnWatchedTable")
        .expect("StartParkedOnWatchedTable");
    let out = lua
        .call(start, &[luagee_aot_rt::host::Value::Table(old_table)])
        .expect("park on old watched table");
    assert_eq!(out[0], luagee_aot_rt::host::Value::Boolean(true));

    let trigger = lua
        .global("TriggerTopLevelPanic")
        .expect("TriggerTopLevelPanic");
    let unwound = catch_unwind(AssertUnwindSafe(|| lua.call(trigger, &[])));
    assert!(unwound.is_err(), "{mode}: top-level panic must unwind");

    lua.collect().expect("collect old watched table");
    assert!(
        lua.vm().observe_missing_reads(&[old_table], None).is_err(),
        "{mode}: old watched table must be collected before slot reuse"
    );

    let new_table = (0..16)
        .map(|_| lua.vm().new_table().expect("new table"))
        .find(|&t| t == old_table)
        .expect("new table must reuse collected table's slot");
    lua.set_global("ReusedWatched", luagee_aot_rt::host::Value::Table(new_table))
        .expect("root reused table");

    let seen: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));
    let cap = Arc::clone(&seen);
    lua.vm()
        .observe_missing_reads(
            &[new_table],
            Some(Arc::new(move |table, key| {
                assert_eq!(table, new_table, "unexpected table in new observer");
                cap.lock().expect("lock").push(key.to_vec());
            })),
        )
        .expect("watch reused table");

    let resume = lua
        .global("ResumeParkedOnWatchedTable")
        .expect("ResumeParkedOnWatchedTable");
    let out2 = lua.call(resume, &[]).expect("resume parked");
    assert_eq!(out2[0], luagee_aot_rt::host::Value::Boolean(true));
    let resumed_reports = std::mem::take(&mut *seen.lock().expect("lock"));

    let probe = lua.global("ProbeWatchedTable").expect("ProbeWatchedTable");
    let out3 = lua
        .call(probe, &[luagee_aot_rt::host::Value::Table(new_table)])
        .expect("probe reused table");
    assert_eq!(out3[0], luagee_aot_rt::host::Value::Boolean(true));
    let probe_reports = std::mem::take(&mut *seen.lock().expect("lock"));
    (resumed_reports, probe_reports)
}

fn check_table_slot_reuse_after_panic_mode(
    mode: &'static str,
    prog: &'static luagee_aot_rt::rt::Program,
) {
    let mem_limit = 32 << 20;
    let stack = 16 << 20;
    let (resumed_reports, probe_reports) = std::thread::Builder::new()
        .stack_size(stack)
        .spawn(move || run_table_slot_reuse_once(mode, prog, mem_limit, stack))
        .expect("spawn")
        .join()
        .expect("join");

    assert!(
        resumed_reports.is_empty(),
        "{mode}: collected watched table misreported {} key(s) against slot-reused table",
        resumed_reports.len()
    );
    assert_eq!(
        probe_reports,
        vec![b"fresh_miss".to_vec()],
        "{mode}: new observer must still report genuine misses on reused table"
    );
    println!("TABLE_SLOT_REUSE_AFTER_PANIC_OK:{mode}");
}

fn run_table_slot_reuse_after_panic() {
    for (mode, prog) in [
        ("closed", &closed_prog::PROGRAM),
        ("open", &open_prog::PROGRAM),
        ("half_odd", &half_odd_prog::PROGRAM),
        ("half_even", &half_even_prog::PROGRAM),
    ] {
        check_table_slot_reuse_after_panic_mode(mode, prog);
    }
}

fn check_coroutine_rooting_case(func: &str, key_len: i64, key_byte: u8) {
    let mem_limit = 32 << 20;
    let stack = 16 << 20;
    let want = vec![(key_len as usize, key_byte, key_byte)];
    for (label, i_stress, a_stress) in [
        (
            "off",
            luagee::GcStress::Off,
            luagee_aot_rt::host::GcStress::Off,
        ),
        (
            "incremental",
            luagee::GcStress::Incremental,
            luagee_aot_rt::host::GcStress::Incremental,
        ),
        (
            "full",
            luagee::GcStress::Full,
            luagee_aot_rt::host::GcStress::Full,
        ),
    ] {
        let i_obs =
            run_simple_engine!(luagee, make_interp(mem_limit), func, key_len, true, i_stress);
        let i_plain =
            run_simple_engine!(luagee, make_interp(mem_limit), func, key_len, false, i_stress);
        assert!(i_obs.ok && i_plain.ok, "interp {func}/{label}");
        assert_eq!(i_obs.misses, want, "interp {func}/{label} misses");
        assert_eq!(i_obs.fuel, i_plain.fuel, "interp {func}/{label} fuel");

        for (mode, prog) in [
            ("closed", &closed_prog::PROGRAM),
            ("open", &open_prog::PROGRAM),
            ("half_odd", &half_odd_prog::PROGRAM),
            ("half_even", &half_even_prog::PROGRAM),
        ] {
            let func_name = func.to_owned();
            let (obs, plain) = std::thread::Builder::new()
                .stack_size(stack)
                .spawn(move || {
                    let obs = run_simple_engine!(
                        luagee_aot_rt::host,
                        make_aot(prog, mem_limit, stack),
                        &func_name,
                        key_len,
                        true,
                        a_stress
                    );
                    let plain = run_simple_engine!(
                        luagee_aot_rt::host,
                        make_aot(prog, mem_limit, stack),
                        &func_name,
                        key_len,
                        false,
                        a_stress
                    );
                    (obs, plain)
                })
                .expect("spawn")
                .join()
                .expect("join");
            assert!(obs.ok && plain.ok, "{mode}/{func}/{label}");
            assert_eq!(obs.misses, want, "{mode}/{func}/{label} misses");
            assert_eq!(obs.fuel, plain.fuel, "{mode}/{func}/{label} observer fuel");
        }
    }
}

fn run_coroutine_rooting() {
    check_coroutine_rooting_case("RunParkedNoUpvalue", 32_768, b'U');
    check_coroutine_rooting_case("RunResurrectedCoroutine", 32_768, b'R');
    println!("COROUTINE_ROOTING_OK");
}

fn check_aot_parked_mode(
    mode: &str,
    prog: &'static luagee_aot_rt::rt::Program,
    interp_fuel: u64,
    want_misses: &[Vec<u8>],
) {
    let mem_limit = 512 << 20;
    let stack = 16 << 20;
    let (aot_plain, aot_obs) = std::thread::Builder::new()
        .stack_size(stack)
        .spawn(move || {
            let args = [PARKED_COUNT, DEAD_TABLES, RESUME_COUNT];
            let plain = run_parked_engine!(
                luagee_aot_rt::host,
                make_aot(prog, mem_limit, stack),
                "RunParkedSweep",
                args,
                false
            );
            let obs = run_parked_engine!(
                luagee_aot_rt::host,
                make_aot(prog, mem_limit, stack),
                "RunParkedSweep",
                args,
                true
            );
            (plain, obs)
        })
        .expect("spawn")
        .join()
        .expect("join");

    assert_eq!(aot_plain.resumed, RESUME_COUNT, "{mode}");
    assert_eq!(aot_obs.resumed, RESUME_COUNT, "{mode}");
    assert_eq!(aot_plain.fuel, interp_fuel, "{mode} plain fuel drift");
    assert_eq!(aot_obs.fuel, interp_fuel, "{mode} obs fuel drift");
    assert_eq!(aot_obs.misses, want_misses, "{mode} misses mismatch");

    let plain_ms = aot_plain.wall.as_millis();
    let obs_ms = aot_obs.wall.as_millis();
    let collect_plain_ms = aot_plain.collect_wall.as_millis();
    let collect_obs_ms = aot_obs.collect_wall.as_millis();
    let max_obs_ms = plain_ms.saturating_mul(6).saturating_add(400);
    assert!(
        obs_ms <= max_obs_ms,
        "{mode}: observed GC sweep blew up ({obs_ms}ms vs unobserved {plain_ms}ms, bound {max_obs_ms}ms)"
    );
    let max_collect_ms = collect_plain_ms.saturating_mul(6).saturating_add(250);
    assert!(
        collect_obs_ms <= max_collect_ms,
        "{mode}: dead-coroutine observed sweep blew up ({collect_obs_ms}ms vs unobserved {collect_plain_ms}ms, bound {max_collect_ms}ms)"
    );
    println!(
        "PARKED_LINEAR_SWEEP_OK:{mode}:plain={plain_ms}ms:obs={obs_ms}ms:collect_plain={collect_plain_ms}ms:collect_obs={collect_obs_ms}ms:fuel={}",
        aot_obs.fuel
    );
}

fn run_parked_linear_sweep() {
    let mem_limit = 512 << 20;
    let args = [PARKED_COUNT, DEAD_TABLES, RESUME_COUNT];
    let want_misses: Vec<Vec<u8>> = (1..=RESUME_COUNT)
        .map(|i| format!("missing_key_{}", i % 64).into_bytes())
        .collect();
    let interp_plain =
        run_parked_engine!(luagee, make_interp(mem_limit), "RunParkedSweep", args, false);
    let interp_obs =
        run_parked_engine!(luagee, make_interp(mem_limit), "RunParkedSweep", args, true);
    assert_eq!(interp_plain.resumed, RESUME_COUNT);
    assert_eq!(interp_obs.resumed, RESUME_COUNT);
    assert_eq!(interp_plain.fuel, interp_obs.fuel);
    assert_eq!(interp_obs.misses, want_misses);

    for (mode, prog) in [
        ("closed", &closed_prog::PROGRAM),
        ("open", &open_prog::PROGRAM),
        ("half_odd", &half_odd_prog::PROGRAM),
        ("half_even", &half_even_prog::PROGRAM),
    ] {
        check_aot_parked_mode(mode, prog, interp_obs.fuel, &want_misses);
    }
}

macro_rules! run_oldest_first_engine {
    ($engine:path, $lua_expr:expr, $observe:expr) => {{
        use $engine as engine;
        let mut lua: engine::Lua = $lua_expr;
        let misses: Arc<Mutex<Vec<Vec<u8>>>> = Arc::new(Mutex::new(Vec::new()));
        let globals = lua.globals();
        if $observe {
            let cap = Arc::clone(&misses);
            lua.vm()
                .observe_missing_reads(
                    &[globals],
                    Some(Arc::new(move |table, key| {
                        assert_eq!(table, globals, "unexpected table in observer");
                        cap.lock().expect("lock").push(key.to_vec());
                    })),
                )
                .expect("observe_missing_reads");
        }
        let chunk = lua.load("observed", SCRIPT.as_bytes()).expect("load");
        lua.call(chunk, &[]).expect("init");
        let park_fn = lua.global("ParkOldestFirst").expect("ParkOldestFirst");
        let resume_fn = lua.global("ResumeOldestFirst").expect("ResumeOldestFirst");
        lua.begin_tick();
        let before = lua.tick_fuel_left();
        let parked_out = lua
            .call(park_fn, &[engine::Value::Number(OLDEST_PARKED as f64)])
            .expect("ParkOldestFirst");
        assert_eq!(parked_out[0], engine::Value::Number(OLDEST_PARKED as f64));
        let start = Instant::now();
        let out = lua
            .call(resume_fn, &[engine::Value::Number(OLDEST_RESUMED as f64)])
            .expect("ResumeOldestFirst");
        let wall = start.elapsed();
        let fuel = before - lua.tick_fuel_left();
        let collect_start = Instant::now();
        lua.collect().expect("final collect");
        let collect_wall = collect_start.elapsed();
        let resumed = match out[0] {
            engine::Value::Number(n) => n as i64,
            other => panic!("expected resumed number, got {other:?}"),
        };
        let misses = std::mem::take(&mut *misses.lock().expect("lock"));
        ParkedOutcome {
            resumed,
            fuel,
            misses,
            wall,
            collect_wall,
        }
    }};
}

fn check_oldest_first_mode(
    mode: &str,
    prog: &'static luagee_aot_rt::rt::Program,
    interp_fuel: u64,
    want_misses: &[Vec<u8>],
) {
    let mem_limit = 512 << 20;
    let stack = 16 << 20;
    let (aot_plain, aot_obs) = std::thread::Builder::new()
        .stack_size(stack)
        .spawn(move || {
            let plain = run_oldest_first_engine!(
                luagee_aot_rt::host,
                make_aot(prog, mem_limit, stack),
                false
            );
            let obs = run_oldest_first_engine!(
                luagee_aot_rt::host,
                make_aot(prog, mem_limit, stack),
                true
            );
            (plain, obs)
        })
        .expect("spawn")
        .join()
        .expect("join");

    assert_eq!(aot_plain.resumed, OLDEST_RESUMED, "{mode}");
    assert_eq!(aot_obs.resumed, OLDEST_RESUMED, "{mode}");
    assert_eq!(aot_plain.fuel, interp_fuel, "{mode} plain fuel drift");
    assert_eq!(aot_obs.fuel, interp_fuel, "{mode} obs fuel drift");
    assert_eq!(aot_obs.misses, want_misses, "{mode} misses mismatch");

    let plain_ms = aot_plain.wall.as_millis();
    let obs_ms = aot_obs.wall.as_millis();
    let max_obs_ms = plain_ms.saturating_mul(2).saturating_add(200);
    assert!(
        obs_ms <= max_obs_ms,
        "{mode}: oldest-first observed resume blew up ({obs_ms}ms vs unobserved {plain_ms}ms, bound {max_obs_ms}ms)"
    );
    println!(
        "OLDEST_FIRST_RESUME_OK:{mode}:plain={plain_ms}ms:obs={obs_ms}ms:fuel={}",
        aot_obs.fuel
    );
}

fn run_oldest_first_resume() {
    let mem_limit = 512 << 20;
    let want_misses: Vec<Vec<u8>> = (1..=OLDEST_RESUMED)
        .map(|i| format!("oldest_key_{}", i % 64).into_bytes())
        .collect();
    let interp_plain = run_oldest_first_engine!(luagee, make_interp(mem_limit), false);
    let interp_obs = run_oldest_first_engine!(luagee, make_interp(mem_limit), true);
    assert_eq!(interp_plain.resumed, OLDEST_RESUMED);
    assert_eq!(interp_obs.resumed, OLDEST_RESUMED);
    assert_eq!(interp_plain.fuel, interp_obs.fuel);
    assert_eq!(interp_obs.misses, want_misses);

    for (mode, prog) in [
        ("closed", &closed_prog::PROGRAM),
        ("open", &open_prog::PROGRAM),
        ("half_odd", &half_odd_prog::PROGRAM),
        ("half_even", &half_even_prog::PROGRAM),
    ] {
        check_oldest_first_mode(mode, prog, interp_obs.fuel, &want_misses);
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("nested-memory") => run_nested_memory(args.get(1).map_or("open", String::as_str)),
        Some("nested-gc-stress") => run_nested_gc_stress(),
        Some("observer-neutrality") => run_observer_neutrality(),
        Some("caught-panic-leak") => run_caught_panic_leak(),
        Some("parked-survives-panic") => run_parked_survives_panic(),
        Some("table-slot-reuse-after-panic") => run_table_slot_reuse_after_panic(),
        Some("coroutine-rooting") => run_coroutine_rooting(),
        Some("parked-linear-sweep") => run_parked_linear_sweep(),
        Some("oldest-first-resume") => run_oldest_first_resume(),
        other => panic!("unknown command: {other:?}"),
    }
}
"##;

fn write_if_changed(path: &Path, content: &str) {
    if std::fs::read_to_string(path).ok().as_deref() != Some(content) {
        std::fs::write(path, content).expect("write test project file");
    }
}

fn observed_hot_half(odd: bool) -> BTreeSet<(String, u32)> {
    let mut hir = luagee_aot::compile::hir::Hir::default();
    hir.add_chunk(OBSERVED_SCRIPT.as_bytes(), b"@observed")
        .expect("observed script parses");
    let parity = u32::from(odd);
    hir.funcs
        .iter()
        .filter(|func| func.line % 2 == parity)
        .map(|func| ("observed".to_owned(), func.line))
        .collect()
}

fn compile_variants() -> (String, String, String, String) {
    let entry = Entry {
        source: Source {
            name: b"@observed".to_vec(),
            text: OBSERVED_SCRIPT.as_bytes().to_vec(),
        },
        own_globals: false,
    };
    let gives = vec![
        ("HostCatch".to_owned(), Given::Function),
        ("HostPanic".to_owned(), Given::Function),
    ];
    let takes = vec![
        "RunNestedLargeKey".to_owned(),
        "RunNestedDistinctKeys".to_owned(),
        "RunNestedForceCollect".to_owned(),
        "RunObserverNeutrality".to_owned(),
        "RunCaughtPanicOnce".to_owned(),
        "ProbeAfterPanic".to_owned(),
        "StartParkedForPanic".to_owned(),
        "TriggerTopLevelPanic".to_owned(),
        "ResumeParkedDuringNestedIndex".to_owned(),
        "StartParkedOnWatchedTable".to_owned(),
        "ResumeParkedOnWatchedTable".to_owned(),
        "ProbeWatchedTable".to_owned(),
        "RunParkedNoUpvalue".to_owned(),
        "RunResurrectedCoroutine".to_owned(),
        "RunParkedSweep".to_owned(),
        "ParkOldestFirst".to_owned(),
        "ResumeOldestFirst".to_owned(),
    ];
    let closed_host = Host {
        gives: gives.clone(),
        takes: takes.clone(),
        ..Host::default()
    };
    let open_host = Host {
        gives,
        loads_more: true,
        takes,
        ..Host::default()
    };
    let closed = compile_hosted(
        &closed_host,
        None,
        std::slice::from_ref(&entry),
        &mut Folders::default(),
        &Options {
            fuel: true,
            closed: true,
            ..Options::default()
        },
    )
    .unwrap_or_else(|e| panic!("closed observed_reads program failed to compile: {e:#?}"));
    let open = compile_hosted(
        &open_host,
        None,
        std::slice::from_ref(&entry),
        &mut Folders::default(),
        &Options {
            fuel: true,
            open: true,
            ..Options::default()
        },
    )
    .unwrap_or_else(|e| panic!("open observed_reads program failed to compile: {e:#?}"));
    let half_odd = compile_hosted(
        &open_host,
        None,
        std::slice::from_ref(&entry),
        &mut Folders::default(),
        &Options {
            fuel: true,
            open: true,
            hot: Some(observed_hot_half(true)),
            ..Options::default()
        },
    )
    .unwrap_or_else(|e| panic!("half_odd observed_reads program failed to compile: {e:#?}"));
    let half_even = compile_hosted(
        &open_host,
        None,
        std::slice::from_ref(&entry),
        &mut Folders::default(),
        &Options {
            fuel: true,
            open: true,
            hot: Some(observed_hot_half(false)),
            ..Options::default()
        },
    )
    .unwrap_or_else(|e| panic!("half_even observed_reads program failed to compile: {e:#?}"));
    (closed.text, open.text, half_odd.text, half_even.text)
}

fn runner_binary() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let folder = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join("aot")
            .join("observed_reads_e2e");
        let scripts_dir = folder.join("src/scripts");
        let own = Path::new(env!("CARGO_MANIFEST_DIR"));
        std::fs::create_dir_all(&scripts_dir).expect("create observed_reads_e2e dir");
        let (closed_text, open_text, half_odd_text, half_even_text) = compile_variants();
        for (file, content) in [
            ("src/scripts/observed.lua", OBSERVED_SCRIPT),
            ("src/main.rs", RUNNER_MAIN),
            ("src/closed_prog.rs", closed_text.as_str()),
            ("src/open_prog.rs", open_text.as_str()),
            ("src/half_odd_prog.rs", half_odd_text.as_str()),
            ("src/half_even_prog.rs", half_even_text.as_str()),
        ] {
            write_if_changed(&folder.join(file), content);
        }
        let manifest = format!(
            "[package]\nname = \"observed-reads-e2e\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n\
             [workspace]\n\n\
             [dependencies]\n\
             luagee = {{ path = {:?}, default-features = false }}\n\
             luagee_aot_rt = {{ path = {:?}, default-features = false, features = [\"open\", \"fuel\", \"send\"] }}\n\n\
             [profile.dev]\nopt-level = 2\ndebug = false\ndebug-assertions = true\noverflow-checks = true\n",
            own.join("../luagee"),
            own.join("../luagee_aot_rt")
        );
        let manifest_path = folder.join("Cargo.toml");
        write_if_changed(&manifest_path, &manifest);

        let target_dir = folder.with_file_name("target_observed_reads_e2e");
        let output = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
            .args(["build", "--offline", "--quiet", "--manifest-path"])
            .arg(&manifest_path)
            .arg("--target-dir")
            .arg(&target_dir)
            .output()
            .expect("build observed_reads_e2e binary");
        assert!(
            output.status.success(),
            "building observed_reads_e2e failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        target_dir
            .join("debug")
            .join(format!("observed-reads-e2e{}", std::env::consts::EXE_SUFFIX))
    })
}

fn run_subcommand(args: &[&str], vmem_kib: Option<usize>) -> String {
    let bin = runner_binary();
    let mut cmd = if let Some(limit_kib) = vmem_kib.filter(|_| cfg!(target_os = "linux")) {
        let mut sh = Command::new("sh");
        sh.args([
            "-c",
            &format!("ulimit -v {limit_kib} && exec \"$0\" \"$@\""),
        ])
        .arg(bin)
        .args(args);
        sh.env("MALLOC_ARENA_MAX", "1");
        sh
    } else {
        let mut direct = Command::new(bin);
        direct.args(args);
        direct
    };
    let output = cmd.output().expect("run observed_reads_e2e");
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "observed_reads_e2e {args:?} failed (status={}):\nstdout:\n{stdout}\nstderr:\n{stderr}",
        output.status
    );
    stdout
}

const MODES: [&str; 4] = ["closed", "open", "half_odd", "half_even"];

#[test]
fn nested_large_key_observed_reads_stay_within_memory_bounds() {
    // 1,500 nested reads of a 256 KiB key would allocate ~384 MiB if copied per frame;
    // a 224 MiB virtual-memory cap + 96 MiB VmHWM bound catches unaccounted per-call copies.
    for mode in MODES {
        let stdout = run_subcommand(&["nested-memory", mode], Some(224 * 1024));
        assert!(
            stdout.contains(&format!("NESTED_MEMORY_OK:{mode}:")),
            "missing success marker for {mode}:\n{stdout}"
        );
    }
}

#[test]
fn nested_observed_read_keys_survive_gc_stress_with_exact_parity() {
    let stdout = run_subcommand(&["nested-gc-stress"], None);
    assert!(
        stdout.contains("NESTED_GC_STRESS_OK"),
        "missing success marker:\n{stdout}"
    );
}

#[test]
fn observer_installation_is_neutral_for_results_memory_and_fuel() {
    let stdout = run_subcommand(&["observer-neutrality"], None);
    for mode in MODES {
        assert!(
            stdout.contains(&format!("OBSERVER_NEUTRALITY_OK:{mode}:")),
            "missing success marker for {mode}:\n{stdout}"
        );
    }
}

#[test]
fn caught_host_panic_during_observed_index_does_not_leak_keys() {
    let stdout = run_subcommand(&["caught-panic-leak"], None);
    for mode in MODES {
        assert!(
            stdout.contains(&format!("CAUGHT_PANIC_LEAK_OK:{mode}:")),
            "missing success marker for {mode}:\n{stdout}"
        );
    }
}

#[test]
fn parked_coroutine_miss_survives_unrelated_top_level_caught_panic() {
    let stdout = run_subcommand(&["parked-survives-panic"], None);
    for mode in MODES {
        assert!(
            stdout.contains(&format!("PARKED_SURVIVES_PANIC_OK:{mode}")),
            "missing success marker for {mode}:\n{stdout}"
        );
    }
}

#[test]
fn collected_watched_table_slot_reuse_after_panic_does_not_misreport() {
    let stdout = run_subcommand(&["table-slot-reuse-after-panic"], None);
    for mode in MODES {
        assert!(
            stdout.contains(&format!("TABLE_SLOT_REUSE_AFTER_PANIC_OK:{mode}")),
            "missing success marker for {mode}:\n{stdout}"
        );
    }
}

#[test]
fn parked_without_upvalue_and_resurrected_coroutines_deliver_exact_keys() {
    let stdout = run_subcommand(&["coroutine-rooting"], None);
    assert!(
        stdout.contains("COROUTINE_ROOTING_OK"),
        "missing success marker:\n{stdout}"
    );
}

#[test]
fn suspended_coroutine_observed_reads_sweep_linearly() {
    let stdout = run_subcommand(&["parked-linear-sweep"], None);
    for mode in MODES {
        assert!(
            stdout.contains(&format!("PARKED_LINEAR_SWEEP_OK:{mode}:")),
            "missing success marker for {mode}:\n{stdout}"
        );
    }
}

#[test]
fn oldest_first_coroutine_resume_finishes_in_constant_time() {
    let stdout = run_subcommand(&["oldest-first-resume"], None);
    for mode in MODES {
        assert!(
            stdout.contains(&format!("OLDEST_FIRST_RESUME_OK:{mode}:")),
            "missing success marker for {mode}:\n{stdout}"
        );
    }
}
