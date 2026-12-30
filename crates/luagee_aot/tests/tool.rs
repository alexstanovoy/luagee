//! The tool itself: what it says, what it writes, and what it never writes over.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// A new folder with some files in it.
fn folder(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("tool")
        .join(name);
    if folder.exists() {
        std::fs::remove_dir_all(&folder).expect("the files of the last run go");
    }
    std::fs::create_dir_all(folder.join("src")).expect("a folder");
    for (file, text) in files {
        std::fs::write(folder.join(file), text).expect("a file");
    }
    folder
}

/// The exit code of a command run in a folder, and what it says on standard output and standard error.
fn run(folder: &Path, command: &Path, args: &[&str]) -> (Option<i32>, String, String) {
    let ended = Command::new(command)
        .args(args)
        .current_dir(folder)
        .output()
        .expect("the command runs");
    let text = |bytes| String::from_utf8(bytes).expect("text");
    (ended.status.code(), text(ended.stdout), text(ended.stderr))
}

fn tool(folder: &Path, args: &[&str]) -> (Option<i32>, String, String) {
    let tool = std::env::var_os("CARGO_BIN_EXE_luagee-aot").expect("cargo says where it is");
    run(folder, Path::new(&tool), args)
}

#[track_caller]
fn fails(folder: &Path, args: &[&str], message: &str) {
    let expected = (Some(1), String::new(), format!("{message}\n"));
    assert_eq!(tool(folder, args), expected, "{args:?}");
}

#[test]
fn a_program_is_built_beside_its_source_and_over_the_last_one() {
    let folder = folder("built", &[]);
    for word in ["first", "second"] {
        let text = format!("print('{word}', ...) error('and its end')");
        std::fs::write(folder.join("main.lua"), text).expect("the source");
        let quiet = (Some(0), String::new(), String::new());
        assert_eq!(tool(&folder, &["-O", "1", "main.lua"]), quiet);
        let (code, printed, said) = run(&folder, &folder.join("main"), &["a", "b c"]);
        assert_eq!((code, printed), (Some(1), format!("{word}\ta\tb c\n")));
        assert_eq!(said, "main.lua:1: and its end\n");
    }
}

#[test]
fn a_program_computes_in_the_math_mode_it_was_built_for_unless_it_is_told_another() {
    let source = "print(string.format('%.17g', 0.5 ^ 1.5))";
    let folder = folder("math", &[("main.lua", source)]);
    let quiet = (Some(0), String::new(), String::new());
    let args = ["-O", "1", "--math-mode", "native", "main.lua"];
    assert_eq!(tool(&folder, &args), quiet);
    let printed = |mode: &str| {
        let output = Command::new(folder.join("main"))
            .env("LUAGEE_AOT_MATH", mode)
            .output()
            .expect("the program runs");
        String::from_utf8(output.stdout).expect("text")
    };
    let given = |mode| luagee::number::pow_with(mode, 0.5, 1.5);
    assert_eq!(
        printed("deterministic").trim_end(),
        format!("{:.17}", given(luagee::MathMode::Deterministic))
    );
    assert_eq!(printed("native"), printed(""));
    let (code, _, said) = tool(&folder, &["--math-mode", "exact", "main.lua"]);
    assert_eq!(code, Some(2));
    assert!(said.starts_with("usage: "), "{said}");
}

#[test]
fn a_program_has_the_memory_it_was_built_for_unless_it_is_told_another_amount() {
    let source = "print('begun') local t = {} for i = 1, 2e5 do t[i] = { i } end print(#t)";
    let folder = folder("memory", &[("main.lua", source)]);
    let quiet = (Some(0), String::new(), String::new());
    let args = ["-O", "1", "--memory", "4194304", "main.lua"];
    assert_eq!(tool(&folder, &args), quiet);
    let ends = |memory: &str| {
        let output = Command::new(folder.join("main"))
            .env("LUAGEE_AOT_MEMORY", memory)
            .output()
            .expect("the program runs");
        let text = |bytes| String::from_utf8(bytes).expect("text");
        (text(output.stdout), text(output.stderr))
    };
    let short = ("begun\n".to_owned(), "out of memory\n".to_owned());
    let enough = ("begun\n200000\n".to_owned(), String::new());
    assert_eq!(ends("4194304"), short);
    assert_eq!(ends("1000000000"), enough);
    // What is no amount changes nothing.
    assert_eq!(ends("much"), short);
    // What is less than any program can do with is taken for the least there may be.
    for least in ["65536", "1", "0"] {
        assert_eq!(ends(least), short, "{least}");
    }
    let (code, _, said) = tool(&folder, &["--memory", "much", "main.lua"]);
    assert_eq!(code, Some(2));
    assert!(said.starts_with("usage: "), "{said}");
    let (code, _, said) = tool(&folder, &["--memory", "1", "main.lua"]);
    assert_eq!(
        (code, &*said),
        (
            Some(1),
            "memory is 1 bytes, but an interpreter needs at least 65536\n"
        )
    );
}

