//! Programs of our own (`programs/`), one topic each: compiled, they print and fail exactly as on the interpreter, with
//! and without fuel, whatever the hash seed, and when everything dead is collected at every chance.

#[allow(dead_code, reason = "each test uses a part of it")]
mod support;

use std::path::Path;

use luagee_aot::compile::emit::Options;
use support::{Batch, PLAIN, Program, SEEDS, STRESS};

fn programs() -> Vec<Program> {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/programs");
    let mut programs = Program::all(&folder);
    for of_several_files in ["modules", "circles", "module_order"] {
        let mut program = Program::read(&folder.join(of_several_files).join("main.lua"));
        program.name = of_several_files.to_owned();
        programs.push(program);
    }
    programs
}

fn check(name: &str, options: &Options) {
    let programs = programs();
    let batch = Batch::build(name, &programs, options);
    batch.check(
        &programs,
        Program::interpret,
        &[PLAIN, SEEDS[0], SEEDS[1], STRESS],
    );
}

#[test]
fn programs_end_as_on_the_interpreter() {
    check("programs", &Options::default());
}

#[test]
fn programs_end_the_same_wherever_compiled_code_is_left() {
    support::check_left_everywhere("programs", &programs());
}

/// Loaded at run time, they cannot be run with a collection at every step: they print what is collected by then, or
/// have so many objects or steps that it would take minutes.
const UNSTRESSED: [&str; 13] = [
    "assigned_while_a_metamethod_collects",
    "errors",
    "finalizers_by_a_computed_name",
    "finalizers_that_set_globals",
    "userdata",
    "weak_liveness_in_calls",
    "weak_tables",
    "finalizers_that_make_garbage",
    "garbage_that_stays_garbage",
    "loops_that_hold_items",
    "loops_without_a_loop_statement",
    "objects_that_come_and_go",
    "tail_calls_and_depth",
];

/// As sources that show only when a program runs.
#[test]
fn programs_loaded_at_run_time_end_as_on_the_interpreter() {
    let batch = Batch::launcher(false);
    let mut programs = programs();
    batch.check(&programs, Program::interpret, &[PLAIN, SEEDS[0], SEEDS[1]]);
    programs.retain(|program| !UNSTRESSED.contains(&&*program.name));
    batch.check(&programs, Program::interpret, &[STRESS]);
}

/// Long functions are split: here every function with more than a few statements is.
#[test]
fn programs_split_into_many_parts_end_as_on_the_interpreter() {
    let options = Options {
        longest: Some(256),
        ..Options::default()
    };
    check("programs_parts", &options);
}

/// A function with thousands of values under way takes more native stack than a call is given: it nests less deep.
#[test]
fn a_huge_function_that_calls_itself_overflows_as_an_error() {
    let work = "s = s + #tostring(t[1] or n) * #tostring(t[2] or s) + (t[3] or n)\n".repeat(4000);
    let text = format!(
        "local function huge(n, t)\nif n == 0 then return 0 end\nlocal s = 0\n{work}return huge(n - 1, t) + s % 7\nend\n\
         print(huge(50, {{ 1, 2, 3 }}))\nlocal fine, message = pcall(huge, 1e6, {{ 1, 2, 3 }})\nprint(fine, message:match('stack overflow'))\n"
    );
    let program = Program {
        name: "huge".to_owned(),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "huge.lua".to_owned(),
        text: text.into_bytes(),
    };
    let batch = Batch::build("huge", std::slice::from_ref(&program), &Options::default());
    batch.check(&[program], Program::interpret, &[PLAIN]);
}

#[test]
fn programs_that_count_fuel_end_as_on_the_interpreter() {
    let options = Options {
        fuel: true,
        ..Options::default()
    };
    check("programs_fuel", &options);
}

