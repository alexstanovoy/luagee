//! Structural and dependency-graph guarantees for the split workspace crates.
//!
//! Verifies that:
//! - Closed-mode compiled AOT programs depend ONLY on `luagee_aot_rt` and `luagee_core` (neither `luagee` nor
//!   `luagee_syntax`), and build and execute cleanly.
//! - Open-mode compiled AOT programs depend ONLY on `luagee_aot_rt`, `luagee_core`, and `luagee_syntax` (never
//!   `luagee`), and build and execute cleanly.
//! - Neither `luagee_aot_rt` nor `luagee_aot` has a normal dependency on `luagee`, and their library/binary sources
//!   contain zero hidden `luagee::Lua` instantiations.
//! - All safe workspace crates enforce `#![forbid(unsafe_code)]`, and the legacy `crates/luagee/src/aot.rs` escape
//!   hatch is gone.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use luagee_aot::compile::emit::Options;
use luagee_aot::compile::project::Build;
use luagee_aot::compile::{Folders, Source, compile};

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/luagee_aot sits two levels below workspace root")
        .to_path_buf()
}

fn cargo_tree_crates(manifest: &Path, extra_args: &[&str]) -> BTreeSet<String> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let output = Command::new(cargo)
        .args(["tree", "--offline", "--edges", "normal", "--prefix", "none"])
        .arg("--manifest-path")
        .arg(manifest)
        .args(extra_args)
        .output()
        .expect("run cargo tree");
    assert!(
        output.status.success(),
        "cargo tree failed for {} ({extra_args:?}):\nstdout:\n{}\nstderr:\n{}",
        manifest.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .map(str::to_owned)
        .collect()
}

fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())) {
        let path = entry.expect("dir entry").path();
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn closed_mode_compiled_program_depends_only_on_aot_rt_and_core() {
    let source = Source {
        name: b"@closed.lua".to_vec(),
        text: b"local s = 0\nfor i = 1, 10 do s = s + i end\nprint(s)\n".to_vec(),
    };
    let options = Options {
        closed: true,
        ..Options::default()
    };
    let compiled = compile(&source, &mut Folders::default(), &options)
        .expect("closed program compiles cleanly");
    assert!(!compiled.open, "closed program must not require open mode");

    let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join("crate_graph");
    let folder = base.join("closed_prog");
    let build = Build {
        name: "graph-closed".to_owned(),
        folder: folder.clone(),
        target: base.join("target_closed"),
        level: 1,
        whole: false,
        processor: "native".to_owned(),
        system: None,
        fuel: false,
        open: compiled.open,
    };
    build
        .write(&[("closed".to_owned(), compiled.text)])
        .expect("write closed project");

    let manifest = folder.join("Cargo.toml");
    let mut crates = cargo_tree_crates(&manifest, &[]);
    crates.remove("graph-closed");
    let expected: BTreeSet<String> = ["luagee_aot_rt", "luagee_core"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    assert_eq!(
        crates, expected,
        "closed AOT crate must depend ONLY on luagee_aot_rt and luagee_core"
    );
    assert!(!crates.contains("luagee"));
    assert!(!crates.contains("luagee_syntax"));

    let exe = build.run().expect("build closed AOT executable");
    let out = Command::new(&exe).output().expect("run closed executable");
    assert!(out.status.success(), "closed executable failed: {out:?}");
    assert_eq!(out.stdout, b"55\n");
}

#[test]
fn open_mode_compiled_program_depends_only_on_aot_rt_core_and_syntax() {
    let source = Source {
        name: b"@open.lua".to_vec(),
        text: b"local code = ...\nprint(assert(loadstring(code))())\n".to_vec(),
    };
    let compiled = compile(&source, &mut Folders::default(), &Options::default())
        .expect("open program compiles cleanly");
    assert!(compiled.open, "dynamic loadstring must enable open mode");

    let base = Path::new(env!("CARGO_TARGET_TMPDIR")).join("crate_graph");
    let folder = base.join("open_prog");
    let build = Build {
        name: "graph-open".to_owned(),
        folder: folder.clone(),
        target: base.join("target_open"),
        level: 1,
        whole: false,
        processor: "native".to_owned(),
        system: None,
        fuel: false,
        open: compiled.open,
    };
    build
        .write(&[("open".to_owned(), compiled.text)])
        .expect("write open project");

    let manifest = folder.join("Cargo.toml");
    let mut crates = cargo_tree_crates(&manifest, &[]);
    crates.remove("graph-open");
    let expected: BTreeSet<String> = ["luagee_aot_rt", "luagee_core", "luagee_syntax"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    assert_eq!(
        crates, expected,
        "open AOT crate must depend ONLY on luagee_aot_rt, luagee_core, and luagee_syntax"
    );
    assert!(!crates.contains("luagee"));

    let exe = build.run().expect("build open AOT executable");
    let out = Command::new(&exe)
        .arg("return 40 + 2")
        .output()
        .expect("run open executable");
    assert!(out.status.success(), "open executable failed: {out:?}");
    assert_eq!(out.stdout, b"42\n");
}

#[test]
fn workspace_crate_dag_matches_feature_boundaries() {
    let manifest = workspace_root().join("Cargo.toml");
    let set =
        |names: &[&str]| -> BTreeSet<String> { names.iter().map(|s| (*s).to_owned()).collect() };

    assert_eq!(
        cargo_tree_crates(&manifest, &["-p", "luagee_core", "--no-default-features"]),
        set(&["luagee_core"])
    );
    assert_eq!(
        cargo_tree_crates(&manifest, &["-p", "luagee_syntax", "--no-default-features"]),
        set(&["luagee_syntax", "luagee_core"])
    );
    assert_eq!(
        cargo_tree_crates(&manifest, &["-p", "luagee_aot_rt", "--no-default-features"]),
        set(&["luagee_aot_rt", "luagee_core"])
    );
    assert_eq!(
        cargo_tree_crates(
            &manifest,
            &[
                "-p",
                "luagee_aot_rt",
                "--no-default-features",
                "--features",
                "open"
            ],
        ),
        set(&["luagee_aot_rt", "luagee_core", "luagee_syntax"])
    );
    assert_eq!(
        cargo_tree_crates(&manifest, &["-p", "luagee_aot", "--no-default-features"]),
        set(&["luagee_aot", "luagee_aot_rt", "luagee_core"])
    );
    assert_eq!(
        cargo_tree_crates(&manifest, &["-p", "luagee_aot"]),
        set(&[
            "luagee_aot",
            "luagee_aot_rt",
            "luagee_core",
            "luagee_syntax"
        ])
    );
}

#[test]
fn aot_manifests_and_sources_have_no_interpreter_dependency_or_hidden_lua() {
    let root = workspace_root();

    assert!(
        !root.join("crates/luagee/src/aot.rs").exists(),
        "legacy crates/luagee/src/aot.rs escape hatch must remain deleted"
    );

    let rt_toml = std::fs::read_to_string(root.join("crates/luagee_aot_rt/Cargo.toml"))
        .expect("rt Cargo.toml");
    for line in rt_toml.lines() {
        let trimmed = line.trim();
        assert!(
            !trimmed.starts_with("luagee ") && !trimmed.starts_with("luagee="),
            "crates/luagee_aot_rt/Cargo.toml must not depend on luagee: {trimmed}"
        );
    }

    let aot_toml =
        std::fs::read_to_string(root.join("crates/luagee_aot/Cargo.toml")).expect("aot Cargo.toml");
    let mut in_deps = false;
    for line in aot_toml.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_deps = trimmed == "[dependencies]";
            continue;
        }
        if in_deps {
            assert!(
                !trimmed.starts_with("luagee ") && !trimmed.starts_with("luagee="),
                "crates/luagee_aot/Cargo.toml [dependencies] must not depend on luagee: {trimmed}"
            );
        }
    }

    let mut files = Vec::new();
    collect_rs_files(&root.join("crates/luagee_aot/src"), &mut files);
    collect_rs_files(&root.join("crates/luagee_aot_rt/src"), &mut files);
    files.sort();
    assert!(!files.is_empty(), "expected AOT source files");
    for path in files {
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        assert!(
            !text.contains("luagee::"),
            "{} references `luagee::` — AOT compiler and runtime must use luagee_core / luagee_syntax / luagee_aot_rt",
            path.display()
        );
    }
}

#[test]
fn safe_workspace_crates_forbid_unsafe_code() {
    let root = workspace_root();
    let entrypoints = [
        "crates/luagee_core/src/lib.rs",
        "crates/luagee_syntax/src/lib.rs",
        "crates/luagee/src/lib.rs",
        "crates/luagee_aot_rt/src/lib.rs",
        "crates/luagee_aot/src/lib.rs",
        "crates/luagee_aot/src/main.rs",
        "crates/luagee_mlua/src/lib.rs",
    ];
    for rel in entrypoints {
        let path = root.join(rel);
        let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {rel}: {e}"));
        assert!(
            text.lines()
                .any(|line| line.trim() == "#![forbid(unsafe_code)]"),
            "{rel} is missing `#![forbid(unsafe_code)]`"
        );
    }
}
