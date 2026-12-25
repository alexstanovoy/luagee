//! Cross-engine fuel-parity and drift-measurement harness.
//!
//! Compares exact `u64` fuel consumption and result parity (`stdout` + ok/error status) across:
//! 1. `luagee` interpreter (default hash seed + second hash seed);
//! 2. `luagee_aot` closed mode (`--fuel --closed`, default + second hash seed, unmasked);
//! 3. `luagee_aot` open mode (`--fuel --open`, default + second hash seed, unmasked);
//! 4. `luagee_aot` left-everywhere mode (`--fuel`, `Batch::build_left`, `LUAGEE_AOT_LEAVE=1`).
//!
//! Note on runtime comparison masks (`is_compared()` / `priced()` in `src/rt/facts.rs`):
//! `is_compared()` is enabled only when `FUEL && self.x.leave_every != 0`, i.e., when `LUAGEE_AOT_LEAVE` is set.
//! Both `aot_closed` and `aot_open` leave `LUAGEE_AOT_LEAVE` unset (`leave_every == 0`), so they record genuine,
//! unmasked production `--fuel` consumption. `aot_left` runs with `LUAGEE_AOT_LEAVE=1` to exercise deopt exits into
//! the evaluator; comparing `aot_left` against unmasked `aot_open` directly exposes any runtime differences masked by
//! `is_compared()` (such as flat-cost `collectgarbage`, intern-hit charging, and `priced()` wrappers).
//!
//! Environment variables:
//! - `LUAGEE_FUEL_DRIFT_REPORT=/path/to/report.tsv`: writes the deterministic TSV drift table to the given path.
//! - `LUAGEE_FUEL_PARITY_STRICT=1`: fails if any `in_contract` program has non-zero fuel drift across seeds, modes,
//!   or host-callback `fuel_left` checkpoints (default `0`: reports drift without failing).
#![forbid(unsafe_code)]

#[allow(dead_code, reason = "each test uses a subset of shared helpers")]
mod support;

#[path = "fuel_parity/corpus.rs"]
mod corpus;
#[path = "fuel_parity/hosted.rs"]
mod hosted;
#[path = "fuel_parity/report.rs"]
mod report;

use std::path::Path;

use luagee_aot::compile::emit::Options;

use corpus::{ClosedSupport, Entry};
use report::{
    CheckpointObservation, ContractClass, DriftReport, ModeDelta, ProgramMeasurement,
    parse_strict_toggle,
};
use support::{Batch, INTERP_SEEDS, PLAIN, Program, SEEDS};