#[test]
fn a_program_that_loads_code_nobody_knows_says_why_and_is_refused_if_it_must_not() {
    let source =
        "print(loadstring('return ' .. select('#', ...))())\nrequire(tostring(select('#', ...)))";
    let folder = folder("loads", &[("main.lua", source)]);
    let reasons = [
        "main.lua:1: source text that is not a constant: `\"return \" .. select(\"#\", ...)`",
        "main.lua:2: require of a module whose name is not a constant: `tostring(select(\"#\", ...))`",
    ];
    let told = |kind: &str| reasons.map(|reason| format!("{kind}: {reason}\n")).concat();
    let refused = (Some(1), String::new(), told("error"));
    let args = ["-O", "1", "--closed", "main.lua"];
    assert_eq!(tool(&folder, &args), refused);
    assert!(!folder.join("main").exists());

    let noted = (Some(0), String::new(), told("note"));
    assert_eq!(tool(&folder, &["-O", "1", "main.lua"]), noted);
    let (code, printed, said) = run(&folder, &folder.join("main"), &["a", "b"]);
    assert_eq!((code, &*printed), (Some(1), "2\n"));
    assert_eq!(
        said,
        "main.lua:2: module '2' not found:\n\tno field package.preload['2']\n\tno module '2'\n"
    );
}

#[test]
fn a_program_looks_for_files_only_where_it_is_told_to() {
    let source = "for i = 1, 3 do print(select(2, pcall(dofile, 'part' .. #tostring(i)))) end";
    let folder = folder("files", &[("main.lua", source)]);
    let args = ["-O", "1", "--modules", "2", "main.lua"];
    assert_eq!(tool(&folder, &args).0, Some(0));
    let given = |paths: Option<std::ffi::OsString>| {
        let output = Command::new(folder.join("main"))
            .env_remove("LUAGEE_AOT_PATH")
            .envs(paths.map(|paths| ("LUAGEE_AOT_PATH", paths)))
            // Where it is started from is no place to look.
            .current_dir(folder.join("src"))
            .output()
            .expect("the program runs");
        let text = |bytes| String::from_utf8(bytes).expect("text");
        (text(output.stdout), text(output.stderr))
    };
    std::fs::write(folder.join("src/part1.lua"), "return 'in a folder'").expect("a file");
    // Nor is where it lies: anybody may have put something there.
    std::fs::write(folder.join("part1.lua"), "return 'beside it'").expect("a file");
    let missing = "module 'part1' not found\n".repeat(3);
    assert_eq!(given(None), (missing.clone(), String::new()));
    assert_eq!(given(Some("".into())), (missing, String::new()));

    // The third is one source more than it may load.
    let limit = "more modules were loaded than a script may load\n";
    let twice = |text: &str| (format!("{text}\n").repeat(2), limit.to_owned());
    for (first, text) in [("none", "in a folder"), (".", "beside it")] {
        let paths = std::env::join_paths([folder.join(first), folder.join("src")]);
        let paths = paths.expect("a list of folders");
        assert_eq!(given(Some(paths)), twice(text));
    }
}

