//! Cross-engine fuel-parity and drift-measurement harness.
//!
//! Compares exact `u64` fuel consumption and result parity (`stdout` + ok/error status) across:
//! 1. `luagee` interpreter (default hash seed, second hash seed, and `GcStress::Incremental` on non-benchmarks);
//! 2. `luagee_aot` closed mode (`--fuel --closed`, default + second hash seed, unmasked);
//! 3. `luagee_aot` open mode (`--fuel --open`, default + second hash seed, unmasked, plus `LUAGEE_AOT_STRESS=1` on
//!    non-benchmarks);
//! 4. `luagee_aot` left-everywhere build (`--fuel --open`, `exits_everywhere: true`) run across three controls on the
//!    same compiled executable to separate build vs leaving effects:
//!    - `aot_left_unmasked`: `LUAGEE_AOT_LEAVE` unset (zero leaving — isolates `exits_everywhere` build);
//!    - `aot_left_never`: `LUAGEE_AOT_LEAVE=4294967295` (`u32::MAX`, zero leaving — verifies `leave_every` never alters
//!      fuel accounting);
//!    - `aot_left` / `aot_left_seed_b`: `LUAGEE_AOT_LEAVE=1` across both hash seeds (actual deopt exits into the
//!      evaluator).
//! 5. A Rust-hosted callback probe (`probe/host_callback_fuel_left`) recording mid-segment `vm.fuel_left()` checkpoints
//!    across closed/open modes, two hash seeds, and `GcStress::Incremental`.
//!
//! Child runs scrub ambient `LUAGEE_AOT_*` variables before applying explicit per-run settings, so every mode records
//! genuine unmasked `--fuel` consumption.
//!
//! Environment variables:
//! - `LUAGEE_FUEL_DRIFT_REPORT=PATH`: writes the deterministic TSV drift table (including checkpoint rows and summary
//!   footer) to `PATH`. Relative paths are resolved against the workspace root (not `crates/luagee_aot/`).
//! - `LUAGEE_FUEL_PARITY_STRICT`: mandatory strict zero-drift parity is ON by default (`1`); fails if any
//!   `in_contract` program has an unallowlisted missing mode or non-zero fuel drift across seeds, modes, left
//!   controls, GC stress, or host-callback checkpoints.
#![forbid(unsafe_code)]

#[allow(dead_code, reason = "each test uses a subset of shared helpers")]
mod support;

#[path = "fuel_parity/corpus.rs"]
mod corpus;
#[path = "fuel_parity/hosted.rs"]
mod hosted;
#[path = "fuel_parity/report.rs"]
mod report;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use luagee_aot::compile::emit::Options;

use corpus::{ClosedSupport, Entry, GcStressSupport, source_observes_gc, workspace_root};
use report::{
    CheckpointObservation, ContractClass, DriftReport, ModeDelta, ModeOmission, ProgramMeasurement,
    TSV_HEADER, parse_strict_toggle,
};
use support::{Batch, INTERP_SEEDS, PLAIN, Program, SEEDS, STRESS};