fn measure_process_corpus(entries: &[Entry]) -> Vec<ProgramMeasurement> {
    let closed_programs: Vec<Program> = entries
        .iter()
        .filter(|entry| entry.closed == ClosedSupport::ClosedCapable)
        .map(|entry| entry.program.clone())
        .collect();
    let all_programs: Vec<Program> = entries.iter().map(|entry| entry.program.clone()).collect();

    let closed_opts = Options {
        fuel: true,
        closed: true,
        open: false,
        ..Options::default()
    };
    let open_opts = Options {
        fuel: true,
        closed: false,
        open: true,
        ..Options::default()
    };
    let left_opts = Options {
        fuel: true,
        ..Options::default()
    };

    // Compile one batched binary per mode so CI compilation stays fast.
    let closed_batch = Batch::build("fuel_parity_closed", &closed_programs, &closed_opts);
    let open_batch = Batch::build("fuel_parity_open", &all_programs, &open_opts);
    let left_batch = Batch::build_left("fuel_parity_left", &all_programs, &left_opts);

    support::each(entries, |entry| {
        let program = &entry.program;
        let (interp_a_end, interp_a_fuel) = program.interpret_counting_with_hash(INTERP_SEEDS[0]);
        let (interp_b_end, interp_b_fuel) = program.interpret_counting_with_hash(INTERP_SEEDS[1]);
        assert_eq!(
            interp_a_end.difference(&interp_b_end),
            None,
            "{}: interpreter output differed across hash seeds",
            program.name
        );

        let (aot_closed_seed_a, aot_closed_seed_b) = match entry.closed {
            ClosedSupport::ClosedCapable => {
                let (closed_a_end, closed_a_fuel) = closed_batch.run_counting(program, PLAIN);
                let (closed_b_end, closed_b_fuel) = closed_batch.run_counting(program, SEEDS[1]);
                assert_eq!(
                    interp_a_end.difference(&closed_a_end),
                    None,
                    "{}: aot_closed (seed A) output differed from interpreter",
                    program.name
                );
                assert_eq!(
                    interp_a_end.difference(&closed_b_end),
                    None,
                    "{}: aot_closed (seed B) output differed from interpreter",
                    program.name
                );
                (Some(closed_a_fuel), Some(closed_b_fuel))
            }
            ClosedSupport::OpenOnly => (None, None),
        };

        let (open_a_end, open_a_fuel) = open_batch.run_counting(program, PLAIN);
        let (open_b_end, open_b_fuel) = open_batch.run_counting(program, SEEDS[1]);
        assert_eq!(
            interp_a_end.difference(&open_a_end),
            None,
            "{}: aot_open (seed A) output differed from interpreter",
            program.name
        );
        assert_eq!(
            interp_a_end.difference(&open_b_end),
            None,
            "{}: aot_open (seed B) output differed from interpreter",
            program.name
        );

        let (left_end, left_fuel) = left_batch.run_counting(program, PLAIN);
        assert_eq!(
            interp_a_end.difference(&left_end),
            None,
            "{}: aot_left output differed from interpreter",
            program.name
        );

        // Repeatability check on a representative subset (every diagnostic probe) to prove deterministic telemetry.
        if program.name.starts_with("probe/") {
            let (interp_repeat_end, interp_repeat_fuel) =
                program.interpret_counting_with_hash(INTERP_SEEDS[0]);
            assert_eq!(
                interp_a_end.difference(&interp_repeat_end),
                None,
                "{}: interpreter output was not repeatable",
                program.name
            );
            assert_eq!(
                interp_repeat_fuel, interp_a_fuel,
                "{}: interpreter fuel was not repeatable",
                program.name
            );
            let (open_repeat_end, open_repeat_fuel) = open_batch.run_counting(program, PLAIN);
            assert_eq!(
                open_a_end.difference(&open_repeat_end),
                None,
                "{}: aot_open output was not repeatable",
                program.name
            );
            assert_eq!(
                open_repeat_fuel, open_a_fuel,
                "{}: aot_open fuel was not repeatable",
                program.name
            );
            let (left_repeat_end, left_repeat_fuel) = left_batch.run_counting(program, PLAIN);
            assert_eq!(
                left_end.difference(&left_repeat_end),
                None,
                "{}: aot_left output was not repeatable",
                program.name
            );
            assert_eq!(
                left_repeat_fuel, left_fuel,
                "{}: aot_left fuel was not repeatable",
                program.name
            );
        }

        ProgramMeasurement {
            name: program.name.clone(),
            contract: entry.contract,
            interp_seed_a: interp_a_fuel,
            interp_seed_b: interp_b_fuel,
            aot_closed_seed_a,
            aot_closed_seed_b,
            aot_open_seed_a: open_a_fuel,
            aot_open_seed_b: open_b_fuel,
            aot_left: Some(left_fuel),
            checkpoints: Vec::new(),
        }
    })
}

fn write_tsv_if_requested(report: &DriftReport) {
    let Ok(path_str) = std::env::var("LUAGEE_FUEL_DRIFT_REPORT") else {
        return;
    };
    if path_str.trim().is_empty() {
        return;
    }
    let path = Path::new(&path_str);
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent)
            .unwrap_or_else(|e| panic!("failed to create directory {}: {e}", parent.display()));
    }
    let tsv = report.to_tsv();
    std::fs::write(path, tsv)
        .unwrap_or_else(|e| panic!("failed to write drift report {}: {e}", path.display()));
}

#[test]
fn cross_engine_fuel_parity_and_drift_harness() {
    let entries = corpus::entries();
    let mut rows = measure_process_corpus(&entries);
    rows.push(hosted::measure_host_callback_probe());

    let report = DriftReport::build(rows.clone());
    // Building the report from differently ordered inputs must produce identical TSV and human output.
    let mut reversed = rows;
    reversed.reverse();
    let report_again = DriftReport::build(reversed);
    assert_eq!(
        report, report_again,
        "drift report must be order-independent"
    );
    assert_eq!(
        report.to_tsv(),
        report_again.to_tsv(),
        "TSV rendering must be deterministic"
    );
    assert_eq!(
        report.to_human_summary(),
        report_again.to_human_summary(),
        "summary rendering must be deterministic"
    );

    assert!(
        report.in_contract.total >= 25,
        "expected broad in_contract coverage, got {}",
        report.in_contract.total
    );
    assert!(
        report.observes_gc.total >= 5,
        "expected observes_gc coverage, got {}",
        report.observes_gc.total
    );

    write_tsv_if_requested(&report);
    eprintln!("{}", report.to_human_summary());

    let strict_env = std::env::var("LUAGEE_FUEL_PARITY_STRICT").ok();
    let strict = parse_strict_toggle(strict_env.as_deref()).unwrap_or_else(|err| panic!("{err}"));
    if strict {
        report.check_strict().unwrap_or_else(|err| panic!("{err}"));
    }
}