/// A build sees the modules there are. Where code is loaded, others may be there when the program runs.
#[test]
fn a_module_that_turns_up_after_the_build_is_asked_for_and_run() {
    let source = "\
loadstring('return 1 --' .. tostring(1))()
local function get(i) return require('m' .. tostring(i)).value * 2 end
local function try(i) local ok, m = pcall(require, 'k' .. tostring(i)) return ok and m.value * 2 or 'without' end
local function optional() local ok, m = pcall(require, 'optional') return ok and m.value or 'without' end
print(get(1), pcall(get, 2)) print(try(1), try(2)) print(optional())
";
    let files = [("main.lua", source), ("m1.lua", "return { value = 1 }")];
    let folder = folder("late", &files);
    assert_eq!(tool(&folder, &["-O", "1", "main.lua"]).0, Some(0));
    let printed = || {
        let output = Command::new(folder.join("main"))
            .env("LUAGEE_AOT_PATH", &folder)
            .output()
            .expect("the program runs");
        String::from_utf8(output.stdout).expect("text")
    };
    let missing = "module 'm2' not found:\n\tno field package.preload['m2']\n\tno module 'm2'";
    let without = "without\twithout\nwithout\n";
    let expected = format!("2\tfalse\tmain.lua:2: {missing}\n{without}");
    assert_eq!(printed(), expected);
    for (file, value) in [("m2", "'21'"), ("k1", "'4'"), ("optional", "'found'")] {
        let text = format!("return {{ value = {value} }}");
        std::fs::write(folder.join(file).with_extension("lua"), text).expect("a file");
    }
    assert_eq!(printed(), "2\ttrue\t42\n8\twithout\nfound\n");
}

#[test]
fn a_program_ends_when_nobody_reads_its_output_any_more() {
    let folder = folder("endless", &[("main.lua", "while true do print('y') end")]);
    let quiet = (Some(0), String::new(), String::new());
    assert_eq!(tool(&folder, &["-O", "1", "--fuel", "main.lua"]), quiet);
    let mut program = Command::new(folder.join("main"))
        // It would end with this, but in another way.
        .env("LUAGEE_AOT_FUEL", "100000000")
        .stdout(Stdio::piped())
        .spawn()
        .expect("the program runs");
    let mut line = [0; 2];
    let mut output = program.stdout.take().expect("its output");
    output.read_exact(&mut line).expect("a line");
    drop(output);
    assert_eq!(
        (&line, program.wait().expect("it ends").code()),
        (b"y\n", Some(141))
    );
}

#[test]
fn a_file_that_is_no_executable_is_never_replaced() {
    let files = [
        ("script", "print('a source without an extension')"),
        ("main.lua", "return require('module')"),
        ("module.lua", "return 1"),
        ("notes.txt", "not to be lost"),
    ];
    let folder = folder("kept", &files);
    let named = |file| ["-o", file, "main.lua"];
    fails(
        &folder,
        &["script"],
        "script is there already, and is no executable: name another file with -o",
    );
    for (file, _) in files {
        let message =
            format!("{file} is there already, and is no executable: name another file with -o");
        fails(&folder, &named(file), &message);
    }
    fails(
        &folder,
        &named("src"),
        "src is there already, and is no executable: name another file with -o",
    );
    for (file, text) in files {
        assert_eq!(
            std::fs::read_to_string(folder.join(file)).expect("it is there"),
            text
        );
    }
}

#[test]
fn a_project_is_only_written_into_a_folder_of_its_own() {
    let files = [
        ("Cargo.toml", "[package]\nname = \"another\"\n"),
        ("src/main.rs", "fn main() {}\n"),
        ("main.lua", "print('built')"),
    ];
    let folder = folder("projects", &files);
    for own in [".", "src"] {
        let args = ["--project", own, "-o", "main", "main.lua"];
        let message = format!("cannot write the project: {own} has other files in it");
        fails(&folder, &args, &message);
    }
    for (file, text) in files {
        assert_eq!(
            std::fs::read_to_string(folder.join(file)).expect("it is there"),
            text
        );
    }
    for _ in 0..2 {
        let made = tool(
            &folder,
            &["-O", "1", "--project", "new", "-o", "main", "main.lua"],
        );
        assert_eq!(made, (Some(0), String::new(), String::new()));
    }
    assert_eq!(run(&folder, &folder.join("main"), &[]).1, "built\n");
}

#[test]
fn help_is_what_was_asked_for_and_wrong_options_are_not() {
    let folder = folder("options", &[("main.lua", "")]);
    for asks in ["--help", "-h"] {
        let (code, printed, said) = tool(&folder, &[asks]);
        assert_eq!((code, said), (Some(0), String::new()));
        assert!(
            printed.starts_with("usage: luagee-aot [options] FILE.lua...\n"),
            "{printed}"
        );
        for wrong in [
            &[][..],
            &["--wrong", "main.lua"],
            &["-O", "4", "main.lua"],
            &["main.lua", "-o"],
        ] {
            assert_eq!(
                tool(&folder, wrong),
                (Some(2), String::new(), printed.clone()),
                "{wrong:?}"
            );
        }
    }
}

