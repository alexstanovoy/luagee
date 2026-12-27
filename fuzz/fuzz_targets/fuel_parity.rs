//! Differential fuel-parity fuzz target: generates deterministic in-contract Lua programs and asserts bit-identical
//! fuel consumption, stdout, status, and exact `spent - 1` / `spent` exhaustion boundary across:
//! 1. `luagee` interpreter (default hash key, second hash key, and `GcStress::Incremental`);
//! 2. `luagee_aot` (`--fuel --open` prebuilt launcher at `$LUAGEE_AOT_FUEL_LAUNCHER`).
#![no_main]

use std::process::{Command, Stdio};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use libfuzzer_sys::arbitrary::Unstructured;
use libfuzzer_sys::fuzz_target;
use luagee::{Error, GcStress, Keys, Limit, Limits, Lua};
use luagee_fuzz::generate::{Dialect, program};

/// Identical one-line launcher compiled ahead of time into `LUAGEE_AOT_FUEL_LAUNCHER` (`--fuel --open`).
const LAUNCHER: &[u8] = b"return assert(loadstring((...), \"stdin\"))()\n";
/// Same limits compiled into `LUAGEE_AOT_FUEL_LAUNCHER` (`--memory 8388608`, `LUAGEE_AOT_FUEL=200000`).
const BUDGET: u64 = 200_000;
const MEMORY: usize = 8 << 20;
const AOT_TIMEOUT: Duration = Duration::from_secs(5);

static AOT_LAUNCHER: LazyLock<String> = LazyLock::new(|| {
    std::env::var("LUAGEE_AOT_FUEL_LAUNCHER")
        .expect("LUAGEE_AOT_FUEL_LAUNCHER names the prebuilt AOT --fuel --open launcher")
});

const SEED_A: Keys = Keys {
    hash: [1, 2],
    random: 3,
};
const SEED_B: Keys = Keys {
    hash: [0x9e37_79b9_7f4a_7c15, 7],
    random: 3,
};

#[derive(Debug, PartialEq, Eq)]
enum Status {
    Ok,
    Runtime,
    Fuel,
    Memory,
    OtherLimit,
}

#[derive(Debug, PartialEq, Eq)]
struct InterpRun {
    printed: Vec<u8>,
    status: Status,
    spent: u64,
}

fn run_interp(source: &str, keys: Keys, stress: GcStress, budget: u64) -> InterpRun {
    let limits = Limits::DEFAULT
        .with_memory(MEMORY)
        .with_fuel_per_call(budget)
        .with_fuel_per_tick(budget);
    let mut lua = Lua::new(limits, keys).expect("interpreter");
    if stress != GcStress::Off {
        lua.set_gc_stress(stress);
    }
    let printed = Arc::new(Mutex::new(Vec::new()));
    let sink = printed.clone();
    lua.set_print(Box::new(move |line| {
        let mut sink = sink.lock().unwrap();
        if sink.len() < 1 << 20 {
            sink.extend_from_slice(line);
        }
    }));
    // Execute the exact same wrapper chunk as `LUAGEE_AOT_FUEL_LAUNCHER`:
    // `return assert(loadstring((...), "stdin"))()`
    let wrapper = lua
        .load("launcher.lua", LAUNCHER)
        .expect("launcher compiles");
    let src_val = lua.string(source.as_bytes()).expect("source fits");
    let (res, spent) = lua.call_with_budget(
        wrapper,
        &[src_val],
        budget,
        Limit::FuelPerCall,
        false,
    );
    let status = match res {
        Ok(_) => Status::Ok,
        Err(Error::Runtime { .. }) => Status::Runtime,
        Err(Error::Limit(Limit::FuelPerCall | Limit::FuelPerTick)) => Status::Fuel,
        Err(Error::Limit(Limit::Memory)) => Status::Memory,
        Err(Error::Limit(_)) => Status::OtherLimit,
        Err(_) => Status::Runtime,
    };
    drop(lua);
    let printed = Arc::into_inner(printed)
        .expect("unique print")
        .into_inner()
        .expect("lock");
    InterpRun {
        printed,
        status,
        spent,
    }
}

#[derive(Debug, PartialEq, Eq)]
struct AotRun {
    printed: Vec<u8>,
    succeeded: bool,
    out_of_fuel: bool,
    out_of_memory: bool,
    spent: u64,
}

