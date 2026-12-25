//! Rust-hosted callback probe verifying `vm.fuel_left()` observations mid-segment across `luagee` and `luagee_aot`
//! (both closed and open modes, across two hash seeds).
//!
//! Compiles a small self-contained Rust runner binary under `CARGO_TARGET_TMPDIR/aot` that links both `luagee` and
//! `luagee_aot` with the `fuel` feature enabled, so this probe runs even when the outer test crate is compiled without
//! `--all-features`.

use std::path::Path;
use std::process::Command;

use luagee_aot::compile::emit::Options;
use luagee_aot::compile::{Entry, Folders, Given, Host, Source, compile_hosted};

use super::report::{CheckpointObservation, ContractClass, ProgramMeasurement};

const PROBE_NAME: &str = "probe/host_callback_fuel_left";
const CHUNK_NAME: &str = "host_callback_fuel_left";

const HOST_CALLBACK_SCRIPT: &str = r#"
local function work(n)
    local acc = 0
    for i = 1, n do
        acc = acc + i * 3 - (i % 5)
    end
    return acc
end

ObserveFuel("entry")
local a = work(40)
ObserveFuel("after_work_a")
local b = work(80)
ObserveFuel("after_work_b")

local branch_sum = 0
for i = 1, 20 do
    if i % 7 == 0 then
        local t = { i, i + 1, i + 2, i + 3 }
        branch_sum = branch_sum + t[1] + t[2] + t[3] + t[4]
    else
        branch_sum = branch_sum + 1
    end
end
ObserveFuel("after_branch")

local ok, err = pcall(function()
    local x = 1 + nil
    return x + 100
end)
ObserveFuel("after_pcall_err")

local loop_sum = 0
for i = 1, 4 do
    loop_sum = loop_sum + work(15 * i)
    ObserveFuel("loop_" .. i)
end

print(a, b, branch_sum, ok, type(err), loop_sum)
ObserveFuel("done")
"#;

const HOST_RUNNER_MAIN: &str = r#"#![forbid(unsafe_code)]

mod closed_prog;
mod open_prog;

use std::sync::{Arc, Mutex};

const CHUNK_NAME: &str = "host_callback_fuel_left";
const BUDGET: u64 = 1 << 40;
const SEEDS: [[u64; 2]; 2] = [
    [0, 0],
    [0x1234_5678_9abc_def0, 0xfedc_ba98_7654_3210],
];

const SCRIPT: &str = include_str!("script.lua");

#[derive(Debug, PartialEq, Eq)]
struct RunOutcome {
    printed: Vec<u8>,
    total_spent: u64,
    checkpoints: Vec<(String, u64)>,
}