#[test]
fn what_is_wrong_with_the_source_is_told_in_one_line() {
    let files = [
        ("open.lua", "print('a'\nprint('b')"),
        ("asked.lua", "\nreturn loadstring(...)()"),
    ];
    let folder = folder("wrong", &files);
    fails(
        &folder,
        &["open.lua"],
        "error: open.lua:2: ')' expected (to close '(' at line 1) near 'print'",
    );
    fails(
        &folder,
        &["--closed", "asked.lua"],
        "error: asked.lua:2: source text that is not a constant: `...`",
    );
    fails(
        &folder,
        &["no.lua"],
        "cannot read no.lua: No such file or directory (os error 2)",
    );
}

/// What Windows takes for an executable: two letters, and where the header is.
fn for_windows() -> Vec<u8> {
    let mut file = vec![0; 0x44];
    file[..2].copy_from_slice(b"MZ");
    file[0x3c] = 0x40;
    file[0x40..].copy_from_slice(b"PE\0\0");
    file
}

#[test]
fn a_source_is_not_taken_for_an_executable_by_its_first_letters() {
    let files = [
        ("empty", ""),
        ("letters", "MZ = 1 print(MZ)"),
        ("main.lua", "print('built')"),
    ];
    let folder = folder("sources", &files);
    for (file, _) in &files[..2] {
        let message =
            format!("{file} is there already, and is no executable: name another file with -o");
        fails(&folder, &[file], &message);
        fails(&folder, &["-o", file, "main.lua"], &message);
    }
    for (file, text) in files {
        let kept = std::fs::read_to_string(folder.join(file)).expect("it is there");
        assert_eq!(kept, text);
    }
    std::fs::write(folder.join("program.exe"), for_windows()).expect("a file");
    let args = ["-O", "1", "-o", "program.exe", "main.lua"];
    assert_eq!(
        tool(&folder, &args),
        (Some(0), String::new(), String::new())
    );
    assert_eq!(run(&folder, &folder.join("program.exe"), &[]).1, "built\n");
}

#[test]
fn an_executable_is_never_written_over_what_it_is_compiled_from() {
    let folder = folder("itself", &[]);
    let mut text = for_windows();
    text.extend_from_slice(b"\nprint('a source that is an executable as well')");
    std::fs::write(folder.join("both"), &text).expect("a file");
    for output in ["both", "./both", "src/../both"] {
        let message = format!("{output} is what is to be compiled: name another file with -o");
        fails(&folder, &["-o", output, "both"], &message);
    }
    assert_eq!(
        std::fs::read(folder.join("both")).expect("it is there"),
        text
    );
}

#[test]
fn a_program_that_runs_is_replaced_in_one_step() {
    let folder = folder(
        "replaced",
        &[("main.lua", "while true do print('old') end")],
    );
    let build = ["-O", "1", "main.lua"];
    let quiet = (Some(0), String::new(), String::new());
    assert_eq!(tool(&folder, &build), quiet);
    // It waits for somebody to read what it prints.
    let mut old = Command::new(folder.join("main"))
        .stdout(Stdio::piped())
        .spawn()
        .expect("the program runs");
    let mut line = [0; 4];
    let mut output = old.stdout.take().expect("its output");
    output.read_exact(&mut line).expect("a line");
    std::fs::write(folder.join("main.lua"), "print('new')").expect("the source");
    assert_eq!(tool(&folder, &build), quiet);
    assert_eq!(run(&folder, &folder.join("main"), &[]).1, "new\n");
    output.read_exact(&mut line).expect("the old one goes on");
    assert_eq!(&line, b"old\n");
    drop(output);
    old.wait().expect("it ends");
    let mut left: Vec<_> = std::fs::read_dir(&folder)
        .expect("the folder")
        .map(|entry| entry.expect("an entry").file_name())
        .collect();
    left.sort_unstable();
    assert_eq!(left, ["main", "main.aot", "main.lua", "src"]);
}

#[test]
fn nothing_is_built_when_one_of_several_programs_does_not_compile() {
    let files = [
        ("good.lua", "print('good')"),
        ("bad.lua", "print('bad'"),
        ("worse.lua", "return getfenv(3)"),
    ];
    let folder = folder("several", &files);
    let args = [
        "--project",
        "new",
        "-o",
        "all",
        "--closed",
        "good.lua",
        "bad.lua",
        "worse.lua",
    ];
    let (code, printed, said) = tool(&folder, &args);
    assert_eq!((code, printed), (Some(1), String::new()));
    assert!(
        said.contains("error: bad.lua:1: ')' expected near '<eof>'"),
        "{said}"
    );
    assert!(said.contains("error: worse.lua:1: "), "{said}");
    assert!(!folder.join("all").exists());
    assert!(!folder.join("new").exists());
}

