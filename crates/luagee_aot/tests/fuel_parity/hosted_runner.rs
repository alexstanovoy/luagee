//! Standalone runner binary compiled by `fuel_parity/hosted.rs` to observe mid-segment `vm.fuel_left()` across
//! `luagee` and `luagee_aot` (closed and open modes, two hash seeds, and incremental GC stress).
#![forbid(unsafe_code)]

mod closed_prog;
mod open_prog;
mod seeds;

use std::sync::{Arc, Mutex};

use seeds::SEEDS;

const CHUNK_NAME: &str = "host_callback_fuel_left";
const BUDGET: u64 = 1 << 40;
const SCRIPT: &str = include_str!("script.lua");

#[derive(Debug, PartialEq, Eq)]
struct RunOutcome {
    printed: Vec<u8>,
    total_spent: u64,
    checkpoints: Vec<(String, u64)>,
}

macro_rules! run_on_engine {
    ($engine:path, $make_lua:expr, $stress:expr) => {{
        use $engine as engine;
        let mut lua = $make_lua;
        if $stress != engine::GcStress::Off {
            lua.set_gc_stress($stress);
        }
        let printed = Arc::new(Mutex::new(Vec::new()));
        let sink = printed.clone();
        lua.set_print(Box::new(move |bytes| {
            sink.lock().expect("sink").extend_from_slice(bytes);
        }));
        let checkpoints = Arc::new(Mutex::new(Vec::new()));
        let log = checkpoints.clone();
        let observe: engine::HostFunction = Arc::new(move |vm, args| {
            let tag_id = vm.check_string(args, 0)?;
            let tag = String::from_utf8_lossy(
                vm.bytes(engine::Value::String(tag_id)).unwrap_or_default(),
            )
            .into_owned();
            let spent = BUDGET.saturating_sub(vm.fuel_left());
            log.lock().expect("log").push((tag, spent));
            Ok(0)
        });
        let observe = lua.function("ObserveFuel", observe).expect("host function");
        lua.set_global("ObserveFuel", observe).expect("set global");
        let chunk = lua.load(CHUNK_NAME, SCRIPT.as_bytes()).expect("load chunk");
        let (res, total_spent) =
            lua.call_with_budget(chunk, &[], BUDGET, engine::Limit::FuelPerCall, false);
        res.expect("script execution succeeded");
        drop(lua);
        let printed = Arc::into_inner(printed)
            .expect("unique print")
            .into_inner()
            .expect("lock");
        let checkpoints = Arc::into_inner(checkpoints)
            .expect("unique log")
            .into_inner()
            .expect("lock");
        RunOutcome {
            printed,
            total_spent,
            checkpoints,
        }
    }};
}

fn run_interp(hash: [u64; 2], stress: luagee::GcStress) -> RunOutcome {
    let limits = luagee::Limits::DEFAULT
        .with_call_depth(200)
        .with_fuel_per_call(BUDGET)
        .with_fuel_per_tick(BUDGET);
    run_on_engine!(
        luagee,
        luagee::Lua::new(limits, luagee::Keys { hash, random: 0 }).expect("interpreter"),
        stress
    )
}

fn run_aot(
    program: &'static luagee_aot_rt::rt::Program,
    hash: [u64; 2],
    stress: luagee_aot_rt::host::GcStress,
) -> RunOutcome {
    let limits = luagee_aot_rt::host::Limits::DEFAULT
        .with_call_depth(200)
        .with_fuel_per_call(BUDGET)
        .with_fuel_per_tick(BUDGET);
    let stack = luagee_aot_rt::host::stack_size(&limits);
    std::thread::Builder::new()
        .stack_size(stack)
        .spawn(move || {
            run_on_engine!(
                luagee_aot_rt::host,
                luagee_aot_rt::host::Lua::open(
                    program,
                    limits,
                    luagee_aot_rt::host::Keys { hash, random: 0 },
                ),
                stress
            )
        })
        .expect("spawn thread")
        .join()
        .expect("join thread")
}