/// `u32::MAX` (`4294967295`): sets `leave_every` non-zero without triggering deopt exits.
const NEVER_LEAVE: &str = "4294967295";
const ENV_SCRUB_CHILD_VAR: &str = "LUAGEE_FUEL_PARITY_ENV_SCRUB_CHILD";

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
        closed: false,
        open: true,
        exits_everywhere: true,
        ..Options::default()
    };

    // Compile one batched binary per mode; `left_batch` is reused across unmasked, never-left, and leave=1 runs.
    let closed_batch = Batch::build("fuel_parity_closed", &closed_programs, &closed_opts);
    let open_batch = Batch::build("fuel_parity_open", &all_programs, &open_opts);
    let left_batch = Batch::build("fuel_parity_left", &all_programs, &left_opts);

    let leave_never = [("LUAGEE_AOT_LEAVE", NEVER_LEAVE)];
    let leave_one_a = [("LUAGEE_AOT_LEAVE", "1")];
    let leave_one_b = [("LUAGEE_AOT_LEAVE", "1"), SEEDS[1][0]];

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

        let mut allowed_omissions = Vec::new();

        let (interp_gc_stress, aot_open_gc_stress) = match entry.gc_stress {
            GcStressSupport::Measured => {
                let (interp_gc_end, interp_gc_fuel) = program
                    .interpret_counting_with_stress(INTERP_SEEDS[0], luagee::GcStress::Incremental);
                assert_eq!(
                    interp_a_end.difference(&interp_gc_end),
                    None,
                    "{}: interpreter output differed under GcStress::Incremental",
                    program.name
                );
                let (open_gc_end, open_gc_fuel) = open_batch.run_counting(program, STRESS);
                assert_eq!(
                    interp_a_end.difference(&open_gc_end),
                    None,
                    "{}: aot_open output differed under LUAGEE_AOT_STRESS=1",
                    program.name
                );
                (Some(interp_gc_fuel), Some(open_gc_fuel))
            }
            GcStressSupport::SkippedBenchmark => {
                allowed_omissions.push(ModeOmission::BenchmarkGcStress);
                (None, None)
            }
        };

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
            ClosedSupport::OpenOnly => {
                allowed_omissions.push(ModeOmission::OpenOnly);
                (None, None)
            }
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

        let (left_unmasked_end, left_unmasked_fuel) = left_batch.run_counting(program, PLAIN);
        let (left_never_end, left_never_fuel) = left_batch.run_counting(program, &leave_never);
        let (left_a_end, left_a_fuel) = left_batch.run_counting(program, &leave_one_a);
        let (left_b_end, left_b_fuel) = left_batch.run_counting(program, &leave_one_b);
        assert_eq!(
            interp_a_end.difference(&left_unmasked_end),
            None,
            "{}: aot_left_unmasked output differed from interpreter",
            program.name
        );
        assert_eq!(
            interp_a_end.difference(&left_never_end),
            None,
            "{}: aot_left_never output differed from interpreter",
            program.name
        );
        assert_eq!(
            interp_a_end.difference(&left_a_end),
            None,
            "{}: aot_left (seed A) output differed from interpreter",
            program.name
        );
        assert_eq!(
            interp_a_end.difference(&left_b_end),
            None,
            "{}: aot_left (seed B) output differed from interpreter",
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
            let (left_repeat_end, left_repeat_fuel) =
                left_batch.run_counting(program, &leave_one_a);
            assert_eq!(
                left_a_end.difference(&left_repeat_end),
                None,
                "{}: aot_left output was not repeatable",
                program.name
            );
            assert_eq!(
                left_repeat_fuel, left_a_fuel,
                "{}: aot_left fuel was not repeatable",
                program.name
            );
        }

        ProgramMeasurement {
            name: program.name.clone(),
            contract: entry.contract,
            interp_seed_a: interp_a_fuel,
            interp_seed_b: interp_b_fuel,
            interp_gc_stress,
            aot_closed_seed_a,
            aot_closed_seed_b,
            aot_open_seed_a: open_a_fuel,
            aot_open_seed_b: open_b_fuel,
            aot_open_gc_stress,
            aot_left_unmasked: Some(left_unmasked_fuel),
            aot_left_never: Some(left_never_fuel),
            aot_left_seed_a: Some(left_a_fuel),
            aot_left_seed_b: Some(left_b_fuel),
            allowed_omissions,
            checkpoints: Vec::new(),
        }
    })
}

/// Resolves `LUAGEE_FUEL_DRIFT_REPORT`, anchoring relative paths at `workspace_root` rather than `crates/luagee_aot/`.
fn resolve_report_path(raw: &str, workspace_root: &Path) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path = Path::new(trimmed);
    if path.is_absolute() {
        Some(path.to_path_buf())
    } else {
        Some(workspace_root.join(path))
    }
}

fn write_tsv_if_requested(report: &DriftReport) {
    let Ok(path_str) = std::env::var("LUAGEE_FUEL_DRIFT_REPORT") else {
        return;
    };
    let Some(path) = resolve_report_path(&path_str, &workspace_root()) else {
        return;
    };
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent)
            .unwrap_or_else(|e| panic!("failed to create directory {}: {e}", parent.display()));
    }
    let tsv = report.to_tsv();
    std::fs::write(&path, tsv)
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
        report.in_contract.total >= 175,
        "expected full in_contract coverage, got {}",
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

