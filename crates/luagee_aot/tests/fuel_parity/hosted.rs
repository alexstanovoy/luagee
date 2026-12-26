//! Rust-hosted callback probe verifying `vm.fuel_left()` observations mid-segment across `luagee` and `luagee_aot`
//! (closed and open modes, two hash seeds, and incremental GC stress).
//!
//! Compiles the standalone runner in `hosted_runner.rs` under `CARGO_TARGET_TMPDIR/aot`, linking both `luagee` and
//! `luagee_aot` with the `fuel` feature enabled, so this probe runs even when the outer test crate is compiled without
//! `--all-features`. Under `tools/wasm.sh aot` this hosted probe still runs natively because `cargo run` executes on
//! the host.

use std::path::Path;
use std::process::Command;

use luagee_aot::compile::emit::Options;
use luagee_aot::compile::{Entry, Folders, Given, Host, Source, compile_hosted};

use crate::support::{INTERP_SEEDS, SCRUBBED_AOT_ENV};

use super::report::{CheckpointObservation, ContractClass, ModeOmission, ProgramMeasurement};

const PROBE_NAME: &str = "probe/host_callback_fuel_left";
const CHUNK_NAME: &str = "host_callback_fuel_left";
const HOST_RUNNER_MAIN: &str = include_str!("hosted_runner.rs");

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

/// Exposes the hosted probe's Lua source so contract-tag unit tests can audit it alongside the process corpus.
#[must_use]
pub fn script_source() -> &'static str {
    HOST_CALLBACK_SCRIPT
}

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
    let seeds_rs = format!("pub const SEEDS: [[u64; 2]; 2] = {INTERP_SEEDS:?};\n");
    write_if_changed(&folder.join("src/closed_prog.rs"), &closed_rs);
    write_if_changed(&folder.join("src/open_prog.rs"), &open_rs);
    write_if_changed(&folder.join("src/seeds.rs"), &seeds_rs);
    write_if_changed(&folder.join("src/script.lua"), HOST_CALLBACK_SCRIPT);
    write_if_changed(&folder.join("src/main.rs"), HOST_RUNNER_MAIN);

    let manifest = format!(
        "[package]\nname = \"fuel-parity-host\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n\
         [workspace]\n\n\
         [dependencies]\n\
         luagee = {{ path = {:?}, default-features = false }}\n\
         luagee_aot_rt = {{ path = {:?}, default-features = false, features = [\"fuel\", \"open\"] }}\n\n\
         [profile.dev]\nopt-level = 1\ndebug = false\n",
        own.join("../luagee"),
        own.join("../luagee_aot_rt")
    );
    write_if_changed(&folder.join("Cargo.toml"), &manifest);

    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut cmd = Command::new(cargo);
    for var in SCRUBBED_AOT_ENV {
        cmd.env_remove(var);
    }
    let output = cmd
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
    let mut totals: Option<[u64; 8]> = None;
    let mut checkpoints = Vec::new();
    for line in stdout.lines() {
        let fields: Vec<&str> = line.split('\t').collect();
        match fields.first().copied() {
            Some("TOTAL") if fields.len() == 9 => {
                let parsed: Vec<u64> = fields[1..]
                    .iter()
                    .map(|field| field.parse().expect("u64 total"))
                    .collect();
                totals = Some([
                    parsed[0], parsed[1], parsed[2], parsed[3], parsed[4], parsed[5], parsed[6],
                    parsed[7],
                ]);
            }
            Some("CP") if fields.len() == 10 => {
                let parsed: Vec<u64> = fields[2..]
                    .iter()
                    .map(|field| field.parse().expect("u64 checkpoint"))
                    .collect();
                checkpoints.push(CheckpointObservation {
                    tag: fields[1].to_owned(),
                    interp_seed_a: parsed[0],
                    interp_seed_b: parsed[1],
                    interp_gc_stress: parsed[2],
                    aot_closed_seed_a: parsed[3],
                    aot_closed_seed_b: parsed[4],
                    aot_open_seed_a: parsed[5],
                    aot_open_seed_b: parsed[6],
                    aot_open_gc_stress: parsed[7],
                });
            }
            _ => panic!("unexpected host probe output line: {line:?}"),
        }
    }
    let [
        interp_a,
        interp_b,
        interp_stress,
        closed_a,
        closed_b,
        open_a,
        open_b,
        open_stress,
    ] = totals.expect("missing TOTAL line from host callback probe");
    assert!(
        !checkpoints.is_empty(),
        "host callback probe returned zero checkpoints"
    );
    ProgramMeasurement {
        name: PROBE_NAME.to_owned(),
        contract: ContractClass::InContract,
        interp_seed_a: interp_a,
        interp_seed_b: interp_b,
        interp_gc_stress: Some(interp_stress),
        aot_closed_seed_a: Some(closed_a),
        aot_closed_seed_b: Some(closed_b),
        aot_open_seed_a: open_a,
        aot_open_seed_b: open_b,
        aot_open_gc_stress: Some(open_stress),
        // Known gap: `luagee_aot::host::Lua` does not yet expose `leave_every` deopt injection, so hosted mid-segment
        // leaving cannot be measured without touching production `host::Lua` APIs. Tracked via `HostedNoLeaveControl`.
        aot_left_unmasked: None,
        aot_left_never: None,
        aot_left_seed_a: None,
        aot_left_seed_b: None,
        allowed_omissions: vec![ModeOmission::HostedNoLeaveControl],
        checkpoints,
    }
}
