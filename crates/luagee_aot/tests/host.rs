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

const STACK_SAFETY_SCRIPTS: [(&str, &str); 20] = [
    (
        "tostring_tail",
        "local t\nt = setmetatable({}, { __tostring = function() return tostring(t) end })\nreturn pcall(tostring, t)\n",
    ),
    (
        "foreachi_tail",
        "local function r() return table.foreachi({ 1 }, r) end\nreturn pcall(r)\n",
    ),
    (
        "format_tail",
        "local t\nt = setmetatable({}, { __tostring = function() return (\"%s\"):format(t) end })\nreturn pcall(tostring, t)\n",
    ),
    (
        "require_self",
        "package.preload.loop_mod = function()\n  package.loaded.loop_mod = nil\n  return require(\"loop_mod\")\nend\nreturn pcall(require, \"loop_mod\")\n",
    ),
    (
        "mutual_tail",
        "local a, b\nfunction a() return b() end\nfunction b() return a() end\nreturn pcall(a)\n",
    ),
    (
        "callable_table_tail",
        "local t\nt = setmetatable({}, { __call = function(s) return t() end })\nreturn pcall(t)\n",
    ),
    (
        "event_table_tail",
        "local H = {}\nfunction H.a() return H[\"b\"]() end\nfunction H.b() return H[\"a\"]() end\nreturn pcall(H.a)\n",
    ),
    (
        "callable_table_1000",
        "local t\nt = setmetatable({}, { __call = function(s, k) if k == 0 then return \"end\" end return t(k - 1) end })\nreturn pcall(t, 1000)\n",
    ),
    (
        "event_table_5000",
        "local H = {}\nfunction H.a(s, n) if n == 0 then return tostring(s) end return H[\"b\"](s + 1, n - 1) end\nfunction H.b(s, n) if n == 0 then return tostring(s) end return H[\"a\"](s + 1, n - 1) end\nreturn pcall(H.a, 0, 5000)\n",
    ),
    (
        "main_plus_coro_90",
        "local function down(n, f) if n == 0 then return f() end return 1 + down(n - 1, f) end\nlocal ok, v = pcall(down, 90, function() return coroutine.wrap(function() return down(90, function() return 0 end) end)() end)\nreturn ok, tostring(v)\n",
    ),
    (
        "main_plus_coro_120",
        "local function down(n, f) if n == 0 then return f() end return 1 + down(n - 1, f) end\nreturn pcall(down, 120, function() return coroutine.wrap(function() return down(120, function() return 0 end) end)() end)\n",
    ),
    (
        "nested_coro_120",
        "local function nest(k) if k == 0 then return 0 end return 1 + coroutine.wrap(function() return nest(k - 1) end)() end\nlocal ok, v = pcall(nest, 120)\nreturn ok, tostring(v)\n",
    ),
    (
        "host_callback_gsub",
        "local levels = 0\nlocal function cb() levels = levels + 1 return HostCall(function() return (\"x\"):gsub(\"x\", cb) end) end\nlocal ok, err = pcall(cb)\nreturn ok, tostring(levels) .. \":\" .. tostring(err)\n",
    ),
    (
        "host_callback_gsub_direct",
        "local levels = 0\nlocal function cb() levels = levels + 1 return HostCall(string.gsub, \"x\", \"x\", cb) end\nlocal ok, err = pcall(cb)\nreturn ok, tostring(levels) .. \":\" .. tostring(err)\n",
    ),
    ("host_vm_call_num", "return pcall(HostCall, 5)\n"),
    (
        "host_vm_call_error",
        "local ok1, e1 = pcall(HostCall, 5)\nlocal ok2, e2 = pcall(HostCall, nil)\nlocal ok3, e3 = pcall(HostCall, function() error(\"boom\") end)\nlocal ok4, e4 = pcall(HostCall, function() return (nil).x end)\nreturn ok1 or ok2 or ok3 or ok4, table.concat({ tostring(e1), tostring(e2), tostring(e3), tostring(e4) }, \"|\")\n",
    ),
    (
        "nested_coro_490",
        "local n, go = 0\nlocal function rec() n = n + 1 if n % 490 == 0 then return go() end\n  local s = (\"x\"):gsub(\"(x)\", rec) return s end\nfunction go() local _, v = coroutine.resume(coroutine.create(rec)) return tostring(v) end\nreturn pcall(go)\n",
    ),
    (
        "nested_coro_wrap_490",
        "local n, go = 0\nlocal function rec() n = n + 1 if n % 490 == 0 then return go() end\n  local s = (\"x\"):gsub(\"(x)\", rec) return s end\nfunction go() return assert(coroutine.resume(coroutine.create(rec))) end\nreturn pcall(go)\n",
    ),
    (
        "nested_coro_990",
        "local n, go = 0\nlocal function rec() n = n + 1 if n % 990 == 0 then return go() end\n  local s = (\"x\"):gsub(\"(x)\", rec) return s end\nfunction go() local _, v = coroutine.resume(coroutine.create(rec)) return tostring(v) end\nreturn pcall(go)\n",
    ),
    (
        "yield_resume_deep_500",
        "local function sub(k)\n  if k == 0 then coroutine.yield(\"ready\") return \"done\" end\n  local r = sub(k - 1)\n  return r\nend\nlocal co = coroutine.create(function() return sub(250) end)\nassert(coroutine.resume(co))\nlocal function outer(k)\n  if k == 0 then local ok, v = coroutine.resume(co) if not ok then error(v, 0) end return v end\n  local r = outer(k - 1)\n  return r\nend\nreturn pcall(outer, 300)\n",
    ),
];

