//! A Rust host around a compiled program. `host/lib.rs` holds its tests; here they become a project of their own and
//! run: against the program compiled from `host/scripts/`, with and without fuel, as one that may load more, and against
//! the interpreter, which the same tests must find no different.

use std::path::{Path, PathBuf};
use std::process::Command;

use luagee_aot::compile::emit::Options;
use luagee_aot::compile::{Entry, Folders, Given, Host, Source, compile_hosted};

/// What the host sets before the program runs, and what it takes from it by name.
const FUNCTIONS: [&str; 9] = [
    "Call",
    "Charge",
    "Double",
    "GiveNan",
    "List",
    "Point",
    "Refuse",
    "Shout",
    "Subscribe",
];
const TAKES: [&str; 9] = [
    "Color",
    "Greeting",
    "OnTick",
    "OnFail",
    "OnMissing",
    "History",
    "Reload",
    "Shown",
    "Version",
];

fn scripts() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/host/scripts")
}

/// The program for each of the project's modules: of the scripts, whose host may load more, and of one whose host gives
/// only what is its own.
fn translate(fuel: bool, loads_more: bool) -> [(&'static str, String); 2] {
    let objects = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/host/objects");
    [
        (
            "program",
            translate_folder(&scripts(), false, loads_more, fuel),
        ),
        ("objects", translate_folder(&objects, true, false, fuel)),
    ]
}

fn translate_folder(folder: &Path, gives_its_own: bool, loads_more: bool, fuel: bool) -> String {
    let host = Host {
        gives_its_own,
        loads_more,
        gives: FUNCTIONS
            .map(|name| (name.to_owned(), Given::Function))
            .into_iter()
            .chain(["Mode", "Mirror"].map(|name| (name.to_owned(), Given::Anything)))
            .collect(),
        takes: TAKES.map(str::to_owned).to_vec(),
        ..Host::default()
    };
    let mut paths: Vec<PathBuf> = std::fs::read_dir(folder)
        .expect("the scripts")
        .map(|entry| entry.expect("an entry").path())
        .collect();
    paths.retain(|path| path.is_file());
    paths.sort();
    let entries = paths.iter().map(|path| {
        let name = path.file_stem().expect("a file").to_string_lossy();
        Entry {
            source: Source {
                name: format!("@{name}").into_bytes(),
                text: std::fs::read(path).expect("a script"),
            },
            own_globals: ["alone", "hooks"].contains(&&*name),
        }
    });
    let entries: Vec<Entry> = entries.collect();
    let options = Options {
        fuel,
        ..Options::default()
    };
    let compiled = compile_hosted(
        &host,
        None,
        &entries,
        &mut Folders(vec![folder.to_owned()]),
        &options,
    );
    let compiled = compiled.unwrap_or_else(|e| panic!("the scripts do not compile: {e:#?}"));
    compiled.text
}

fn copy(from: &Path, to: &Path) {
    let text = std::fs::read(from).unwrap_or_else(|e| panic!("{}: {e}", from.display()));
    // Cargo builds again what was written again.
    if std::fs::read(to).ok().as_ref() != Some(&text) {
        std::fs::write(to, text).expect("the project's file");
    }
}

/// Makes the project `name` and runs its tests.
fn run(name: &str, features: &str, programs: &[(&str, String)]) {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("aot")
        .join(name);
    let own = Path::new(env!("CARGO_MANIFEST_DIR"));
    std::fs::create_dir_all(folder.join("src/scripts/modules")).expect("the project's folder");
    let texts = [
        ("scripts", "src/scripts"),
        ("scripts/modules", "src/scripts/modules"),
        ("objects", "src/scripts"),
    ];
    for (from, to) in texts {
        for entry in std::fs::read_dir(own.join("tests/host").join(from)).expect("the scripts") {
            let path = entry.expect("an entry").path();
            if path.is_file() {
                copy(
                    &path,
                    &folder.join(to).join(path.file_name().expect("a file")),
                );
            }
        }
    }
    copy(&own.join("tests/host/lib.rs"), &folder.join("src/lib.rs"));
    for (module, program) in programs {
        std::fs::write(
            folder.join("src").join(module).with_extension("rs"),
            program,
        )
        .expect("the program");
    }
    let manifest = format!(
        "[package]\nname = \"host\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[workspace]\n\n\
         [features]\ninterpreter = [\"dep:luagee\", \"counts\", \"send\"]\nfuel = [\"counts\", \"luagee_aot_rt/fuel\"]\nsend = [\"luagee_aot_rt/send\"]\nopen = [\"luagee_aot_rt/open\"]\ncounts = []\n\n\
         [dependencies]\nluagee = {{ path = {:?}, optional = true }}\nluagee_aot_rt = {{ path = {:?}, default-features = false }}\n\n\
         [profile.dev]\nopt-level = 1\ndebug = false\n",
        own.join("../luagee"),
        own.join("../luagee_aot_rt")
    );
    std::fs::write(folder.join("Cargo.toml"), manifest).expect("the manifest");
    let output = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
        .args([
            "test",
            "--offline",
            "--quiet",
            "--features",
            features,
            "--manifest-path",
        ])
        .arg(folder.join("Cargo.toml"))
        .arg("--target-dir")
        .arg(folder.with_file_name("target_host"))
        .output()
        .expect("cargo");
    let (said, told) = (
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    assert!(output.status.success(), "{said}\n{told}");
}

#[test]
fn a_host_drives_a_compiled_program() {
    run("host", "", &translate(false, false));
}

#[test]
fn a_host_drives_a_compiled_program_that_counts_fuel_and_changes_threads() {
    run("host_fuel", "fuel,send", &translate(true, false));
}

#[test]
fn a_host_loads_sources_nobody_compiled_into_a_compiled_program() {
    run("host_open", "open,fuel,send", &translate(true, true));
}

#[test]
fn a_host_drives_the_interpreter_with_the_same_code() {
    run("host_interpreter", "interpreter", &[]);
}

/// A host's chunk that loads what nobody knows when it is compiled.
fn compile_one_that_loads(host: &Host, options: &Options) -> Result<Vec<String>, Vec<String>> {
    let chunk = Entry {
        source: Source {
            name: b"@loads".to_vec(),
            text: b"local text = ...\nreturn loadstring(text)()".to_vec(),
        },
        own_globals: false,
    };
    let told = |all: Vec<luagee_aot::compile::Error>| all.iter().map(ToString::to_string).collect();
    let compiled = compile_hosted(host, None, &[chunk], &mut Folders::default(), options);
    compiled.map(|compiled| told(compiled.loads)).map_err(told)
}

#[test]
fn a_host_that_does_not_ask_for_it_gets_no_program_that_loads_more() {
    let reasons = vec!["loads:2: source text that is not a constant: `text`".to_owned()];
    let (asks, open) = (
        Host {
            loads_more: true,
            ..Host::default()
        },
        Options {
            open: true,
            ..Options::default()
        },
    );
    let none = Options::default();
    assert_eq!(
        compile_one_that_loads(&Host::default(), &none),
        Err(reasons)
    );
    assert_eq!(compile_one_that_loads(&asks, &none), Ok(Vec::new()));
    assert_eq!(
        compile_one_that_loads(&Host::default(), &open),
        Ok(Vec::new())
    );
}
