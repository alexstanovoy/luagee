//! Per-tick responsiveness and latency-percentile benchmark driver for the bytecode interpreter.
//!
//! Loads a latency workload returning `{ warmup = W, ticks = N, step = fn(tick, acc) -> acc }`,
//! runs `W` warmup ticks and `N` measured ticks (`begin_tick()` + `call()`), emits the
//! deterministic final checksum to stdout, and when `LUAGEE_BENCH_STATS=1` emits exact fuel and
//! nearest-rank per-tick latency percentiles (`p50`, `p95`, `p99`, `p99.9`, `max`) to stderr.

#![forbid(unsafe_code)]

use std::io::Write as _;
use std::path::PathBuf;
use std::time::Instant;

use luagee::{FolderLoader, GcStress, Keys, Limits, Lua, Value};

fn nearest_rank(sorted: &[u64], num: usize, den: usize) -> u64 {
    let n = sorted.len();
    let rank = (n * num).div_ceil(den);
    sorted[rank.saturating_sub(1).min(n - 1)]
}

fn read_usize_field(lua: &mut Lua, table: luagee::TableId, name: &[u8], default: usize) -> usize {
    let key = lua.string(name).expect("field key");
    match lua.raw_get_unmetered(table, key).expect("raw_get field") {
        Value::Number(n) if n >= 0.0 => n as usize,
        Value::Nil => default,
        other => panic!(
            "expected numeric field '{}', got {other:?}",
            String::from_utf8_lossy(name)
        ),
    }
}

fn main() {
    let path = PathBuf::from(
        std::env::args()
            .nth(1)
            .expect("usage: bench_latency FILE.lua"),
    );
    let source = std::fs::read(&path).expect("read latency workload");
    let folder = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let setting = |name: &str, default: u64| {
        std::env::var(name)
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(default)
    };
    let fuel = setting("LUA_FUEL", 1 << 40);
    let memory = setting("LUA_MEMORY", Limits::DEFAULT.memory as u64) as usize;
    let limits = Limits::DEFAULT
        .with_fuel_per_call(fuel)
        .with_fuel_per_tick(fuel)
        .with_memory(memory);
    let mut lua = Lua::new(
        limits,
        Keys {
            hash: [0, 0],
            random: 0,
        },
    )
    .expect("create interpreter");
    match std::env::var("LUA_GC_STRESS").as_deref() {
        Ok("full") => lua.set_gc_stress(GcStress::Full),
        Ok("incremental") => lua.set_gc_stress(GcStress::Incremental),
        _ => {}
    }
    lua.set_print(Box::new(|line| {
        std::io::stdout().write_all(line).expect("write stdout");
    }));
    lua.set_loader(FolderLoader::new(&folder, limits.module_size as u64).expect("folder loader"));

    let chunk = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "latency.lua".to_owned());
    let init = match lua.exec(&chunk, &source) {
        Ok(vals) => vals,
        Err(error) => {
            eprintln!("bench_latency: init failed: {error}");
            std::process::exit(1);
        }
    };
    let (warmup, default_ticks, step) = match init.first().copied() {
        Some(Value::Table(spec)) => {
            let warmup = read_usize_field(&mut lua, spec, b"warmup", 200);
            let ticks = read_usize_field(&mut lua, spec, b"ticks", 2000);
            let key = lua.string(b"step").expect("step key");
            let step = lua.raw_get_unmetered(spec, key).expect("raw_get step");
            (warmup, ticks, step)
        }
        Some(step @ Value::Function(_)) => (200, 2000, step),
        other => {
            eprintln!("bench_latency: expected spec table or function, got {other:?}");
            std::process::exit(2);
        }
    };
    let ticks = std::env::var("LUAGEE_LATENCY_TICKS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(default_ticks)
        .max(1);
    lua.pin(step).expect("pin step callback");

    let mut acc = 0.0_f64;
    for i in 1..=warmup {
        lua.begin_tick();
        let out = match lua.call(step, &[Value::Number(i as f64), Value::Number(acc)]) {
            Ok(vals) => vals,
            Err(error) => {
                eprintln!("bench_latency: warmup tick {i} failed: {error}");
                std::process::exit(1);
            }
        };
        acc = match out.first().copied() {
            Some(Value::Number(n)) => n,
            other => {
                eprintln!("bench_latency: warmup tick {i} returned {other:?}");
                std::process::exit(2);
            }
        };
    }

    let mut samples_ns = Vec::with_capacity(ticks);
    let mut total_fuel: u64 = 0;
    let mut total_tick_ns: u128 = 0;
    for i in 1..=ticks {
        let tick_id = warmup + i;
        let started = Instant::now();
        lua.begin_tick();
        let before = lua.tick_fuel_left();
        let out = match lua.call(step, &[Value::Number(tick_id as f64), Value::Number(acc)]) {
            Ok(vals) => vals,
            Err(error) => {
                eprintln!("bench_latency: tick {tick_id} failed: {error}");
                std::process::exit(1);
            }
        };
        let spent = before - lua.tick_fuel_left();
        let elapsed_ns = started.elapsed().as_nanos() as u64;
        total_fuel += spent;
        total_tick_ns += u128::from(elapsed_ns);
        samples_ns.push(elapsed_ns);
        acc = match out.first().copied() {
            Some(Value::Number(n)) => n,
            other => {
                eprintln!("bench_latency: tick {tick_id} returned {other:?}");
                std::process::exit(2);
            }
        };
    }

    println!("checksum={} ticks={ticks}", luagee::number::format(acc));
    if std::env::var_os("LUAGEE_BENCH_STATS").is_some() {
        samples_ns.sort_unstable();
        let min_ns = samples_ns[0];
        let p50_ns = nearest_rank(&samples_ns, 50, 100);
        let p95_ns = nearest_rank(&samples_ns, 95, 100);
        let p99_ns = nearest_rank(&samples_ns, 99, 100);
        let p999_ns = nearest_rank(&samples_ns, 999, 1000);
        let max_ns = samples_ns[samples_ns.len() - 1];
        eprintln!("fuel={total_fuel}");
        eprintln!(
            "latency_json={{\"ticks\":{ticks},\"total_tick_ns\":{total_tick_ns},\"min_ns\":{min_ns},\"p50_ns\":{p50_ns},\"p95_ns\":{p95_ns},\"p99_ns\":{p99_ns},\"p999_ns\":{p999_ns},\"max_ns\":{max_ns}}}"
        );
    }
}