const STACK_SAFETY_RUNNER: &str = r#"
#![forbid(unsafe_code)]

mod closed_prog;
mod open_prog;

use std::sync::Arc;

const HASH: [u64; 2] = [0x1234_5678_9abc_def0, 0xfedc_ba98_7654_3210];

#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Caught(bool, String),
    FuelLimit,
}

macro_rules! run_engine {
    ($engine:path, $make_lua:expr, $name:expr, $src:expr, $budget:expr) => {{
        use $engine as engine;
        let mut lua = $make_lua;
        let host_call: engine::HostFunction = Arc::new(|vm, args| {
            let func = vm.arg(args, 0);
            let mut rest = Vec::with_capacity(args.len().saturating_sub(1));
            for i in 1..args.len() {
                rest.push(vm.arg(args, i));
            }
            let out = vm.call(func, &rest)?;
            vm.results(&out)
        });
        let host_call = lua.function("HostCall", host_call).expect("host function");
        lua.set_global("HostCall", host_call).expect("set global");
        let chunk = lua.load($name, $src.as_bytes()).expect("load chunk");
        let (res, spent) =
            lua.call_with_budget(chunk, &[], $budget, engine::Limit::FuelPerCall, false);
        let outcome = match res {
            Ok(values) => {
                assert!(
                    values.len() >= 2,
                    "{}: expected (ok, msg), got {values:?}",
                    $name
                );
                let ok = match values[0] {
                    engine::Value::Boolean(b) => b,
                    other => panic!("{}: expected bool, got {other:?}", $name),
                };
                let msg = lua
                    .bytes(values[1])
                    .map(|b| String::from_utf8_lossy(b).into_owned())
                    .unwrap_or_else(|| format!("{:?}", values[1]));
                Outcome::Caught(ok, msg)
            }
            Err(engine::Error::Limit(engine::Limit::FuelPerCall)) => Outcome::FuelLimit,
            Err(other) => panic!("{}: unexpected error {other:?}", $name),
        };
        (outcome, spent)
    }};
}

fn run_on_sized_stack<F>(call_depth: u32, body: F)
where
    F: FnOnce() + Send + 'static,
{
    let limits = luagee_aot_rt::host::Limits::DEFAULT.with_call_depth(call_depth);
    let stack = luagee_aot_rt::host::stack_size(&limits);
    std::thread::Builder::new()
        .stack_size(stack)
        .spawn(body)
        .expect("spawn sized thread")
        .join()
        .expect("join sized thread");
}