fn run_interp(hash: [u64; 2]) -> RunOutcome {
    let limits = luagee::Limits::DEFAULT
        .with_call_depth(200)
        .with_fuel_per_call(BUDGET)
        .with_fuel_per_tick(BUDGET);
    let mut lua = luagee::Lua::new(limits, luagee::Keys { hash, random: 0 })
        .expect("interpreter");
    let printed = Arc::new(Mutex::new(Vec::new()));
    let sink = printed.clone();
    lua.set_print(Box::new(move |bytes| {
        sink.lock().expect("sink").extend_from_slice(bytes);
    }));
    let checkpoints = Arc::new(Mutex::new(Vec::new()));
    let log = checkpoints.clone();
    let observe: luagee::HostFunction = Arc::new(move |vm, args| {
        let tag_id = vm.check_string(args, 0)?;
        let tag = String::from_utf8_lossy(
            vm.bytes(luagee::Value::String(tag_id)).unwrap_or_default(),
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
        lua.call_with_budget(chunk, &[], BUDGET, luagee::Limit::FuelPerCall, false);
    res.expect("interp execution succeeded");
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
}

fn run_aot(program: &'static luagee_aot::rt::Program, hash: [u64; 2]) -> RunOutcome {
    let limits = luagee_aot::host::Limits::DEFAULT
        .with_call_depth(200)
        .with_fuel_per_call(BUDGET)
        .with_fuel_per_tick(BUDGET);
    let stack = luagee_aot::host::stack_size(&limits);
    std::thread::Builder::new()
        .stack_size(stack)
        .spawn(move || {
            let mut lua = luagee_aot::host::Lua::open(
                program,
                limits,
                luagee_aot::host::Keys { hash, random: 0 },
            );
            let printed = Arc::new(Mutex::new(Vec::new()));
            let sink = printed.clone();
            lua.set_print(Box::new(move |bytes| {
                sink.lock().expect("sink").extend_from_slice(bytes);
            }));
            let checkpoints = Arc::new(Mutex::new(Vec::new()));
            let log = checkpoints.clone();
            let observe: luagee_aot::host::HostFunction = Arc::new(move |vm, args| {
                let tag_id = vm.check_string(args, 0)?;
                let tag = String::from_utf8_lossy(
                    vm.bytes(luagee_aot::host::Value::String(tag_id))
                        .unwrap_or_default(),
                )
                .into_owned();
                let spent = BUDGET.saturating_sub(vm.fuel_left());
                log.lock().expect("log").push((tag, spent));
                Ok(0)
            });
            let observe = lua.function("ObserveFuel", observe).expect("host function");
            lua.set_global("ObserveFuel", observe).expect("set global");
            let chunk = lua.load(CHUNK_NAME, SCRIPT.as_bytes()).expect("load chunk");
            let (res, total_spent) = lua.call_with_budget(
                chunk,
                &[],
                BUDGET,
                luagee_aot::host::Limit::FuelPerCall,
                false,
            );
            res.expect("aot execution succeeded");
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
    let interp_a = run_interp(SEEDS[0]);
    let interp_b = run_interp(SEEDS[1]);
    let closed_a = run_aot(&closed_prog::PROGRAM, SEEDS[0]);
    let closed_b = run_aot(&closed_prog::PROGRAM, SEEDS[1]);
    let open_a = run_aot(&open_prog::PROGRAM, SEEDS[0]);
    let open_b = run_aot(&open_prog::PROGRAM, SEEDS[1]);

    // Repeatability check on both engines.
    assert_eq!(interp_a, run_interp(SEEDS[0]), "interp host run not deterministic");
    assert_eq!(
        closed_a,
        run_aot(&closed_prog::PROGRAM, SEEDS[0]),
        "aot closed host run not deterministic"
    );
    assert_eq!(
        open_a,
        run_aot(&open_prog::PROGRAM, SEEDS[0]),
        "aot open host run not deterministic"
    );

    let all = [
        ("interp_a", &interp_a),
        ("interp_b", &interp_b),
        ("closed_a", &closed_a),
        ("closed_b", &closed_b),
        ("open_a", &open_a),
        ("open_b", &open_b),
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
        assert_eq!(tags, expected_tags, "{label}: checkpoint tag order mismatch");
    }

    println!(
        "TOTAL\t{}\t{}\t{}\t{}\t{}\t{}",
        interp_a.total_spent,
        interp_b.total_spent,
        closed_a.total_spent,
        closed_b.total_spent,
        open_a.total_spent,
        open_b.total_spent,
    );
    for (idx, tag) in expected_tags.iter().enumerate() {
        println!(
            "CP\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            tag,
            interp_a.checkpoints[idx].1,
            interp_b.checkpoints[idx].1,
            closed_a.checkpoints[idx].1,
            closed_b.checkpoints[idx].1,
            open_a.checkpoints[idx].1,
            open_b.checkpoints[idx].1,
        );
    }
}
"#;

fn translate_hosted(loads_more: bool) -> String {
    let host = Host {
        gives_its_own: false,
        loads_more,
        gives: [("ObserveFuel".to_owned(), Given::Function)]
            .into_iter()
            .collect(),
        takes: Vec::new(),
        ..Host::default()
    };
    let entry = Entry {
        source: Source {
            name: format!("@{CHUNK_NAME}").into_bytes(),
            text: HOST_CALLBACK_SCRIPT.as_bytes().to_vec(),
        },
        own_globals: false,
    };
    let options = Options {
        fuel: true,
        closed: !loads_more,
        open: loads_more,
        ..Options::default()
    };
    compile_hosted(&host, None, &[entry], &mut Folders::default(), &options)
        .unwrap_or_else(|errors| panic!("host callback probe failed to compile: {errors:#?}"))
        .text
}

fn write_if_changed(path: &Path, content: &str) {
    if std::fs::read_to_string(path).ok().as_deref() != Some(content) {
        std::fs::write(path, content).expect("write generated host probe file");
    }
}

/// Builds and runs the Rust-hosted callback probe, returning its unified `ProgramMeasurement`.
pub fn measure_host_callback_probe() -> ProgramMeasurement {
    let group = std::env::var("LUAGEE_AOT_GROUP").unwrap_or_default();
    let base = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("aot")
        .join(group);
    let folder = base.join("fuel_parity_host");
    let target_dir = base.join("target_fuel_host");
    let own = Path::new(env!("CARGO_MANIFEST_DIR"));
    std::fs::create_dir_all(folder.join("src")).expect("create host probe directory");

    let closed_rs = translate_hosted(false);
    let open_rs = translate_hosted(true);
    write_if_changed(&folder.join("src/closed_prog.rs"), &closed_rs);
    write_if_changed(&folder.join("src/open_prog.rs"), &open_rs);
    write_if_changed(&folder.join("src/script.lua"), HOST_CALLBACK_SCRIPT);
    write_if_changed(&folder.join("src/main.rs"), HOST_RUNNER_MAIN);

    let manifest = format!(
        "[package]\nname = \"fuel-parity-host\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n\
         [workspace]\n\n\
         [dependencies]\n\
         luagee = {{ path = {:?}, default-features = false }}\n\
         luagee_aot = {{ path = {own:?}, default-features = false, features = [\"fuel\"] }}\n\n\
         [profile.dev]\nopt-level = 1\ndebug = false\n",
        own.join("../luagee")
    );
    write_if_changed(&folder.join("Cargo.toml"), &manifest);

    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let output = Command::new(cargo)
        .args(["run", "--offline", "--quiet", "--manifest-path"])
        .arg(folder.join("Cargo.toml"))
        .arg("--target-dir")
        .arg(&target_dir)
        .output()
        .expect("run host callback fuel probe");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "host callback fuel probe failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );

    parse_host_probe_output(&stdout)
}

fn parse_host_probe_output(stdout: &str) -> ProgramMeasurement {
    let mut totals: Option<[u64; 6]> = None;
    let mut checkpoints = Vec::new();
    for line in stdout.lines() {
        let fields: Vec<&str> = line.split('\t').collect();
        match fields.first().copied() {
            Some("TOTAL") if fields.len() == 7 => {
                let parsed: Vec<u64> = fields[1..]
                    .iter()
                    .map(|field| field.parse().expect("u64 total"))
                    .collect();
                totals = Some([
                    parsed[0], parsed[1], parsed[2], parsed[3], parsed[4], parsed[5],
                ]);
            }
            Some("CP") if fields.len() == 8 => {
                let parsed: Vec<u64> = fields[2..]
                    .iter()
                    .map(|field| field.parse().expect("u64 checkpoint"))
                    .collect();
                checkpoints.push(CheckpointObservation {
                    tag: fields[1].to_owned(),
                    interp_seed_a: parsed[0],
                    interp_seed_b: parsed[1],
                    aot_closed_seed_a: parsed[2],
                    aot_closed_seed_b: parsed[3],
                    aot_open_seed_a: parsed[4],
                    aot_open_seed_b: parsed[5],
                });
            }
            _ => panic!("unexpected host probe output line: {line:?}"),
        }
    }
    let [interp_a, interp_b, closed_a, closed_b, open_a, open_b] =
        totals.expect("missing TOTAL line from host callback probe");
    assert!(
        !checkpoints.is_empty(),
        "host callback probe returned zero checkpoints"
    );
    ProgramMeasurement {
        name: PROBE_NAME.to_owned(),
        contract: ContractClass::InContract,
        interp_seed_a: interp_a,
        interp_seed_b: interp_b,
        aot_closed_seed_a: Some(closed_a),
        aot_closed_seed_b: Some(closed_b),
        aot_open_seed_a: open_a,
        aot_open_seed_b: open_b,
        // `luagee_aot::host::Lua` does not expose `LUAGEE_AOT_LEAVE` deopt injection.
        aot_left: None,
        checkpoints,
    }
}
