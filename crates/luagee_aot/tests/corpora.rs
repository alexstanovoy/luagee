//! The interpreter's conformance corpus and the benchmark programs, compiled: what they print is what is recorded beside
//! them, with and without fuel and whatever the hash seed.
//!
//! `skips.txt` lists the lines of the conformance scripts the compiler refuses. Without those lines a script has no
//! recorded output: what the interpreter prints for the same text stands for it.

#[allow(dead_code, reason = "the suites' tests use the rest")]
#[path = "../../luagee/tests/support/suites.rs"]
mod borrowed;
#[allow(dead_code, reason = "each test uses a part of it")]
mod support;

use std::path::{Path, PathBuf};

use borrowed::{Part, Skips, blanked};
use luagee_aot::compile::emit::Options;
use support::{Batch, PLAIN, Program, SEEDS, STRESS};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn bench() -> PathBuf {
    root().join("tools/bench")
}

fn counting_fuel(fuel: bool) -> Options {
    Options {
        fuel,
        closed: true,
        ..Options::default()
    }
}

/// The conformance scripts without the lines that are refused, and the names of those that had some.
fn known_scripts() -> (Vec<Program>, Vec<String>) {
    let mut programs = Program::all(&root().join("crates/luagee/tests/conformance"));
    let skips = Skips::read(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/skips.txt"),
        "conformance",
    );
    programs.retain(|program| skips.find(&program.chunk, &Part::File).is_none());
    let mut changed = Vec::new();
    for program in &mut programs {
        let ranges: Vec<(u32, u32)> = skips
            .ranges(&program.chunk)
            .into_iter()
            .map(borrowed::range_of)
            .collect();
        if !ranges.is_empty() {
            program.text = blanked(&program.text, &ranges);
            changed.push(program.name.clone());
        }
    }
    assert_eq!(skips.unused(), Vec::<String>::new());
    (programs, changed)
}

fn conformance(name: &str, fuel: bool) {
    let (programs, changed) = known_scripts();
    let batch = Batch::build(name, &programs, &counting_fuel(fuel));
    let expected = |program: &Program| {
        if changed.contains(&program.name) {
            program.interpret()
        } else {
            program.recorded()
        }
    };
    batch.check(&programs, expected, &[PLAIN, SEEDS[0], SEEDS[1], STRESS]);
}

#[test]
fn conformance_scripts_print_what_is_recorded() {
    conformance("conformance", false);
}

#[test]
fn conformance_scripts_that_count_fuel_print_what_is_recorded() {
    conformance("conformance_fuel", true);
}

#[test]
fn conformance_scripts_end_the_same_wherever_compiled_code_is_left() {
    support::check_left_everywhere("conformance", &known_scripts().0);
}

/// With all their lines, those that load code nobody knows before they run.
#[test]
fn conformance_scripts_that_load_code_print_what_is_recorded() {
    let mut programs = Program::all(&root().join("crates/luagee/tests/conformance"));
    let wanted = support::each(&programs, Program::loads_more);
    let mut wanted = wanted.into_iter();
    programs.retain(|_| wanted.next() == Some(true));
    assert!(programs.len() > 10, "only {} do", programs.len());
    let options = Options {
        fuel: true,
        ..Options::default()
    };
    let batch = Batch::build("conformance_open", &programs, &options);
    batch.check(&programs, Program::recorded, &[PLAIN, SEEDS[1], STRESS]);
}

/// All of it as sources that show only when a program runs.
#[test]
fn conformance_scripts_loaded_at_run_time_print_what_is_recorded() {
    let mut programs = Program::all(&root().join("crates/luagee/tests/conformance"));
    let batches = [false, true].map(Batch::launcher);
    batches[0].check(&programs, Program::recorded, &[PLAIN, SEEDS[1]]);
    batches[1].check(&programs, Program::recorded, &[SEEDS[0]]);
    // They take so many steps that a collection at each would make most of what all the others take together.
    let long = [
        "error_variable_names_preserve_bytes_before_nul",
        "func_calls",
    ];
    programs.retain(|program| !long.contains(&&*program.name));
    batches[1].check(&programs, Program::recorded, &[STRESS]);
}

/// The programs below a folder of `tools/bench` that have a recorded output, by their paths from there.
fn recorded(folder: &Path, programs: &mut Vec<Program>) {
    let outputs = Program::all(folder)
        .into_iter()
        .filter(|program| folder.join(&program.chunk).with_extension("out").exists());
    let within = folder
        .strip_prefix(bench())
        .expect("a folder of the benchmarks");
    programs.extend(outputs.map(|program| Program {
        name: within.join(&program.name).display().to_string(),
        ..program
    }));
    let mut folders: Vec<PathBuf> = std::fs::read_dir(folder)
        .expect("a folder")
        .map(|entry| entry.expect("an entry").path())
        .collect();
    // Those two hold what a Rust host drives.
    folders.retain(|path| path.is_dir() && !path.ends_with("host") && !path.ends_with("latency"));
    folders.sort();
    folders.iter().for_each(|folder| recorded(folder, programs));
}

/// The programs `tools/bench` times, compiled.
fn benchmarks(name: &str, fuel: bool) -> (Vec<Program>, Batch) {
    let mut programs = Vec::new();
    recorded(&bench(), &mut programs);
    if support::opens_all() {
        // Half a megabyte of calls that make data: with all of them looked up, rustc takes more than 20 GB for it.
        programs.retain(|program| !program.name.ends_with("zefbench/air"));
    }
    assert!(
        programs.len() > 100,
        "the benchmark programs moved: only {} are left",
        programs.len()
    );
    let options = Options {
        closed: !support::opens_all(),
        ..counting_fuel(fuel)
    };
    let batch = Batch::build(name, &programs, &options);
    (programs, batch)
}

#[test]
fn benchmark_programs_print_what_is_recorded() {
    let (programs, batch) = benchmarks("benchmarks", false);
    batch.check(&programs, Program::recorded, &[PLAIN, SEEDS[0]]);
}

/// Work whose result nobody uses is left out of a compiled program, and costs nothing: these are made of it.
const IDLE: [&str; 3] = [
    "luau/micro_tests/",
    "dellingr/closure",
    "dellingr/same_obj_read",
];

#[test]
fn benchmark_programs_that_count_fuel_print_what_is_recorded_and_spend_the_same_every_time() {
    let (programs, batch) = benchmarks("benchmarks_fuel", true);
    let differences = support::each(&programs, |program| {
        let (ended, spent) = batch.run_counting(program, PLAIN);
        let again = batch.run_counting(program, SEEDS[0]);
        let expected = program.interpret_counting().1;
        let idle = IDLE.iter().any(|idle| program.name.starts_with(idle));
        let (least, most) = (if idle { 0 } else { expected / 4 }, expected * 4);
        let differences = [
            (ended != program.recorded(), "prints something else"),
            (again != (ended.clone(), spent), "depends on the hash seed"),
            (
                !(least..=most).contains(&spent),
                "spends far from what the interpreter does",
            ),
        ];
        let differing = differences.into_iter().filter(|(differs, _)| *differs);
        differing
            .map(|(_, how)| {
                format!(
                    "{} {how} ({spent} units, {} and {expected})",
                    program.name, again.1
                )
            })
            .collect::<Vec<_>>()
    });
    assert_eq!(differences.concat(), Vec::<String>::new());
}