fn sharded_source() -> String {
    let mut lua = String::from("local total = 0\ncfg = { scale = 2 }\n");
    let step = "s = s + (x * cfg.scale + i) % 97\nt[i % 5 + 1] = s\n";
    let body = step.repeat(14);
    for i in 0..380 {
        let prev = if i > 0 && i % 20 == 0 {
            format!("s = s + f{}(x % 3)\n", i - 1)
        } else {
            String::new()
        };
        lua.push_str(&format!(
            "function f{i}(x)\nlocal s, t = {i}, {{ 1, 2, 3, 4, 5 }}\n\
             for i = 1, 4 do\n{body}end\n{prev}return s + t[1]\nend\n"
        ));
    }
    for i in 0..380 {
        lua.push_str(&format!("total = total + f{i}({i})\n"));
    }
    lua.push_str("assert(loadstring('cfg.scale = 3 --' .. tostring(1)))()\n");
    lua.push_str("print(total, f0(5), f160(5), f379(5))\n");
    lua
}

fn build_and_run_sharded(folder: &Path, sharded: &luagee_aot::compile::Compiled) -> Vec<u8> {
    use std::process::Command;

    let own = Path::new(env!("CARGO_MANIFEST_DIR"));
    std::fs::create_dir_all(folder.join("src")).expect("mkdir");
    std::fs::write(folder.join("src/pack.rs"), &sharded.text).expect("write pack.rs");
    for (file, content) in &sharded.files {
        std::fs::write(folder.join("src").join(file), content).expect("write shard");
    }
    let main_rs = "#![forbid(unsafe_code)]\n#[path = \"pack.rs\"]\nmod pack;\n\
                   fn main() -> std::process::ExitCode {\n\
                   \tluagee_aot_rt::rt::run_compact(&pack::PROGRAM, std::iter::empty())\n\
                   }\n";
    std::fs::write(folder.join("src/main.rs"), main_rs).expect("write main.rs");
    let manifest = format!(
        "[package]\nname = \"sharded-multi-file\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n\
         [workspace]\n\n\
         [dependencies]\n\
         luagee_aot_rt = {{ path = {:?}, default-features = false, features = [\"open\", \"fuel\", \"fs\"] }}\n\n\
         [profile.dev]\nopt-level = 1\ndebug = false\n",
        own.join("../luagee_aot_rt")
    );
    let manifest_path = folder.join("Cargo.toml");
    std::fs::write(&manifest_path, manifest).expect("write manifest");

    let output = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
        .args(["run", "--offline", "--quiet", "--manifest-path"])
        .arg(&manifest_path)
        .arg("--target-dir")
        .arg(folder.with_file_name("target_sharded_multi_file"))
        .output()
        .expect("run sharded binary");
    assert!(
        output.status.success(),
        "sharded build/run failed:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

#[test]
fn sharded_multi_file_program_compiles_and_matches_interpreter() {
    use luagee_aot::compile::{Folders, Source, compile};

    let program = Program {
        name: "sharded".to_owned(),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "sharded.lua".to_owned(),
        text: sharded_source().into_bytes(),
    };
    let source = Source {
        name: b"@sharded.lua".to_vec(),
        text: program.text.clone(),
    };
    let base_opts = Options {
        fuel: true,
        open: true,
        ..Options::default()
    };
    let unsharded = compile(&source, &mut Folders::default(), &base_opts).expect("unsharded");
    let unsharded_again =
        compile(&source, &mut Folders::default(), &base_opts).expect("unsharded deterministic");
    assert!(unsharded.files.is_empty());
    assert_eq!(unsharded.text, unsharded_again.text);

    let sharded = compile(
        &source,
        &mut Folders::default(),
        &Options {
            files: Some("pack".to_owned()),
            ..base_opts
        },
    )
    .expect("sharded");
    assert!(
        sharded.files.len() >= 2,
        "expected >= 2 shard files, got {} (unsharded {} bytes)",
        sharded.files.len(),
        unsharded.text.len()
    );
    assert_eq!(sharded.files[0].0, "pack_0.rs");
    assert_eq!(sharded.files[1].0, "pack_1.rs");

    let folder = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("aot")
        .join("sharded_multi_file");
    let stdout = build_and_run_sharded(&folder, &sharded);
    let expected = program.interpret();
    assert_eq!(expected.error, None);
    assert_eq!(stdout, expected.printed);
}