fn check_monotonic(label: &str, outcome: &RunOutcome) {
    assert!(outcome.total_spent > 0, "{label}: total_spent must be > 0");
    assert!(
        !outcome.checkpoints.is_empty(),
        "{label}: expected non-empty checkpoints"
    );
    let mut prev = 0u64;
    for (tag, spent) in &outcome.checkpoints {
        assert!(*spent > 0, "{label}: checkpoint `{tag}` observed 0 spent");
        assert!(
            *spent >= prev,
            "{label}: checkpoint `{tag}` regressed ({spent} < {prev})"
        );
        assert!(
            *spent <= outcome.total_spent,
            "{label}: checkpoint `{tag}` exceeded total ({spent} > {})",
            outcome.total_spent
        );
        prev = *spent;
    }
    let first = outcome.checkpoints.first().expect("first").1;
    let last = outcome.checkpoints.last().expect("last").1;
    assert!(
        last > first,
        "{label}: fuel_left did not advance across script ({first} -> {last})"
    );
}

fn main() {
    let interp_a = run_interp(SEEDS[0], luagee::GcStress::Off);
    let interp_b = run_interp(SEEDS[1], luagee::GcStress::Off);
    let interp_stress = run_interp(SEEDS[0], luagee::GcStress::Incremental);
    let closed_a = run_aot(
        &closed_prog::PROGRAM,
        SEEDS[0],
        luagee_aot_rt::host::GcStress::Off,
    );
    let closed_b = run_aot(
        &closed_prog::PROGRAM,
        SEEDS[1],
        luagee_aot_rt::host::GcStress::Off,
    );
    let open_a = run_aot(
        &open_prog::PROGRAM,
        SEEDS[0],
        luagee_aot_rt::host::GcStress::Off,
    );
    let open_b = run_aot(
        &open_prog::PROGRAM,
        SEEDS[1],
        luagee_aot_rt::host::GcStress::Off,
    );
    let open_stress = run_aot(
        &open_prog::PROGRAM,
        SEEDS[0],
        luagee_aot_rt::host::GcStress::Incremental,
    );

    // Repeatability check on both engines.
    assert_eq!(
        interp_a,
        run_interp(SEEDS[0], luagee::GcStress::Off),
        "interp host run not deterministic"
    );
    assert_eq!(
        closed_a,
        run_aot(
            &closed_prog::PROGRAM,
            SEEDS[0],
            luagee_aot_rt::host::GcStress::Off,
        ),
        "aot closed host run not deterministic"
    );
    assert_eq!(
        open_a,
        run_aot(
            &open_prog::PROGRAM,
            SEEDS[0],
            luagee_aot_rt::host::GcStress::Off,
        ),
        "aot open host run not deterministic"
    );
    assert_eq!(
        open_stress,
        run_aot(
            &open_prog::PROGRAM,
            SEEDS[0],
            luagee_aot_rt::host::GcStress::Incremental,
        ),
        "aot open stressed host run not deterministic"
    );

    let all = [
        ("interp_a", &interp_a),
        ("interp_b", &interp_b),
        ("interp_stress", &interp_stress),
        ("closed_a", &closed_a),
        ("closed_b", &closed_b),
        ("open_a", &open_a),
        ("open_b", &open_b),
        ("open_stress", &open_stress),
    ];
    let expected_tags: Vec<&str> = interp_a
        .checkpoints
        .iter()
        .map(|(tag, _)| tag.as_str())
        .collect();
    for (label, outcome) in all {
        check_monotonic(label, outcome);
        assert_eq!(
            outcome.printed, interp_a.printed,
            "{label}: stdout mismatch vs interp_a"
        );
        let tags: Vec<&str> = outcome
            .checkpoints
            .iter()
            .map(|(tag, _)| tag.as_str())
            .collect();
        assert_eq!(
            tags, expected_tags,
            "{label}: checkpoint tag order mismatch"
        );
    }

    println!(
        "TOTAL\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
        interp_a.total_spent,
        interp_b.total_spent,
        interp_stress.total_spent,
        closed_a.total_spent,
        closed_b.total_spent,
        open_a.total_spent,
        open_b.total_spent,
        open_stress.total_spent,
    );
    for (idx, tag) in expected_tags.iter().enumerate() {
        println!(
            "CP\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            tag,
            interp_a.checkpoints[idx].1,
            interp_b.checkpoints[idx].1,
            interp_stress.checkpoints[idx].1,
            closed_a.checkpoints[idx].1,
            closed_b.checkpoints[idx].1,
            open_a.checkpoints[idx].1,
            open_b.checkpoints[idx].1,
            open_stress.checkpoints[idx].1,
        );
    }
}