fn run_case(
    name: &'static str,
    src: &'static str,
    call_depth: u32,
    budget: u64,
) -> ((Outcome, u64), (Outcome, u64), (Outcome, u64)) {
    let i_limits = luagee::Limits::DEFAULT
        .with_call_depth(call_depth)
        .with_fuel_per_call(budget)
        .with_fuel_per_tick(budget);
    let a_limits = luagee_aot_rt::host::Limits::DEFAULT
        .with_call_depth(call_depth)
        .with_fuel_per_call(budget)
        .with_fuel_per_tick(budget);
    let interp = run_engine!(
        luagee,
        luagee::Lua::new(i_limits, luagee::Keys { hash: HASH, random: 0 }).expect("interp"),
        name,
        src,
        budget
    );
    let closed = run_engine!(
        luagee_aot_rt::host,
        luagee_aot_rt::host::Lua::open(
            &closed_prog::PROGRAM,
            a_limits,
            luagee_aot_rt::host::Keys { hash: HASH, random: 0 },
        ),
        name,
        src,
        budget
    );
    let open = run_engine!(
        luagee_aot_rt::host,
        luagee_aot_rt::host::Lua::open(
            &open_prog::PROGRAM,
            a_limits,
            luagee_aot_rt::host::Keys { hash: HASH, random: 0 },
        ),
        name,
        src,
        budget
    );
    (interp, closed, open)
}

fn assert_caught_overflow(label: &str, outcome: &Outcome, expect_ok: bool) {
    match outcome {
        Outcome::Caught(ok, msg) => {
            assert_eq!(*ok, expect_ok, "{label}: unexpected pcall ok={ok}, msg={msg:?}");
            assert!(
                msg.contains("stack overflow"),
                "{label}: expected stack overflow message, got {msg:?}"
            );
        }
        other => panic!("{label}: expected caught stack overflow, got {other:?}"),
    }
}

fn assert_exact_parity(
    label: &str,
    ((io, ifuel), (co, cfuel), (oo, ofuel)): ((Outcome, u64), (Outcome, u64), (Outcome, u64)),
) -> (Outcome, u64) {
    assert_eq!(co, io, "{label}: closed outcome mismatch");
    assert_eq!(oo, io, "{label}: open outcome mismatch");
    assert_eq!(cfuel, ifuel, "{label}: closed fuel mismatch (closed={cfuel}, interp={ifuel})");
    assert_eq!(ofuel, ifuel, "{label}: open fuel mismatch (open={ofuel}, interp={ifuel})");
    (io, ifuel)
}

