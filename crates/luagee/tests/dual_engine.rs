//! Interpreter runner for the unified dual-engine regression corpus (`tests/dual_engine/`).
//!
//! Runs every script under its exact declared limits across two SipHash keys (plus incremental GC stress for
//! in-contract scripts) and verifies expectation matching, hash-key independence, and exact fuel determinism.
//! The companion harness in `crates/luagee_aot/tests/dual_engine.rs` compiles and verifies the exact same corpus
//! across interpreter + AOT (`closed`, `open`, `left-everywhere`) with `0` fuel drift.

#![forbid(unsafe_code)]

#[allow(
    dead_code,
    reason = "shared with crates/luagee_aot/tests/dual_engine.rs"
)]
#[path = "support/dual_engine.rs"]
mod shared;

use std::path::Path;
use std::sync::{Arc, Mutex};

use luagee::{Error, FolderLoader, GcStress, Keys, Lua};
use shared::{Contract, DualCase, Expectation};

/// The Rust stack an interpreter runs on in unoptimized builds, matching `corpus.rs`.
const STACK: usize = 16 << 20;

const SEEDS: [[u64; 2]; 2] = [[0, 0], [0x1234_5678_9abc_def0, 0xfedc_ba98_7654_3210]];

#[derive(Debug, PartialEq, Eq)]
struct RunResult {
    printed: Vec<u8>,
    error: Option<String>,
    limit: Option<luagee::Limit>,
    fuel: u64,
}

fn run_case(case: &DualCase, hash: [u64; 2], stress: GcStress) -> RunResult {
    let mut lua = Lua::new(case.limits, Keys { hash, random: 0 }).expect("valid limits");
    if stress != GcStress::Off {
        lua.set_gc_stress(stress);
    }
    let printed = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&printed);
    lua.set_print(Box::new(move |bytes| {
        sink.lock().expect("sink").extend_from_slice(bytes);
    }));
    lua.set_loader(
        FolderLoader::new(&case.folder, case.limits.module_size as u64).expect("folder loader"),
    );
    let outcome = lua.exec(&case.chunk, &case.text);
    let fuel = case.fuel_budget.saturating_sub(lua.tick_fuel_left());
    let (error, limit) = match outcome {
        Ok(_) => (None, None),
        Err(Error::Limit(lim)) => (Some(lim.to_string()), Some(lim)),
        Err(err) => (Some(err.to_string()), None),
    };
    drop(lua);
    let printed = Arc::into_inner(printed)
        .expect("unique print")
        .into_inner()
        .expect("sink");
    RunResult {
        printed,
        error,
        limit,
        fuel,
    }
}

fn check_expectation(case: &DualCase, label: &str, res: &RunResult) -> Result<(), String> {
    match &case.expectation {
        Expectation::Ok => {
            if res.error.is_some() {
                return Err(format!(
                    "{} ({label}): expected ok, got error {:?} (printed={:?})",
                    case.name,
                    res.error,
                    String::from_utf8_lossy(&res.printed)
                ));
            }
        }
        Expectation::Error(sub) => {
            let msg = res.error.as_deref().unwrap_or_default();
            if res.limit.is_some() || !msg.contains(sub) {
                return Err(format!(
                    "{} ({label}): expected error containing {sub:?}, got error={:?} limit={:?}",
                    case.name, res.error, res.limit
                ));
            }
        }
        Expectation::Limit(expected) => {
            if res.limit != Some(*expected) {
                return Err(format!(
                    "{} ({label}): expected limit {expected:?}, got error={:?} limit={:?}",
                    case.name, res.error, res.limit
                ));
            }
        }
    }
    Ok(())
}

#[test]
fn dual_engine_corpus_passes_on_interpreter_deterministically() {
    std::thread::Builder::new()
        .name("dual_engine_interp".to_owned())
        .stack_size(STACK)
        .spawn(run_dual_engine_corpus)
        .expect("spawn dual_engine thread")
        .join()
        .unwrap_or_else(|payload| std::panic::resume_unwind(payload));
}

fn run_dual_engine_corpus() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/dual_engine");
    let cases = shared::discover(&dir).unwrap_or_else(|e| panic!("{e}"));
    assert!(
        !cases.is_empty(),
        "expected non-empty dual_engine corpus in {}",
        dir.display()
    );

    let mut failures = Vec::new();
    for case in &cases {
        let observes = shared::case_observes_gc(case);
        if (case.contract == Contract::ObservesGc) != observes {
            failures.push(format!(
                "{}: contract {:?} disagrees with GC-observation tokens in source",
                case.name, case.contract
            ));
            continue;
        }

        let a = run_case(case, SEEDS[0], GcStress::Off);
        if let Err(msg) = check_expectation(case, "seed_a", &a) {
            failures.push(msg);
            continue;
        }

        let b = run_case(case, SEEDS[1], GcStress::Off);
        if let Err(msg) = check_expectation(case, "seed_b", &b) {
            failures.push(msg);
            continue;
        }
        if a.printed != b.printed {
            failures.push(format!("{}: stdout differed across hash seeds", case.name));
        }
        if a.limit != b.limit {
            failures.push(format!("{}: limit differed across hash seeds", case.name));
        }
        if a.fuel != b.fuel {
            failures.push(format!(
                "{}: fuel differed across hash seeds ({} vs {})",
                case.name, a.fuel, b.fuel
            ));
        }

        if case.gc_stress {
            let gc = run_case(case, SEEDS[0], GcStress::Incremental);
            if let Err(msg) = check_expectation(case, "gc_stress", &gc) {
                failures.push(msg);
                continue;
            }
            if a.printed != gc.printed {
                failures.push(format!(
                    "{}: stdout differed under GcStress::Incremental",
                    case.name
                ));
            }
            if a.limit != gc.limit {
                failures.push(format!(
                    "{}: limit differed under GcStress::Incremental",
                    case.name
                ));
            }
            if a.fuel != gc.fuel {
                failures.push(format!(
                    "{}: fuel differed under GcStress::Incremental ({} vs {})",
                    case.name, a.fuel, gc.fuel
                ));
            }
        }
    }

    assert!(
        failures.is_empty(),
        "interpreter dual_engine corpus had {} failure(s):\n{}",
        failures.len(),
        failures.join("\n")
    );
}