fn run_aot(source: &str, budget: u64) -> AotRun {
    let mut child = Command::new(&*AOT_LAUNCHER)
        .arg(source)
        .env("LUAGEE_AOT_FUEL", budget.to_string())
        .env("LUAGEE_BENCH_STATS", "1")
        .env_remove("LUAGEE_AOT_LEAVE")
        .env_remove("LUAGEE_AOT_STRESS")
        .env_remove("LUAGEE_AOT_SEED")
        .env_remove("LUAGEE_AOT_MEMORY")
        .env_remove("LUAGEE_AOT_MATH")
        .env_remove("LUAGEE_AOT_EXPLAIN")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("AOT fuel launcher starts");
    let began = Instant::now();
    loop {
        if child.try_wait().expect("AOT launcher status").is_some() {
            break;
        }
        assert!(
            began.elapsed() < AOT_TIMEOUT,
            "AOT launcher exceeded {AOT_TIMEOUT:?}:\n{source}"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
    let output = child.wait_with_output().expect("AOT launcher output");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let spent: u64 = stderr
        .lines()
        .find_map(|line| line.strip_prefix("fuel=")?.parse().ok())
        .unwrap_or_else(|| panic!("AOT launcher omitted fuel= line:\nstderr:\n{stderr}\n--- source\n{source}"));
    let first_err = stderr.lines().next().unwrap_or("");
    AotRun {
        printed: output.stdout,
        succeeded: output.status.success(),
        out_of_fuel: !output.status.success() && first_err == "out of fuel",
        out_of_memory: !output.status.success() && first_err == "out of memory",
        spent,
    }
}

fuzz_target!(|data: &[u8]| {
    let mut u = Unstructured::new(data);
    let Ok(source) = program(&mut u, Dialect::Deterministic) else {
        return;
    };
    if source.as_bytes().contains(&0) {
        return;
    }

    // 1. Interpreter seed-A, seed-B, and incremental GC-stress must agree bit-for-bit on output, status, and fuel.
    let base = run_interp(&source, SEED_A, GcStress::Off, BUDGET);
    let rekeyed = run_interp(&source, SEED_B, GcStress::Off, BUDGET);
    assert_eq!(
        base, rekeyed,
        "interpreter fuel parity broke across hash seeds\n--- source\n{source}"
    );
    let stressed = run_interp(&source, SEED_A, GcStress::Incremental, BUDGET);
    assert_eq!(
        base, stressed,
        "interpreter fuel parity broke under GcStress::Incremental\n--- source\n{source}"
    );

    // Memory limit depends on each engine's internal Rust heap sizes and is excluded from cross-engine comparison.
    if base.status == Status::Memory {
        return;
    }

    // 2. Compare exact u64 fuel, stdout, and status against AOT (`--fuel --open`).
    let aot = run_aot(&source, BUDGET);
    if aot.out_of_memory {
        return;
    }
    let expected_ok = base.status == Status::Ok;
    let expected_fuel = base.status == Status::Fuel;
    assert!(
        aot.succeeded == expected_ok
            && aot.out_of_fuel == expected_fuel
            && aot.printed == base.printed
            && aot.spent == base.spent,
        "interpreter vs AOT fuel parity mismatch\n--- source\n{source}\n--- interp: {base:?}\n--- aot: {aot:?}"
    );

    // 3. Exact exhaustion boundary check when the program completed cleanly within budget.
    if base.status == Status::Ok && base.spent > 0 {
        let exact = run_interp(&source, SEED_A, GcStress::Off, base.spent);
        assert_eq!(
            exact, base,
            "interpreter did not succeed at exact budget={}\n--- source\n{source}",
            base.spent
        );
        let short = run_interp(&source, SEED_A, GcStress::Off, base.spent - 1);
        assert!(
            short.status == Status::Fuel && short.spent == base.spent - 1,
            "interpreter did not exhaust at budget={}: {short:?}\n--- source\n{source}",
            base.spent - 1
        );
        let aot_short = run_aot(&source, base.spent - 1);
        assert!(
            aot_short.out_of_fuel
                && aot_short.spent == base.spent - 1
                && aot_short.printed == short.printed,
            "AOT exhaustion boundary diverged at budget={}\n--- source\n{source}\n--- interp: {short:?}\n--- aot: {aot_short:?}",
            base.spent - 1
        );
    }
});