#[test]
fn selective_half_compilation_matches_interpreter_with_zero_fuel_drift() {
    let entries = corpus::entries();
    let all_programs: Vec<Program> = entries.iter().map(|entry| entry.program.clone()).collect();
    let half_opts = Options {
        fuel: true,
        open: true,
        ..Options::default()
    };
    let half_odd = Batch::build_half("fuel_parity_half_odd", &all_programs, &half_opts, true);
    let half_even = Batch::build_half("fuel_parity_half_even", &all_programs, &half_opts, false);

    let strict_env = std::env::var("LUAGEE_FUEL_PARITY_STRICT").ok();
    let strict = parse_strict_toggle(strict_env.as_deref()).unwrap_or_else(|err| panic!("{err}"));

    let failures: Vec<String> = support::each(&entries, |entry| {
        let program = &entry.program;
        let (interp_end, interp_fuel) = program.interpret_counting_with_hash(INTERP_SEEDS[0]);
        let mut errs = Vec::new();
        for (side, batch) in [("half_odd", &half_odd), ("half_even", &half_even)] {
            let mut settings: Vec<(&str, &[(&str, &str)])> =
                vec![("seed_a", PLAIN), ("seed_b", SEEDS[1])];
            if entry.gc_stress == GcStressSupport::Measured {
                settings.push(("gc_stress", STRESS));
            }
            for (label, vars) in settings {
                let (got_end, got_fuel) = batch.run_counting(program, vars);
                if let Some(diff) = interp_end.difference(&got_end) {
                    errs.push(format!("{}/{side}/{label}: {diff}", program.name));
                } else if got_fuel == 0 {
                    errs.push(format!("{}/{side}/{label}: reported 0 fuel", program.name));
                } else if strict
                    && entry.contract == ContractClass::InContract
                    && got_fuel != interp_fuel
                {
                    errs.push(format!(
                        "{}/{side}/{label}: fuel drift (got={got_fuel}, interp={interp_fuel}, delta={:+})",
                        program.name,
                        i128::from(got_fuel) - i128::from(interp_fuel)
                    ));
                }
            }
        }
        errs
    })
    .concat();

    assert!(
        failures.is_empty(),
        "selective half compilation fuel parity failed on {} checks:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// Regression test proving exported `LUAGEE_AOT_*` variables in the caller's environment cannot corrupt child runs.
#[test]
fn child_runs_ignore_ambient_aot_env_vars() {
    let probe = Program {
        name: "env_scrub_probe".to_owned(),
        folder: Path::new(env!("CARGO_MANIFEST_DIR")).join("tests"),
        chunk: "env_scrub_probe.lua".to_owned(),
        text: br#"
local acc = 0
for i = 1, 5 do
    local t = { i, "s_" .. i }
    acc = acc + t[1] + #t[2]
    collectgarbage("collect")
end
print(acc)
"#
        .to_vec(),
    };
    let opts = Options {
        fuel: true,
        closed: false,
        open: true,
        ..Options::default()
    };
    let batch = Batch::build("fuel_parity_env_scrub", std::slice::from_ref(&probe), &opts);

    if std::env::var_os(ENV_SCRUB_CHILD_VAR).is_some() {
        assert_eq!(
            std::env::var("LUAGEE_AOT_LEAVE").as_deref(),
            Ok(NEVER_LEAVE),
            "child test expected poisoned LUAGEE_AOT_LEAVE in its own environment"
        );
        let (ended, fuel) = batch.run_counting(&probe, PLAIN);
        assert_eq!(ended.error, None, "scrubbed child run should not fail");
        println!("SCRUB_FUEL={fuel}");
        return;
    }

    let (clean_end, clean_fuel) = batch.run_counting(&probe, PLAIN);
    assert_eq!(clean_end.error, None);
    let (masked_end, masked_fuel) =
        batch.run_counting(&probe, &[("LUAGEE_AOT_LEAVE", NEVER_LEAVE)]);
    assert_eq!(masked_end.error, None);
    assert_eq!(
        clean_fuel, masked_fuel,
        "LUAGEE_AOT_LEAVE must not alter fuel accounting after runtime comparison masks were removed"
    );
    let (capped_end, _) = batch.run_counting(&probe, &[("LUAGEE_AOT_FUEL", "10")]);
    assert!(
        capped_end.error.is_some(),
        "probe must observe LUAGEE_AOT_FUEL when explicitly requested"
    );

    let exe = std::env::current_exe().expect("current test executable");
    let output = Command::new(exe)
        .args([
            "--exact",
            "child_runs_ignore_ambient_aot_env_vars",
            "--nocapture",
        ])
        .env(ENV_SCRUB_CHILD_VAR, "1")
        .env("LUAGEE_AOT_LEAVE", NEVER_LEAVE)
        .env("LUAGEE_AOT_STRESS", "1")
        .env("LUAGEE_AOT_SEED", "999999")
        .env("LUAGEE_AOT_FUEL", "10")
        .env("LUAGEE_AOT_MEMORY", "65536")
        .output()
        .expect("spawn poisoned-env child test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "child test failed under poisoned ambient env:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    let child_fuel: u64 = stdout
        .lines()
        .find_map(|line| line.strip_prefix("SCRUB_FUEL=")?.parse().ok())
        .unwrap_or_else(|| panic!("missing SCRUB_FUEL line in child output:\n{stdout}"));
    assert_eq!(
        child_fuel, clean_fuel,
        "ambient LUAGEE_AOT_* leaked into child run (clean={clean_fuel}, poisoned={child_fuel}, masked={masked_fuel})"
    );
}

// --- Unit tests for contract tags, path resolution, drift math, TSV formatting, and strict mode -------------

#[test]
fn corpus_contract_and_open_only_tags_match_source_and_compiler() {
    let entries = corpus::entries();
    let mut seen_names = BTreeSet::new();
    let closed_opts = Options {
        closed: true,
        ..Options::default()
    };

    for entry in &entries {
        assert!(
            seen_names.insert(entry.program.name.clone()),
            "duplicate corpus entry name: {}",
            entry.program.name
        );

        let observes_gc = source_observes_gc(&entry.program.text);
        if entry.plain_mode_key {
            // Writes `__mode` on plain tables without attaching any metatable, so it never observes GC
            // and must stay in the strict `InContract` zero-drift set.
            let text = String::from_utf8_lossy(&entry.program.text);
            assert!(text.contains("__mode"));
            assert!(!text.contains("setmetatable"));
            assert!(!text.contains("collectgarbage"));
            assert_eq!(entry.contract, ContractClass::InContract);
        } else {
            assert_eq!(
                entry.contract == ContractClass::ObservesGc,
                observes_gc,
                "{}: ContractClass::{:?} disagrees with GC-observation tokens in source",
                entry.program.name,
                entry.contract
            );
        }

        let requires_open = entry.program.translate(&closed_opts).is_err();
        assert_eq!(
            entry.closed == ClosedSupport::OpenOnly,
            requires_open,
            "{}: ClosedSupport::{:?} disagrees with closed-mode compilation",
            entry.program.name,
            entry.closed
        );
        if !support::opens_all() {
            assert_eq!(
                entry.closed == ClosedSupport::OpenOnly,
                entry.program.loads_more(),
                "{}: ClosedSupport::{:?} disagrees with Program::loads_more()",
                entry.program.name,
                entry.closed
            );
        }

        assert_eq!(
            entry.gc_stress == GcStressSupport::SkippedBenchmark,
            entry.program.name.starts_with("corpus/bench/"),
            "{}: GcStressSupport::{:?} disagrees with benchmark prefix",
            entry.program.name,
            entry.gc_stress
        );
    }

    assert!(
        !source_observes_gc(hosted::script_source().as_bytes()),
        "hosted callback probe is tagged InContract and must not contain GC-observation tokens"
    );
}

#[test]
fn report_path_resolves_relative_against_workspace_root() {
    let root = Path::new("/repo/root");
    assert_eq!(resolve_report_path("", root), None);
    assert_eq!(resolve_report_path("   ", root), None);
    assert_eq!(
        resolve_report_path("temp/fuel-drift.tsv", root),
        Some(PathBuf::from("/repo/root/temp/fuel-drift.tsv"))
    );
    assert_eq!(
        resolve_report_path("/abs/out/fuel-drift.tsv", root),
        Some(PathBuf::from("/abs/out/fuel-drift.tsv"))
    );

    // Real workspace root must contain root Cargo.toml and crates/luagee_aot (not crates/luagee_aot itself).
    let real_root = workspace_root();
    assert!(
        real_root.join("crates/luagee_aot/Cargo.toml").is_file(),
        "workspace_root() did not resolve to repository root: {}",
        real_root.display()
    );
    let resolved =
        resolve_report_path("temp/fuel-drift.tsv", &real_root).expect("relative path resolves");
    assert_eq!(resolved, real_root.join("temp/fuel-drift.tsv"));
}

fn exact_sample_row(name: &str, contract: ContractClass, fuel: u64) -> ProgramMeasurement {
    ProgramMeasurement {
        name: name.to_owned(),
        contract,
        interp_seed_a: fuel,
        interp_seed_b: fuel,
        interp_gc_stress: Some(fuel),
        aot_closed_seed_a: Some(fuel),
        aot_closed_seed_b: Some(fuel),
        aot_open_seed_a: fuel,
        aot_open_seed_b: fuel,
        aot_open_gc_stress: Some(fuel),
        aot_left_unmasked: Some(fuel),
        aot_left_never: Some(fuel),
        aot_left_seed_a: Some(fuel),
        aot_left_seed_b: Some(fuel),
        allowed_omissions: Vec::new(),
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
fn strict_mode_passes_when_in_contract_matches_with_allowlisted_omissions() {
    let p_exact = exact_sample_row("p_exact", ContractClass::InContract, 500);

    let mut p_open_only = exact_sample_row("p_open_only", ContractClass::InContract, 800);
    p_open_only.aot_closed_seed_a = None;
    p_open_only.aot_closed_seed_b = None;
    p_open_only.allowed_omissions.push(ModeOmission::OpenOnly);

    let mut p_bench = exact_sample_row("p_bench", ContractClass::InContract, 900);
    p_bench.interp_gc_stress = None;
    p_bench.aot_open_gc_stress = None;
    p_bench
        .allowed_omissions
        .push(ModeOmission::BenchmarkGcStress);

    let mut p_hosted = exact_sample_row("p_hosted", ContractClass::InContract, 700);
    p_hosted.aot_left_unmasked = None;
    p_hosted.aot_left_never = None;
    p_hosted.aot_left_seed_a = None;
    p_hosted.aot_left_seed_b = None;
    p_hosted
        .allowed_omissions
        .push(ModeOmission::HostedNoLeaveControl);

    let mut p_gc = exact_sample_row("p_gc", ContractClass::ObservesGc, 1000);
    p_gc.aot_closed_seed_a = Some(2500);
    p_gc.aot_open_seed_a = 2500;
    p_gc.aot_left_seed_a = Some(1500);

    let report = DriftReport::build(vec![p_exact, p_open_only, p_bench, p_hosted, p_gc]);
    assert_eq!(report.check_strict(), Ok(()));
    assert_eq!(report.in_contract.total, 4);
    assert_eq!(report.in_contract.exact_matches, 4);
    assert_eq!(report.in_contract.median_rel_drift_ppm, 0);
    assert_eq!(report.in_contract.max_rel_drift_ppm, 0);
    assert_eq!(report.observes_gc.total, 1);
    assert_eq!(report.observes_gc.exact_matches, 0);
    assert_eq!(report.observes_gc.max_rel_drift_ppm, 1_500_000);
}

#[test]
fn strict_mode_rejects_unexpected_missing_modes() {
    // 1. Missing closed and left without any allowlist reason must fail strict mode.
    let mut missing = exact_sample_row("unallowlisted_missing", ContractClass::InContract, 1000);
    missing.aot_closed_seed_a = None;
    missing.aot_closed_seed_b = None;
    missing.aot_left_seed_a = None;
    let report = DriftReport::build(vec![missing]);
    assert_eq!(report.in_contract.exact_matches, 0);
    let err = report
        .check_strict()
        .expect_err("must reject unallowlisted None columns");
    assert!(
        err.contains("missing aot_closed (not allowlisted)"),
        "{err}"
    );
    assert!(
        err.contains("missing aot_closed_seed_b (not allowlisted)"),
        "{err}"
    );
    assert!(err.contains("missing aot_left (not allowlisted)"), "{err}");

    // 2. Wrong omission reason (OpenOnly does not allow omitting GC stress or left).
    let mut wrong_reason = exact_sample_row("wrong_omission", ContractClass::InContract, 1000);
    wrong_reason.interp_gc_stress = None;
    wrong_reason.aot_left_never = None;
    wrong_reason.allowed_omissions.push(ModeOmission::OpenOnly);
    let err = DriftReport::build(vec![wrong_reason])
        .check_strict()
        .expect_err("OpenOnly must not excuse missing GC stress or left columns");
    assert!(
        err.contains("missing interp_gc_stress (not allowlisted)"),
        "{err}"
    );
    assert!(
        err.contains("missing aot_left_never (not allowlisted)"),
        "{err}"
    );
}

#[test]
fn strict_mode_catches_injected_mode_seed_gc_and_checkpoint_drift() {
    // 1. Cross-mode drift (even 1 unit out of 10 million must fail strict mode).
    let mut mode_drift = exact_sample_row("tiny_mode_drift", ContractClass::InContract, 10_000_000);
    mode_drift.aot_closed_seed_a = Some(10_000_001);
    let err = DriftReport::build(vec![mode_drift])
        .check_strict()
        .expect_err("must reject 1-unit drift");
    assert!(err.contains("tiny_mode_drift"), "{err}");
    assert!(err.contains("aot_closed=10000001"), "{err}");

    // 2. Interpreter hash-seed drift.
    let mut seed_drift = exact_sample_row("interp_seed_drift", ContractClass::InContract, 1000);
    seed_drift.interp_seed_b = 1005;
    let seed_report = DriftReport::build(vec![seed_drift]);
    let err = seed_report
        .check_strict()
        .expect_err("must reject interpreter seed drift");
    assert!(err.contains("interp_seed_b=1005"), "{err}");
    assert_eq!(seed_report.in_contract.interp_seed_drifts, 1);

    // 3. AOT left seed-B drift.
    let mut left_seed = exact_sample_row("aot_left_seed_drift", ContractClass::InContract, 1000);
    left_seed.aot_left_seed_b = Some(1002);
    let left_report = DriftReport::build(vec![left_seed]);
    let err = left_report
        .check_strict()
        .expect_err("must reject AOT left seed drift");
    assert!(err.contains("aot_left_seed_b=1002"), "{err}");
    assert_eq!(left_report.in_contract.aot_seed_drifts, 1);

    // 4. GC-timing drift on either interpreter or AOT.
    let mut gc_drift = exact_sample_row("gc_timing_drift", ContractClass::InContract, 1000);
    gc_drift.interp_gc_stress = Some(1050);
    gc_drift.aot_open_gc_stress = Some(1009);
    let err = DriftReport::build(vec![gc_drift])
        .check_strict()
        .expect_err("must reject GC-timing drift");
    assert!(err.contains("interp_gc_stress=1050"), "{err}");
    assert!(err.contains("aot_open_gc_stress=1009"), "{err}");

    // 5. Left control columns (`aot_left_unmasked` / `aot_left_never`).
    let mut ctrl_drift = exact_sample_row("left_ctrl_drift", ContractClass::InContract, 1000);
    ctrl_drift.aot_left_unmasked = Some(1200);
    ctrl_drift.aot_left_never = Some(1300);
    let err = DriftReport::build(vec![ctrl_drift])
        .check_strict()
        .expect_err("must reject left control drift");
    assert!(err.contains("aot_left_unmasked=1200"), "{err}");
    assert!(err.contains("aot_left_never=1300"), "{err}");

    // 6. Mid-segment host checkpoint drift (even when totals agree!).
    let mut cp_drift = exact_sample_row("host_cp_drift", ContractClass::InContract, 1000);
    cp_drift.aot_left_unmasked = None;
    cp_drift.aot_left_never = None;
    cp_drift.aot_left_seed_a = None;
    cp_drift.aot_left_seed_b = None;
    cp_drift
        .allowed_omissions
        .push(ModeOmission::HostedNoLeaveControl);
    cp_drift.checkpoints.push(CheckpointObservation {
        tag: "mid".to_owned(),
        interp_seed_a: 400,
        interp_seed_b: 400,
        interp_gc_stress: 400,
        aot_closed_seed_a: 412,
        aot_closed_seed_b: 412,
        aot_open_seed_a: 400,
        aot_open_seed_b: 400,
        aot_open_gc_stress: 400,
    });
    let err = DriftReport::build(vec![cp_drift])
        .check_strict()
        .expect_err("must reject host checkpoint drift");
    assert!(err.contains("checkpoints=[mid(max_delta=12)]"), "{err}");
}

#[test]
fn tsv_and_summary_formatting_include_checkpoints_and_footer() {
    let mut a_closed = exact_sample_row("a_closed", ContractClass::InContract, 1000);
    a_closed.aot_closed_seed_a = Some(900);
    a_closed.aot_closed_seed_b = Some(900);
    a_closed.aot_open_seed_a = 900;
    a_closed.aot_open_seed_b = 900;
    a_closed.aot_open_gc_stress = Some(900);
    a_closed.aot_left_unmasked = Some(900);
    a_closed.aot_left_never = Some(900);
    a_closed.aot_left_seed_a = Some(900);
    a_closed.aot_left_seed_b = Some(900);

    let mut b_open = exact_sample_row("b_open_only", ContractClass::InContract, 1000);
    b_open.aot_closed_seed_a = None;
    b_open.aot_closed_seed_b = None;
    b_open.aot_open_seed_a = 1250;
    b_open.aot_open_seed_b = 1250;
    b_open.aot_open_gc_stress = Some(1250);
    b_open.aot_left_unmasked = Some(1300);
    b_open.aot_left_never = Some(1400);
    b_open.aot_left_seed_a = Some(1500);
    b_open.aot_left_seed_b = Some(1500);
    b_open.allowed_omissions.push(ModeOmission::OpenOnly);

    let mut c_hosted = exact_sample_row("c_hosted", ContractClass::InContract, 1000);
    c_hosted.aot_left_unmasked = None;
    c_hosted.aot_left_never = None;
    c_hosted.aot_left_seed_a = None;
    c_hosted.aot_left_seed_b = None;
    c_hosted
        .allowed_omissions
        .push(ModeOmission::HostedNoLeaveControl);
    c_hosted.checkpoints.push(CheckpointObservation {
        tag: "mid".to_owned(),
        interp_seed_a: 500,
        interp_seed_b: 500,
        interp_gc_stress: 500,
        aot_closed_seed_a: 500,
        aot_closed_seed_b: 500,
        aot_open_seed_a: 500,
        aot_open_seed_b: 500,
        aot_open_gc_stress: 500,
    });

    let mut z_gc = exact_sample_row("z_gc", ContractClass::ObservesGc, 2000);
    z_gc.aot_closed_seed_a = Some(1000);
    z_gc.aot_closed_seed_b = Some(1000);
    z_gc.aot_open_seed_a = 1000;
    z_gc.aot_open_seed_b = 1000;
    z_gc.aot_open_gc_stress = Some(1000);
    z_gc.aot_left_unmasked = Some(1000);
    z_gc.aot_left_never = Some(1200);
    z_gc.aot_left_seed_a = Some(1500);
    z_gc.aot_left_seed_b = Some(1500);

    let report_clean_cp = DriftReport::build(vec![
        b_open.clone(),
        a_closed.clone(),
        c_hosted.clone(),
        z_gc.clone(),
    ]);

    let mut c_hosted_drifted_cp = c_hosted;
    c_hosted_drifted_cp.checkpoints[0].aot_open_seed_a = 560;
    let report_drifted_cp = DriftReport::build(vec![b_open, a_closed, c_hosted_drifted_cp, z_gc]);

    // Equal totals but different checkpoint deltas must yield distinct TSV outputs.
    let tsv_clean = report_clean_cp.to_tsv();
    let tsv_drifted = report_drifted_cp.to_tsv();
    assert_ne!(
        tsv_clean, tsv_drifted,
        "checkpoint drift must change the recorded TSV even when totals agree"
    );

    let lines: Vec<&str> = tsv_drifted.lines().collect();
    assert_eq!(lines[0], TSV_HEADER);
    // 1 header + 4 program rows + 1 checkpoint row + 2 # summary + 1 # footer = 9 lines.
    assert_eq!(lines.len(), 9, "unexpected TSV lines:\n{tsv_drifted}");
    assert!(lines[5].starts_with("c_hosted#mid\tcheckpoint\tin_contract\t"));
    assert!(
        lines[6].starts_with("# summary\tin_contract\tprograms=3\texact=0\t"),
        "{}",
        lines[6]
    );
    assert!(
        lines[6].contains(
            "checkpoints=1\tcheckpoints_exact=0\tcross_engine_checkpoints_exact=0\t\
             cross_engine_checkpoint_max_delta=60\tgc_stress_checkpoint_max_delta=0\tmax_checkpoint_delta=60"
        ),
        "{}",
        lines[6]
    );
    assert!(
        lines[7].starts_with("# summary\tobserves_gc\tprograms=1\texact=0\t"),
        "{}",
        lines[7]
    );
    assert_eq!(
        lines[8],
        "# footer\tprogram_rows=4\tcheckpoint_rows=1\ttotal_data_rows=5"
    );

    // Every data row must match the header column count.
    let expected_cols = TSV_HEADER.split('\t').count();
    for data_line in &lines[1..6] {
        assert_eq!(
            data_line.split('\t').count(),
            expected_cols,
            "column count mismatch on {data_line:?}"
        );
    }

    assert_eq!(report_clean_cp.in_contract.exact_matches, 1);
    assert_eq!(report_drifted_cp.in_contract.exact_matches, 0);
    assert_eq!(report_drifted_cp.in_contract.max_checkpoint_delta, 60);

    let human = report_drifted_cp.to_human_summary();
    assert!(
        human.contains("summary[in_contract]: count=3 exact=0"),
        "{human}"
    );
    assert!(
        human.contains("summary[observes_gc]: count=1 exact=0"),
        "{human}"
    );
}

#[test]
fn tsv_exact_full_row_serialization_catches_any_column_swap() {
    // Every numeric cell on both the program row and the checkpoint row is distinct, so swapping any two columns
    // in `DriftReport::to_tsv` immediately fails these exact-line assertions.
    let row = ProgramMeasurement {
        name: "distinct_cols".to_owned(),
        contract: ContractClass::InContract,
        interp_seed_a: 1000,
        interp_seed_b: 1007,
        interp_gc_stress: Some(1311),
        aot_closed_seed_a: Some(877),
        aot_closed_seed_b: Some(889),
        aot_open_seed_a: 1141,
        aot_open_seed_b: 1153,
        aot_open_gc_stress: Some(1429),
        aot_left_unmasked: Some(1217),
        aot_left_never: Some(1263),
        aot_left_seed_a: Some(1537),
        aot_left_seed_b: Some(1619),
        allowed_omissions: Vec::new(),
        checkpoints: vec![CheckpointObservation {
            tag: "step_one".to_owned(),
            interp_seed_a: 2000,
            interp_seed_b: 2013,
            interp_gc_stress: 2471,
            aot_closed_seed_a: 1765,
            aot_closed_seed_b: 1789,
            aot_open_seed_a: 2297,
            aot_open_seed_b: 2819,
            aot_open_gc_stress: 2743,
        }],
    };
    let report = DriftReport::build(vec![row]);
    let tsv = report.to_tsv();
    let lines: Vec<&str> = tsv.lines().collect();
    assert_eq!(lines.len(), 6, "unexpected TSV lines:\n{tsv}");
    assert_eq!(lines[0], TSV_HEADER);

    let expected_program_row = concat!(
        "distinct_cols\tprogram\tin_contract\t",
        "1000\t1007\t7\t",
        "1311\t311\t",
        "877\t889\t-123\t0.8770\t",
        "1141\t1153\t141\t1.1410\t",
        "1429\t429\t",
        "1217\t217\t",
        "1263\t263\t",
        "1537\t1619\t537\t1.5370\t",
        "819\t619\t61.90\tfalse",
    );
    assert_eq!(lines[1], expected_program_row);

    let expected_checkpoint_row = concat!(
        "distinct_cols#step_one\tcheckpoint\tin_contract\t",
        "2000\t2013\t13\t",
        "2471\t471\t",
        "1765\t1789\t-235\t0.8825\t",
        "2297\t2819\t297\t1.1485\t",
        "2743\t743\t",
        "-\t-\t",
        "-\t-\t",
        "-\t-\t-\t-\t",
        "-\t819\t40.95\tfalse",
    );
    assert_eq!(lines[2], expected_checkpoint_row);

    // Confirm our fixture truly has distinct non-placeholder numeric cells on both rows.
    for row_line in [lines[1], lines[2]] {
        let cols: Vec<&str> = row_line.split('\t').collect();
        let numeric_cells: Vec<&str> = cols[3..cols.len() - 1]
            .iter()
            .copied()
            .filter(|cell| *cell != "-")
            .collect();
        let unique: BTreeSet<&str> = numeric_cells.iter().copied().collect();
        assert_eq!(
            unique.len(),
            numeric_cells.len(),
            "test fixture must keep every numeric column distinct on {row_line:?}"
        );
    }

    // Confirm summary separates cross-engine drift (max 61.90%, cp delta 819) from GC-stress drift (max 42.90%, cp delta 743).
    assert_eq!(report.in_contract.cross_engine_max_rel_drift_ppm, 619_000);
    assert_eq!(
        report.in_contract.gc_stress_max_rel_drift_ppm,
        Some(429_000)
    );
    assert_eq!(report.in_contract.cross_engine_max_checkpoint_delta, 819);
    assert_eq!(report.in_contract.gc_stress_max_checkpoint_delta, 743);
    assert!(
        lines[3].contains(
            "cross_engine_exact=0\tcross_engine_median_pct=61.90\tcross_engine_max_pct=61.90\tcross_engine_worst=distinct_cols\t\
             gc_stress_median_pct=42.90\tgc_stress_max_pct=42.90\tgc_stress_worst=distinct_cols\t"
        ),
        "{}",
        lines[3]
    );
    assert!(
        lines[3].contains(
            "cross_engine_checkpoints_exact=0\tcross_engine_checkpoint_max_delta=819\tgc_stress_checkpoint_max_delta=743\tmax_checkpoint_delta=819"
        ),
        "{}",
        lines[3]
    );
}

#[test]
fn summary_separates_cross_engine_from_gc_stress_when_gc_stress_dominates() {
    let mut a = exact_sample_row("a_small_cross", ContractClass::InContract, 1000);
    a.interp_gc_stress = Some(9000);
    a.aot_open_seed_a = 1050;
    a.aot_open_seed_b = 1050;

    let mut b = exact_sample_row("b_zero_cross", ContractClass::InContract, 1000);
    b.interp_gc_stress = Some(5000);
    b.checkpoints.push(CheckpointObservation {
        tag: "cp".to_owned(),
        interp_seed_a: 500,
        interp_seed_b: 500,
        interp_gc_stress: 4105,
        aot_closed_seed_a: 500,
        aot_closed_seed_b: 500,
        aot_open_seed_a: 500,
        aot_open_seed_b: 500,
        aot_open_gc_stress: 500,
    });

    let report = DriftReport::build(vec![a, b]);
    let s = &report.in_contract;
    assert_eq!(s.exact_matches, 0);
    assert_eq!(s.cross_engine_exact, 1);
    assert_eq!(s.cross_engine_max_rel_drift_ppm, 50_000);
    assert_eq!(
        s.cross_engine_worst_program.as_deref(),
        Some("a_small_cross")
    );
    assert_eq!(s.gc_stress_max_rel_drift_ppm, Some(8_000_000));
    assert_eq!(s.gc_stress_worst_program.as_deref(), Some("a_small_cross"));
    assert_eq!(s.checkpoints_exact, 0);
    assert_eq!(s.cross_engine_checkpoints_exact, 1);
    assert_eq!(s.cross_engine_max_checkpoint_delta, 0);
    assert_eq!(s.gc_stress_max_checkpoint_delta, 3605);
    assert_eq!(s.max_checkpoint_delta, 3605);
}

#[test]
fn strict_toggle_parser_validates_explicit_values() {
    assert_eq!(parse_strict_toggle(None), Ok(true));
    assert_eq!(parse_strict_toggle(Some("")), Ok(true));
    assert_eq!(parse_strict_toggle(Some("0")), Ok(false));
    assert_eq!(parse_strict_toggle(Some("false")), Ok(false));
    assert_eq!(parse_strict_toggle(Some("off")), Ok(false));
    assert_eq!(parse_strict_toggle(Some("1")), Ok(true));
    assert_eq!(parse_strict_toggle(Some("true")), Ok(true));
    assert_eq!(parse_strict_toggle(Some("on")), Ok(true));
    assert!(parse_strict_toggle(Some("yes")).is_err());
}