#[test]
fn a_processor_has_a_name_that_is_one_word() {
    let folder = folder("processors", &[("main.lua", "print('built')")]);
    for args in [
        ["--cpu", ""],
        ["--cpu", "a\"b"],
        ["--cpu", "-x"],
        ["--target", "a b"],
    ] {
        let (code, printed, said) = tool(&folder, &[&args[..], &["main.lua"]].concat());
        assert_eq!((code, printed), (Some(2), String::new()));
        assert!(said.starts_with("usage: luagee-aot"), "{said}");
    }
}

#[test]
fn a_program_is_told_what_varies_in_it() {
    let source = "function OnTick(n) return n + 1 end print(OnTick(1)) loadstring(arg and '' or 'OnTick = nil --' .. tostring(1))() print(OnTick)";
    let folder = folder("varies", &[("main.lua", source)]);
    let emitted = |options: &[&str]| {
        let (code, printed, _) = tool(&folder, &[&["--emit"], options, &["main.lua"]].concat());
        assert_eq!(code, Some(0));
        printed
    };
    let (sure, varies) = (emitted(&[]), emitted(&["--varies", "Other.field,OnTick"]));
    let calls = |text: &str| {
        text.matches("vm.call_any(").count()
            + text.matches("vm.call_at(").count()
            + text.matches("vm.quick_any(").count()
            + text.matches("vm.quick_at(").count()
    };
    assert!(calls(&varies) > calls(&sure), "it calls whatever is there");
    let (code, _, said) = tool(&folder, &["--varies"]);
    assert_eq!(code, Some(2));
    assert!(said.starts_with("usage: "), "{said}");
}

#[test]
fn optimized_binary_runs_within_fixed_1500_mib_virtual_memory_and_reports_spawn_error() {
    let folder = folder("vmem_limit", &[("main.lua", "print('hi')\n")]);
    let quiet = (Some(0), String::new(), String::new());
    assert_eq!(tool(&folder, &["-O", "3", "--fuel", "main.lua"]), quiet);
    let exe = folder.join("main");
    if cfg!(not(target_os = "linux")) {
        assert_eq!(
            run(&folder, &exe, &[]),
            (Some(0), "hi\n".to_owned(), String::new())
        );
        return;
    }
    // 1.5 GiB (1,572,864 KiB) fixed virtual memory cap without MALLOC_ARENA_MAX overrides.
    let run_ulimit = |kib: u64| {
        let cmd = format!("ulimit -v {kib} && exec \"$0\"");
        let ended = Command::new("sh")
            .args(["-c", &cmd])
            .arg(&exe)
            .current_dir(&folder)
            .output()
            .expect("run under ulimit -v");
        let text = |bytes| String::from_utf8(bytes).expect("utf-8 output");
        (ended.status.code(), text(ended.stdout), text(ended.stderr))
    };
    assert_eq!(
        run_ulimit(1_572_864),
        (Some(0), "hi\n".to_owned(), String::new()),
        "-O3 executable must fit cleanly within a fixed 1.5 GiB virtual-memory cap"
    );

    // An impossibly small cap must refuse thread spawn with a descriptive error on stderr (never silent exit 1).
    let (code, stdout, stderr) = run_ulimit(131_072);
    assert_eq!(
        code,
        Some(1),
        "expected exit 1 on refused runtime thread spawn"
    );
    assert!(stdout.is_empty(), "unexpected stdout: {stdout:?}");
    assert!(
        stderr.contains("failed to spawn runtime thread") && stderr.contains("bytes"),
        "expected descriptive thread-spawn error on stderr, got: {stderr:?}"
    );
}