fn main() {
    let scripts: &[(&str, &str)] = &[
        ("tostring_tail", include_str!("scripts/tostring_tail.lua")),
        ("foreachi_tail", include_str!("scripts/foreachi_tail.lua")),
        ("format_tail", include_str!("scripts/format_tail.lua")),
        ("require_self", include_str!("scripts/require_self.lua")),
        ("mutual_tail", include_str!("scripts/mutual_tail.lua")),
        ("callable_table_tail", include_str!("scripts/callable_table_tail.lua")),
        ("event_table_tail", include_str!("scripts/event_table_tail.lua")),
        ("callable_table_1000", include_str!("scripts/callable_table_1000.lua")),
        ("event_table_5000", include_str!("scripts/event_table_5000.lua")),
        ("main_plus_coro_90", include_str!("scripts/main_plus_coro_90.lua")),
        ("main_plus_coro_120", include_str!("scripts/main_plus_coro_120.lua")),
        ("nested_coro_120", include_str!("scripts/nested_coro_120.lua")),
        ("host_callback_gsub", include_str!("scripts/host_callback_gsub.lua")),
        ("host_callback_gsub_direct", include_str!("scripts/host_callback_gsub_direct.lua")),
        ("host_vm_call_num", include_str!("scripts/host_vm_call_num.lua")),
        ("host_vm_call_error", include_str!("scripts/host_vm_call_error.lua")),
        ("nested_coro_490", include_str!("scripts/nested_coro_490.lua")),
        ("nested_coro_wrap_490", include_str!("scripts/nested_coro_wrap_490.lua")),
        ("nested_coro_990", include_str!("scripts/nested_coro_990.lua")),
        ("yield_resume_deep_500", include_str!("scripts/yield_resume_deep_500.lua")),
    ];
    let script = |name: &str| {
        scripts
            .iter()
            .find(|(n, _)| *n == name)
            .expect("script")
            .1
    };

    // 1. Small call_depth = 60 (-O0 stack_size(&limits)) stack safety & exact parity.
    let s_tostring = script("tostring_tail");
    let s_foreachi = script("foreachi_tail");
    let s_format = script("format_tail");
    let s_require = script("require_self");
    let s_mutual = script("mutual_tail");
    let s_callable_tail = script("callable_table_tail");
    let s_event_tail = script("event_table_tail");
    let s_coro_490 = script("nested_coro_490");
    let s_coro_wrap_490 = script("nested_coro_wrap_490");
    let s_yield_deep_500 = script("yield_resume_deep_500");
    run_on_sized_stack(60, move || {
        for (name, src, expect_ok) in [
            ("foreachi_tail", s_foreachi, false),
            ("format_tail", s_format, false),
            ("require_self", s_require, false),
            ("nested_coro_490", s_coro_490, true),
            ("nested_coro_wrap_490", s_coro_wrap_490, false),
        ] {
            let (io, _) = assert_exact_parity(&format!("{name}@60"), run_case(name, src, 60, 500_000));
            assert_caught_overflow(&format!("{name}@60"), &io, expect_ok);
        }
        for (name, src) in [
            ("tostring_tail", s_tostring),
            ("mutual_tail", s_mutual),
            ("callable_table_tail", s_callable_tail),
            ("event_table_tail", s_event_tail),
        ] {
            let ((io, _), (co, _), (oo, _)) = run_case(name, src, 60, 500_000);
            assert_eq!(io, Outcome::FuelLimit, "{name}@60/interp");
            assert_caught_overflow(&format!("{name}@60/closed"), &co, false);
            assert_caught_overflow(&format!("{name}@60/open"), &oo, false);
        }
    });

    // 2. Small call_depth = 200 (-O0 stack_size(&limits)): stack safety, tail-call parity,
    // cumulative coroutine/host depth parity, and Vm::call host error prefix + fuel parity.
    let s_callable_1000 = script("callable_table_1000");
    let s_event_5000 = script("event_table_5000");
    let s_main_coro_90 = script("main_plus_coro_90");
    let s_main_coro_120 = script("main_plus_coro_120");
    let s_coro_120 = script("nested_coro_120");
    let s_host_gsub = script("host_callback_gsub");
    let s_host_gsub_direct = script("host_callback_gsub_direct");
    let s_host_num = script("host_vm_call_num");
    let s_host_err = script("host_vm_call_error");
    run_on_sized_stack(200, move || {
        // Native recursion with exact parity across all three engines.
        for (name, src) in [
            ("foreachi_tail", s_foreachi),
            ("format_tail", s_format),
            ("require_self", s_require),
        ] {
            let (io, _) = assert_exact_parity(&format!("{name}@200"), run_case(name, src, 200, 500_000));
            assert_caught_overflow(&format!("{name}@200"), &io, false);
        }
        // Runtime tail calls whose interpreter path is O(1) Rust stack: AOT must catch
        // stack overflow on stack_size(&limits) (never SIGABRT); interpreter hits FuelPerCall cleanly.
        for (name, src) in [
            ("tostring_tail", s_tostring),
            ("mutual_tail", s_mutual),
            ("callable_table_tail", s_callable_tail),
            ("event_table_tail", s_event_tail),
        ] {
            let ((io, _), (co, _), (oo, _)) = run_case(name, src, 200, 500_000);
            assert_eq!(io, Outcome::FuelLimit, "{name}@200/interp");
            assert_caught_overflow(&format!("{name}@200/closed"), &co, false);
            assert_caught_overflow(&format!("{name}@200/open"), &oo, false);
        }
        // Bounded tail calls at call_depth = 200: exact outcome + exact u64 fuel parity.
        let (io, _) = assert_exact_parity(
            "callable_table_1000@200",
            run_case("callable_table_1000", s_callable_1000, 200, 500_000),
        );
        assert_eq!(io, Outcome::Caught(true, "end".to_owned()));

        let (io, _) = assert_exact_parity(
            "event_table_5000@200",
            run_case("event_table_5000", s_event_5000, 200, 500_000),
        );
        assert_eq!(io, Outcome::Caught(true, "5000".to_owned()));

        // Unified cumulative call_depth across coroutines & host callbacks at call_depth = 200.
        let (io, _) = assert_exact_parity(
            "main_plus_coro_90@200",
            run_case("main_plus_coro_90", s_main_coro_90, 200, 500_000),
        );
        assert_eq!(io, Outcome::Caught(true, "180".to_owned()));

        let (io, _) = assert_exact_parity(
            "main_plus_coro_120@200",
            run_case("main_plus_coro_120", s_main_coro_120, 200, 500_000),
        );
        assert_caught_overflow("main_plus_coro_120@200", &io, false);

        let (io, _) = assert_exact_parity(
            "nested_coro_120@200",
            run_case("nested_coro_120", s_coro_120, 200, 500_000),
        );
        assert_eq!(io, Outcome::Caught(true, "120".to_owned()));

        let (io, _) = assert_exact_parity(
            "host_callback_gsub@200",
            run_case("host_callback_gsub", s_host_gsub, 200, 500_000),
        );
        match &io {
            Outcome::Caught(false, msg) => {
                assert!(
                    msg.starts_with("99:") && msg.contains("stack overflow"),
                    "host_callback_gsub@200 expected 99 levels + stack overflow, got {msg:?}"
                );
            }
            other => panic!("host_callback_gsub@200 unexpected outcome: {other:?}"),
        }

        let (io, _) = assert_exact_parity(
            "host_callback_gsub_direct@200",
            run_case("host_callback_gsub_direct", s_host_gsub_direct, 200, 500_000),
        );
        match &io {
            Outcome::Caught(false, msg) => {
                assert!(
                    msg.starts_with("100:") && msg.contains("C stack overflow"),
                    "host_callback_gsub_direct@200 expected 100 levels + C stack overflow, got {msg:?}"
                );
            }
            other => panic!("host_callback_gsub_direct@200 unexpected outcome: {other:?}"),
        }

        // Vm::call host callback error file:line: prefix & exact u64 fuel parity
        // (both top-level tail `return pcall(HostCall, 5)` and non-tail `local ok, e = pcall(HostCall, ...)`).
        let (io, _) = assert_exact_parity(
            "host_vm_call_num@200",
            run_case("host_vm_call_num", s_host_num, 200, 500_000),
        );
        assert_eq!(
            io,
            Outcome::Caught(false, "attempt to call a number value".to_owned())
        );

        let (io, _) = assert_exact_parity(
            "host_vm_call_error@200",
            run_case("host_vm_call_error", s_host_err, 200, 500_000),
        );
        match &io {
            Outcome::Caught(false, msg) => {
                assert!(
                    msg.contains("host_vm_call_error:1: attempt to call a number value")
                        && msg.contains("host_vm_call_error:2: attempt to call a nil value")
                        && msg.contains("host_vm_call_error:3: boom")
                        && msg.contains("host_vm_call_error:4: attempt to index a nil value"),
                    "host_vm_call_error@200 unexpected message: {msg:?}"
                );
            }
            other => panic!("host_vm_call_error@200 unexpected outcome: {other:?}"),
        }
    });

    // 3. Nested coroutines & deep resume at call_depth = 500 (stack_size(&limits)), 2M fuel.
    // Exact outcome AND exact u64 fuel parity across interpreter, closed, and open.
    run_on_sized_stack(500, move || {
        let (io, _) = assert_exact_parity(
            "nested_coro_490@500",
            run_case("nested_coro_490", s_coro_490, 500, 2_000_000),
        );
        assert_caught_overflow("nested_coro_490@500", &io, true);

        let (io, _) = assert_exact_parity(
            "nested_coro_wrap_490@500",
            run_case("nested_coro_wrap_490", s_coro_wrap_490, 500, 2_000_000),
        );
        assert_caught_overflow("nested_coro_wrap_490@500", &io, false);

        let (io, _) = assert_exact_parity(
            "yield_resume_deep_500@500",
            run_case("yield_resume_deep_500", s_yield_deep_500, 500, 2_000_000),
        );
        assert_caught_overflow("yield_resume_deep_500@500", &io, false);
    });

    // 4. Nested coroutines at call_depth = 1000 (stack_size(&limits)), 3M fuel.
    let s_coro_990 = script("nested_coro_990");
    run_on_sized_stack(1000, move || {
        let (io, _) = assert_exact_parity(
            "nested_coro_990@1000",
            run_case("nested_coro_990", s_coro_990, 1000, 3_000_000),
        );
        assert_caught_overflow("nested_coro_990@1000", &io, true);
    });

    println!("STACK_SAFETY_OK");
}
"#;