// --- Unit tests for drift reporting, summary math, TSV formatting, contract tagging, and strict mode --------

fn sample_row(
    name: &str,
    contract: ContractClass,
    interp_a: u64,
    interp_b: u64,
    closed: Option<u64>,
    open: u64,
    left: Option<u64>,
) -> ProgramMeasurement {
    ProgramMeasurement {
        name: name.to_owned(),
        contract,
        interp_seed_a: interp_a,
        interp_seed_b: interp_b,
        aot_closed_seed_a: closed,
        aot_closed_seed_b: closed,
        aot_open_seed_a: open,
        aot_open_seed_b: open,
        aot_left: left,
        checkpoints: Vec::new(),
    }
}

#[test]
fn mode_delta_and_ratio_math_is_exact_and_deterministic() {
    let eq = ModeDelta::compute(1000, 1000);
    assert_eq!(eq.signed_delta, 0);
    assert_eq!(eq.abs_delta, 0);
    assert_eq!(eq.ratio_string(), "1.0000");
    assert_eq!(eq.rel_drift_ppm, 0);

    let half = ModeDelta::compute(2000, 1000);
    assert_eq!(half.signed_delta, -1000);
    assert_eq!(half.abs_delta, 1000);
    assert_eq!(half.ratio_string(), "0.5000");
    assert_eq!(half.rel_drift_ppm, 500_000);

    let triple = ModeDelta::compute(1000, 3000);
    assert_eq!(triple.signed_delta, 2000);
    assert_eq!(triple.abs_delta, 2000);
    assert_eq!(triple.ratio_string(), "3.0000");
    assert_eq!(triple.rel_drift_ppm, 2_000_000);

    let tiny = ModeDelta::compute(10_000_000, 10_000_001);
    assert_eq!(tiny.abs_delta, 1);
    assert_eq!(tiny.signed_delta, 1);
    assert_eq!(tiny.ratio_string(), "1.0000");
}

#[test]
fn strict_mode_passes_when_in_contract_matches_even_if_observes_gc_drifts() {
    let report = DriftReport::build(vec![
        sample_row(
            "p_exact",
            ContractClass::InContract,
            500,
            500,
            Some(500),
            500,
            Some(500),
        ),
        sample_row(
            "p_open_only",
            ContractClass::InContract,
            800,
            800,
            None,
            800,
            Some(800),
        ),
        sample_row(
            "p_gc",
            ContractClass::ObservesGc,
            1000,
            1000,
            Some(2500),
            2500,
            Some(1500),
        ),
    ]);
    assert_eq!(report.check_strict(), Ok(()));
    assert_eq!(report.in_contract.total, 2);
    assert_eq!(report.in_contract.exact_matches, 2);
    assert_eq!(report.in_contract.median_rel_drift_ppm, 0);
    assert_eq!(report.in_contract.max_rel_drift_ppm, 0);
    assert_eq!(report.observes_gc.total, 1);
    assert_eq!(report.observes_gc.exact_matches, 0);
    assert_eq!(report.observes_gc.max_rel_drift_ppm, 1_500_000);
}

#[test]
fn strict_mode_catches_injected_mode_seed_and_checkpoint_drift() {
    // 1. Cross-mode drift (even 1 unit out of 10 million must fail strict mode).
    let mode_drift = DriftReport::build(vec![sample_row(
        "tiny_mode_drift",
        ContractClass::InContract,
        10_000_000,
        10_000_000,
        Some(10_000_001),
        10_000_000,
        Some(10_000_000),
    )]);
    let err = mode_drift
        .check_strict()
        .expect_err("must reject 1-unit drift");
    assert!(err.contains("tiny_mode_drift"), "{err}");
    assert!(err.contains("aot_closed=10000001"), "{err}");

    // 2. Interpreter hash-seed drift.
    let seed_drift = DriftReport::build(vec![sample_row(
        "interp_seed_drift",
        ContractClass::InContract,
        1000,
        1005,
        Some(1000),
        1000,
        Some(1000),
    )]);
    let err = seed_drift
        .check_strict()
        .expect_err("must reject interpreter seed drift");
    assert!(err.contains("interp_seed_b=1005"), "{err}");
    assert_eq!(seed_drift.in_contract.interp_seed_drifts, 1);

    // 3. AOT closed seed-B drift.
    let mut aot_seed = sample_row(
        "aot_seed_drift",
        ContractClass::InContract,
        1000,
        1000,
        Some(1000),
        1000,
        Some(1000),
    );
    aot_seed.aot_closed_seed_b = Some(1002);
    let aot_report = DriftReport::build(vec![aot_seed]);
    let err = aot_report
        .check_strict()
        .expect_err("must reject AOT seed drift");
    assert!(err.contains("aot_closed_seed_b=1002"), "{err}");
    assert_eq!(aot_report.in_contract.aot_seed_drifts, 1);

    // 4. Mid-segment host checkpoint drift (even when totals agree!).
    let mut cp_drift = sample_row(
        "host_cp_drift",
        ContractClass::InContract,
        1000,
        1000,
        Some(1000),
        1000,
        None,
    );
    cp_drift.checkpoints.push(CheckpointObservation {
        tag: "mid".to_owned(),
        interp_seed_a: 400,
        interp_seed_b: 400,
        aot_closed_seed_a: 412,
        aot_closed_seed_b: 412,
        aot_open_seed_a: 400,
        aot_open_seed_b: 400,
    });
    let cp_report = DriftReport::build(vec![cp_drift]);
    let err = cp_report
        .check_strict()
        .expect_err("must reject host checkpoint drift");
    assert!(err.contains("checkpoints=[mid(max_delta=12)]"), "{err}");
}