#[test]
fn unoptimized_open_cli_handles_cold_field_write_tail_loops() {
    let cold_writes = |count: usize, rhs: &str| {
        let mut writes = String::new();
        for i in 0..count {
            writes.push_str(&format!("t.k{i} = {rhs}{i} "));
        }
        format!(
            "local F = {{}}\nfor j = 1, 2 do\n  F[j] = function(n, t)\n    if t.cold then {writes}end\n    return F[j % 2 + 1](n, t)\n  end\nend\nlocal q = {{ op = tostring(#tostring(F[1])) }}\nq.cold = #q.op > 50\nfunction OP(k, v) q[k] = v end\nprint(pcall(F[1], 1, q))\n"
        )
    };
    let set28 = cold_writes(28, "n + ");
    let const200 = cold_writes(200, "");
    let folder = folder(
        "o0_cold_writes",
        &[("set28.lua", &set28), ("const200.lua", &const200)],
    );
    let quiet = (Some(0), String::new(), String::new());
    for file in ["set28.lua", "const200.lua"] {
        assert_eq!(tool(&folder, &["-O", "0", "--fuel", "--open", file]), quiet);
        let exe = folder.join(file.trim_end_matches(".lua"));
        let ended = Command::new(&exe)
            .env("LUAGEE_AOT_FUEL", "50000000")
            .current_dir(&folder)
            .output()
            .expect("run -O 0 open binary");
        let stdout = String::from_utf8(ended.stdout).expect("utf-8 stdout");
        let stderr = String::from_utf8(ended.stderr).expect("utf-8 stderr");
        assert_eq!(
            ended.status.code(),
            Some(0),
            "{file} (-O 0 --open) exited abnormally: status={:?}, stdout={stdout:?}, stderr={stderr:?}",
            ended.status
        );
        assert!(
            stdout.starts_with("false\t") && stdout.contains("stack overflow"),
            "{file} (-O 0 --open) expected caught stack overflow, got stdout={stdout:?}, stderr={stderr:?}"
        );
    }
}

#[test]
fn kept_project_dev_profile_build_matches_compact_stack_budget() {
    let q_ts2 = "local T = {}\nfor i = 1, 3 do\n  T[i] = setmetatable({}, { __tostring = function(x) return tostring(T[i % 3 + 1], {}, {}, i, x, x) end })\nend\nprint(pcall(tostring, T[1]))\n";
    let g_big = "local T = {}\nfor i = 1, 3 do\n  T[i] = setmetatable({}, { __tostring = setmetatable({}, { __call = function(_, x) local a, b, c, d = i, x, T, i + 1 if a == 9 then return a .. d end return tostring(T[i % 3 + 1], a, b, c, d, {}, a, b) end }) })\nend\nprint(pcall(tostring, T[1]))\n";
    let folder = folder(
        "kept_dev_profile",
        &[("q_ts2.lua", q_ts2), ("g_big.lua", g_big)],
    );
    let shared_target = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("tool")
        .join("target_kept_dev_profile");
    let quiet = (Some(0), String::new(), String::new());

    for file in ["q_ts2.lua", "g_big.lua"] {
        let stem = file.trim_end_matches(".lua");
        let project_dir = format!("proj_{stem}");
        assert_eq!(
            tool(
                &folder,
                &["--project", &project_dir, "-O", "3", "--fuel", file]
            ),
            quiet,
            "luagee-aot --project failed for {file}"
        );

        let manifest_path = folder.join(&project_dir).join("Cargo.toml");
        let manifest = std::fs::read_to_string(&manifest_path).expect("read generated Cargo.toml");
        assert!(
            manifest.contains("[profile.dev]\nopt-level = 3\n"),
            "kept project manifest missing dev opt-level for {file}:\n{manifest}"
        );

        let build = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
            .args(["build", "--offline", "--quiet", "--manifest-path"])
            .arg(&manifest_path)
            .arg("--target-dir")
            .arg(&shared_target)
            .output()
            .expect("plain cargo build on kept project");
        assert!(
            build.status.success(),
            "plain cargo build failed for {file}:\n{}",
            String::from_utf8_lossy(&build.stderr)
        );

        let exe = shared_target
            .join("debug")
            .join(format!("program{}", std::env::consts::EXE_SUFFIX));
        let ended = Command::new(&exe)
            .env("LUAGEE_AOT_FUEL", "50000000")
            .current_dir(&folder)
            .output()
            .expect("run kept-project dev binary");
        let stdout = String::from_utf8_lossy(&ended.stdout);
        let stderr = String::from_utf8_lossy(&ended.stderr);
        assert_eq!(
            ended.status.code(),
            Some(0),
            "{file} (kept project dev build) exited abnormally: status={:?}, stdout={stdout:?}, stderr={stderr:?}",
            ended.status
        );
        assert!(
            stdout.starts_with("false\t") && stdout.contains("stack overflow"),
            "{file} (kept project dev build) expected caught stack overflow, got stdout={stdout:?}, stderr={stderr:?}"
        );
    }
}