#[test]
fn hosted_small_call_depth_and_nested_coroutine_stack_safety() {
    let translate = |loads_more: bool| {
        let host = Host {
            loads_more,
            gives: [("HostCall".to_owned(), Given::Function)]
                .into_iter()
                .collect(),
            ..Host::default()
        };
        let entries: Vec<Entry> = STACK_SAFETY_SCRIPTS
            .iter()
            .map(|(name, text)| Entry {
                source: Source {
                    name: format!("@{name}").into_bytes(),
                    text: text.as_bytes().to_vec(),
                },
                own_globals: false,
            })
            .collect();
        let options = Options {
            fuel: true,
            closed: !loads_more,
            open: loads_more,
            ..Options::default()
        };
        compile_hosted(&host, None, &entries, &mut Folders::default(), &options)
            .unwrap_or_else(|e| panic!("stack safety scripts failed to compile: {e:#?}"))
            .text
    };

    let folder = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("aot")
        .join("host_stack_safety");
    let own = Path::new(env!("CARGO_MANIFEST_DIR"));
    std::fs::create_dir_all(folder.join("src/scripts")).expect("create stack safety dir");
    for (name, text) in STACK_SAFETY_SCRIPTS {
        let path = folder.join("src/scripts").join(format!("{name}.lua"));
        if std::fs::read_to_string(&path).ok().as_deref() != Some(text) {
            std::fs::write(&path, text).expect("write script");
        }
    }
    for (file, content) in [
        ("src/closed_prog.rs", translate(false)),
        ("src/open_prog.rs", translate(true)),
        ("src/main.rs", STACK_SAFETY_RUNNER.to_owned()),
    ] {
        let path = folder.join(file);
        if std::fs::read_to_string(&path).ok().as_deref() != Some(content.as_str()) {
            std::fs::write(&path, content).expect("write generated source");
        }
    }
    let manifest = format!(
        "[package]\nname = \"host-stack-safety\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n\
         [workspace]\n\n\
         [dependencies]\n\
         luagee = {{ path = {:?}, default-features = false }}\n\
         luagee_aot_rt = {{ path = {:?}, default-features = false, features = [\"fuel\", \"open\"] }}\n\n\
         [profile.dev]\nopt-level = 0\ndebug = false\n",
        own.join("../luagee"),
        own.join("../luagee_aot_rt")
    );
    let manifest_path = folder.join("Cargo.toml");
    if std::fs::read_to_string(&manifest_path).ok().as_deref() != Some(manifest.as_str()) {
        std::fs::write(&manifest_path, manifest).expect("write manifest");
    }

    let output = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()))
        .args(["run", "--offline", "--quiet", "--manifest-path"])
        .arg(&manifest_path)
        .arg("--target-dir")
        .arg(folder.with_file_name("target_host_stack_safety"))
        .output()
        .expect("run hosted stack safety binary");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains("STACK_SAFETY_OK"),
        "hosted stack safety failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
}