#[test]
fn tsv_and_summary_formatting_are_stable_and_handle_missing_modes() {
    let report = DriftReport::build(vec![
        sample_row(
            "b_open_only",
            ContractClass::InContract,
            1000,
            1000,
            None,
            1250,
            Some(1500),
        ),
        sample_row(
            "a_closed",
            ContractClass::InContract,
            1000,
            1000,
            Some(900),
            900,
            Some(900),
        ),
        sample_row(
            "c_exact",
            ContractClass::InContract,
            1000,
            1000,
            Some(1000),
            1000,
            Some(1000),
        ),
        sample_row(
            "z_gc",
            ContractClass::ObservesGc,
            2000,
            2000,
            Some(1000),
            1000,
            Some(1500),
        ),
    ]);

    // Sorted: in_contract (a_closed, b_open_only, c_exact), then observes_gc (z_gc).
    let tsv = report.to_tsv();
    let lines: Vec<&str> = tsv.lines().collect();
    assert_eq!(lines.len(), 5, "header + 4 rows");
    assert!(lines[0].starts_with("program\tcontract\tinterp_seed_a\t"));
    assert_eq!(
        lines[1],
        "a_closed\tin_contract\t1000\t1000\t0\t900\t900\t-100\t0.9000\t900\t900\t-100\t0.9000\t900\t-100\t0.9000\t100\t10.00\tfalse"
    );
    assert_eq!(
        lines[2],
        "b_open_only\tin_contract\t1000\t1000\t0\t-\t-\t-\t-\t1250\t1250\t250\t1.2500\t1500\t500\t1.5000\t500\t50.00\tfalse"
    );
    assert_eq!(
        lines[3],
        "c_exact\tin_contract\t1000\t1000\t0\t1000\t1000\t0\t1.0000\t1000\t1000\t0\t1.0000\t1000\t0\t1.0000\t0\t0.00\ttrue"
    );
    assert_eq!(
        lines[4],
        "z_gc\tobserves_gc\t2000\t2000\t0\t1000\t1000\t-1000\t0.5000\t1000\t1000\t-1000\t0.5000\t1500\t-500\t0.7500\t1000\t50.00\tfalse"
    );

    // Median of in_contract max drifts [0, 100_000, 500_000] = 100_000 (10.00%); max = 500_000 (50.00%).
    assert_eq!(report.in_contract.median_rel_drift_ppm, 100_000);
    assert_eq!(report.in_contract.max_rel_drift_ppm, 500_000);
    assert_eq!(
        report.in_contract.max_drift_program.as_deref(),
        Some("b_open_only")
    );
    // Closed mode median of [0, 100_000] = 50_000 (5.00%).
    assert_eq!(report.in_contract.median_closed_ppm, Some(50_000));

    let human = report.to_human_summary();
    assert!(
        human.contains("summary[in_contract]: count=3 exact=1"),
        "{human}"
    );
    assert!(
        human.contains("summary[observes_gc]: count=1 exact=0"),
        "{human}"
    );
}

#[test]
fn strict_toggle_parser_validates_explicit_values() {
    assert_eq!(parse_strict_toggle(None), Ok(false));
    assert_eq!(parse_strict_toggle(Some("")), Ok(false));
    assert_eq!(parse_strict_toggle(Some("0")), Ok(false));
    assert_eq!(parse_strict_toggle(Some("false")), Ok(false));
    assert_eq!(parse_strict_toggle(Some("off")), Ok(false));
    assert_eq!(parse_strict_toggle(Some("1")), Ok(true));
    assert_eq!(parse_strict_toggle(Some("true")), Ok(true));
    assert_eq!(parse_strict_toggle(Some("on")), Ok(true));
    assert!(parse_strict_toggle(Some("yes")).is_err());
}
