//! A Rust host around a compiled program. `host/lib.rs` holds its tests; here they become a project of their own and
//! run: against the program compiled from `host/scripts/`, with and without fuel, as one that may load more, and against
//! the interpreter, which the same tests must find no different.

use std::path::{Path, PathBuf};
use std::process::Command;

use luagee_aot::compile::emit::Options;
use luagee_aot::compile::{Entry, Folders, Given, Host, Source, compile, compile_hosted};

/// What the host sets before the program runs, and what it takes from it by name.
const FUNCTIONS: [&str; 14] = [
    "After",
    "Attempt",
    "Call",
    "Charge",
    "Double",
    "Fail",
    "GiveNan",
    "Instead",
    "List",
    "Make",
    "Point",
    "Refuse",
    "Shout",
    "Subscribe",
];
/// The loaders of a host that has its own.
const LOADERS: [(&str, Given); 2] = [("require", Given::Require), ("dofile", Given::DoFile)];
const TAKES: [&str; 13] = [
    "Bump",
    "Color",
    "Greeting",
    "OnTick",
    "OnFail",
    "OnMissing",
    "History",
    "Load",
    "RaiseAll",
    "Reload",
    "Show",
    "Shown",
    "Version",
];

fn scripts() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/host/scripts")
}

/// The program for each of the project's modules: of the scripts, whose host may load more, of one whose host gives only
/// what is its own, of one that asks for the calls under way, which all of its code then keeps, and of one whose host has
/// loaders of its own. Where more is loaded, there are some that were compiled for no host as well.
fn translate(fuel: bool, loads_more: bool) -> Vec<(&'static str, String)> {
    let host = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/host");
    let more = Host {
        loads_more,
        ..Host::default()
    };
    let (own, loaders) = (
        Host {
            gives_its_own: true,
            ..Host::default()
        },
        Host {
            gives: LOADERS
                .into_iter()
                .chain([("Where", Given::Text(b"scripts".as_slice().into()))])
                .map(|(name, given)| (name.to_owned(), given))
                .collect(),
            ..more.clone()
        },
    );
    let mut programs = vec![
        ("program", translate_folder(&scripts(), more.clone(), fuel)),
        (
            "objects",
            translate_folder(&host.join("objects"), own, fuel),
        ),
        ("traces", translate_folder(&host.join("traces"), more, fuel)),
        (
            "loaders",
            translate_folder(&host.join("loaders"), loaders, fuel),
        ),
    ];
    if loads_more {
        let folders = ["plain", "lone"].into_iter();
        programs.extend(folders.map(|name| (name, translate_plain(&host.join(name), fuel))));
    }
    programs
}

fn translate_plain(folder: &Path, fuel: bool) -> String {
    let main = Source {
        name: b"@main.lua".to_vec(),
        text: std::fs::read(folder.join("main.lua")).expect("the main chunk"),
    };
    let options = Options {
        open: true,
        fuel,
        ..Options::default()
    };
    let compiled = compile(&main, &mut Folders(vec![folder.to_owned()]), &options);
    compiled.expect("it compiles").text
}

/// Compiles the scripts of a folder for a host that gives, besides what `host` does, what every one gives here.
fn translate_folder(folder: &Path, mut host: Host, fuel: bool) -> String {
    host.gives.extend(
        FUNCTIONS
            .map(|name| (name.to_owned(), Given::Function))
            .into_iter()
            .chain(["Mode", "Mirror"].map(|name| (name.to_owned(), Given::Anything)))
            .chain([(
                "Folder".to_owned(),
                Given::Text(b"scripts".as_slice().into()),
            )]),
    );
    host.takes = TAKES.map(str::to_owned).to_vec();
    let mut paths: Vec<PathBuf> = std::fs::read_dir(folder)
        .expect("the scripts")
        .map(|entry| entry.expect("an entry").path())
        .collect();
    // Only a program that may load more asks for files whose names it does not know.
    let is_partly = |path: &PathBuf| path.file_stem().is_some_and(|stem| stem == "partly");
    paths.retain(|path| path.is_file() && (host.loads_more || !is_partly(path)));
    paths.sort();
    let entries = paths.iter().map(|path| {
        let name = path.file_stem().expect("a file").to_string_lossy();
        Entry {
            source: Source {
                name: format!("@{name}").into_bytes(),
                text: std::fs::read(path).expect("a script"),
            },
            own_globals: ["alone", "hooks", "sandbox", "shadowed", "walks"].contains(&&*name),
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
    for scripts in ["src/scripts/modules", "src/lone"] {
        std::fs::create_dir_all(folder.join(scripts)).expect("the project's folder");
    }
    let texts = [
        ("scripts", "src/scripts"),
        ("scripts/modules", "src/scripts/modules"),
        ("objects", "src/scripts"),
        ("traces", "src/scripts"),
        ("loaders", "src/scripts"),
        ("loaders/scripts", "src/scripts"),
        ("lone", "src/lone"),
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

/// Where a program knows how the names of some files begin, all that begin so are part of it.
#[test]
fn files_whose_names_are_known_in_part_are_compiled_with_the_program() {
    let programs = translate(true, true);
    let mut programs = programs.iter();
    let (_, text) = programs
        .find(|(name, _)| *name == "loaders")
        .expect("the program");
    for name in ["sub_alpha", "sub_alpha.lua", "sub_beta", "sub_beta.lua"] {
        let chunk = format!("Chunk {{ name: \"scripts/{name}\", ");
        assert!(text.contains(&chunk), "{name}");
    }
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

const STACK_SAFETY_SCRIPTS: &[(&str, &str)] = &[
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
    // Stale depth after yield in metamethods / pcall / xpcall (stack safety & exact parity).
    (
        "yield_index_chain",
        "local N = ... or 180\nlocal Y = setmetatable({}, {__index = function() coroutine.yield(1) return 1 end})\nlocal K, cos, down = 150, {}\ndown = function(n, k)\n  if n == 0 then if k < K then cos[k + 1]() end return \"\" end\n  local s = (\"x\"):gsub(\"(x)\", function() return down(n - 1, k) end)\n  return s\nend\nfor k = 1, K do\n  cos[k] = coroutine.wrap(function() local _ = Y.x local v = down(N, k) return v end)\n  cos[k]()\nend\nreturn pcall(cos[1])\n",
    ),
    (
        "yield_pcall_chain",
        "local N = ... or 40\nlocal K, cos, down = 150, {}\ndown = function(n, k)\n  if n == 0 then if k < K then cos[k + 1]() end return \"\" end\n  local s = (\"x\"):gsub(\"(x)\", function() return down(n - 1, k) end)\n  return s\nend\nlocal function y() coroutine.yield(1) return 1 end\nfor k = 1, K do\n  cos[k] = coroutine.wrap(function() local _ = pcall(y) local v = down(N, k) return v end)\n  cos[k]()\nend\nreturn pcall(cos[1])\n",
    ),
    (
        "yield_pcall_resume_depth",
        "local outer_n, inner_n = ...\nlocal function down(n) if n == 0 then return 0 end return 1 + down(n - 1) end\nlocal function y_ok() coroutine.yield(1) return 1 end\nlocal function y_err() coroutine.yield(1) error(\"e\") end\nlocal co1 = coroutine.wrap(function() local ok, v = pcall(y_ok) return down(inner_n) + (ok and v or 0) end)\nco1()\nlocal co2 = coroutine.wrap(function() local ok, v = pcall(y_err) return down(inner_n) + (ok and 1 or 0) end)\nco2()\nlocal function enter(n, f) if n == 0 then return f() end return 1 + enter(n - 1, f) end\nlocal ok1, r1 = pcall(enter, outer_n, co1)\nlocal ok2, r2 = pcall(enter, outer_n, co2)\nreturn ok1 or ok2, tostring(ok1) .. \":\" .. tostring(r1) .. \"|\" .. tostring(ok2) .. \":\" .. tostring(r2)\n",
    ),
    (
        "yield_xpcall_resume_depth",
        "local outer_n, inner_n = ...\nlocal function down(n) if n == 0 then return 0 end return 1 + down(n - 1) end\nlocal function y_ok() coroutine.yield(1) return 1 end\nlocal function y_err() coroutine.yield(1) error(\"e\") end\nlocal function h(e) return \"H\" end\nlocal co1 = coroutine.wrap(function() local ok, v = xpcall(y_ok, h) return down(inner_n) + (ok and v or 0) end)\nco1()\nlocal co2 = coroutine.wrap(function() local ok, v = xpcall(y_err, h) return down(inner_n) + (ok and 1 or 0) end)\nco2()\nlocal function enter(n, f) if n == 0 then return f() end return 1 + enter(n - 1, f) end\nlocal ok1, r1 = pcall(enter, outer_n, co1)\nlocal ok2, r2 = pcall(enter, outer_n, co2)\nreturn ok1 or ok2, tostring(ok1) .. \":\" .. tostring(r1) .. \"|\" .. tostring(ok2) .. \":\" .. tostring(r2)\n",
    ),
    (
        "yield_meta_index",
        "local outer_n, inner_n = ...\nlocal function down(n) if n == 0 then return 0 end return 1 + down(n - 1) end\nlocal T = setmetatable({}, { __index = function() coroutine.yield(1) return 1 end })\nlocal co = coroutine.wrap(function() local v = T.k return v + down(inner_n) end)\nco()\nlocal function enter(n, f) if n == 0 then return f() end return 1 + enter(n - 1, f) end\nlocal ok, r = pcall(enter, outer_n, co)\nreturn ok, tostring(r)\n",
    ),
    (
        "yield_meta_newindex",
        "local outer_n, inner_n = ...\nlocal function down(n) if n == 0 then return 0 end return 1 + down(n - 1) end\nlocal T = setmetatable({}, { __newindex = function() coroutine.yield(1) end })\nlocal co = coroutine.wrap(function() T.k = 1 return down(inner_n) end)\nco()\nlocal function enter(n, f) if n == 0 then return f() end return 1 + enter(n - 1, f) end\nlocal ok, r = pcall(enter, outer_n, co)\nreturn ok, tostring(r)\n",
    ),
    (
        "yield_meta_eq",
        "local outer_n, inner_n = ...\nlocal function down(n) if n == 0 then return 0 end return 1 + down(n - 1) end\nlocal mt = { __eq = function() coroutine.yield(1) return true end }\nlocal A, B = setmetatable({}, mt), setmetatable({}, mt)\nlocal co = coroutine.wrap(function() local b = (A == B) return (b and 1 or 0) + down(inner_n) end)\nco()\nlocal function enter(n, f) if n == 0 then return f() end return 1 + enter(n - 1, f) end\nlocal ok, r = pcall(enter, outer_n, co)\nreturn ok, tostring(r)\n",
    ),
    (
        "yield_meta_lt",
        "local outer_n, inner_n = ...\nlocal function down(n) if n == 0 then return 0 end return 1 + down(n - 1) end\nlocal mt = { __lt = function() coroutine.yield(1) return true end }\nlocal A, B = setmetatable({}, mt), setmetatable({}, mt)\nlocal co = coroutine.wrap(function() local b = (A < B) return (b and 1 or 0) + down(inner_n) end)\nco()\nlocal function enter(n, f) if n == 0 then return f() end return 1 + enter(n - 1, f) end\nlocal ok, r = pcall(enter, outer_n, co)\nreturn ok, tostring(r)\n",
    ),
    (
        "yield_meta_add",
        "local outer_n, inner_n = ...\nlocal function down(n) if n == 0 then return 0 end return 1 + down(n - 1) end\nlocal mt = { __add = function() coroutine.yield(1) return 1 end }\nlocal A = setmetatable({}, mt)\nlocal co = coroutine.wrap(function() local x = A + 1 return x + down(inner_n) end)\nco()\nlocal function enter(n, f) if n == 0 then return f() end return 1 + enter(n - 1, f) end\nlocal ok, r = pcall(enter, outer_n, co)\nreturn ok, tostring(r)\n",
    ),
    (
        "yield_meta_concat",
        "local outer_n, inner_n = ...\nlocal function down(n) if n == 0 then return 0 end return 1 + down(n - 1) end\nlocal mt = { __concat = function() coroutine.yield(1) return \"z\" end }\nlocal A = setmetatable({}, mt)\nlocal co = coroutine.wrap(function() local s = A .. \"b\" return #s + down(inner_n) end)\nco()\nlocal function enter(n, f) if n == 0 then return f() end return 1 + enter(n - 1, f) end\nlocal ok, r = pcall(enter, outer_n, co)\nreturn ok, tostring(r)\n",
    ),
    (
        "yield_meta_unm",
        "local outer_n, inner_n = ...\nlocal function down(n) if n == 0 then return 0 end return 1 + down(n - 1) end\nlocal mt = { __unm = function() coroutine.yield(1) return 1 end }\nlocal A = setmetatable({}, mt)\nlocal co = coroutine.wrap(function() local x = -A return x + down(inner_n) end)\nco()\nlocal function enter(n, f) if n == 0 then return f() end return 1 + enter(n - 1, f) end\nlocal ok, r = pcall(enter, outer_n, co)\nreturn ok, tostring(r)\n",
    ),
    // Native callback + coroutine.wrap double-counting parity.
    (
        "wrap_in_gsub",
        "local n = 0\nlocal function r() n = n + 1 return ((\"x\"):gsub(\"x\", coroutine.wrap(r))) end\nlocal ok, err = pcall(r)\nreturn ok, tostring(n) .. \":\" .. tostring(err)\n",
    ),
    (
        "wrap_in_sort",
        "local n = 0\nlocal function r() n = n + 1 table.sort({ 1, 2 }, coroutine.wrap(r)) return false end\nlocal ok, err = pcall(r)\nreturn ok, tostring(n) .. \":\" .. tostring(err)\n",
    ),
    (
        "wrap_in_foreach",
        "local n = 0\nlocal function r() n = n + 1 return table.foreach({ 1 }, coroutine.wrap(r)) end\nlocal ok, err = pcall(r)\nreturn ok, tostring(n) .. \":\" .. tostring(err)\n",
    ),
    (
        "wrap_in_index",
        "local n = 0\nlocal function r()\n  n = n + 1\n  local t = setmetatable({}, { __index = coroutine.wrap(r) })\n  return t.x\nend\nlocal ok, err = pcall(r)\nreturn ok, tostring(n) .. \":\" .. tostring(err)\n",
    ),
    (
        "wrap_mixed_500",
        "local n = 0\nlocal r\nlocal function f2() return (\"x\"):gsub(\"x\", coroutine.wrap(r)) end\nlocal function f1() return 1 + f2() end\nlocal function f0() return 1 + f1() end\nr = function() n = n + 1 return 1 + f0() end\nlocal ok, err = pcall(r)\nreturn ok, tostring(n) .. \":\" .. tostring(err)\n",
    ),
    // xpcall handler error-raise call depth parity.
    (
        "xpcall_error_in_handler",
        "local n = 0\nlocal function h()\n  n = n + 1\n  local _, e = xpcall(error, h)\n  return e\nend\nlocal ok, err = xpcall(error, h)\nreturn ok, tostring(n) .. \":\" .. tostring(err)\n",
    ),
    (
        "xpcall_deep_error_handler_recurse",
        "local err_d, h_d = ...\nlocal function down(k) if k == 0 then error(\"boom\") end return 1 + down(k - 1) end\nlocal function hrec(k) if k == 0 then return h_d end return 1 + hrec(k - 1) end\nlocal ok, res = xpcall(function() return down(err_d) end, function() return hrec(h_d) end)\nreturn ok, tostring(res)\n",
    ),
    (
        "xpcall_levels_left",
        "local err_d = ...\nlocal function down(k) if k == 0 then error(\"boom\") end return 1 + down(k - 1) end\nlocal max_n = 0\nlocal function probe() max_n = max_n + 1 return 1 + probe() end\nlocal ok, res = xpcall(function() return down(err_d) end, function() pcall(probe) return max_n end)\nreturn ok, tostring(res)\n",
    ),
    // Remaining host-callback error edge cases (closed & open).
    (
        "host_err_index",
        "local t1 = setmetatable({}, { __index = HostCall5 })\nlocal t2 = setmetatable({}, { __index = HostErr })\nlocal ok1, e1 = pcall(function() return t1.x end)\nlocal ok2, e2 = pcall(function() return t2.x end)\nreturn ok1 or ok2, tostring(e1) .. \"|\" .. tostring(e2)\n",
    ),
    (
        "host_err_wrap",
        "local w1 = coroutine.wrap(HostCall5)\nlocal w2 = coroutine.wrap(HostErr)\nlocal w3 = coroutine.wrap(HostCall5)\nlocal w4 = coroutine.wrap(HostErr)\nlocal ok1, e1 = pcall(w1)\nlocal ok2, e2 = pcall(w2)\nlocal ok3, e3 = pcall(function() return w3() end)\nlocal ok4, e4 = pcall(function() return w4() end)\nreturn ok1 or ok2 or ok3 or ok4, table.concat({ tostring(e1), tostring(e2), tostring(e3), tostring(e4) }, \"|\")\n",
    ),
    (
        "host_err_format_cstack",
        "local t1\nt1 = setmetatable({}, { __tostring = function() return (\"%s\"):format(t1) end })\nlocal ok1, e1 = pcall(HostCall, string.format, \"%s\", t1)\nlocal t2\nt2 = setmetatable({}, { __tostring = function() return HostCall(string.format, \"%s\", t2) end })\nlocal ok2, e2 = pcall(HostCall, string.format, \"%s\", t2)\nlocal ok3, e3 = pcall(tostring, t2)\nlocal function rec(k) if k == 0 then return HostCall(string.format, \"%s\", 1) end return HostCall(rec, k - 1) end\nlocal ok4, e4 = pcall(rec, 199)\nlocal ok5, e5 = pcall(HostCall, function() return (\"%s\"):format(t1) end)\nreturn ok1 or ok2 or ok3 or ok4 or ok5, table.concat({ tostring(e1), tostring(e2), tostring(e3), tostring(e4), tostring(e5) }, \"|\")\n",
    ),
    (
        "host_err_call_meta_tail",
        "local t1 = setmetatable({}, { __call = HostCall5 })\nlocal function f1() return t1() end\nlocal ok1, e1 = pcall(f1)\nlocal t2 = setmetatable({}, { __call = HostErr })\nlocal function f2() return t2() end\nlocal ok2, e2 = pcall(f2)\nlocal t3 = setmetatable({}, { __call = function() return HostCall5() end })\nlocal ok3, e3 = pcall(t3)\nlocal t4 = setmetatable({}, { __call = function() return HostErr() end })\nlocal ok4, e4 = pcall(t4)\nlocal t5 = setmetatable({}, { __call = HostCall })\nlocal function f5() return t5(function() return 7 end) end\nlocal ok5, e5 = pcall(f5)\nlocal ok6, e6 = pcall(function() return t3() end)\nlocal ok7, e7 = pcall(function() local x = t3() return x end)\nlocal ok8, e8 = pcall(function() return t4() end)\nlocal ok9, e9 = pcall(function() local x = t4() return x end)\nlocal ok10, e10 = pcall(t1)\nreturn ok1 or ok2 or ok3 or ok4 or ok5 or ok6 or ok7 or ok8 or ok9 or ok10, table.concat({ tostring(e1), tostring(e2), tostring(e3), tostring(e4), tostring(e5), tostring(e6), tostring(e7), tostring(e8), tostring(e9), tostring(e10) }, \"|\")\n",
    ),
    (
        "host_err_error_level3",
        "local ok1, e1 = pcall(HostCall, error, \"m\", 3)\nlocal ok2, e2 = pcall(function() return HostCall(error, \"m\", 3) end)\nlocal ok3, e3 = pcall(function() return HostCall(function() error(\"m\", 3) end) end)\nlocal function a1() return HostCall(error, \"m\", 3) end\nlocal function b1() local r = a1() return r end\nlocal ok4, e4 = pcall(b1)\nlocal function a2() local r = HostCall(error, \"m\", 3) return r end\nlocal function b2() local r = a2() return r end\nlocal ok5, e5 = pcall(b2)\nlocal function a3() return HostCall(function() error(\"m\", 3) end) end\nlocal function b3() local r = a3() return r end\nlocal ok6, e6 = pcall(b3)\nreturn ok1 or ok2 or ok3 or ok4 or ok5 or ok6, table.concat({ tostring(e1), tostring(e2), tostring(e3), tostring(e4), tostring(e5), tostring(e6) }, \"|\")\n",
    ),
    // A level counts the host's function, and `pcall` that calls it.
    (
        "host_err_error_levels",
        "local function raise(level) error(\"m\", level) end\nlocal function direct(level) local m = HostCall(raise, level) return m end\nlocal function itself(level) local m = HostCall(error, \"m\", level) return m end\nlocal function caught(level) local _, m = pcall(HostCall, raise, level) return m end\nlocal function caught_itself(level) local _, m = pcall(HostCall, error, \"m\", level) return m end\nlocal function within(level) local m = HostCall(function() local _, m = pcall(raise, level) return m end) return m end\nlocal function twice(level) local m = HostCall(HostCall, raise, level) return m end\nlocal said = {}\nfor _, f in ipairs({ direct, itself, caught, caught_itself, within, twice }) do\n  for level = 1, 6 do said[#said + 1] = tostring(select(2, pcall(f, level))) end\nend\nreturn true, table.concat(said, \"|\")\n",
    ),
    // A failing xpcall handler calling through the host spends the same fuel in both engines.
    (
        "host_err_handler_through_host",
        "local LONG = (\"a message longer than sixteen bytes \"):rep(4)\nlocal function bad() local t = nil t.x = 1 end\nlocal function worse() error(\"R\", 0) end\nlocal function raise(l) error(LONG, l) end\nlocal said = {}\nfor l = 0, 9 do\n  for _, f in ipairs({ bad, worse }) do\n    said[#said + 1] = tostring(select(2, xpcall(f, function() local r = HostCall(raise, l) return r end)))\n    said[#said + 1] = tostring(select(2, xpcall(f, function() local r = HostCall(error, LONG, l) return r end)))\n    said[#said + 1] = tostring(select(2, xpcall(f, function() return HostCall(raise, l) end)))\n    said[#said + 1] = tostring(select(2, xpcall(f, function() local r = HostCall(HostCall, raise, l) return r end)))\n  end\nend\nreturn true, table.concat(said, \"|\")\n",
    ),
    // Uncaught runtime error fuel at host API.
    ("t", "local x = nil x.y = 1\n"),
    ("uncaught_nil_index", "local x = nil x.y = 1\n"),
    ("uncaught_num_error", "error(1.5, 0)\n"),
    (
        "uncaught_long_str_error",
        "error(string.rep(\"a\", 80), 0)\n",
    ),
    // Async early return + yield + error inside xpcall (verifies compilation and exact error-raise depth).
    (
        "xpcall_async_early_return",
        "local outer_n, inner_n, early = ...\nlocal function down(k) if k == 0 then error(\"boom\") end return 1 + down(k - 1) end\nlocal function work(flag)\n  if flag then return 42 end\n  coroutine.yield(1)\n  return down(inner_n)\nend\nlocal co = coroutine.wrap(work)\nif early == 1 then\n  local ok, v = xpcall(function() return co(true) end, function(e) return e end)\n  return ok, tostring(v)\nend\nco(false)\nlocal function enter(k, f) if k == 0 then return f() end return 1 + enter(k - 1, f) end\nlocal max_n = 0\nlocal function probe() max_n = max_n + 1 return 1 + probe() end\nlocal ok, r = xpcall(function() return enter(outer_n, co) end, function() pcall(probe) return max_n end)\nreturn ok, tostring(r)\n",
    ),
    // Tail calls with inline temporaries / table arguments / heavy runtime chains (unoptimized stack safety).
    (
        "tail_state_tables",
        "local S = {}\nfunction S.a(ctx, o)\n  return S[o.k]({ctx = ctx.ctx, id = 1}, {k = \"b\", pos = {x = 1, y = 2}, size = {w = 3, h = 4}}, {1, 2, 3})\nend\nfunction S.b(ctx, o, l)\n  return S[o.k]({ctx = ctx.ctx, id = 2}, {k = \"a\", pos = {x = o.pos.x, y = o.pos.y}, size = {w = 1, h = 2}}, {l[1], l[2]})\nend\nreturn pcall(S.a, {ctx = 1}, {k = \"b\", pos = {x = 0, y = 0}}, {})\n",
    ),
    (
        "tail_tostring_extra_args",
        "local t\nt = setmetatable({}, { __tostring = function(s) return tostring(t, 1, 2, 3, {1, 2}, {x = 1}, {a = 1, b = 2}) end })\nreturn pcall(tostring, t)\n",
    ),
    (
        "tail_dispatch_6_tables",
        "local F = {}\nfunction F.a(k) return F[k](k == \"a\" and \"b\" or \"a\", {1, 2}, {3}, {x = 1}, {}, {}, {}) end\nfunction F.b(k) return F[k](k == \"a\" and \"b\" or \"a\", {1, 2}, {3}, {x = 1}, {}, {}, {}) end\nreturn pcall(F.a, \"b\")\n",
    ),
    (
        "tail_callable_tables",
        "local t\nt = setmetatable({}, { __call = function(s, a, b) return t({1, 2}, {x = 3}, {a, b}, {k = 4}) end })\nreturn pcall(t, {}, {})\n",
    ),
    (
        "tail_tostring_callable_meta",
        "local t\nlocal cb = setmetatable({}, { __call = function() return tostring(t) end })\nt = setmetatable({}, { __tostring = cb })\nreturn pcall(tostring, t)\n",
    ),
    (
        "tail_tostring_mixed_closure",
        "local T = {}\nfor i = 1, 3 do\n  T[i] = setmetatable({}, { __tostring = setmetatable({}, { __call = function(_, x) return tostring(T[i % 3 + 1], { i, { x } }, \"a\" .. i, function() return x end, { k = { i } }) end }) })\nend\nreturn pcall(tostring, T[1])\n",
    ),
    (
        "cotl_tail_dispatch",
        "local H = {}\nH.a = function(k, n) return H[k](k == \"a\" and \"b\" or \"a\", n + 1) end\nH.b = function(k, n) return H[k](k == \"a\" and \"b\" or \"a\", n + 1) end\nreturn coroutine.resume(coroutine.create(function(...) if ... == 77 then coroutine.yield() end return (H.a)(...) end), \"b\", 0)\n",
    ),
    (
        "cotl_tostring_tail",
        "local a, b = setmetatable({}, {}), setmetatable({}, {})\ngetmetatable(a).__tostring = function(...) return tostring(b) end\ngetmetatable(b).__tostring = function(...) return tostring(a) end\nreturn coroutine.resume(coroutine.create(function(...) if ... == 77 then coroutine.yield() end return (tostring)(...) end), a)\n",
    ),
    // Realistic non-tiny mixed tail-call recursion: tree-walking interpreter (eval -> E.call -> exec) and 40-statement step.
    (
        "tree_walk_interp",
        "local target = ...\nlocal E, S = {}, {}\nlocal function eval(node, env) env.steps = env.steps + 1 if env.steps > 1e9 then error(\"step limit\") end local h = E[node.k] if h == nil then error(\"line \" .. tostring(node.line) .. \": bad expression \" .. tostring(node.k)) end return h(node, env) end\nlocal function exec(node, env) env.steps = env.steps + 1 local h = S[node.k] if h == nil then error(\"line \" .. tostring(node.line) .. \": bad statement \" .. tostring(node.k)) end return h(node, env) end\nlocal function lookup(env, name) local e = env while e do local v = e.vars[name] if v ~= nil then return v end e = e.parent end return nil end\nE.num = function(node) return node.v end\nE.var = function(node, env) local v = lookup(env, node.name) if v == nil then error(\"undefined variable \" .. node.name) end return v end\nE.bin = function(node, env)\n  local op = node.op local a = eval(node.a, env)\n  if op == \"and\" then if not a then return a end return eval(node.b, env) elseif op == \"or\" then if a then return a end return eval(node.b, env) end\n  local b = eval(node.b, env)\n  if op == \"==\" then return a == b elseif op == \"~=\" then return a ~= b end\n  if type(a) ~= \"number\" then error(\"line \" .. tostring(node.line) .. \": number expected, got \" .. type(a)) end\n  if type(b) ~= \"number\" then error(\"line \" .. tostring(node.line) .. \": number expected, got \" .. type(b)) end\n  if op == \"+\" then return a + b elseif op == \"-\" then return a - b elseif op == \"*\" then return a * b elseif op == \"/\" then return a / b elseif op == \"%\" then return a % b elseif op == \"<\" then return a < b elseif op == \"<=\" then return a <= b elseif op == \">\" then return a > b elseif op == \">=\" then return a >= b end\n  error(\"unknown operator \" .. tostring(op))\nend\nE.call = function(node, env)\n  local fn = eval(node.fn, env)\n  if type(fn) ~= \"table\" or fn.params == nil then error(\"line \" .. tostring(node.line) .. \": attempt to call a \" .. type(fn) .. \" value\") end\n  local args = node.args local params = fn.params local count = #params\n  if #args < count then error(\"line \" .. tostring(node.line) .. \": not enough arguments, expected \" .. count .. \", got \" .. #args) end\n  local vars = {}\n  for i = 1, #args do local v = eval(args[i], env) local name = params[i] if name ~= nil then vars[name] = v end end\n  local scope = { vars = vars, parent = fn.env, steps = env.steps, calls = (env.calls or 0) + 1, fn = fn }\n  if scope.calls > scope.steps then scope.calls = scope.steps end\n  if fn.self_name ~= nil and vars[fn.self_name] == nil then vars[fn.self_name] = fn end\n  if env.trace then local trace = env.trace trace[#trace + 1] = { name = fn.name, line = node.line, depth = scope.calls } scope.trace = trace end\n  if env.profile then local p = env.profile local r = p[fn] if r == nil then r = { count = 0, name = fn.name } p[fn] = r end r.count = r.count + 1 scope.profile = p end\n  return exec(fn.body, scope)\nend\nS.block = function(node, env) local list = node.list local n = #list for i = 1, n - 1 do local r = exec(list[i], env) if r ~= nil then return r end end if n == 0 then return nil end return exec(list[n], env) end\nS[\"return\"] = function(node, env) return eval(node.v, env) end\nS[\"if\"] = function(node, env) if eval(node.c, env) then return exec(node.t, env) elseif node.e then return exec(node.e, env) end end\nS.set = function(node, env) env.vars[node.name] = eval(node.v, env) end\nlocal function num(v) return { k = \"num\", v = v } end\nlocal function var(n) return { k = \"var\", name = n } end\nlocal function bin(op, a, b) return { k = \"bin\", op = op, a = a, b = b } end\nlocal body = { k = \"block\", list = { { k = \"set\", name = \"t\", v = bin(\"*\", var(\"n\"), num(2)) }, { k = \"if\", c = bin(\"<\", var(\"n\"), num(1)), t = { k = \"return\", v = num(0) }, e = { k = \"return\", v = bin(\"+\", num(1), { k = \"call\", fn = var(\"f\"), args = { bin(\"-\", var(\"n\"), num(1)) } }) } } } }\nlocal f = { params = { \"n\" }, body = body, self_name = \"f\", name = \"f\" }\nlocal function guest(n) return eval({ k = \"call\", fn = var(\"f\"), args = { num(n) } }, { vars = { f = f }, steps = 0 }) end\nlocal ok, res = pcall(guest, target)\nreturn ok, tostring(res)\n",
    ),
    (
        "step_40_tail_depth",
        "local T = {}\nlocal n = 0\nfunction T.visit(t) n = n + 1 local s = T.step(t) return s end\nfunction T.step(t)\n  local a0 = (t.v or 0) * 1 + #t if a0 > 1e9 then t.v = a0 end\n  local a1 = (t.v or 1) * 2 + #t if a1 > 1e9 then t.v = a1 end\n  local a2 = (t.v or 2) * 3 + #t if a2 > 1e9 then t.v = a2 end\n  local a3 = (t.v or 3) * 4 + #t if a3 > 1e9 then t.v = a3 end\n  local a4 = (t.v or 4) * 5 + #t if a4 > 1e9 then t.v = a4 end\n  local a5 = (t.v or 5) * 6 + #t if a5 > 1e9 then t.v = a5 end\n  local a6 = (t.v or 6) * 7 + #t if a6 > 1e9 then t.v = a6 end\n  local a7 = (t.v or 7) * 8 + #t if a7 > 1e9 then t.v = a7 end\n  local a8 = (t.v or 8) * 9 + #t if a8 > 1e9 then t.v = a8 end\n  local a9 = (t.v or 9) * 10 + #t if a9 > 1e9 then t.v = a9 end\n  local a10 = (t.v or 10) * 11 + #t if a10 > 1e9 then t.v = a10 end\n  local a11 = (t.v or 11) * 12 + #t if a11 > 1e9 then t.v = a11 end\n  local a12 = (t.v or 12) * 13 + #t if a12 > 1e9 then t.v = a12 end\n  local a13 = (t.v or 13) * 14 + #t if a13 > 1e9 then t.v = a13 end\n  local a14 = (t.v or 14) * 15 + #t if a14 > 1e9 then t.v = a14 end\n  local a15 = (t.v or 15) * 16 + #t if a15 > 1e9 then t.v = a15 end\n  local a16 = (t.v or 16) * 17 + #t if a16 > 1e9 then t.v = a16 end\n  local a17 = (t.v or 17) * 18 + #t if a17 > 1e9 then t.v = a17 end\n  local a18 = (t.v or 18) * 19 + #t if a18 > 1e9 then t.v = a18 end\n  local a19 = (t.v or 19) * 20 + #t if a19 > 1e9 then t.v = a19 end\n  local a20 = (t.v or 20) * 21 + #t if a20 > 1e9 then t.v = a20 end\n  local a21 = (t.v or 21) * 22 + #t if a21 > 1e9 then t.v = a21 end\n  local a22 = (t.v or 22) * 23 + #t if a22 > 1e9 then t.v = a22 end\n  local a23 = (t.v or 23) * 24 + #t if a23 > 1e9 then t.v = a23 end\n  local a24 = (t.v or 24) * 25 + #t if a24 > 1e9 then t.v = a24 end\n  local a25 = (t.v or 25) * 26 + #t if a25 > 1e9 then t.v = a25 end\n  local a26 = (t.v or 26) * 27 + #t if a26 > 1e9 then t.v = a26 end\n  local a27 = (t.v or 27) * 28 + #t if a27 > 1e9 then t.v = a27 end\n  local a28 = (t.v or 28) * 29 + #t if a28 > 1e9 then t.v = a28 end\n  local a29 = (t.v or 29) * 30 + #t if a29 > 1e9 then t.v = a29 end\n  local a30 = (t.v or 30) * 31 + #t if a30 > 1e9 then t.v = a30 end\n  local a31 = (t.v or 31) * 32 + #t if a31 > 1e9 then t.v = a31 end\n  local a32 = (t.v or 32) * 33 + #t if a32 > 1e9 then t.v = a32 end\n  local a33 = (t.v or 33) * 34 + #t if a33 > 1e9 then t.v = a33 end\n  local a34 = (t.v or 34) * 35 + #t if a34 > 1e9 then t.v = a34 end\n  local a35 = (t.v or 35) * 36 + #t if a35 > 1e9 then t.v = a35 end\n  local a36 = (t.v or 36) * 37 + #t if a36 > 1e9 then t.v = a36 end\n  local a37 = (t.v or 37) * 38 + #t if a37 > 1e9 then t.v = a37 end\n  local a38 = (t.v or 38) * 39 + #t if a38 > 1e9 then t.v = a38 end\n  local a39 = (t.v or 39) * 40 + #t if a39 > 1e9 then t.v = a39 end\n  return T.visit(t)\nend\nlocal ok, err = pcall(T.visit, {})\nreturn ok, tostring(n) .. \":\" .. tostring(err)\n",
    ),
    // Non-recursive helper call-depth parity under --fuel.
    (
        "non_recursive_helper_depth",
        "local n, m = 0, 0\nlocal function helper() m = m + 1 local t = {} return t end\nlocal function r() n = n + 1 local t = helper() return 1 + r() end\nlocal ok, err = pcall(r)\nreturn ok, tostring(n) .. \":\" .. tostring(m) .. \":\" .. tostring(err)\n",
    ),
    // Cyclic tail-call encoder and table.foreach(t, tostring) depth parity at call_depth = 10,000.
    (
        "cyclic_encoder_tail_depth",
        "local encode, value\nlocal levels = 0\nfunction value(v)\n  if type(v) == \"table\" then return encode(v) end\n  return tostring(v)\nend\nfunction encode(t)\n  levels = levels + 1\n  local parts = {}\n  for i = 1, #t do parts[i] = value(t[i]) end\n  return \"[\" .. table.concat(parts, \",\") .. \"]\"\nend\nlocal c = {}\nc[1] = c\nlocal ok, err = pcall(encode, c)\nreturn ok, tostring(levels) .. \":\" .. tostring(err)\n",
    ),
    (
        "foreach_tostring_depth",
        "local levels = 0\nlocal t = {}\nt[t] = 1\nsetmetatable(t, { __tostring = function(x) levels = levels + 1 return table.foreach(x, tostring) end })\nlocal ok, err = pcall(tostring, t)\nreturn ok, tostring(levels) .. \":\" .. tostring(err)\n",
    ),
    // xpcall handler depth after error inside single/nested host callbacks (and xpcall inside host callback).
    (
        "xpcall_after_host_callback",
        "local err_d, h_d = ...\nlocal function down(k) if k == 0 then error(\"boom\") end return 1 + down(k - 1) end\nlocal function hrec(k) if k == 0 then return 0 end return 1 + hrec(k - 1) end\nlocal ok1, r1 = xpcall(function() return HostCall(function() return down(err_d) end) end, function() return hrec(h_d) end)\nlocal ok2, r2 = xpcall(function() return HostCall(function() return HostCall(function() return down(err_d) end) end) end, function() return hrec(h_d) end)\nlocal ok3, r3, r3b = pcall(HostCall, function() return xpcall(function() return down(err_d) end, function() return hrec(h_d) end) end)\nlocal function inf() return 1 + inf() end\nlocal ok4, r4 = xpcall(function() return HostCall(inf) end, function() return hrec(h_d) end)\nreturn ok1 or ok2 or ok4, table.concat({ tostring(ok1), tostring(r1), tostring(ok2), tostring(r2), tostring(ok3), tostring(r3), tostring(r3b), tostring(ok4), tostring(r4) }, \"|\")\n",
    ),
    // Host callback invoked through a Lua __call wrapper (C-depth + __call fuel parity).
    (
        "host_call_lua_meta_cycle",
        "local t = setmetatable({}, { __call = function(s) return HostCall(s) end })\nlocal ok1, e1 = pcall(t)\nlocal ok2, e2 = pcall(HostCall, t)\nreturn ok1 or ok2, tostring(e1) .. \"|\" .. tostring(e2)\n",
    ),
    // pcall as its own __call metamethod (exact continuation depth & fuel parity).
    (
        "pcall_self_call_meta",
        "local t = setmetatable({}, { __call = pcall })\nreturn true, tostring(select(\"#\", pcall(t)))\n",
    ),
    // Deterministic matrix covering yield inside pcall/xpcall/all 7 yielding metamethods across varied depths & exits.
    (
        "yield_matrix",
        "local site, pre_d, res_d, post_d, fail_after = ...\nlocal function down(k) if k == 0 then if fail_after == 1 then error(\"m_boom\", 0) end return 7 end return 1 + down(k - 1) end\nlocal Y = setmetatable({}, {\n  __index = function() coroutine.yield(1) return 3 end,\n  __newindex = function() coroutine.yield(1) end,\n  __eq = function() coroutine.yield(1) return true end,\n  __lt = function() coroutine.yield(1) return true end,\n  __add = function() coroutine.yield(1) return 5 end,\n  __concat = function() coroutine.yield(1) return \"ab\" end,\n  __unm = function() coroutine.yield(1) return 9 end,\n})\nlocal Y2 = setmetatable({}, getmetatable(Y))\nlocal function step_yield()\n  if site == 0 then local ok, v = pcall(function() coroutine.yield(1) return 11 end) return ok and v or 0\n  elseif site == 1 then local ok, v = xpcall(function() coroutine.yield(1) return 13 end, function(e) return e end) return ok and v or 0\n  elseif site == 2 then return Y.k\n  elseif site == 3 then Y.k = 1 return 4\n  elseif site == 4 then return (Y == Y2) and 6 or 0\n  elseif site == 5 then return (Y < Y2) and 8 or 0\n  elseif site == 6 then return Y + 1\n  elseif site == 7 then return #(Y .. \"c\")\n  else return -Y end\nend\nlocal function pre(k) if k == 0 then local v = step_yield() return v + down(post_d) end return 1 + pre(k - 1) end\nlocal co = coroutine.wrap(function() return pre(pre_d) end)\nco()\nlocal function enter(k, f) if k == 0 then return f() end return 1 + enter(k - 1, f) end\nlocal ok, res = pcall(enter, res_d, co)\nreturn ok, tostring(res)\n",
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
    Uncaught(String),
    FuelLimit,
}

macro_rules! run_engine {
    ($engine:path, $make_lua:expr, $name:expr, $src:expr, $args:expr, $budget:expr) => {{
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
        let host_call5: engine::HostFunction = Arc::new(|vm, _args| {
            let out = vm.call(engine::Value::Number(5.0), &[])?;
            vm.results(&out)
        });
        let host_call5 = lua.function("HostCall5", host_call5).expect("host function");
        lua.set_global("HostCall5", host_call5).expect("set global");
        let host_err: engine::HostFunction =
            Arc::new(|vm, _args| Err(vm.error("a long host error message")));
        let host_err = lua.function("HostErr", host_err).expect("host function");
        lua.set_global("HostErr", host_err).expect("set global");
        let chunk = lua.load($name, $src.as_bytes()).expect("load chunk");
        let lua_args: Vec<engine::Value> = $args
            .iter()
            .copied()
            .map(|n: i64| engine::Value::Number(n as f64))
            .collect();
        let (res, spent) =
            lua.call_with_budget(chunk, &lua_args, $budget, engine::Limit::FuelPerCall, false);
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
            Err(engine::Error::Runtime { message, .. }) => Outcome::Uncaught(message),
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

fn run_on_margin_stack<F>(call_depth: u32, numer: usize, denom: usize, body: F)
where
    F: FnOnce() + Send + 'static,
{
    let limits = luagee_aot_rt::host::Limits::DEFAULT.with_call_depth(call_depth);
    let stack = luagee_aot_rt::host::stack_size(&limits) * numer / denom;
    std::thread::Builder::new()
        .stack_size(stack)
        .spawn(body)
        .expect("spawn margin thread")
        .join()
        .expect("join margin thread");
}

fn run_compiled_only(
    name: &'static str,
    src: &'static str,
    call_depth: u32,
    budget: u64,
) -> ((Outcome, u64), (Outcome, u64)) {
    run_compiled_only_args(name, src, &[], call_depth, budget)
}

fn run_compiled_only_args(
    name: &'static str,
    src: &'static str,
    args: &[i64],
    call_depth: u32,
    budget: u64,
) -> ((Outcome, u64), (Outcome, u64)) {
    let a_limits = luagee_aot_rt::host::Limits::DEFAULT
        .with_call_depth(call_depth)
        .with_fuel_per_call(budget)
        .with_fuel_per_tick(budget);
    let closed = run_engine!(
        luagee_aot_rt::host,
        luagee_aot_rt::host::Lua::open(
            &closed_prog::PROGRAM,
            a_limits,
            luagee_aot_rt::host::Keys { hash: HASH, random: 0 },
        ),
        name,
        src,
        args,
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
        args,
        budget
    );
    (closed, open)
}

fn run_case_args(
    name: &'static str,
    src: &'static str,
    args: &[i64],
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
        args,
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
        args,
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
        args,
        budget
    );
    (interp, closed, open)
}

fn run_case(
    name: &'static str,
    src: &'static str,
    call_depth: u32,
    budget: u64,
) -> ((Outcome, u64), (Outcome, u64), (Outcome, u64)) {
    run_case_args(name, src, &[], call_depth, budget)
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
        ("yield_index_chain", include_str!("scripts/yield_index_chain.lua")),
        ("yield_pcall_chain", include_str!("scripts/yield_pcall_chain.lua")),
        ("yield_pcall_resume_depth", include_str!("scripts/yield_pcall_resume_depth.lua")),
        ("yield_xpcall_resume_depth", include_str!("scripts/yield_xpcall_resume_depth.lua")),
        ("yield_meta_index", include_str!("scripts/yield_meta_index.lua")),
        ("yield_meta_newindex", include_str!("scripts/yield_meta_newindex.lua")),
        ("yield_meta_eq", include_str!("scripts/yield_meta_eq.lua")),
        ("yield_meta_lt", include_str!("scripts/yield_meta_lt.lua")),
        ("yield_meta_add", include_str!("scripts/yield_meta_add.lua")),
        ("yield_meta_concat", include_str!("scripts/yield_meta_concat.lua")),
        ("yield_meta_unm", include_str!("scripts/yield_meta_unm.lua")),
        ("wrap_in_gsub", include_str!("scripts/wrap_in_gsub.lua")),
        ("wrap_in_sort", include_str!("scripts/wrap_in_sort.lua")),
        ("wrap_in_foreach", include_str!("scripts/wrap_in_foreach.lua")),
        ("wrap_in_index", include_str!("scripts/wrap_in_index.lua")),
        ("wrap_mixed_500", include_str!("scripts/wrap_mixed_500.lua")),
        ("xpcall_error_in_handler", include_str!("scripts/xpcall_error_in_handler.lua")),
        ("xpcall_deep_error_handler_recurse", include_str!("scripts/xpcall_deep_error_handler_recurse.lua")),
        ("xpcall_levels_left", include_str!("scripts/xpcall_levels_left.lua")),
        ("host_err_index", include_str!("scripts/host_err_index.lua")),
        ("host_err_wrap", include_str!("scripts/host_err_wrap.lua")),
        ("host_err_format_cstack", include_str!("scripts/host_err_format_cstack.lua")),
        ("host_err_call_meta_tail", include_str!("scripts/host_err_call_meta_tail.lua")),
        ("host_err_error_level3", include_str!("scripts/host_err_error_level3.lua")),
        ("host_err_error_levels", include_str!("scripts/host_err_error_levels.lua")),
        ("host_err_handler_through_host", include_str!("scripts/host_err_handler_through_host.lua")),
        ("t", include_str!("scripts/t.lua")),
        ("uncaught_nil_index", include_str!("scripts/uncaught_nil_index.lua")),
        ("uncaught_num_error", include_str!("scripts/uncaught_num_error.lua")),
        ("uncaught_long_str_error", include_str!("scripts/uncaught_long_str_error.lua")),
        ("xpcall_async_early_return", include_str!("scripts/xpcall_async_early_return.lua")),
        ("tail_state_tables", include_str!("scripts/tail_state_tables.lua")),
        ("tail_tostring_extra_args", include_str!("scripts/tail_tostring_extra_args.lua")),
        ("tail_dispatch_6_tables", include_str!("scripts/tail_dispatch_6_tables.lua")),
        ("tail_callable_tables", include_str!("scripts/tail_callable_tables.lua")),
        ("tail_tostring_callable_meta", include_str!("scripts/tail_tostring_callable_meta.lua")),
        ("tail_tostring_mixed_closure", include_str!("scripts/tail_tostring_mixed_closure.lua")),
        ("cotl_tail_dispatch", include_str!("scripts/cotl_tail_dispatch.lua")),
        ("cotl_tostring_tail", include_str!("scripts/cotl_tostring_tail.lua")),
        ("cold_const_200_tail", include_str!("scripts/cold_const_200_tail.lua")),
        ("cold_set_28_tail", include_str!("scripts/cold_set_28_tail.lua")),
        ("cold_set_70_tail", include_str!("scripts/cold_set_70_tail.lua")),
        ("cold_idx_60_tail", include_str!("scripts/cold_idx_60_tail.lua")),
        ("cold_table_insert_60_tail", include_str!("scripts/cold_table_insert_60_tail.lua")),
        ("large_to_small_handoff", include_str!("scripts/large_to_small_handoff.lua")),
        ("tostring_multi_tables", include_str!("scripts/tostring_multi_tables.lua")),
        ("tree_walk_interp", include_str!("scripts/tree_walk_interp.lua")),
        ("step_40_tail_depth", include_str!("scripts/step_40_tail_depth.lua")),
        ("non_recursive_helper_depth", include_str!("scripts/non_recursive_helper_depth.lua")),
        ("cyclic_encoder_tail_depth", include_str!("scripts/cyclic_encoder_tail_depth.lua")),
        ("foreach_tostring_depth", include_str!("scripts/foreach_tostring_depth.lua")),
        ("xpcall_after_host_callback", include_str!("scripts/xpcall_after_host_callback.lua")),
        ("host_call_lua_meta_cycle", include_str!("scripts/host_call_lua_meta_cycle.lua")),
        ("pcall_self_call_meta", include_str!("scripts/pcall_self_call_meta.lua")),
        ("yield_matrix", include_str!("scripts/yield_matrix.lua")),
    ];
    let script = |name: &str| {
        scripts
            .iter()
            .find(|(n, _)| *n == name)
            .expect("script")
            .1
    };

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
    let s_yield_index_chain = script("yield_index_chain");
    let s_yield_pcall_chain = script("yield_pcall_chain");
    let s_yield_pcall_rd = script("yield_pcall_resume_depth");
    let s_yield_xpcall_rd = script("yield_xpcall_resume_depth");
    let s_yield_metas: [(&'static str, &'static str); 7] = [
        ("yield_meta_index", script("yield_meta_index")),
        ("yield_meta_newindex", script("yield_meta_newindex")),
        ("yield_meta_eq", script("yield_meta_eq")),
        ("yield_meta_lt", script("yield_meta_lt")),
        ("yield_meta_add", script("yield_meta_add")),
        ("yield_meta_concat", script("yield_meta_concat")),
        ("yield_meta_unm", script("yield_meta_unm")),
    ];
    let s_wrap_gsub = script("wrap_in_gsub");
    let s_wrap_sort = script("wrap_in_sort");
    let s_wrap_foreach = script("wrap_in_foreach");
    let s_wrap_index = script("wrap_in_index");
    let s_wrap_mixed = script("wrap_mixed_500");
    let s_xpcall_h = script("xpcall_error_in_handler");
    let s_xpcall_deep = script("xpcall_deep_error_handler_recurse");
    let s_xpcall_left = script("xpcall_levels_left");
    let s_xpcall_async = script("xpcall_async_early_return");
    let s_tail_shapes: [(&'static str, &'static str); 13] = [
        ("tail_state_tables", script("tail_state_tables")),
        ("tail_tostring_extra_args", script("tail_tostring_extra_args")),
        ("tail_dispatch_6_tables", script("tail_dispatch_6_tables")),
        ("tail_callable_tables", script("tail_callable_tables")),
        ("tail_tostring_callable_meta", script("tail_tostring_callable_meta")),
        ("tail_tostring_mixed_closure", script("tail_tostring_mixed_closure")),
        ("cotl_tail_dispatch", script("cotl_tail_dispatch")),
        ("cotl_tostring_tail", script("cotl_tostring_tail")),
        ("cold_const_200_tail", script("cold_const_200_tail")),
        ("cold_set_28_tail", script("cold_set_28_tail")),
        ("cold_set_70_tail", script("cold_set_70_tail")),
        ("cold_idx_60_tail", script("cold_idx_60_tail")),
        ("tostring_multi_tables", script("tostring_multi_tables")),
    ];
    let s_cold_ins_60 = script("cold_table_insert_60_tail");
    let s_large_to_small = script("large_to_small_handoff");
    let s_tree_walk = script("tree_walk_interp");
    let s_step_40 = script("step_40_tail_depth");
    let s_non_rec_helper = script("non_recursive_helper_depth");
    let s_cyclic_enc = script("cyclic_encoder_tail_depth");
    let s_foreach_tostr = script("foreach_tostring_depth");
    let s_xpcall_host = script("xpcall_after_host_callback");
    let s_host_lua_meta = script("host_call_lua_meta_cycle");
    let s_pcall_self = script("pcall_self_call_meta");
    let s_yield_matrix = script("yield_matrix");

    // 1. Small call_depth = 60 (-O0 stack_size(&limits)) stack safety & exact parity.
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
        // Yield inside pcall/xpcall/metamethods resumed at different depths (call_depth = 60).
        let (io, _) = assert_exact_parity(
            "yield_index_chain@60",
            run_case_args("yield_index_chain", s_yield_index_chain, &[40], 60, 500_000),
        );
        assert_caught_overflow("yield_index_chain@60", &io, false);
        let (io, _) = assert_exact_parity(
            "yield_pcall_chain@60",
            run_case_args("yield_pcall_chain", s_yield_pcall_chain, &[40], 60, 500_000),
        );
        assert_caught_overflow("yield_pcall_chain@60", &io, false);
        for (outer_n, inner_n) in [(20, 20), (35, 35), (45, 45)] {
            assert_exact_parity(
                &format!("yield_pcall_rd({outer_n},{inner_n})@60"),
                run_case_args("yield_pcall_resume_depth", s_yield_pcall_rd, &[outer_n, inner_n], 60, 500_000),
            );
            assert_exact_parity(
                &format!("yield_xpcall_rd({outer_n},{inner_n})@60"),
                run_case_args("yield_xpcall_resume_depth", s_yield_xpcall_rd, &[outer_n, inner_n], 60, 500_000),
            );
            for (mname, msrc) in s_yield_metas {
                assert_exact_parity(
                    &format!("{mname}({outer_n},{inner_n})@60"),
                    run_case_args(mname, msrc, &[outer_n, inner_n], 60, 500_000),
                );
            }
        }
        // Native callback + coroutine.wrap at call_depth = 60.
        let (io, fuel) = assert_exact_parity(
            "wrap_in_gsub@60",
            run_case("wrap_in_gsub", s_wrap_gsub, 60, 500_000),
        );
        match &io {
            Outcome::Caught(false, msg) => assert!(
                msg.starts_with("58:") && msg.contains("stack overflow"),
                "wrap_in_gsub@60 expected 58 levels, got {msg:?}"
            ),
            other => panic!("wrap_in_gsub@60 unexpected: {other:?}"),
        }
        assert!(fuel >= 1_700, "wrap_in_gsub@60 fuel={fuel}");
        for (name, src) in [
            ("wrap_in_sort", s_wrap_sort),
            ("wrap_in_foreach", s_wrap_foreach),
            ("wrap_in_index", s_wrap_index),
        ] {
            let (io, _) = assert_exact_parity(&format!("{name}@60"), run_case(name, src, 60, 500_000));
            assert_caught_overflow(&format!("{name}@60"), &io, false);
        }
        // xpcall handler error-raise depth at call_depth = 60.
        let (io, _) = assert_exact_parity(
            "xpcall_error_in_handler@60",
            run_case("xpcall_error_in_handler", s_xpcall_h, 60, 500_000),
        );
        assert_eq!(io, Outcome::Caught(false, "29:error in error handling".to_owned()));
        let (io, _) = assert_exact_parity(
            "xpcall_deep_error_handler_recurse@60",
            run_case_args("xpcall_deep_error_handler_recurse", s_xpcall_deep, &[40, 25], 60, 500_000),
        );
        assert_eq!(io, Outcome::Caught(false, "error in error handling".to_owned()));
        // Non-recursive helper depth, cyclic tail encoder, foreach(tostring), host xpcall, host __call cycle, pcall __call @60.
        let (io, _) = assert_exact_parity(
            "non_recursive_helper_depth@60",
            run_case("non_recursive_helper_depth", s_non_rec_helper, 60, 500_000),
        );
        assert!(
            matches!(&io, Outcome::Caught(false, msg) if msg.starts_with("58:57:") && msg.contains("stack overflow")),
            "non_recursive_helper_depth@60 unexpected: {io:?}"
        );
        let (io, _) = assert_exact_parity(
            "cyclic_encoder_tail_depth@60",
            run_case("cyclic_encoder_tail_depth", s_cyclic_enc, 60, 500_000),
        );
        assert!(
            matches!(&io, Outcome::Caught(false, msg) if msg.starts_with("58:") && msg.contains("stack overflow")),
            "cyclic_encoder_tail_depth@60 unexpected: {io:?}"
        );
        let (io, _) = assert_exact_parity(
            "foreach_tostring_depth@60",
            run_case("foreach_tostring_depth", s_foreach_tostr, 60, 500_000),
        );
        assert!(
            matches!(&io, Outcome::Caught(false, msg) if msg.starts_with("58:") && msg.contains("stack overflow")),
            "foreach_tostring_depth@60 unexpected: {io:?}"
        );
        let (io, _) = assert_exact_parity(
            "xpcall_after_host_callback(40,20)@60",
            run_case_args("xpcall_after_host_callback", s_xpcall_host, &[40, 20], 60, 500_000),
        );
        assert_eq!(
            io,
            Outcome::Caught(
                false,
                "false|20|false|20|true|false|error in error handling|false|20".to_owned()
            )
        );
        assert_exact_parity(
            "host_call_lua_meta_cycle@60",
            run_case("host_call_lua_meta_cycle", s_host_lua_meta, 60, 500_000),
        );
        let (io, _) = assert_exact_parity(
            "pcall_self_call_meta@60",
            run_case("pcall_self_call_meta", s_pcall_self, 60, 500_000),
        );
        assert_eq!(io, Outcome::Caught(true, "61".to_owned()));
        let (io, _) = assert_exact_parity(
            "tree_walk_interp(53)@60",
            run_case_args("tree_walk_interp", s_tree_walk, &[53], 60, 500_000),
        );
        assert_eq!(io, Outcome::Caught(true, "53".to_owned()));
        let (io, _) = assert_exact_parity(
            "tree_walk_interp(54)@60",
            run_case_args("tree_walk_interp", s_tree_walk, &[54], 60, 500_000),
        );
        assert_caught_overflow("tree_walk_interp(54)@60", &io, false);
        let (io, _) = assert_exact_parity(
            "step_40_tail_depth@60",
            run_case("step_40_tail_depth", s_step_40, 60, 500_000),
        );
        assert!(
            matches!(&io, Outcome::Caught(false, msg) if msg.starts_with("58:") && msg.contains("stack overflow")),
            "step_40_tail_depth@60 unexpected: {io:?}"
        );
        // Deterministic randomized/matrix sweep across all 9 yield sites at call_depth = 60.
        let mut rng60: u64 = 0x9e37_79b9_7f4a_7c15;
        for case_idx in 0..18_u32 {
            rng60 = rng60.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let site = (case_idx % 9) as i64;
            let pre_d = ((rng60 >> 16) % 10) as i64;
            let res_d = ((rng60 >> 24) % 45) as i64;
            let post_d = ((rng60 >> 36) % 45) as i64;
            let fail_after = ((rng60 >> 48) & 1) as i64;
            assert_exact_parity(
                &format!("yield_matrix60[{case_idx}](s={site},pre={pre_d},res={res_d},post={post_d},err={fail_after})@60"),
                run_case_args("yield_matrix", s_yield_matrix, &[site, pre_d, res_d, post_d, fail_after], 60, 500_000),
            );
        }
    });

    // 2. Small call_depth = 200 (-O0 stack_size(&limits)): stack safety, tail-call parity,
    // cumulative coroutine/host depth parity, xpcall depth, and host error + uncaught fuel parity.
    let s_callable_1000 = script("callable_table_1000");
    let s_event_5000 = script("event_table_5000");
    let s_main_coro_90 = script("main_plus_coro_90");
    let s_main_coro_120 = script("main_plus_coro_120");
    let s_coro_120 = script("nested_coro_120");
    let s_host_gsub = script("host_callback_gsub");
    let s_host_gsub_direct = script("host_callback_gsub_direct");
    let s_host_num = script("host_vm_call_num");
    let s_host_err = script("host_vm_call_error");
    let s_host_err_index = script("host_err_index");
    let s_host_err_wrap = script("host_err_wrap");
    let s_host_err_fmt = script("host_err_format_cstack");
    let s_host_err_call_meta = script("host_err_call_meta_tail");
    let s_host_err_lvl3 = script("host_err_error_level3");
    let s_host_err_levels = script("host_err_error_levels");
    let s_host_err_handler_host = script("host_err_handler_through_host");
    let s_t = script("t");
    let s_uncaught_nil = script("uncaught_nil_index");
    let s_uncaught_num = script("uncaught_num_error");
    let s_uncaught_long = script("uncaught_long_str_error");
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

        // Vm::call host callback error file:line: prefix & exact u64 fuel parity.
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

        // Yield inside pcall/xpcall/metamethods resumed at different depths (call_depth = 200).
        let (io, _) = assert_exact_parity(
            "yield_index_chain@200",
            run_case_args("yield_index_chain", s_yield_index_chain, &[180], 200, 500_000),
        );
        assert_caught_overflow("yield_index_chain@200", &io, false);
        let (io, _) = assert_exact_parity(
            "yield_pcall_chain@200",
            run_case_args("yield_pcall_chain", s_yield_pcall_chain, &[180], 200, 500_000),
        );
        assert_caught_overflow("yield_pcall_chain@200", &io, false);
        for (outer_n, inner_n) in [(50, 50), (120, 120), (180, 180)] {
            assert_exact_parity(
                &format!("yield_pcall_rd({outer_n},{inner_n})@200"),
                run_case_args("yield_pcall_resume_depth", s_yield_pcall_rd, &[outer_n, inner_n], 200, 500_000),
            );
            assert_exact_parity(
                &format!("yield_xpcall_rd({outer_n},{inner_n})@200"),
                run_case_args("yield_xpcall_resume_depth", s_yield_xpcall_rd, &[outer_n, inner_n], 200, 500_000),
            );
            for (mname, msrc) in s_yield_metas {
                assert_exact_parity(
                    &format!("{mname}({outer_n},{inner_n})@200"),
                    run_case_args(mname, msrc, &[outer_n, inner_n], 200, 500_000),
                );
            }
        }

        // Native callback + coroutine.wrap at call_depth = 200.
        let (io, fuel) = assert_exact_parity(
            "wrap_in_gsub@200",
            run_case("wrap_in_gsub", s_wrap_gsub, 200, 500_000),
        );
        match &io {
            Outcome::Caught(false, msg) => assert!(
                msg.starts_with("198:") && msg.contains("stack overflow"),
                "wrap_in_gsub@200 expected 198 levels, got {msg:?}"
            ),
            other => panic!("wrap_in_gsub@200 unexpected: {other:?}"),
        }
        assert!(fuel >= 5_900, "wrap_in_gsub@200 fuel={fuel}");
        for (name, src) in [
            ("wrap_in_sort", s_wrap_sort),
            ("wrap_in_foreach", s_wrap_foreach),
            ("wrap_in_index", s_wrap_index),
        ] {
            let (io, _) = assert_exact_parity(&format!("{name}@200"), run_case(name, src, 200, 500_000));
            assert_caught_overflow(&format!("{name}@200"), &io, false);
        }

        // xpcall handler error-raise call depth at call_depth = 200.
        let (io, fuel) = assert_exact_parity(
            "xpcall_error_in_handler@200",
            run_case("xpcall_error_in_handler", s_xpcall_h, 200, 500_000),
        );
        assert_eq!(io, Outcome::Caught(false, "99:error in error handling".to_owned()));
        assert!(fuel >= 900, "xpcall_error_in_handler@200 fuel={fuel}");
        let (io, _) = assert_exact_parity(
            "xpcall_deep_error_handler_recurse@200",
            run_case_args("xpcall_deep_error_handler_recurse", s_xpcall_deep, &[150, 60], 200, 500_000),
        );
        assert_eq!(io, Outcome::Caught(false, "error in error handling".to_owned()));

        // Non-recursive helper depth, cyclic tail encoder, foreach(tostring), host xpcall, host __call cycle, pcall __call @200.
        let (io, _) = assert_exact_parity(
            "non_recursive_helper_depth@200",
            run_case("non_recursive_helper_depth", s_non_rec_helper, 200, 500_000),
        );
        assert!(
            matches!(&io, Outcome::Caught(false, msg) if msg.starts_with("198:197:") && msg.contains("stack overflow")),
            "non_recursive_helper_depth@200 unexpected: {io:?}"
        );
        let (io, _) = assert_exact_parity(
            "cyclic_encoder_tail_depth@200",
            run_case("cyclic_encoder_tail_depth", s_cyclic_enc, 200, 500_000),
        );
        assert!(
            matches!(&io, Outcome::Caught(false, msg) if msg.starts_with("198:") && msg.contains("stack overflow")),
            "cyclic_encoder_tail_depth@200 unexpected: {io:?}"
        );
        let (io, _) = assert_exact_parity(
            "foreach_tostring_depth@200",
            run_case("foreach_tostring_depth", s_foreach_tostr, 200, 500_000),
        );
        assert!(
            matches!(&io, Outcome::Caught(false, msg) if msg.starts_with("198:") && msg.contains("stack overflow")),
            "foreach_tostring_depth@200 unexpected: {io:?}"
        );
        let (io, _) = assert_exact_parity(
            "xpcall_after_host_callback(140,60)@200",
            run_case_args("xpcall_after_host_callback", s_xpcall_host, &[140, 60], 200, 500_000),
        );
        assert_eq!(
            io,
            Outcome::Caught(
                false,
                "false|60|false|60|true|false|error in error handling|false|60".to_owned()
            )
        );
        assert_exact_parity(
            "host_call_lua_meta_cycle@200",
            run_case("host_call_lua_meta_cycle", s_host_lua_meta, 200, 500_000),
        );
        let (io, _) = assert_exact_parity(
            "pcall_self_call_meta@200",
            run_case("pcall_self_call_meta", s_pcall_self, 200, 500_000),
        );
        assert_eq!(io, Outcome::Caught(true, "201".to_owned()));
        let (io, _) = assert_exact_parity(
            "tree_walk_interp(193)@200",
            run_case_args("tree_walk_interp", s_tree_walk, &[193], 200, 500_000),
        );
        assert_eq!(io, Outcome::Caught(true, "193".to_owned()));
        let (io, _) = assert_exact_parity(
            "tree_walk_interp(194)@200",
            run_case_args("tree_walk_interp", s_tree_walk, &[194], 200, 500_000),
        );
        assert_caught_overflow("tree_walk_interp(194)@200", &io, false);
        let (io, _) = assert_exact_parity(
            "step_40_tail_depth@200",
            run_case("step_40_tail_depth", s_step_40, 200, 500_000),
        );
        assert!(
            matches!(&io, Outcome::Caught(false, msg) if msg.starts_with("198:") && msg.contains("stack overflow")),
            "step_40_tail_depth@200 unexpected: {io:?}"
        );

        // Remaining 5 host-callback error edge cases (closed & open).
        assert_exact_parity("host_err_index@200", run_case("host_err_index", s_host_err_index, 200, 500_000));
        assert_exact_parity("host_err_wrap@200", run_case("host_err_wrap", s_host_err_wrap, 200, 500_000));
        assert_exact_parity("host_err_format_cstack@200", run_case("host_err_format_cstack", s_host_err_fmt, 200, 500_000));
        assert_exact_parity("host_err_call_meta_tail@200", run_case("host_err_call_meta_tail", s_host_err_call_meta, 200, 500_000));
        assert_exact_parity("host_err_error_level3@200", run_case("host_err_error_level3", s_host_err_lvl3, 200, 500_000));
        assert_exact_parity("host_err_error_levels@200", run_case("host_err_error_levels", s_host_err_levels, 200, 500_000));
        assert_exact_parity("host_err_handler_through_host@200", run_case("host_err_handler_through_host", s_host_err_handler_host, 200, 500_000));

        // Async early return + yield + error inside xpcall.
        let (io, _) = assert_exact_parity(
            "xpcall_async_early_return(early)@200",
            run_case_args("xpcall_async_early_return", s_xpcall_async, &[10, 10, 1], 200, 500_000),
        );
        assert_eq!(io, Outcome::Caught(true, "42".to_owned()));
        assert_exact_parity(
            "xpcall_async_early_return(yield_err)@200",
            run_case_args("xpcall_async_early_return", s_xpcall_async, &[40, 30, 0], 200, 500_000),
        );

        // Deterministic randomized/matrix sweep across all 9 yield sites, depths, and ok/error outcomes.
        let mut rng: u64 = 0x51a7_c0de_f00d_2026;
        for case_idx in 0..36_u32 {
            rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let site = (case_idx % 9) as i64;
            let pre_d = ((rng >> 16) % 25) as i64;
            let res_d = ((rng >> 24) % 140) as i64;
            let post_d = ((rng >> 36) % 140) as i64;
            let fail_after = ((rng >> 48) & 1) as i64;
            assert_exact_parity(
                &format!("yield_matrix[{case_idx}](s={site},pre={pre_d},res={res_d},post={post_d},err={fail_after})@200"),
                run_case_args("yield_matrix", s_yield_matrix, &[site, pre_d, res_d, post_d, fail_after], 200, 500_000),
            );
        }

        // Uncaught runtime error fuel at host API (including boundary budget = spent - 1).
        let (io_t, fuel_t) = assert_exact_parity(
            "t@200",
            run_case("t", s_t, 200, 500_000),
        );
        assert!(matches!(io_t, Outcome::Uncaught(ref m) if m.contains("attempt to index local 'x'")), "{io_t:?}");
        assert_eq!(fuel_t, 8, "short-chunk uncaught nil index exact fuel");
        let (io_tb, _) = assert_exact_parity(
            "t_boundary@200",
            run_case("t", s_t, 200, fuel_t - 1),
        );
        assert_eq!(io_tb, Outcome::FuelLimit);

        let (io, fuel) = assert_exact_parity(
            "uncaught_nil_index@200",
            run_case("uncaught_nil_index", s_uncaught_nil, 200, 500_000),
        );
        assert!(matches!(io, Outcome::Uncaught(ref m) if m.contains("attempt to index local 'x'")), "{io:?}");
        assert_eq!(fuel, 9, "uncaught_nil_index exact fuel");
        let (io_b, _) = assert_exact_parity(
            "uncaught_nil_index_boundary@200",
            run_case("uncaught_nil_index", s_uncaught_nil, 200, fuel - 1),
        );
        assert_eq!(io_b, Outcome::FuelLimit);

        let (_, fuel_num) = assert_exact_parity(
            "uncaught_num_error@200",
            run_case("uncaught_num_error", s_uncaught_num, 200, 500_000),
        );
        let (io_nb, _) = assert_exact_parity(
            "uncaught_num_error_boundary@200",
            run_case("uncaught_num_error", s_uncaught_num, 200, fuel_num - 1),
        );
        assert_eq!(io_nb, Outcome::FuelLimit);

        let (_, fuel_long) = assert_exact_parity(
            "uncaught_long_str_error@200",
            run_case("uncaught_long_str_error", s_uncaught_long, 200, 500_000),
        );
        let (io_lb, _) = assert_exact_parity(
            "uncaught_long_str_error_boundary@200",
            run_case("uncaught_long_str_error", s_uncaught_long, 200, fuel_long - 1),
        );
        assert_eq!(io_lb, Outcome::FuelLimit);
    });

    // 3. Nested coroutines, wrap mixed case, & deep resume at call_depth = 500 (stack_size(&limits)), 2M fuel.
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

        let (io, _) = assert_exact_parity(
            "wrap_mixed_500@500",
            run_case("wrap_mixed_500", s_wrap_mixed, 500, 2_000_000),
        );
        match &io {
            Outcome::Caught(false, msg) => assert!(
                msg.starts_with("125:") && msg.contains("stack overflow"),
                "wrap_mixed_500@500 expected 125 levels, got {msg:?}"
            ),
            other => panic!("wrap_mixed_500@500 unexpected: {other:?}"),
        }
        for (name, src) in [
            ("wrap_in_gsub", s_wrap_gsub),
            ("wrap_in_sort", s_wrap_sort),
            ("wrap_in_foreach", s_wrap_foreach),
            ("wrap_in_index", s_wrap_index),
        ] {
            assert_exact_parity(&format!("{name}@500"), run_case(name, src, 500, 2_000_000));
        }
    });

    // 4. Nested coroutines & yield-resume depth sync at call_depth = 1000 (stack_size(&limits)), 3M fuel.
    let s_coro_990 = script("nested_coro_990");
    run_on_sized_stack(1000, move || {
        let (io, _) = assert_exact_parity(
            "nested_coro_990@1000",
            run_case("nested_coro_990", s_coro_990, 1000, 3_000_000),
        );
        assert_caught_overflow("nested_coro_990@1000", &io, true);

        let (io, _) = assert_exact_parity(
            "yield_index_chain@1000",
            run_case_args("yield_index_chain", s_yield_index_chain, &[900], 1000, 3_000_000),
        );
        assert_caught_overflow("yield_index_chain@1000", &io, false);

        let (io, _) = assert_exact_parity(
            "yield_pcall_chain@1000",
            run_case_args("yield_pcall_chain", s_yield_pcall_chain, &[900], 1000, 3_000_000),
        );
        assert_caught_overflow("yield_pcall_chain@1000", &io, false);

        assert_exact_parity(
            "yield_pcall_rd(600,600)@1000",
            run_case_args("yield_pcall_resume_depth", s_yield_pcall_rd, &[600, 600], 1000, 3_000_000),
        );
        assert_exact_parity(
            "yield_xpcall_rd(600,600)@1000",
            run_case_args("yield_xpcall_resume_depth", s_yield_xpcall_rd, &[600, 600], 1000, 3_000_000),
        );
        for (mname, msrc) in s_yield_metas {
            assert_exact_parity(
                &format!("{mname}(600,600)@1000"),
                run_case_args(mname, msrc, &[600, 600], 1000, 3_000_000),
            );
        }
        let (io, _) = assert_exact_parity(
            "tree_walk_interp(993)@1000",
            run_case_args("tree_walk_interp", s_tree_walk, &[993], 1000, 3_000_000),
        );
        assert_eq!(io, Outcome::Caught(true, "993".to_owned()));
        let (io, _) = assert_exact_parity(
            "tree_walk_interp(994)@1000",
            run_case_args("tree_walk_interp", s_tree_walk, &[994], 1000, 3_000_000),
        );
        assert_caught_overflow("tree_walk_interp(994)@1000", &io, false);
        let (io, _) = assert_exact_parity(
            "step_40_tail_depth@1000",
            run_case("step_40_tail_depth", s_step_40, 1000, 3_000_000),
        );
        assert!(
            matches!(&io, Outcome::Caught(false, msg) if msg.starts_with("998:") && msg.contains("stack overflow")),
            "step_40_tail_depth@1000 unexpected: {io:?}"
        );
    });

    // 5. Default call_depth = 10,000: xpcall levels left, non-recursive helper depth, cyclic tail encoder,
    // foreach(tostring), host callback + xpcall, pcall __call, and all 5 adversarial tail-call shapes at full stack_size.
    run_on_sized_stack(10_000, move || {
        let (io, _) = assert_exact_parity(
            "xpcall_levels_left(30)@10000",
            run_case_args("xpcall_levels_left", s_xpcall_left, &[30], 10_000, 5_000_000),
        );
        assert_eq!(io, Outcome::Caught(false, "9965".to_owned()));

        let (io, _) = assert_exact_parity(
            "non_recursive_helper_depth@10000",
            run_case("non_recursive_helper_depth", s_non_rec_helper, 10_000, 5_000_000),
        );
        assert!(
            matches!(&io, Outcome::Caught(false, msg) if msg.starts_with("9998:9997:") && msg.contains("stack overflow")),
            "non_recursive_helper_depth@10000 unexpected: {io:?}"
        );

        let (io, _) = assert_exact_parity(
            "cyclic_encoder_tail_depth@10000",
            run_case("cyclic_encoder_tail_depth", s_cyclic_enc, 10_000, 5_000_000),
        );
        assert!(
            matches!(&io, Outcome::Caught(false, msg) if msg.starts_with("9998:") && msg.contains("stack overflow")),
            "cyclic_encoder_tail_depth@10000 unexpected: {io:?}"
        );

        let (io, _) = assert_exact_parity(
            "foreach_tostring_depth@10000",
            run_case("foreach_tostring_depth", s_foreach_tostr, 10_000, 5_000_000),
        );
        assert!(
            matches!(&io, Outcome::Caught(false, msg) if msg.starts_with("9998:") && msg.contains("stack overflow")),
            "foreach_tostring_depth@10000 unexpected: {io:?}"
        );

        let (io, _) = assert_exact_parity(
            "xpcall_after_host_callback(5000,6000)@10000",
            run_case_args("xpcall_after_host_callback", s_xpcall_host, &[5000, 6000], 10_000, 5_000_000),
        );
        assert_eq!(
            io,
            Outcome::Caught(
                false,
                "false|6000|false|6000|true|false|error in error handling|false|6000".to_owned()
            )
        );

        let (io, _) = assert_exact_parity(
            "pcall_self_call_meta@10000",
            run_case("pcall_self_call_meta", s_pcall_self, 10_000, 5_000_000),
        );
        assert_eq!(io, Outcome::Caught(true, "10001".to_owned()));

        let (io, _) = assert_exact_parity(
            "tree_walk_interp(9993)@10000",
            run_case_args("tree_walk_interp", s_tree_walk, &[9993], 10_000, 10_000_000),
        );
        assert_eq!(io, Outcome::Caught(true, "9993".to_owned()));
        let (io, _) = assert_exact_parity(
            "tree_walk_interp(9994)@10000",
            run_case_args("tree_walk_interp", s_tree_walk, &[9994], 10_000, 10_000_000),
        );
        assert_caught_overflow("tree_walk_interp(9994)@10000", &io, false);
        let (io, _) = assert_exact_parity(
            "step_40_tail_depth@10000",
            run_case("step_40_tail_depth", s_step_40, 10_000, 10_000_000),
        );
        assert!(
            matches!(&io, Outcome::Caught(false, msg) if msg.starts_with("9998:") && msg.contains("stack overflow")),
            "step_40_tail_depth@10000 unexpected: {io:?}"
        );

        for (name, src) in s_tail_shapes {
            let ((co, _), (oo, _)) = run_compiled_only(name, src, 10_000, 60_000_000);
            assert_caught_overflow(&format!("{name}@10000/closed"), &co, false);
            assert_caught_overflow(&format!("{name}@10000/open"), &oo, false);
        }
    });

    // 6. Unoptimized (-O0) stack-margin check: run all adversarial tail-call shapes (including closure-bearing
    // __tostring and async coroutine tail chains) on threads sized strictly below stack_size(&limits) (75%)
    // across call_depth = 60, 200, 1,000 so any future stack margin loss fails cleanly before overflowing.
    for (depth, budget) in [(60, 500_000), (200, 2_000_000), (1_000, 5_000_000)] {
        run_on_margin_stack(depth, 3, 4, move || {
            for (name, src) in s_tail_shapes {
                let ((co, _), (oo, _)) = run_compiled_only(name, src, depth, budget);
                assert_caught_overflow(&format!("{name}@{depth}@75%/closed"), &co, false);
                assert_caught_overflow(&format!("{name}@{depth}@75%/open"), &oo, false);
            }
        });
    }

    // 7. Unoptimized (-O0) real-stack headroom check: a 60-table.insert cold-branch tail loop
    // whose unoptimized frame exceeds the static estimate, and a large-to-small handoff (115-insert
    // cold-branch function handing off at 5,750 hops into a small-body __tostring cycle), must
    // catch stack overflow cleanly on stack_size(&limits) threads without aborting.
    for (depth, budget) in [
        (60, 500_000),
        (200, 2_000_000),
        (1_000, 5_000_000),
        (10_000, 60_000_000),
    ] {
        run_on_sized_stack(depth, move || {
            let ((co, _), (oo, _)) =
                run_compiled_only("cold_table_insert_60_tail", s_cold_ins_60, depth, budget);
            assert_caught_overflow(&format!("cold_table_insert_60_tail@{depth}/closed"), &co, false);
            assert_caught_overflow(&format!("cold_table_insert_60_tail@{depth}/open"), &oo, false);
        });
    }
    run_on_sized_stack(200, move || {
        for hops in [5_000_i64, 5_500, 5_750, 6_000] {
            let ((co, _), (oo, _)) = run_compiled_only_args(
                "large_to_small_handoff",
                s_large_to_small,
                &[hops],
                200,
                2_000_000,
            );
            assert_caught_overflow(
                &format!("large_to_small_handoff({hops})@200/closed"),
                &co,
                false,
            );
            assert_caught_overflow(
                &format!("large_to_small_handoff({hops})@200/open"),
                &oo,
                false,
            );
        }
    });

    println!("STACK_SAFETY_OK");
}
"#;

fn cold_field_write_tail(count: usize, rhs: &str) -> String {
    let mut writes = String::new();
    for i in 0..count {
        writes.push_str(&format!("t.k{i} = {rhs}{i} "));
    }
    format!(
        "local F = {{}}\nfor j = 1, 2 do\n  F[j] = function(n, t)\n    if t.cold then {writes}end\n    return F[j % 2 + 1](n, t)\n  end\nend\nlocal q = {{ op = tostring(#tostring(F[1])) }}\nq.cold = #q.op > 50\nfunction OP(k, v) q[k] = v end\nreturn pcall(F[1], 1, q)\n"
    )
}

fn cold_index_write_tail(count: usize) -> String {
    let mut writes = String::new();
    for i in 0..count {
        let lhs = i % 9 + 1;
        let rhs = i % 7 + 1;
        writes.push_str(&format!("t[{lhs}] = t[{rhs}] or n "));
    }
    format!(
        "local F = {{}}\nfor j = 1, 2 do\n  F[j] = function(n, t)\n    if t.cold then {writes}end\n    return F[j % 2 + 1](n, t)\n  end\nend\nlocal q = {{ op = tostring(#tostring(F[1])) }}\nq.cold = #q.op > 50\nfunction OP(k, v) q[k] = v end\nreturn pcall(F[1], 1, q)\n"
    )
}

fn cold_table_insert_tail(count: usize) -> String {
    let mut inserts = String::new();
    for i in 1..=count {
        inserts.push_str(&format!("table.insert(t, {i}) "));
    }
    format!(
        "local F = {{}}\nfor j = 1, 2 do\n  F[j] = function(n, t)\n    if t.cold then {inserts}end\n    return F[j % 2 + 1](n, t)\n  end\nend\nlocal q = {{ op = tostring(#tostring(F[1])) }}\nq.cold = #q.op > 50\nfunction OP(k, v) q[k] = v end\nreturn pcall(F[1], 1, q)\n"
    )
}

fn large_to_small_handoff_script(count: usize) -> String {
    let mut inserts = String::new();
    for i in 1..=count {
        inserts.push_str(&format!("table.insert(t, {i}) "));
    }
    format!(
        "local hops = ...\nlocal S, F = {{}}, {{}}\nfor i = 1, 3 do\n  S[i] = setmetatable({{}}, {{ __tostring = function(x) return tostring(S[i % 3 + 1], {{}}, {{}}, i, x, x) end }})\nend\nfor j = 1, 2 do\n  F[j] = function(n, t)\n    if t.cold then {inserts}end\n    if n == 0 then return tostring(S[1]) end\n    return F[j % 2 + 1](n - 1, t)\n  end\nend\nlocal q = {{ op = tostring(#tostring(F[1])) }}\nq.cold = #q.op > 50\nfunction OP(k, v) q[k] = v end\nreturn pcall(F[1], hops, q)\n"
    )
}

fn generated_tail_scripts() -> Vec<(&'static str, String)> {
    vec![
        ("cold_const_200_tail", cold_field_write_tail(200, "")),
        ("cold_set_28_tail", cold_field_write_tail(28, "n + ")),
        ("cold_set_70_tail", cold_field_write_tail(70, "n + ")),
        ("cold_idx_60_tail", cold_index_write_tail(60)),
        ("cold_table_insert_60_tail", cold_table_insert_tail(60)),
        ("large_to_small_handoff", large_to_small_handoff_script(115)),
        (
            "tostring_multi_tables",
            "local T = {}\nfor i = 1, 3 do\n  T[i] = setmetatable({}, { __tostring = function(x) return tostring(T[i % 3 + 1], {}, {}, i, x, x) end })\nend\nreturn pcall(tostring, T[1])\n".to_owned(),
        ),
    ]
}

#[test]
fn hosted_small_call_depth_and_nested_coroutine_stack_safety() {
    let mut all_scripts: Vec<(&'static str, String)> = STACK_SAFETY_SCRIPTS
        .iter()
        .map(|(name, text)| (*name, (*text).to_owned()))
        .collect();
    all_scripts.extend(generated_tail_scripts());

    let translate = |loads_more: bool| {
        let host = Host {
            loads_more,
            gives: [
                ("HostCall".to_owned(), Given::Function),
                ("HostCall5".to_owned(), Given::Function),
                ("HostErr".to_owned(), Given::Function),
            ]
            .into_iter()
            .collect(),
            ..Host::default()
        };
        let entries: Vec<Entry> = all_scripts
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
    for (name, text) in &all_scripts {
        let path = folder.join("src/scripts").join(format!("{name}.lua"));
        if std::fs::read_to_string(&path).ok().as_deref() != Some(text.as_str()) {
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

const MIXED_PROFILE_RUNNER: &str = r#"
#![forbid(unsafe_code)]

mod closed_prog;
mod open_prog;

use luagee_aot_rt::host as engine;

const HASH: [u64; 2] = [0x1234_5678_9abc_def0, 0xfedc_ba98_7654_3210];

fn run_one(
    program: &'static luagee_aot_rt::rt::Program,
    name: &'static str,
    src: &'static str,
    args: &[i64],
    call_depth: u32,
    budget: u64,
    label: &str,
) {
    let limits = engine::Limits::DEFAULT
        .with_call_depth(call_depth)
        .with_fuel_per_call(budget)
        .with_fuel_per_tick(budget);
    let mut lua = engine::Lua::open(program, limits, engine::Keys { hash: HASH, random: 0 });
    let chunk = lua.load(name, src.as_bytes()).expect("load chunk");
    let lua_args: Vec<engine::Value> = args
        .iter()
        .copied()
        .map(|n| engine::Value::Number(n as f64))
        .collect();
    let (res, _spent) =
        lua.call_with_budget(chunk, &lua_args, budget, engine::Limit::FuelPerCall, false);
    match res {
        Ok(values) => {
            assert!(values.len() >= 2, "{label}: expected (ok, msg), got {values:?}");
            assert_eq!(values[0], engine::Value::Boolean(false), "{label}: expected pcall false");
            let msg = lua
                .bytes(values[1])
                .map(|b| String::from_utf8_lossy(b).into_owned())
                .unwrap_or_else(|| format!("{:?}", values[1]));
            assert!(
                msg.contains("stack overflow"),
                "{label}: expected stack overflow, got {msg:?}"
            );
        }
        Err(other) => panic!("{label}: expected caught stack overflow, got {other:?}"),
    }
}

fn main() {
    let cases: [(&'static str, &'static str); 6] = [
        ("cold_const_200_tail", include_str!("scripts/cold_const_200_tail.lua")),
        ("cold_set_28_tail", include_str!("scripts/cold_set_28_tail.lua")),
        ("cold_set_70_tail", include_str!("scripts/cold_set_70_tail.lua")),
        ("cold_idx_60_tail", include_str!("scripts/cold_idx_60_tail.lua")),
        ("cold_table_insert_60_tail", include_str!("scripts/cold_table_insert_60_tail.lua")),
        ("tostring_multi_tables", include_str!("scripts/tostring_multi_tables.lua")),
    ];
    let handoff = (
        "large_to_small_handoff",
        include_str!("scripts/large_to_small_handoff.lua"),
    );
    let small_case = cases[5];

    // Under [profile.dev.package."*"] opt-level = 3 with an unoptimized host crate (opt-level = 0),
    // every cold-branch tail loop (including 60-table.insert guarded by real-stack headroom charge
    // adjustment) must catch stack overflow cleanly on stack_size(&limits) threads across small and
    // default call depths in both closed and open modes.
    for (depth, budget) in [
        (60_u32, 500_000_u64),
        (200, 2_000_000),
        (1_000, 5_000_000),
        (10_000, 60_000_000),
    ] {
        let limits = engine::Limits::DEFAULT.with_call_depth(depth);
        let full_stack = engine::stack_size(&limits);
        std::thread::Builder::new()
            .stack_size(full_stack)
            .spawn(move || {
                for (name, src) in cases {
                    run_one(
                        &closed_prog::PROGRAM,
                        name,
                        src,
                        &[],
                        depth,
                        budget,
                        &format!("{name}@{depth}/closed"),
                    );
                    run_one(
                        &open_prog::PROGRAM,
                        name,
                        src,
                        &[],
                        depth,
                        budget,
                        &format!("{name}@{depth}/open"),
                    );
                }
            })
            .expect("spawn mixed-profile thread")
            .join()
            .expect("join mixed-profile thread");

        // Small-body functions (below the real-stack headroom adjustment threshold) also retain
        // >25% native stack headroom under mixed-profile builds.
        let margin_stack = full_stack * 3 / 4;
        std::thread::Builder::new()
            .stack_size(margin_stack)
            .spawn(move || {
                let (name, src) = small_case;
                run_one(
                    &closed_prog::PROGRAM,
                    name,
                    src,
                    &[],
                    depth,
                    budget,
                    &format!("{name}@{depth}@75%/closed"),
                );
                run_one(
                    &open_prog::PROGRAM,
                    name,
                    src,
                    &[],
                    depth,
                    budget,
                    &format!("{name}@{depth}@75%/open"),
                );
            })
            .expect("spawn mixed-profile margin thread")
            .join()
            .expect("join mixed-profile margin thread");
    }

    // Large-to-small handoff at call_depth = 200 across the critical mixed-profile hop window
    // (3,250..=4,000, plus 5,750) must inherit the adjusted native charge and catch stack overflow
    // cleanly without aborting.
    let limits_200 = engine::Limits::DEFAULT.with_call_depth(200);
    std::thread::Builder::new()
        .stack_size(engine::stack_size(&limits_200))
        .spawn(move || {
            let (name, src) = handoff;
            for hops in [3_250_i64, 3_500, 3_750, 4_000, 5_750] {
                run_one(
                    &closed_prog::PROGRAM,
                    name,
                    src,
                    &[hops],
                    200,
                    2_000_000,
                    &format!("{name}({hops})@200/closed"),
                );
                run_one(
                    &open_prog::PROGRAM,
                    name,
                    src,
                    &[hops],
                    200,
                    2_000_000,
                    &format!("{name}({hops})@200/open"),
                );
            }
        })
        .expect("spawn mixed-profile handoff thread")
        .join()
        .expect("join mixed-profile handoff thread");

    println!("MIXED_PROFILE_OK");
}
"#;

#[test]
fn hosted_mixed_profile_optimized_deps_stack_safety() {
    let cases = generated_tail_scripts();
    let translate = |loads_more: bool| {
        let host = Host {
            loads_more,
            ..Host::default()
        };
        let entries: Vec<Entry> = cases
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
            .unwrap_or_else(|e| panic!("mixed-profile scripts failed to compile: {e:#?}"))
            .text
    };

    let folder = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("aot")
        .join("host_mixed_profile");
    let own = Path::new(env!("CARGO_MANIFEST_DIR"));
    std::fs::create_dir_all(folder.join("src/scripts")).expect("create mixed-profile dir");
    for (name, text) in &cases {
        let path = folder.join("src/scripts").join(format!("{name}.lua"));
        if std::fs::read_to_string(&path).ok().as_deref() != Some(text.as_str()) {
            std::fs::write(&path, text).expect("write script");
        }
    }
    for (file, content) in [
        ("src/closed_prog.rs", translate(false)),
        ("src/open_prog.rs", translate(true)),
        ("src/main.rs", MIXED_PROFILE_RUNNER.to_owned()),
    ] {
        let path = folder.join(file);
        if std::fs::read_to_string(&path).ok().as_deref() != Some(content.as_str()) {
            std::fs::write(&path, content).expect("write generated source");
        }
    }
    let manifest = format!(
        "[package]\nname = \"host-mixed-profile\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n\
         [workspace]\n\n\
         [dependencies]\n\
         luagee_aot_rt = {{ path = {:?}, default-features = false, features = [\"fuel\", \"open\"] }}\n\n\
         [profile.dev]\nopt-level = 0\ndebug = false\n\n\
         [profile.dev.package.\"*\"]\nopt-level = 3\n",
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
        .arg(folder.with_file_name("target_host_mixed_profile"))
        .output()
        .expect("run mixed-profile hosted stack safety binary");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains("MIXED_PROFILE_OK"),
        "mixed-profile hosted stack safety failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

const SEND_SCOPED_CALLBACK_SCRIPT: &str = "\
local function big(t, n)
  t.k0 = (t.k0 or 0) + n t.k1 = (t.k1 or 1) + n t.k2 = (t.k2 or 2) + n
  t.k3 = (t.k3 or 3) + n t.k4 = (t.k4 or 4) + n t.k5 = (t.k5 or 5) + n
  t.k6 = (t.k6 or 6) + n t.k7 = (t.k7 or 7) + n t.k8 = (t.k8 or 8) + n
  t.k9 = (t.k9 or 9) + n t.k10 = (t.k10 or 10) + n t.k11 = (t.k11 or 11) + n
  t.k12 = (t.k12 or 12) + n t.k13 = (t.k13 or 13) + n t.k14 = (t.k14 or 14) + n
  t.k15 = (t.k15 or 15) + n t.k16 = (t.k16 or 16) + n t.k17 = (t.k17 or 17) + n
  t.k18 = (t.k18 or 18) + n t.k19 = (t.k19 or 19) + n t.k20 = (t.k20 or 20) + n
  t.k21 = (t.k21 or 21) + n t.k22 = (t.k22 or 22) + n t.k23 = (t.k23 or 23) + n
  t.k24 = (t.k24 or 24) + n t.k25 = (t.k25 or 25) + n t.k26 = (t.k26 or 26) + n
  t.k27 = (t.k27 or 27) + n t.k28 = (t.k28 or 28) + n t.k29 = (t.k29 or 29) + n
  return t.k3
end
local function small(n) return n + 1 end
local ok_big, v_big = pcall(Obs, function() return big({}, 1) end)
local ok_small, v_small = pcall(Obs, function() return small(1) end)
local function deep(n)
  if n == 0 then return Obs(function() return big({}, 1) end) end
  return 1 + deep(n - 1)
end
local ok_deep, v_deep = pcall(deep, 100)
local after_outer = big({}, 2)
return ok_big and ok_small and ok_deep,
  tostring(v_big) .. \"|\" .. tostring(v_small) .. \"|\" .. tostring(v_deep) .. \"|\" .. tostring(after_outer)
";

const SEND_SCOPED_CALLBACK_RUNNER: &str = r#"
#![forbid(unsafe_code)]

mod closed_prog;
mod open_prog;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use luagee_aot_rt::host as engine;

const HASH: [u64; 2] = [0x1234_5678_9abc_def0, 0xfedc_ba98_7654_3210];
static USE_SCOPED: AtomicBool = AtomicBool::new(false);

fn run_one(
    program: &'static luagee_aot_rt::rt::Program,
    src: &'static str,
    limits: engine::Limits,
    worker_stack: usize,
    label: &str,
) -> u64 {
    let mut lua = engine::Lua::open(program, limits, engine::Keys { hash: HASH, random: 0 });
    let obs: engine::HostFunction = Arc::new(move |vm, args| {
        let f = vm.arg(args, 0);
        let out = if USE_SCOPED.load(Ordering::Relaxed) {
            std::thread::scope(|s| {
                std::thread::Builder::new()
                    .stack_size(worker_stack)
                    .spawn_scoped(s, || vm.call(f, &[]))
                    .expect("spawn scoped worker")
                    .join()
                    .expect("join scoped worker")
            })?
        } else {
            vm.call(f, &[])?
        };
        vm.results(&out)
    });
    let obs = lua.function("Obs", obs).expect("host function");
    lua.set_global("Obs", obs).expect("set global");
    let chunk = lua.load("scoped", src.as_bytes()).expect("load chunk");
    let (res, spent) = lua.call_with_budget(
        chunk,
        &[],
        limits.fuel_per_call,
        engine::Limit::FuelPerCall,
        false,
    );
    let values = res.unwrap_or_else(|e| panic!("{label}: unexpected error {e}"));
    assert_eq!(
        values.first().copied(),
        Some(engine::Value::Boolean(true)),
        "{label}: expected all pcall checks to succeed, got {values:?}"
    );
    let summary = lua
        .bytes(values[1])
        .map(|b| String::from_utf8_lossy(b).into_owned())
        .expect("summary string");
    assert_eq!(summary, "4|2|104|5", "{label}: unexpected summary");
    spent
}

fn main() {
    let src = include_str!("scripts/scoped.lua");
    let limits = engine::Limits::DEFAULT
        .with_call_depth(200)
        .with_fuel_per_call(2_000_000)
        .with_fuel_per_tick(2_000_000);
    let outer_stack = engine::stack_size(&limits);

    for (name, program) in [
        ("closed", &closed_prog::PROGRAM),
        ("open", &open_prog::PROGRAM),
    ] {
        // Baseline on the same thread.
        USE_SCOPED.store(false, Ordering::Relaxed);
        let same_fuel = std::thread::Builder::new()
            .stack_size(outer_stack)
            .spawn(move || run_one(program, src, limits, outer_stack, &format!("{name}/same")))
            .expect("spawn outer")
            .join()
            .expect("join outer");

        // Scoped worker thread callbacks across both full stack_size and 64 MiB worker stacks,
        // with sibling threads alive so worker stacks span varied addresses relative to the caller.
        USE_SCOPED.store(true, Ordering::Relaxed);
        let barrier = Arc::new(std::sync::Barrier::new(5));
        let holders: Vec<_> = (0..4)
            .map(|_| {
                let b = Arc::clone(&barrier);
                std::thread::Builder::new()
                    .stack_size(outer_stack)
                    .spawn(move || {
                        b.wait();
                        b.wait();
                    })
                    .expect("spawn sibling")
            })
            .collect();
        barrier.wait();
        for (idx, worker_stack) in [outer_stack, 64 << 20, outer_stack].into_iter().enumerate() {
            let scoped_fuel = std::thread::Builder::new()
                .stack_size(outer_stack)
                .spawn(move || {
                    run_one(
                        program,
                        src,
                        limits,
                        worker_stack,
                        &format!("{name}/scoped_{idx}"),
                    )
                })
                .expect("spawn outer")
                .join()
                .expect("join outer");
            assert_eq!(
                scoped_fuel, same_fuel,
                "{name}/scoped_{idx}: fuel must match same-thread execution"
            );
        }
        barrier.wait();
        for h in holders {
            h.join().expect("join sibling");
        }
    }

    println!("SEND_SCOPED_CALLBACK_OK");
}
"#;

#[test]
fn hosted_send_scoped_thread_callback_avoids_false_stack_overflow() {
    let translate = |loads_more: bool| {
        let host = Host {
            loads_more,
            gives: [("Obs".to_owned(), Given::Function)].into_iter().collect(),
            ..Host::default()
        };
        let entries = [Entry {
            source: Source {
                name: b"@scoped".to_vec(),
                text: SEND_SCOPED_CALLBACK_SCRIPT.as_bytes().to_vec(),
            },
            own_globals: false,
        }];
        let options = Options {
            fuel: true,
            closed: !loads_more,
            open: loads_more,
            ..Options::default()
        };
        compile_hosted(&host, None, &entries, &mut Folders::default(), &options)
            .unwrap_or_else(|e| panic!("scoped callback script failed to compile: {e:#?}"))
            .text
    };

    let folder = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("aot")
        .join("host_send_scoped_callback");
    let own = Path::new(env!("CARGO_MANIFEST_DIR"));
    std::fs::create_dir_all(folder.join("src/scripts")).expect("create scoped callback dir");
    let script_path = folder.join("src/scripts/scoped.lua");
    if std::fs::read_to_string(&script_path).ok().as_deref() != Some(SEND_SCOPED_CALLBACK_SCRIPT) {
        std::fs::write(&script_path, SEND_SCOPED_CALLBACK_SCRIPT).expect("write script");
    }
    for (file, content) in [
        ("src/closed_prog.rs", translate(false)),
        ("src/open_prog.rs", translate(true)),
        ("src/main.rs", SEND_SCOPED_CALLBACK_RUNNER.to_owned()),
    ] {
        let path = folder.join(file);
        if std::fs::read_to_string(&path).ok().as_deref() != Some(content.as_str()) {
            std::fs::write(&path, content).expect("write generated source");
        }
    }
    let manifest = format!(
        "[package]\nname = \"host-send-scoped-callback\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n\
         [workspace]\n\n\
         [dependencies]\n\
         luagee_aot_rt = {{ path = {:?}, default-features = false, features = [\"fuel\", \"open\", \"send\"] }}\n\n\
         [profile.dev]\nopt-level = 0\ndebug = false\n",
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
        .arg(folder.with_file_name("target_host_send_scoped_callback"))
        .output()
        .expect("run send scoped callback binary");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains("SEND_SCOPED_CALLBACK_OK"),
        "send scoped callback test failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

const STRING_REQUIRE_MAIN: &str = r#"
function LoadMod(k)
    local m = require("mod_" .. string.format("%d", k))
    local label = string.lower(m.tag):sub(1, 3) .. ("!"):rep(k)
    return m.value + k, label, label:custom()
end
"#;

const STRING_REQUIRE_MOD_1: &str = "return { tag = 'ALPHA', value = 10 }\n";
const STRING_REQUIRE_MOD_2: &str = "return { tag = 'BETA', value = 20 }\n";

const STRING_REQUIRE_RUNNER: &str = r#"
#![forbid(unsafe_code)]

mod closed_prog;

use std::borrow::Cow;
use std::sync::Arc;

const MAIN_SRC: &str = include_str!("scripts/main.lua");
const MOD_1_SRC: &[u8] = include_bytes!("scripts/mod_1.lua");
const MOD_2_SRC: &[u8] = include_bytes!("scripts/mod_2.lua");
const HASH: [u64; 2] = [0x1111_2222_3333_4444, 0x5555_6666_7777_8888];

struct ModLoader;

impl luagee::Loader for ModLoader {
    fn load(&mut self, name: &luagee::ModuleName) -> Option<Vec<u8>> {
        match name.to_string().as_str() {
            "mod_1" => Some(MOD_1_SRC.to_vec()),
            "mod_2" => Some(MOD_2_SRC.to_vec()),
            _ => None,
        }
    }

    fn load_source(&mut self, name: &luagee::ModuleName) -> Option<luagee::ModuleSource<'static>> {
        match name.to_string().as_str() {
            "mod_1" => Some(luagee::ModuleSource::Source(Cow::Borrowed(MOD_1_SRC))),
            "mod_2" => Some(luagee::ModuleSource::Source(Cow::Borrowed(MOD_2_SRC))),
            _ => None,
        }
    }
}

macro_rules! run_string_require {
    ($engine:path, $lua:expr) => {{
        use $engine as engine;
        let mut lua = $lua;
        let custom_fn: engine::HostFunction = Arc::new(|vm, args| {
            let s = vm.check_string(args, 0)?;
            let mut bytes = b"cust:".to_vec();
            bytes.extend_from_slice(vm.bytes(engine::Value::String(s)).unwrap_or_default());
            let out = vm.new_string(&bytes)?;
            vm.results(&[out])
        });
        let custom_val = lua.function("custom", custom_fn).expect("custom fn");
        let string_lib = match lua.global("string").expect("string") {
            engine::Value::Table(t) => t,
            other => panic!("expected string table, got {other:?}"),
        };
        lua.vm()
            .raw_set_field(string_lib, b"custom", custom_val)
            .expect("declared string.custom write");

        let chunk = lua.load("main", MAIN_SRC.as_bytes()).expect("load main");
        lua.call(chunk, &[]).expect("init main");
        let load_mod = lua.global("LoadMod").expect("LoadMod");

        let mut results = Vec::new();
        for k in [1.0, 2.0] {
            lua.begin_tick();
            let before = lua.tick_fuel_left();
            let out = lua
                .call(load_mod, &[engine::Value::Number(k)])
                .expect("call LoadMod");
            let spent = before - lua.tick_fuel_left();
            let num = match out[0] {
                engine::Value::Number(n) => n as i64,
                other => panic!("expected number, got {other:?}"),
            };
            let label = String::from_utf8_lossy(lua.bytes(out[1]).unwrap_or_default()).into_owned();
            let cust = String::from_utf8_lossy(lua.bytes(out[2]).unwrap_or_default()).into_owned();
            results.push((num, label, cust, spent));
        }
        (lua, results)
    }};
}

fn main() {
    let i_limits = luagee::Limits::DEFAULT
        .with_fuel_per_call(50_000)
        .with_fuel_per_tick(50_000);
    let mut interp = luagee::Lua::new(
        i_limits,
        luagee::Keys {
            hash: HASH,
            random: 0,
        },
    )
    .expect("interp");
    interp.set_loader(ModLoader);
    let (_, interp_out) = run_string_require!(luagee, interp);
    assert_eq!(
        interp_out
            .iter()
            .map(|(n, l, c, _)| (*n, l.as_str(), c.as_str()))
            .collect::<Vec<_>>(),
        vec![
            (11, "alp!", "cust:alp!"),
            (22, "bet!!", "cust:bet!!"),
        ]
    );

    let a_limits = luagee_aot_rt::host::Limits::DEFAULT
        .with_fuel_per_call(50_000)
        .with_fuel_per_tick(50_000);
    let stack = luagee_aot_rt::host::stack_size(&a_limits);
    let aot_out = std::thread::Builder::new()
        .stack_size(stack)
        .spawn(move || {
            let lua = luagee_aot_rt::host::Lua::open(
                &closed_prog::PROGRAM,
                a_limits,
                luagee_aot_rt::host::Keys {
                    hash: HASH,
                    random: 0,
                },
            );
            let (mut lua, out) = run_string_require!(luagee_aot_rt::host, lua);

            // Undeclared writes to `string` or `STRING_META` fail cleanly when `changes_strings: false`.
            let string_lib = match lua.global("string").expect("string") {
                luagee_aot_rt::host::Value::Table(t) => t,
                other => panic!("expected string table, got {other:?}"),
            };
            let s = lua.string(b"abc").expect("sample");
            let string_meta = lua.vm().get_metatable(s).expect("string metatable");
            let extra = lua.vm().new_table().expect("extra");
            let dummy = lua
                .function("dummy", Arc::new(|_, _| Ok(0)))
                .expect("dummy");
            assert!(
                lua.vm()
                    .raw_set_field(string_lib, b"upper", dummy)
                    .is_err(),
                "undeclared string.upper write must fail"
            );
            assert!(
                lua.vm()
                    .raw_set_field(string_meta, b"__index", luagee_aot_rt::host::Value::Table(extra))
                    .is_err(),
                "string metatable write must fail"
            );
            assert!(
                lua.vm().set_metatable(string_lib, Some(extra)).is_err(),
                "set_metatable on string library must fail"
            );
            out
        })
        .expect("spawn")
        .join()
        .expect("join");

    assert_eq!(aot_out, interp_out, "closed AOT diverged from interpreter");
    println!("STRING_REQUIRE_OK");
}
"#;

#[test]
fn hosted_closed_string_require_compiles_and_matches_interpreter() {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("aot")
        .join("host_string_require");
    let scripts_dir = folder.join("src/scripts");
    let own = Path::new(env!("CARGO_MANIFEST_DIR"));
    std::fs::create_dir_all(&scripts_dir).expect("create host string require dir");
    for (file, content) in [
        ("src/scripts/main.lua", STRING_REQUIRE_MAIN),
        ("src/scripts/mod_1.lua", STRING_REQUIRE_MOD_1),
        ("src/scripts/mod_2.lua", STRING_REQUIRE_MOD_2),
        ("src/main.rs", STRING_REQUIRE_RUNNER),
    ] {
        let path = folder.join(file);
        if std::fs::read_to_string(&path).ok().as_deref() != Some(content) {
            std::fs::write(&path, content).expect("write test source");
        }
    }

    let entry = Entry {
        source: Source {
            name: b"@main".to_vec(),
            text: STRING_REQUIRE_MAIN.as_bytes().to_vec(),
        },
        own_globals: false,
    };
    let options = Options {
        fuel: true,
        closed: true,
        open: false,
        ..Options::default()
    };

    // With default `changes_strings: false`, `require("mod_" .. string.format("%d", k))` compiles cleanly.
    let default_host = Host {
        gives: vec![("string.custom".to_owned(), Given::Function)],
        takes: vec!["LoadMod".to_owned()],
        ..Host::default()
    };
    assert!(!default_host.changes_strings);
    let compiled = compile_hosted(
        &default_host,
        None,
        std::slice::from_ref(&entry),
        &mut Folders(vec![scripts_dir.clone()]),
        &options,
    )
    .unwrap_or_else(|errors| {
        panic!("hosted closed string.format require should compile cleanly: {errors:#?}")
    });

    // With `changes_strings: true`, the same `string.format` call is no longer constant-folded and is refused.
    let mutating_host = Host {
        changes_strings: true,
        ..default_host
    };
    let refused = compile_hosted(
        &mutating_host,
        None,
        &[entry],
        &mut Folders(vec![scripts_dir]),
        &options,
    )
    .expect_err("changes_strings: true should refuse non-constant require");
    assert!(
        refused
            .iter()
            .any(|e| e.to_string().contains("require of a module")),
        "unexpected refusal diagnostics: {refused:#?}"
    );

    let prog_path = folder.join("src/closed_prog.rs");
    if std::fs::read_to_string(&prog_path).ok().as_deref() != Some(compiled.text.as_str()) {
        std::fs::write(&prog_path, &compiled.text).expect("write generated program");
    }
    let manifest = format!(
        "[package]\nname = \"host-string-require\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n\
         [workspace]\n\n\
         [dependencies]\n\
         luagee = {{ path = {:?}, default-features = false }}\n\
         luagee_aot_rt = {{ path = {:?}, default-features = false, features = [\"fuel\"] }}\n\n\
         [profile.dev]\nopt-level = 1\ndebug = false\n",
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
        .arg(folder.with_file_name("target_host_string_require"))
        .output()
        .expect("run host string require binary");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains("STRING_REQUIRE_OK"),
        "host string require test failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

const OWN_GLOBALS_SANDBOX_SCRIPT: &str = r#"
count = 0
local step = 1
function Bump(n)
  local delta = step
  if n == 2 then
    delta = 2
  elseif n == 5 then
    delta = 5
  end
  count = count + delta
  return count
end
"#;

const OWN_GLOBALS_BOT_SCRIPT: &str = r#"
ticks = 0
local total = 0
function Think(n)
  ticks = ticks + 1
  local acc = 0
  for i = 1, n do
    acc = acc + math.floor(i * 3 / 2) + BONUS
  end
  total = total + acc
  return ticks, total
end
"#;

const OWN_GLOBALS_PARITY_RUNNER: &str = r##"
mod open_prog;

const HASH: [u64; 2] = [0x1111_2222_3333_4444, 0x5555_6666_7777_8888];

const SANDBOX_SRC: &str = include_str!("scripts/sandbox.lua");
const BOT_SRC: &str = include_str!("scripts/bot.lua");

#[derive(Debug, PartialEq)]
struct RunRecord {
    plain_ok: Vec<(i64, u64)>,
    sandbox_ok: Vec<(i64, i64, u64)>,
    host_mut_err: (bool, u64),
    meta_mut_err: (bool, u64),
    dynamic_mut_err: (bool, u64),
    bare_on_g_reader_err: (bool, u64),
}

macro_rules! run_own_globals_parity {
    ($engine:path, $lua:ident, $check_explain:expr) => {{
        use $engine as engine;
        $lua.set_global("BONUS", engine::Value::Number(7.0)).expect("BONUS");

        let call_metered = |lua: &mut engine::Lua, f: engine::Value, args: &[engine::Value]| {
            lua.begin_tick();
            let before = lua.tick_fuel_left();
            let res = lua.call(f, args);
            let spent = before - lua.tick_fuel_left();
            (res, spent)
        };

        // 1. Plain `env = vm.new_table()` (no metatable) on SANDBOX.
        let mut plain_ok = Vec::new();
        let plain_chunk = $lua.load("sandbox", SANDBOX_SRC.as_bytes()).expect("load sandbox");
        let plain_env = $lua.vm().new_table().expect("plain env");
        $lua.pin(engine::Value::Table(plain_env)).expect("pin");
        $lua.set_env(plain_chunk, plain_env).expect("set_env");
        let (res, spent) = call_metered(&mut $lua, plain_chunk, &[]);
        res.expect("run sandbox");
        plain_ok.push((0, spent));
        let bump = $lua.vm().raw_get_field(plain_env, b"Bump").expect("Bump");
        for arg in [Some(2.0), None, Some(5.0)] {
            let args: Vec<engine::Value> = arg.into_iter().map(engine::Value::Number).collect();
            let (res, spent) = call_metered(&mut $lua, bump, &args);
            let val = match res.expect("Bump")[0] {
                engine::Value::Number(n) => n as i64,
                other => panic!("expected number, got {other:?}"),
            };
            plain_ok.push((val, spent));
        }
        $check_explain(&mut $lua, true, "plain own_globals set_env");

        // 2. `{ __index = _G }` metatable sandbox pattern across two instances.
        let mut sandbox_ok = Vec::new();
        let make_bot = |lua: &mut engine::Lua| {
            let chunk = lua.load("bot", BOT_SRC.as_bytes()).expect("load bot");
            let env = lua.vm().new_table().expect("env");
            let meta = lua.vm().new_table().expect("meta");
            let globals = lua.globals();
            lua.vm().raw_set_field(meta, b"__index", engine::Value::Table(globals)).expect("__index");
            lua.vm().set_metatable(env, Some(meta)).expect("set_metatable");
            lua.pin(engine::Value::Table(env)).expect("pin");
            lua.set_env(chunk, env).expect("set_env");
            let (res, spent) = call_metered(lua, chunk, &[]);
            res.expect("run bot");
            (env, spent)
        };
        let (bot1, init1) = make_bot(&mut $lua);
        let (bot2, init2) = make_bot(&mut $lua);
        sandbox_ok.push((0, 0, init1));
        sandbox_ok.push((0, 0, init2));
        let think1 = $lua.vm().raw_get_field(bot1, b"Think").expect("Think1");
        let think2 = $lua.vm().raw_get_field(bot2, b"Think").expect("Think2");
        for (f, n) in [(think1, 10.0), (think1, 20.0), (think2, 5.0)] {
            let (res, spent) = call_metered(&mut $lua, f, &[engine::Value::Number(n)]);
            let out = res.expect("Think");
            let (t, tot) = match (out[0], out[1]) {
                (engine::Value::Number(a), engine::Value::Number(b)) => (a as i64, b as i64),
                other => panic!("expected 2 numbers, got {other:?}"),
            };
            sandbox_ok.push((t, tot, spent));
        }
        $check_explain(&mut $lua, true, "index-G own_globals Think loop");

        // 3. Host mutates adopted `env.ticks` to string -> deopt + exact fuel/error parity.
        let bad = $lua.string(b"bad").expect("bad");
        $lua.vm().raw_set_field(bot1, b"ticks", bad).expect("mutate ticks");
        $check_explain(&mut $lua, false, "host mutation of adopted env.ticks");
        let (res, spent) = call_metered(&mut $lua, think1, &[engine::Value::Number(3.0)]);
        let host_mut_err = (res.is_err(), spent);

        // 4. Host mutates adopted `meta.__index` to empty table -> deopt + exact fuel/error parity.
        let meta2 = $lua.vm().get_metatable(engine::Value::Table(bot2)).expect("meta2");
        let empty = $lua.vm().new_table().expect("empty");
        $lua.vm().raw_set_field(meta2, b"__index", engine::Value::Table(empty)).expect("swap __index");
        $check_explain(&mut $lua, false, "host mutation of adopted fallback.__index");
        let (res, spent) = call_metered(&mut $lua, think2, &[engine::Value::Number(3.0)]);
        let meta_mut_err = (res.is_err(), spent);

        // 5. Dynamic `loadstring` mutates adopted `plain_env.count` -> deopt + exact fuel/error parity.
        let mutator = $lua.load("mutator", b"local e = ... e.count = 'oops'").expect("load mutator");
        let (res, _) = call_metered(&mut $lua, mutator, &[engine::Value::Table(plain_env)]);
        res.expect("run mutator");
        $check_explain(&mut $lua, false, "dynamic mutation of adopted plain_env.count");
        let (res, spent) = call_metered(&mut $lua, bump, &[engine::Value::Number(1.0)]);
        let dynamic_mut_err = (res.is_err(), spent);

        // 6. Bare `new_table()` on `bot` (which reads `_G.math` & `_G.BONUS`) -> deopt + exact fuel/error parity.
        let bare_chunk = $lua.load("bot", BOT_SRC.as_bytes()).expect("load bot");
        let bare_env = $lua.vm().new_table().expect("bare env");
        $lua.pin(engine::Value::Table(bare_env)).expect("pin");
        $lua.set_env(bare_chunk, bare_env).expect("set_env");
        let (res, _) = call_metered(&mut $lua, bare_chunk, &[]);
        res.expect("run bare bot");
        let bare_think = $lua.vm().raw_get_field(bare_env, b"Think").expect("bare Think");
        let (res, spent) = call_metered(&mut $lua, bare_think, &[engine::Value::Number(2.0)]);
        let bare_on_g_reader_err = (res.is_err(), spent);

        RunRecord {
            plain_ok,
            sandbox_ok,
            host_mut_err,
            meta_mut_err,
            dynamic_mut_err,
            bare_on_g_reader_err,
        }
    }};
}

fn main() {
    let i_limits = luagee::Limits::DEFAULT
        .with_fuel_per_call(500_000)
        .with_fuel_per_tick(500_000);
    let mut interp = luagee::Lua::new(
        i_limits,
        luagee::Keys { hash: HASH, random: 0 },
    )
    .expect("interp");
    let interp_rec = run_own_globals_parity!(luagee, interp, |_lua: &mut luagee::Lua, _empty: bool, _label: &str| {});

    let a_limits = luagee_aot_rt::host::Limits::DEFAULT
        .with_fuel_per_call(500_000)
        .with_fuel_per_tick(500_000);
    let stack = luagee_aot_rt::host::stack_size(&a_limits);
    let aot_rec = std::thread::Builder::new()
        .stack_size(stack)
        .spawn(move || {
            let mut lua = luagee_aot_rt::host::Lua::open(
                &open_prog::PROGRAM,
                a_limits,
                luagee_aot_rt::host::Keys { hash: HASH, random: 0 },
            );
            lua.explain(true);
            run_own_globals_parity!(
                luagee_aot_rt::host,
                lua,
                |lua: &mut luagee_aot_rt::host::Lua, expect_empty: bool, label: &str| {
                    let notes = lua.explained();
                    if expect_empty {
                        assert!(notes.is_empty(), "{label}: unexpected deopt: {notes:?}");
                    } else {
                        assert!(!notes.is_empty(), "{label}: expected deopt, got none");
                    }
                }
            )
        })
        .expect("spawn")
        .join()
        .expect("join");

    assert_eq!(aot_rec, interp_rec, "open AOT own_globals diverged from interpreter");
    println!("OWN_GLOBALS_PARITY_OK");
}
"##;

#[test]
fn hosted_open_own_globals_zero_deopt_and_exact_fuel_parity() {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("aot")
        .join("host_own_globals_parity");
    let own = Path::new(env!("CARGO_MANIFEST_DIR"));
    std::fs::create_dir_all(folder.join("src/scripts")).expect("create own_globals parity dir");
    for (file, content) in [
        ("src/scripts/sandbox.lua", OWN_GLOBALS_SANDBOX_SCRIPT),
        ("src/scripts/bot.lua", OWN_GLOBALS_BOT_SCRIPT),
        ("src/main.rs", OWN_GLOBALS_PARITY_RUNNER),
    ] {
        let path = folder.join(file);
        if std::fs::read_to_string(&path).ok().as_deref() != Some(content) {
            std::fs::write(&path, content).expect("write test source");
        }
    }

    let host = Host {
        loads_more: true,
        gives: vec![("BONUS".to_owned(), Given::Number(7.0))],
        takes: vec!["Bump".to_owned(), "Think".to_owned()],
        ..Host::default()
    };
    let entries = [
        Entry {
            source: Source {
                name: b"@sandbox".to_vec(),
                text: OWN_GLOBALS_SANDBOX_SCRIPT.as_bytes().to_vec(),
            },
            own_globals: true,
        },
        Entry {
            source: Source {
                name: b"@bot".to_vec(),
                text: OWN_GLOBALS_BOT_SCRIPT.as_bytes().to_vec(),
            },
            own_globals: true,
        },
    ];
    let options = Options {
        fuel: true,
        open: true,
        ..Options::default()
    };
    let compiled = compile_hosted(&host, None, &entries, &mut Folders::default(), &options)
        .unwrap_or_else(|e| panic!("own_globals open program failed to compile: {e:#?}"));
    let prog_path = folder.join("src/open_prog.rs");
    if std::fs::read_to_string(&prog_path).ok().as_deref() != Some(compiled.text.as_str()) {
        std::fs::write(&prog_path, &compiled.text).expect("write open_prog");
    }
    let manifest = format!(
        "[package]\nname = \"host-own-globals-parity\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n\
         [workspace]\n\n\
         [dependencies]\n\
         luagee = {{ path = {:?}, default-features = false }}\n\
         luagee_aot_rt = {{ path = {:?}, default-features = false, features = [\"open\", \"fuel\"] }}\n\n\
         [profile.dev]\nopt-level = 1\ndebug = false\n",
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
        .arg(folder.with_file_name("target_host_own_globals_parity"))
        .output()
        .expect("run own_globals parity binary");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains("OWN_GLOBALS_PARITY_OK"),
        "host own_globals parity test failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

const HOST_STACK_BUDGET_MAIN: &str = r#"
local deep60 = require("deep60")

function Probe(n)
  return pcall(deep60.rec, n)
end

function Small(n)
  local function step(k)
    if k <= 0 then return 1 end
    return 1 + step(k - 1)
  end
  return pcall(step, n)
end

function RecurseAndCall(n, cb)
  if n <= 0 then
    return cb()
  end
  local a, b, c, d = n + 1, n + 2, n + 3, n + 4
  local r1, r2 = RecurseAndCall(n - 1, cb)
  return r1, r2, a + b + c + d
end

function RecurseToFloorThen(cb)
  local called = false
  local out_ok, out_err
  local function step(n)
    if n <= 0 then
      local ok, err = pcall(step, 48)
      if not ok then
        assert(string.find(tostring(err), "stack overflow"), "expected stack overflow at floor, got: " .. tostring(err))
        called = true
        out_ok, out_err = pcall(cb)
      end
      return 0
    end
    local v1, v2, v3, v4, v5, v6, v7, v8 = n, n+1, n+2, n+3, n+4, n+5, n+6, n+7
    local sub = step(n - 1)
    return sub + v1 + v2 + v3 + v4 + v5 + v6 + v7 + v8
  end
  step(48)
  return called, out_ok, out_err
end

function Ping(x)
  return x + 1
end
"#;

fn deep60_module_source() -> String {
    let mut s = String::from("local M = {}\nfunction M.rec(n)\n");
    for i in 1..=60 {
        s.push_str(&format!("  local v{i} = n + {i}\n"));
    }
    s.push_str("  local box = { v1, v30, v60 }\n");
    s.push_str("  if n <= 0 then\n    return box[1] + box[2] + box[3]\n  end\n");
    s.push_str("  local sub = M.rec(n - 1)\n  return sub + box[1]");
    for i in 2..=60 {
        s.push_str(&format!(" + v{i}"));
    }
    s.push_str("\nend\nreturn M\n");
    s
}

const HOST_STACK_BUDGET_RUNNER: &str = r##"
#![forbid(unsafe_code)]

mod closed_prog;
mod open_prog;

use std::sync::{Arc, Mutex};

const HASH: [u64; 2] = [0x2468_1357_9bdf_ace0, 0x1357_2468_ace0_9bdf];

const MAIN_SRC: &str = include_str!("scripts/main.lua");

fn deep60_dynamic_source() -> String {
    let mut s = String::from("local function rec(n)\n");
    for i in 1..=60 {
        s.push_str(&format!("  local v{i} = n + {i}\n"));
    }
    s.push_str("  if n <= 0 then return v1 + v60 end\n");
    s.push_str("  local r = rec(n - 1)\n  return r");
    for i in 1..=60 {
        s.push_str(&format!(" + v{i}"));
    }
    s.push_str("\nend\nreturn pcall(rec, ...)\n");
    s
}

fn run_budget_check(
    label: &str,
    program: &'static luagee_aot_rt::rt::Program,
    stack_bytes: usize,
    is_open: bool,
) {
    let limits = luagee_aot_rt::host::Limits::DEFAULT
        .with_call_depth(10_000)
        .with_fuel_per_call(125_000_000)
        .with_fuel_per_tick(750_000_000);
    let mut lua = luagee_aot_rt::host::Lua::open(
        program,
        limits,
        luagee_aot_rt::host::Keys {
            hash: HASH,
            random: 0,
        },
    );
    assert_eq!(lua.stack_bytes(), None);
    lua.set_stack_bytes(stack_bytes);
    assert_eq!(lua.stack_bytes(), Some(stack_bytes));

    let main = lua.load("main", MAIN_SRC.as_bytes()).expect("load main");
    lua.call(main, &[]).expect("run main");

    let probe = lua.global("Probe").expect("Probe");
    let small = lua.global("Small").expect("Small");
    let ping = lua.global("Ping").expect("Ping");

    // Moderate depth (> 64 and > 27) succeeds without spurious early overflow.
    let shallow = lua
        .call(probe, &[luagee_aot_rt::host::Value::Number(100.0)])
        .expect("shallow Probe");
    assert_eq!(
        shallow[0],
        luagee_aot_rt::host::Value::Boolean(true),
        "{label}: depth-100 recursion should succeed, got {shallow:?}"
    );

    // Deep 60-local non-tail recursion inside pcall cleanly catches Lua's "stack overflow".
    for attempt in 1..=2 {
        let out = lua
            .call(probe, &[luagee_aot_rt::host::Value::Number(10_000.0)])
            .expect("pcall Probe(10000)");
        assert_eq!(
            out[0],
            luagee_aot_rt::host::Value::Boolean(false),
            "{label} attempt {attempt}: expected pcall false, got {out:?}"
        );
        let msg = String::from_utf8_lossy(lua.bytes(out[1]).unwrap_or_default()).into_owned();
        assert!(
            msg.contains("stack overflow"),
            "{label} attempt {attempt}: expected stack overflow, got {msg:?}"
        );

        // Subsequent calls keep working after catching stack overflow.
        let pong = lua
            .call(ping, &[luagee_aot_rt::host::Value::Number(41.0)])
            .expect("Ping after overflow");
        assert_eq!(pong, vec![luagee_aot_rt::host::Value::Number(42.0)]);
    }

    // Small-body non-tail recursion also never aborts on a tight host stack.
    let small_out = lua
        .call(small, &[luagee_aot_rt::host::Value::Number(20_000.0)])
        .expect("pcall Small(20000)");
    assert_eq!(small_out[0], luagee_aot_rt::host::Value::Boolean(false));
    let small_msg =
        String::from_utf8_lossy(lua.bytes(small_out[1]).unwrap_or_default()).into_owned();
    assert!(
        small_msg.contains("stack overflow"),
        "{label}: expected Small stack overflow, got {small_msg:?}"
    );

    if is_open {
        let dyn_src = deep60_dynamic_source();
        let dyn_fn = lua
            .load("dyn60", dyn_src.as_bytes())
            .expect("load dyn60");
        let dyn_out = lua
            .call(dyn_fn, &[luagee_aot_rt::host::Value::Number(10_000.0)])
            .expect("pcall dyn60");
        assert_eq!(dyn_out[0], luagee_aot_rt::host::Value::Boolean(false));
        let dyn_msg =
            String::from_utf8_lossy(lua.bytes(dyn_out[1]).unwrap_or_default()).into_owned();
        assert!(
            dyn_msg.contains("stack overflow"),
            "{label}: expected dyn60 stack overflow, got {dyn_msg:?}"
        );
    }
}

fn nested_parens_source(depth: usize) -> String {
    let mut s = String::with_capacity(depth * 2 + 16);
    s.push_str("return ");
    for _ in 0..depth {
        s.push('(');
    }
    s.push('1');
    for _ in 0..depth {
        s.push(')');
    }
    s
}

fn eq_chain_source(terms: usize) -> String {
    let mut s = String::with_capacity(terms * 5 + 16);
    s.push_str("local x = 1; return x");
    for _ in 1..terms {
        s.push_str(" == x");
    }
    s
}

#[inline(never)]
fn burn_host_stack<R>(frames_32k: usize, f: impl FnOnce() -> R) -> R {
    if frames_32k == 0 {
        return f();
    }
    let mut buf = [0u8; 32 << 10];
    buf[0] = frames_32k as u8;
    let keep = std::hint::black_box(buf);
    let out = burn_host_stack(frames_32k - 1, f);
    std::hint::black_box(keep[0]);
    out
}

fn run_two_states_one_thread(program: &'static luagee_aot_rt::rt::Program, label: &'static str) {
    let stack_bytes = 16 << 20;
    std::thread::Builder::new()
        .name(format!("two-states-{label}"))
        .stack_size(stack_bytes)
        .spawn(move || {
            let limits = luagee_aot_rt::host::Limits::DEFAULT
                .with_call_depth(10_000)
                .with_fuel_per_call(125_000_000)
                .with_fuel_per_tick(750_000_000);
            let mut state_a = luagee_aot_rt::host::Lua::open(
                program,
                limits,
                luagee_aot_rt::host::Keys {
                    hash: HASH,
                    random: 0,
                },
            );
            let mut state_b = luagee_aot_rt::host::Lua::open(
                program,
                limits,
                luagee_aot_rt::host::Keys {
                    hash: HASH,
                    random: 1,
                },
            );
            // Both states anchor near the top of the 16 MiB thread.
            state_a.set_stack_bytes(stack_bytes);
            state_b.set_stack_bytes(stack_bytes);

            let main_a = state_a.load("main", MAIN_SRC.as_bytes()).expect("load A");
            state_a.call(main_a, &[]).expect("run A");
            let main_b = state_b.load("main", MAIN_SRC.as_bytes()).expect("load B");
            state_b.call(main_b, &[]).expect("run B");
            let probe_b = state_b.global("Probe").expect("Probe B");
            let state_b = Arc::new(Mutex::new(state_b));

            let b_ref = Arc::clone(&state_b);
            let invoke_b = state_a
                .function(
                    "InvokeB",
                    Arc::new(move |vm, _| {
                        let mut b = b_ref.lock().expect("lock B");
                        let out = b
                            .call(probe_b, &[luagee_aot_rt::host::Value::Number(10_000.0)])
                            .expect("B pcall Probe(10000)");
                        assert_eq!(out[0], luagee_aot_rt::host::Value::Boolean(false));
                        let msg = String::from_utf8_lossy(b.bytes(out[1]).unwrap_or_default())
                            .into_owned();
                        assert!(
                            msg.contains("stack overflow"),
                            "State B expected stack overflow, got {msg:?}"
                        );
                        vm.results(&[luagee_aot_rt::host::Value::Boolean(true)])
                    }),
                )
                .expect("InvokeB");
            state_a.pin(invoke_b).expect("pin InvokeB");

            let rec_a = state_a.global("RecurseAndCall").expect("RecurseAndCall");
            for depth in [100.0, 1_000.0, 2_500.0, 5_000.0] {
                state_a.begin_tick();
                match state_a.call(rec_a, &[luagee_aot_rt::host::Value::Number(depth), invoke_b]) {
                    Ok(res) => assert_eq!(res[0], luagee_aot_rt::host::Value::Boolean(true)),
                    Err(luagee_aot_rt::host::Error::Runtime { message, .. }) => {
                        assert!(
                            message.contains("stack overflow"),
                            "{label} depth {depth}: unexpected error {message:?}"
                        );
                    }
                    Err(other) => panic!("{label} depth {depth}: unexpected {other:?}"),
                }
            }
        })
        .expect("spawn two-states")
        .join()
        .expect("two-states thread must not abort");
}

fn run_host_frames_above_lua(program: &'static luagee_aot_rt::rt::Program, label: &'static str) {
    let stack_bytes = 16 << 20;
    std::thread::Builder::new()
        .name(format!("host-frames-{label}"))
        .stack_size(stack_bytes)
        .spawn(move || {
            let limits = luagee_aot_rt::host::Limits::DEFAULT
                .with_call_depth(10_000)
                .with_fuel_per_call(125_000_000)
                .with_fuel_per_tick(750_000_000);
            let mut lua = luagee_aot_rt::host::Lua::open(
                program,
                limits,
                luagee_aot_rt::host::Keys {
                    hash: HASH,
                    random: 0,
                },
            );
            lua.set_stack_bytes(stack_bytes);
            let main = lua.load("main", MAIN_SRC.as_bytes()).expect("load main");
            lua.call(main, &[]).expect("run main");
            let probe = lua.global("Probe").expect("Probe");

            // ~3 MiB of host frames above Lua on a 16 MiB thread.
            burn_host_stack(96, || {
                let out = lua
                    .call(probe, &[luagee_aot_rt::host::Value::Number(10_000.0)])
                    .expect("pcall Probe under 3 MiB host frames");
                assert_eq!(out[0], luagee_aot_rt::host::Value::Boolean(false));
                let msg =
                    String::from_utf8_lossy(lua.bytes(out[1]).unwrap_or_default()).into_owned();
                assert!(
                    msg.contains("stack overflow"),
                    "{label}: expected stack overflow under 3 MiB host frames, got {msg:?}"
                );
            });
        })
        .expect("spawn host-frames")
        .join()
        .expect("host-frames thread must not abort");
}

fn run_loadstring_at_floor(stack_bytes: usize, syntax_depth: u32, nested_depth: usize) {
    std::thread::Builder::new()
        .name(format!("load-floor-{}k-d{syntax_depth}", stack_bytes >> 10))
        .stack_size(stack_bytes)
        .spawn(move || {
            let limits = luagee_aot_rt::host::Limits::DEFAULT
                .with_call_depth(10_000)
                .with_syntax_depth(syntax_depth)
                .with_fuel_per_call(125_000_000)
                .with_fuel_per_tick(750_000_000);
            let mut lua = luagee_aot_rt::host::Lua::open(
                &open_prog::PROGRAM,
                limits,
                luagee_aot_rt::host::Keys {
                    hash: HASH,
                    random: 0,
                },
            );
            lua.set_stack_bytes(stack_bytes);
            let main = lua.load("main", MAIN_SRC.as_bytes()).expect("load main");
            lua.call(main, &[]).expect("run main");

            // Shallow loadstring still succeeds at top level even with large syntax_depth.
            let shallow = lua
                .load("shallow", b"return assert(loadstring('return 42'))()")
                .expect("load shallow");
            assert_eq!(
                lua.call(shallow, &[]).expect("run shallow"),
                vec![luagee_aot_rt::host::Value::Number(42.0)]
            );

            let parens = nested_parens_source(nested_depth);
            let eqs = eq_chain_source(nested_depth.min(2_000));
            let floor_fn = lua
                .global("RecurseToFloorThen")
                .expect("RecurseToFloorThen");

            for (name, src) in [("parens", parens), ("eq_chain", eqs)] {
                lua.begin_tick();
                let src_val = lua.string(src.as_bytes()).expect("src");
                lua.set_global("TargetSrc", src_val).expect("TargetSrc");

                // 1. Direct loadstring at depth 0 never aborts.
                let top_probe = lua
                    .load("top_probe", b"return pcall(loadstring, TargetSrc)")
                    .expect("load top_probe");
                let top_res = lua.call(top_probe, &[]).expect("call top_probe");
                if top_res[0] == luagee_aot_rt::host::Value::Boolean(false) {
                    let msg = String::from_utf8_lossy(lua.bytes(top_res[1]).unwrap_or_default())
                        .into_owned();
                    assert!(
                        msg.contains("stack overflow"),
                        "top {name} unexpected error: {msg:?}"
                    );
                }

                // 2. loadstring right at the pcall stack floor never aborts.
                let cb = lua
                    .load("floor_cb", b"return loadstring(TargetSrc)")
                    .expect("load floor_cb");
                let out = lua.call(floor_fn, &[cb]).expect("call RecurseToFloorThen");
                assert_eq!(
                    out[0],
                    luagee_aot_rt::host::Value::Boolean(true),
                    "floor {name} did not reach stack floor: {out:?}"
                );
                assert_eq!(
                    out[1],
                    luagee_aot_rt::host::Value::Boolean(false),
                    "floor {name} (stack={}KiB, syntax_depth={syntax_depth}) expected pcall false, got {out:?}",
                    stack_bytes >> 10
                );
                let msg =
                    String::from_utf8_lossy(lua.bytes(out[2]).unwrap_or_default()).into_owned();
                assert!(
                    msg.contains("stack overflow"),
                    "floor {name} expected stack overflow, got {msg:?}"
                );
            }
        })
        .expect("spawn loadstring-floor")
        .join()
        .expect("loadstring-floor thread must not abort");
}

fn run_pattern_at_floor() {
    let stack_bytes = 512 << 10;
    std::thread::Builder::new()
        .name("pattern-floor-512k".to_owned())
        .stack_size(stack_bytes)
        .spawn(move || {
            let limits = luagee_aot_rt::host::Limits::DEFAULT
                .with_call_depth(10_000)
                .with_pattern_depth(200)
                .with_fuel_per_call(125_000_000)
                .with_fuel_per_tick(750_000_000);
            let mut lua = luagee_aot_rt::host::Lua::open(
                &open_prog::PROGRAM,
                limits,
                luagee_aot_rt::host::Keys {
                    hash: HASH,
                    random: 0,
                },
            );
            lua.set_stack_bytes(stack_bytes);
            let main = lua.load("main", MAIN_SRC.as_bytes()).expect("load main");
            lua.call(main, &[]).expect("run main");

            // Shallow string.find succeeds on 512 KiB thread.
            let ok_find = lua
                .load("ok_find", b"return string.find('hello world', 'world')")
                .expect("load ok_find");
            assert_eq!(
                lua.call(ok_find, &[]).expect("ok_find"),
                vec![
                    luagee_aot_rt::host::Value::Number(7.0),
                    luagee_aot_rt::host::Value::Number(11.0),
                ]
            );

            // 150-item recursive pattern at depth 0 and at pcall floor (matches linearly in O(N)).
            let pat_cb = lua
                .load(
                    "pat_cb",
                    b"local pat = string.rep('a?', 150)\n\
                      local subj = string.rep('a', 150)\n\
                      return string.find(subj, pat)",
                )
                .expect("load pat_cb");
            let top_pat = lua
                .load("top_pat", b"local cb = ... return pcall(cb)")
                .expect("load top_pat");
            let top_res = lua.call(top_pat, &[pat_cb]).expect("top_pat");
            if top_res[0] == luagee_aot_rt::host::Value::Boolean(false) {
                let msg = String::from_utf8_lossy(lua.bytes(top_res[1]).unwrap_or_default())
                    .into_owned();
                assert!(
                    msg.contains("stack overflow") || msg.contains("pattern too complex"),
                    "top pattern unexpected error: {msg:?}"
                );
            }

            let floor_fn = lua
                .global("RecurseToFloorThen")
                .expect("RecurseToFloorThen");
            let out = lua
                .call(floor_fn, &[pat_cb])
                .expect("floor string.find must not abort");
            assert_eq!(
                out[0],
                luagee_aot_rt::host::Value::Boolean(true),
                "floor pattern did not reach stack floor: {out:?}"
            );
            assert_eq!(
                out[1],
                luagee_aot_rt::host::Value::Boolean(false),
                "floor pattern expected pcall false, got {out:?}"
            );
            let msg =
                String::from_utf8_lossy(lua.bytes(out[2]).unwrap_or_default()).into_owned();
            assert!(
                msg.contains("stack overflow") || msg.contains("pattern too complex"),
                "floor pattern unexpected error: {msg:?}"
            );
        })
        .expect("spawn pattern-floor")
        .join()
        .expect("pattern-floor thread must not abort");
}

fn main() {
    for stack_bytes in [16 << 20, 8 << 20] {
        std::thread::Builder::new()
            .name(format!("host-stack-{}m", stack_bytes >> 20))
            .stack_size(stack_bytes)
            .spawn(move || {
                run_budget_check(
                    &format!("closed@{}MiB", stack_bytes >> 20),
                    &closed_prog::PROGRAM,
                    stack_bytes,
                    false,
                );
                run_budget_check(
                    &format!("open@{}MiB", stack_bytes >> 20),
                    &open_prog::PROGRAM,
                    stack_bytes,
                    true,
                );
            })
            .expect("spawn fixed-stack worker thread")
            .join()
            .expect("fixed-stack worker thread must not abort or panic");
    }

    run_two_states_one_thread(&closed_prog::PROGRAM, "closed");
    run_two_states_one_thread(&open_prog::PROGRAM, "open");
    run_host_frames_above_lua(&closed_prog::PROGRAM, "closed");
    run_host_frames_above_lua(&open_prog::PROGRAM, "open");
    run_loadstring_at_floor(2 << 20, 200, 195);
    run_loadstring_at_floor(16 << 20, 4_000, 3_900);
    run_pattern_at_floor();

    println!("HOST_STACK_BUDGET_OK");
}
"##;

#[test]
fn hosted_fixed_stack_budget_catches_deep_60_local_recursion_without_abort() {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("aot")
        .join("host_stack_budget");
    let scripts_dir = folder.join("src/scripts");
    let own = Path::new(env!("CARGO_MANIFEST_DIR"));
    std::fs::create_dir_all(&scripts_dir).expect("create host stack budget dir");
    let deep60_src = deep60_module_source();
    for (file, content) in [
        ("src/scripts/main.lua", HOST_STACK_BUDGET_MAIN),
        ("src/scripts/deep60.lua", deep60_src.as_str()),
        ("src/main.rs", HOST_STACK_BUDGET_RUNNER),
    ] {
        let path = folder.join(file);
        if std::fs::read_to_string(&path).ok().as_deref() != Some(content) {
            std::fs::write(&path, content).expect("write test source");
        }
    }

    let entry = Entry {
        source: Source {
            name: b"@main".to_vec(),
            text: HOST_STACK_BUDGET_MAIN.as_bytes().to_vec(),
        },
        own_globals: false,
    };
    let host_closed = Host {
        takes: vec![
            "Probe".to_owned(),
            "Small".to_owned(),
            "RecurseAndCall".to_owned(),
            "RecurseToFloorThen".to_owned(),
            "Ping".to_owned(),
        ],
        ..Host::default()
    };
    let host_open = Host {
        loads_more: true,
        takes: vec![
            "Probe".to_owned(),
            "Small".to_owned(),
            "RecurseAndCall".to_owned(),
            "RecurseToFloorThen".to_owned(),
            "Ping".to_owned(),
        ],
        ..Host::default()
    };
    let closed_opts = Options {
        fuel: true,
        closed: true,
        ..Options::default()
    };
    let open_opts = Options {
        fuel: true,
        open: true,
        ..Options::default()
    };
    let closed = compile_hosted(
        &host_closed,
        None,
        std::slice::from_ref(&entry),
        &mut Folders(vec![scripts_dir.clone()]),
        &closed_opts,
    )
    .unwrap_or_else(|e| panic!("closed stack budget program failed to compile: {e:#?}"));
    let open = compile_hosted(
        &host_open,
        None,
        &[entry],
        &mut Folders(vec![scripts_dir]),
        &open_opts,
    )
    .unwrap_or_else(|e| panic!("open stack budget program failed to compile: {e:#?}"));

    for (file, content) in [
        ("src/closed_prog.rs", closed.text.as_str()),
        ("src/open_prog.rs", open.text.as_str()),
    ] {
        let path = folder.join(file);
        if std::fs::read_to_string(&path).ok().as_deref() != Some(content) {
            std::fs::write(&path, content).expect("write generated program");
        }
    }
    let manifest = format!(
        "[package]\nname = \"host-stack-budget\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n\
         [workspace]\n\n\
         [dependencies]\n\
         luagee_aot_rt = {{ path = {:?}, default-features = false, features = [\"open\", \"fuel\", \"send\"] }}\n\n\
         [profile.dev]\nopt-level = 0\ndebug = false\n\n\
         [profile.release]\nopt-level = 2\ndebug = false\n",
        own.join("../luagee_aot_rt")
    );
    let manifest_path = folder.join("Cargo.toml");
    if std::fs::read_to_string(&manifest_path).ok().as_deref() != Some(manifest.as_str()) {
        std::fs::write(&manifest_path, manifest).expect("write manifest");
    }

    for (label, extra_args) in [
        ("opt-level=0", &[][..]),
        ("opt-level=2", &["--release"][..]),
    ] {
        let mut cmd = Command::new(std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
        cmd.args(["run", "--offline", "--quiet"])
            .args(extra_args)
            .arg("--manifest-path")
            .arg(&manifest_path)
            .arg("--target-dir")
            .arg(folder.with_file_name("target_host_stack_budget"));
        let output = cmd.output().expect("run host stack budget binary");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success() && stdout.contains("HOST_STACK_BUDGET_OK"),
            "host stack budget test ({label}) failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
    }
}

const MISSING_READS_COMPILED_SCRIPT: &str = r#"
function ProbeCompiled(tbl, unit)
  local a = MissingGlobal
  local b = rawget(_G, "RawMissingGlobal")
  local c = tbl.MissingField
  local d = rawget(tbl, "RawMissingField")
  local e = tbl.PresentField
  local f = tbl[1]
  local g = unit.GetMissingApi
  local ok_m = pcall(function() return unit:GetMissingMethod() end)
  local h = unit:GetPresentApi()
  local hits = 0
  for i = 1, 5 do
    if LoopMiss == nil then
      hits = hits + 1
    end
  end
  local sub = string.gsub("SubMiss", "%w+", tbl)
  return (a == nil), (b == nil), (c == nil), (d == nil), e, f, (g == nil), ok_m, h, hits, sub
end

function ProbeMidLoopInstall(tbl, hook)
  local hits = 0
  for i = 1, 4 do
    if i == 2 then
      hook()
    end
    if tbl.MidLoopKey == nil then
      hits = hits + 1
    end
  end
  return hits
end
"#;

const MISSING_READS_OWN_ENV_SCRIPT: &str = r#"
function ProbeOwnEnv()
  local x = MissingThroughOwnEnv
  local y = KnownGlobalVal
  return (x == nil), y
end
"#;

const MISSING_READS_PARITY_RUNNER: &str = r##"
#![forbid(unsafe_code)]

mod closed_prog;
mod open_prog;

use std::sync::{Arc, Mutex};

const HASH: [u64; 2] = [0x1719_2329_3137_4143, 0x4753_5961_6771_7379];

const COMPILED_SRC: &str = include_str!("scripts/compiled.lua");
const OWN_ENV_SRC: &str = include_str!("scripts/own_env.lua");

const DYNAMIC_SRC: &str = r#"
return function(tbl, unit)
  local a = DynMissingGlobal
  local b = rawget(_G, "DynRawMissing")
  local c = tbl.DynMissingField
  local d = unit.GetDynMissingApi
  local ok_dm = pcall(function() return unit:GetDynMissingMethod() end)
  local e = unit:GetPresentApi()
  -- Function __index: synthesized non-nil does not report; nil and error do.
  local mt_tbl = setmetatable({}, {
    __index = setmetatable({}, {
      __index = function(_, k)
        if k == "Lazy" then return 77 end
        if k == "Boom" then error("boom") end
        return nil
      end
    })
  })
  local g_mt = getmetatable(_G)
  setmetatable(_G, {
    __index = function(_, k)
      if k == "LazyGlobal" then return 88 end
      if k == "BoomGlobal" then error("boom_global") end
      return nil
    end
  })
  local lg = LazyGlobal
  local ng = NilMetaGlobal
  local ok_err = pcall(function() return BoomGlobal end)
  -- Coroutine yielding __index in string.gsub
  setmetatable(_G, {
    __index = function(_, k)
      if k == "FoundGsub" then return "OK" end
      return coroutine.yield(k)
    end
  })
  local gs_found = string.gsub("FoundGsub", "%w+", _G)
  local co = coroutine.create(function()
    return string.gsub("YieldGsub", "%w+", _G)
  end)
  local ok1, y1 = coroutine.resume(co)
  local ok2, y2 = coroutine.resume(co)
  setmetatable(_G, {
    __index = function() error("gsub_err") end
  })
  local ok_gs_err = pcall(string.gsub, "ErrGsub", "%w+", _G)
  setmetatable(_G, g_mt)
  return (a == nil), (b == nil), (c == nil), (d == nil), ok_dm, e, lg, (ng == nil), ok_err, gs_found, (ok1 and y1 == "YieldGsub"), (ok2 and y2 == "YieldGsub"), ok_gs_err
end
"#;

const DYNAMIC_CORO_FUEL_SRC: &str = r#"
local function stall()
  local s = 0
  for i = 1, 20000 do s = s + i end
  return s
end
setmetatable(_G, { __index = stall })
local function main_miss() return MainFuelMiss end
local function coro_miss()
  local co = coroutine.create(function() return CoroFuelMiss end)
  return coroutine.resume(co)
end
return main_miss, coro_miss
"#;

const DYNAMIC_WEAK_GC_SRC: &str = r#"
holder = {}
local mt = {}
holder.obj = setmetatable({}, mt)
mt.__index = setmetatable({}, {
  __index = function(t, k)
    mt.__index = nil
    t = nil
    for i = 1, 3 do collectgarbage() end
    return nil
  end
})
return mt.__index, function() return holder.obj.WeakCollectedMiss end
"#;

const DYNAMIC_REPLACE_OBS_SRC: &str = r#"
local swap_same, swap_other, swap_recycled = ...
local t_same = setmetatable({}, {
  __index = function(_, k)
    swap_same()
    if k == "BoomReplace" then error("boom_replace") end
    return nil
  end
})
local t_other = setmetatable({}, {
  __index = function(_, _)
    swap_other()
    return nil
  end
})
local holder = {}
local mt = {}
holder.obj = setmetatable({}, mt)
local watched_dead = setmetatable({}, {
  __index = function(t, _)
    mt.__index = nil
    t = nil
    for i = 1, 3 do collectgarbage() end
    local fresh = {}
    swap_recycled(fresh)
    return nil
  end
})
mt.__index = watched_dead
local function run_same()
  local a = t_same.ReplacedSameMiss
  local ok = pcall(function() return t_same.BoomReplace end)
  return (a == nil), ok
end
local function run_other()
  return t_other.ReplacedOtherMiss == nil
end
local function run_recycled()
  return holder.obj.RecycledSlotMiss == nil
end
return t_same, t_other, watched_dead, run_same, run_other, run_recycled
"#;

#[derive(Debug, PartialEq)]
struct MissingRecord {
    compiled_out: String,
    compiled_fuel: u64,
    own_env_out: String,
    own_env_fuel: u64,
    compiled_misses: Vec<(String, String)>,
    mid_loop_misses: Vec<(String, String)>,
    dynamic_out: Option<String>,
    dynamic_fuel: Option<u64>,
    dynamic_misses: Vec<(String, String)>,
    fuel_fail_misses: Vec<(String, String)>,
    weak_gc_misses: Vec<(String, String)>,
    replaced_obs_misses: Vec<(String, String)>,
}

macro_rules! run_missing_reads_suite {
    ($engine:path, $make_lua:expr, $run_dynamic:expr, $observe:expr, $check_zero_deopt:expr) => {{
        use $engine as engine;
        let mut lua = $make_lua;
        lua.set_global("KnownGlobalVal", engine::Value::Number(123.0))
            .expect("KnownGlobalVal");

        let present_fn = lua
            .function(
                "GetPresentApi",
                Arc::new(|vm, _| vm.results(&[engine::Value::Number(55.0)])),
            )
            .expect("GetPresentApi");
        let unit_methods = lua.vm().new_table().expect("unit_methods");
        lua.pin(engine::Value::Table(unit_methods)).expect("pin");
        lua.vm()
            .raw_set_field(unit_methods, b"GetPresentApi", present_fn)
            .expect("set GetPresentApi");
        let unit_mt = lua.vm().new_table().expect("unit_mt");
        lua.vm()
            .raw_set_field(unit_mt, b"__index", engine::Value::Table(unit_methods))
            .expect("set __index");
        let unit = lua
            .vm()
            .userdata(42u32, Some(unit_mt), 0)
            .expect("unit userdata");
        lua.pin(unit).expect("pin unit");

        let tbl = lua.vm().new_table().expect("tbl");
        lua.pin(engine::Value::Table(tbl)).expect("pin tbl");
        lua.vm()
            .raw_set_field(tbl, b"PresentField", engine::Value::Number(9.0))
            .expect("PresentField");

        let globals = lua.globals();
        let tag_of = move |id: engine::TableId| -> String {
            if id == globals {
                "G".to_owned()
            } else if id == tbl {
                "TBL".to_owned()
            } else if id == unit_methods {
                "UNIT".to_owned()
            } else {
                "OTHER".to_owned()
            }
        };

        let seen: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
        if $observe {
            let capture = Arc::clone(&seen);
            lua.vm()
                .observe_missing_reads(
                    &[globals, tbl, unit_methods],
                    Some(Arc::new(move |table, key| {
                        capture
                            .lock()
                            .expect("seen")
                            .push((tag_of(table), String::from_utf8_lossy(key).into_owned()));
                    })),
                )
                .expect("observe_missing_reads");
        }

        // Host raw reads must never report.
        assert_eq!(lua.global("HostRawMiss"), Ok(engine::Value::Nil));
        assert!(seen.lock().expect("seen").is_empty());

        let compiled_chunk = lua
            .load("compiled", COMPILED_SRC.as_bytes())
            .expect("load compiled");
        lua.call(compiled_chunk, &[]).expect("run compiled");
        let probe_fn = lua.global("ProbeCompiled").expect("ProbeCompiled");

        lua.begin_tick();
        let before = lua.tick_fuel_left();
        let out = lua
            .call(probe_fn, &[engine::Value::Table(tbl), unit])
            .expect("call ProbeCompiled");
        let compiled_fuel = before - lua.tick_fuel_left();
        let fmt_vals = |lua: &engine::Lua, vals: &[engine::Value]| -> String {
            vals.iter()
                .map(|v| match *v {
                    engine::Value::Nil => "nil".to_owned(),
                    engine::Value::Boolean(b) => b.to_string(),
                    engine::Value::Number(n) => format!("{n}"),
                    engine::Value::String(_) => {
                        String::from_utf8_lossy(lua.bytes(*v).unwrap_or_default()).into_owned()
                    }
                    _ => "obj".to_owned(),
                })
                .collect::<Vec<_>>()
                .join("|")
        };
        let compiled_out = fmt_vals(&lua, &out);

        // own_globals chunk with `{ __index = _G }` must report misses on `_G` with zero deopts!
        let own_chunk = lua
            .load("own_env", OWN_ENV_SRC.as_bytes())
            .expect("load own_env");
        let own_env = lua.vm().new_table().expect("own_env");
        let own_mt = lua.vm().new_table().expect("own_mt");
        lua.vm()
            .raw_set_field(own_mt, b"__index", engine::Value::Table(globals))
            .expect("__index = _G");
        lua.vm()
            .set_metatable(own_env, Some(own_mt))
            .expect("set_metatable");
        lua.pin(engine::Value::Table(own_env)).expect("pin own_env");
        lua.set_env(own_chunk, own_env).expect("set_env");
        lua.call(own_chunk, &[]).expect("run own_env");
        let probe_own = lua
            .vm()
            .raw_get_field(own_env, b"ProbeOwnEnv")
            .expect("ProbeOwnEnv");
        lua.begin_tick();
        let before = lua.tick_fuel_left();
        let own_out = lua.call(probe_own, &[]).expect("call ProbeOwnEnv");
        let own_env_fuel = before - lua.tick_fuel_left();
        let own_env_out = fmt_vals(&lua, &own_out);
        $check_zero_deopt(&mut lua);

        let compiled_misses = std::mem::take(&mut *seen.lock().expect("seen"));

        // Installing an observer inside a host callback mid-loop must report immediately on iteration 2..4!
        let mid_seen: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
        lua.vm().observe_missing_reads(&[], None).expect("clear");
        let mid_fn = lua.global("ProbeMidLoopInstall").expect("ProbeMidLoopInstall");
        let mid_capture = Arc::clone(&mid_seen);
        let mid_hook = lua
            .function(
                "MidHook",
                Arc::new(move |vm, _| {
                    if $observe {
                        let cap = Arc::clone(&mid_capture);
                        vm.observe_missing_reads(
                            &[tbl],
                            Some(Arc::new(move |table, key| {
                                let tag = if table == tbl { "TBL" } else { "OTHER" };
                                cap.lock()
                                    .expect("mid")
                                    .push((tag.to_owned(), String::from_utf8_lossy(key).into_owned()));
                            })),
                        )?;
                    }
                    Ok(0)
                }),
            )
            .expect("MidHook");
        let mid_out = lua
            .call(mid_fn, &[engine::Value::Table(tbl), mid_hook])
            .expect("ProbeMidLoopInstall");
        assert_eq!(mid_out, vec![engine::Value::Number(4.0)]);
        let mid_loop_misses = std::mem::take(&mut *mid_seen.lock().expect("mid"));
        if $observe {
            let capture = Arc::clone(&seen);
            lua.vm()
                .observe_missing_reads(
                    &[globals, tbl, unit_methods],
                    Some(Arc::new(move |table, key| {
                        capture
                            .lock()
                            .expect("seen")
                            .push((tag_of(table), String::from_utf8_lossy(key).into_owned()));
                    })),
                )
                .expect("reinstall observer");
        }

        let mut dynamic_out = None;
        let mut dynamic_fuel = None;
        let mut dynamic_misses = Vec::new();
        let mut fuel_fail_misses = Vec::new();
        let mut weak_gc_misses = Vec::new();
        let mut replaced_obs_misses = Vec::new();
        if $run_dynamic {
            let dyn_chunk = lua
                .load("dyn", DYNAMIC_SRC.as_bytes())
                .expect("load dynamic");
            let dyn_fn = lua.call(dyn_chunk, &[]).expect("make dyn fn")[0];
            lua.begin_tick();
            let before = lua.tick_fuel_left();
            let dout = lua
                .call(dyn_fn, &[engine::Value::Table(tbl), unit])
                .expect("call dyn fn");
            dynamic_fuel = Some(before - lua.tick_fuel_left());
            dynamic_out = Some(fmt_vals(&lua, &dout));
            dynamic_misses = std::mem::take(&mut *seen.lock().expect("seen"));

            // Fuel exhaustion inside __index (main + coroutine) reports the pending miss.
            let fuel_chunk = lua
                .load("dyn_fuel", DYNAMIC_CORO_FUEL_SRC.as_bytes())
                .expect("load dyn_fuel");
            let entries = lua.call(fuel_chunk, &[]).expect("make fuel fns");
            for &entry in &entries {
                lua.pin(entry).expect("pin");
            }
            seen.lock().expect("seen").clear();
            for entry in entries {
                let (res, _) = lua.call_with_budget(
                    entry,
                    &[],
                    20_000,
                    engine::Limit::FuelPerCall,
                    false,
                );
                assert!(matches!(res, Err(engine::Error::Limit(engine::Limit::FuelPerCall))));
            }
            fuel_fail_misses = std::mem::take(&mut *seen.lock().expect("seen"));

            // Weak/collected watched namespace collected during __index still reports cleanly and never panics.
            let weak_chunk = lua
                .load("dyn_weak", DYNAMIC_WEAK_GC_SRC.as_bytes())
                .expect("load dyn_weak");
            let weak_res = lua.call(weak_chunk, &[]).expect("make weak");
            let engine::Value::Table(weak_tbl) = weak_res[0] else {
                panic!("expected weak table");
            };
            let weak_fn = weak_res[1];
            lua.pin(weak_fn).expect("pin weak_fn");
            if $observe {
                let capture = Arc::clone(&seen);
                lua.vm()
                    .observe_missing_reads(
                        &[weak_tbl],
                        Some(Arc::new(move |table, key| {
                            let tag = if table == weak_tbl { "WEAK" } else { "OTHER" };
                            capture
                                .lock()
                                .expect("seen")
                                .push((tag.to_owned(), String::from_utf8_lossy(key).into_owned()));
                        })),
                    )
                    .expect("watch weak_tbl");
            }
            let out = lua.call(weak_fn, &[]).expect("call weak_fn");
            assert_eq!(out, vec![engine::Value::Nil]);
            weak_gc_misses = std::mem::take(&mut *seen.lock().expect("seen"));

            // Replacing observer during __index:
            // (1) replacing with new observer watching SAME table -> reports to NEW observer!
            // (2) replacing with new observer watching OTHER table -> reports to NOBODY!
            // (3) dead watched table GC'd + new observer watching fresh/recycled table -> reports to NOBODY!
            let rep_seen: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
            let rep_slot: Arc<Mutex<Option<engine::TableId>>> = Arc::new(Mutex::new(None));
            let other_tbl = lua.vm().new_table().expect("other_tbl");
            lua.pin(engine::Value::Table(other_tbl)).expect("pin other");

            let cap_same = Arc::clone(&rep_seen);
            let slot_same = Arc::clone(&rep_slot);
            let swap_same = lua
                .function(
                    "swap_same",
                    Arc::new(move |vm, _| {
                        if $observe {
                            let target = slot_same.lock().expect("slot").expect("t_same");
                            let cap = Arc::clone(&cap_same);
                            vm.observe_missing_reads(
                                &[target],
                                Some(Arc::new(move |table, key| {
                                    let tag = if table == target { "NEW_SAME" } else { "OTHER" };
                                    cap.lock().expect("rep").push((
                                        tag.to_owned(),
                                        String::from_utf8_lossy(key).into_owned(),
                                    ));
                                })),
                            )?;
                        }
                        Ok(0)
                    }),
                )
                .expect("swap_same");
            let cap_other = Arc::clone(&rep_seen);
            let swap_other = lua
                .function(
                    "swap_other",
                    Arc::new(move |vm, _| {
                        if $observe {
                            let cap = Arc::clone(&cap_other);
                            vm.observe_missing_reads(
                                &[other_tbl],
                                Some(Arc::new(move |_, key| {
                                    cap.lock().expect("rep").push((
                                        "NEW_OTHER".to_owned(),
                                        String::from_utf8_lossy(key).into_owned(),
                                    ));
                                })),
                            )?;
                        }
                        Ok(0)
                    }),
                )
                .expect("swap_other");
            let cap_rec = Arc::clone(&rep_seen);
            let swap_recycled = lua
                .function(
                    "swap_recycled",
                    Arc::new(move |vm, args| {
                        if $observe {
                            let fresh = vm.check_table(args, 0)?;
                            let cap = Arc::clone(&cap_rec);
                            vm.observe_missing_reads(
                                &[fresh],
                                Some(Arc::new(move |_, key| {
                                    cap.lock().expect("rep").push((
                                        "NEW_RECYCLED".to_owned(),
                                        String::from_utf8_lossy(key).into_owned(),
                                    ));
                                })),
                            )?;
                        }
                        Ok(0)
                    }),
                )
                .expect("swap_recycled");
            let rep_chunk = lua
                .load("dyn_replace", DYNAMIC_REPLACE_OBS_SRC.as_bytes())
                .expect("load dyn_replace");
            let rep_res = lua
                .call(rep_chunk, &[swap_same, swap_other, swap_recycled])
                .expect("run dyn_replace");
            let engine::Value::Table(t_same) = rep_res[0] else {
                panic!("expected t_same");
            };
            let engine::Value::Table(t_other) = rep_res[1] else {
                panic!("expected t_other");
            };
            let engine::Value::Table(watched_dead) = rep_res[2] else {
                panic!("expected watched_dead");
            };
            let (run_same, run_other, run_recycled) = (rep_res[3], rep_res[4], rep_res[5]);
            for &v in &rep_res {
                lua.pin(v).expect("pin rep");
            }
            *rep_slot.lock().expect("slot") = Some(t_same);

            if $observe {
                let cap = Arc::clone(&rep_seen);
                lua.vm()
                    .observe_missing_reads(
                        &[t_same],
                        Some(Arc::new(move |_, key| {
                            cap.lock().expect("rep").push((
                                "OLD_SAME".to_owned(),
                                String::from_utf8_lossy(key).into_owned(),
                            ));
                        })),
                    )
                    .expect("watch t_same");
            }
            let r1 = lua.call(run_same, &[]).expect("run_same");
            assert_eq!(r1, vec![engine::Value::Boolean(true), engine::Value::Boolean(false)]);

            if $observe {
                let cap = Arc::clone(&rep_seen);
                lua.vm()
                    .observe_missing_reads(
                        &[t_other],
                        Some(Arc::new(move |_, key| {
                            cap.lock().expect("rep").push((
                                "OLD_OTHER".to_owned(),
                                String::from_utf8_lossy(key).into_owned(),
                            ));
                        })),
                    )
                    .expect("watch t_other");
            }
            let r2 = lua.call(run_other, &[]).expect("run_other");
            assert_eq!(r2, vec![engine::Value::Boolean(true)]);

            // Unpin watched_dead so GC collects it inside __index before swap_recycled runs!
            assert_eq!(lua.unpin(engine::Value::Table(watched_dead)), Ok(true));
            if $observe {
                let cap = Arc::clone(&rep_seen);
                lua.vm()
                    .observe_missing_reads(
                        &[watched_dead],
                        Some(Arc::new(move |_, key| {
                            cap.lock().expect("rep").push((
                                "OLD_DEAD".to_owned(),
                                String::from_utf8_lossy(key).into_owned(),
                            ));
                        })),
                    )
                    .expect("watch watched_dead");
            }
            let r3 = lua.call(run_recycled, &[]).expect("run_recycled");
            assert_eq!(r3, vec![engine::Value::Boolean(true)]);
            replaced_obs_misses = std::mem::take(&mut *rep_seen.lock().expect("rep"));

            // Clearing observer stops further notifications.
            lua.vm()
                .observe_missing_reads(&[], None)
                .expect("clear observer");
            let _ = lua.call(probe_fn, &[engine::Value::Table(tbl), unit]).expect("probe after clear");
            assert!(seen.lock().expect("seen").is_empty());
        }

        MissingRecord {
            compiled_out,
            compiled_fuel,
            own_env_out,
            own_env_fuel,
            compiled_misses,
            mid_loop_misses,
            dynamic_out,
            dynamic_fuel,
            dynamic_misses,
            fuel_fail_misses,
            weak_gc_misses,
            replaced_obs_misses,
        }
    }};
}

fn main() {
    let i_limits = luagee::Limits::DEFAULT
        .with_fuel_per_call(500_000)
        .with_fuel_per_tick(500_000);
    let interp_plain = run_missing_reads_suite!(
        luagee,
        luagee::Lua::new(i_limits, luagee::Keys { hash: HASH, random: 0 }).expect("interp"),
        true,
        false,
        |_lua: &mut luagee::Lua| {}
    );
    let interp_obs = run_missing_reads_suite!(
        luagee,
        luagee::Lua::new(i_limits, luagee::Keys { hash: HASH, random: 0 }).expect("interp"),
        true,
        true,
        |_lua: &mut luagee::Lua| {}
    );
    assert_eq!(interp_plain.compiled_out, interp_obs.compiled_out);
    assert_eq!(interp_plain.compiled_fuel, interp_obs.compiled_fuel);
    assert_eq!(interp_plain.own_env_out, interp_obs.own_env_out);
    assert_eq!(interp_plain.own_env_fuel, interp_obs.own_env_fuel);
    assert_eq!(interp_plain.dynamic_out, interp_obs.dynamic_out);
    assert_eq!(interp_plain.dynamic_fuel, interp_obs.dynamic_fuel);
    assert!(interp_plain.compiled_misses.is_empty());
    assert!(!interp_obs.compiled_misses.is_empty());

    let a_limits = luagee_aot_rt::host::Limits::DEFAULT
        .with_fuel_per_call(500_000)
        .with_fuel_per_tick(500_000);
    let stack = 16 << 20;
    std::thread::Builder::new()
        .stack_size(stack)
        .spawn(move || {
            let open_plain = run_missing_reads_suite!(
                luagee_aot_rt::host,
                {
                    let mut l = luagee_aot_rt::host::Lua::open(
                        &open_prog::PROGRAM,
                        a_limits,
                        luagee_aot_rt::host::Keys { hash: HASH, random: 0 },
                    );
                    l.set_stack_bytes(stack);
                    l.explain(true);
                    l
                },
                true,
                false,
                |lua: &mut luagee_aot_rt::host::Lua| {
                    let notes = lua.explained();
                    assert!(notes.is_empty(), "open plain unexpected deopt: {notes:?}");
                }
            );
            let open_obs = run_missing_reads_suite!(
                luagee_aot_rt::host,
                {
                    let mut l = luagee_aot_rt::host::Lua::open(
                        &open_prog::PROGRAM,
                        a_limits,
                        luagee_aot_rt::host::Keys { hash: HASH, random: 0 },
                    );
                    l.set_stack_bytes(stack);
                    l.explain(true);
                    l
                },
                true,
                true,
                |lua: &mut luagee_aot_rt::host::Lua| {
                    let notes = lua.explained();
                    assert!(notes.is_empty(), "open observed unexpected deopt: {notes:?}");
                }
            );
            assert_eq!(open_plain, interp_plain, "open plain vs interp");
            assert_eq!(open_obs, interp_obs, "open observed vs interp");

            let closed_plain = run_missing_reads_suite!(
                luagee_aot_rt::host,
                {
                    let mut l = luagee_aot_rt::host::Lua::open(
                        &closed_prog::PROGRAM,
                        a_limits,
                        luagee_aot_rt::host::Keys { hash: HASH, random: 0 },
                    );
                    l.set_stack_bytes(stack);
                    l
                },
                false,
                false,
                |_lua: &mut luagee_aot_rt::host::Lua| {}
            );
            let closed_obs = run_missing_reads_suite!(
                luagee_aot_rt::host,
                {
                    let mut l = luagee_aot_rt::host::Lua::open(
                        &closed_prog::PROGRAM,
                        a_limits,
                        luagee_aot_rt::host::Keys { hash: HASH, random: 0 },
                    );
                    l.set_stack_bytes(stack);
                    l
                },
                false,
                true,
                |_lua: &mut luagee_aot_rt::host::Lua| {}
            );
            assert_eq!(closed_plain.compiled_out, interp_plain.compiled_out);
            assert_eq!(closed_plain.compiled_fuel, interp_plain.compiled_fuel);
            assert_eq!(closed_plain.own_env_out, interp_plain.own_env_out);
            assert_eq!(closed_plain.own_env_fuel, interp_plain.own_env_fuel);
            assert_eq!(closed_obs.compiled_out, interp_obs.compiled_out);
            assert_eq!(closed_obs.compiled_fuel, interp_obs.compiled_fuel);
            assert_eq!(closed_obs.own_env_out, interp_obs.own_env_out);
            assert_eq!(closed_obs.own_env_fuel, interp_obs.own_env_fuel);
            assert_eq!(closed_obs.compiled_misses, interp_obs.compiled_misses);
            assert_eq!(closed_obs.mid_loop_misses, interp_obs.mid_loop_misses);
            assert_eq!(
                interp_obs.replaced_obs_misses,
                vec![
                    ("NEW_SAME".to_owned(), "ReplacedSameMiss".to_owned()),
                    ("NEW_SAME".to_owned(), "BoomReplace".to_owned()),
                ],
                "replacing observer during __index must deliver to new observer on same table only"
            );
            assert_eq!(
                interp_obs.mid_loop_misses,
                vec![
                    ("TBL".to_owned(), "MidLoopKey".to_owned()),
                    ("TBL".to_owned(), "MidLoopKey".to_owned()),
                    ("TBL".to_owned(), "MidLoopKey".to_owned()),
                ]
            );
        })
        .expect("spawn")
        .join()
        .expect("join");

    println!("MISSING_READS_PARITY_OK");
}
"##;

#[test]
fn hosted_observe_missing_reads_dual_engine_parity() {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("aot")
        .join("host_missing_reads_parity");
    let scripts_dir = folder.join("src/scripts");
    let own = Path::new(env!("CARGO_MANIFEST_DIR"));
    std::fs::create_dir_all(&scripts_dir).expect("create missing reads parity dir");
    for (file, content) in [
        ("src/scripts/compiled.lua", MISSING_READS_COMPILED_SCRIPT),
        ("src/scripts/own_env.lua", MISSING_READS_OWN_ENV_SCRIPT),
        ("src/main.rs", MISSING_READS_PARITY_RUNNER),
    ] {
        let path = folder.join(file);
        if std::fs::read_to_string(&path).ok().as_deref() != Some(content) {
            std::fs::write(&path, content).expect("write test source");
        }
    }

    let entries = [
        Entry {
            source: Source {
                name: b"@compiled".to_vec(),
                text: MISSING_READS_COMPILED_SCRIPT.as_bytes().to_vec(),
            },
            own_globals: false,
        },
        Entry {
            source: Source {
                name: b"@own_env".to_vec(),
                text: MISSING_READS_OWN_ENV_SCRIPT.as_bytes().to_vec(),
            },
            own_globals: true,
        },
    ];
    let host_closed = Host {
        gives: vec![("KnownGlobalVal".to_owned(), Given::Number(123.0))],
        takes: vec![
            "ProbeCompiled".to_owned(),
            "ProbeMidLoopInstall".to_owned(),
            "ProbeOwnEnv".to_owned(),
        ],
        ..Host::default()
    };
    let host_open = Host {
        loads_more: true,
        gives: vec![("KnownGlobalVal".to_owned(), Given::Number(123.0))],
        takes: vec![
            "ProbeCompiled".to_owned(),
            "ProbeMidLoopInstall".to_owned(),
            "ProbeOwnEnv".to_owned(),
        ],
        ..Host::default()
    };
    let closed = compile_hosted(
        &host_closed,
        None,
        &entries,
        &mut Folders::default(),
        &Options {
            fuel: true,
            closed: true,
            ..Options::default()
        },
    )
    .unwrap_or_else(|e| panic!("closed missing_reads program failed to compile: {e:#?}"));
    let open = compile_hosted(
        &host_open,
        None,
        &entries,
        &mut Folders::default(),
        &Options {
            fuel: true,
            open: true,
            ..Options::default()
        },
    )
    .unwrap_or_else(|e| panic!("open missing_reads program failed to compile: {e:#?}"));

    for (file, content) in [
        ("src/closed_prog.rs", closed.text.as_str()),
        ("src/open_prog.rs", open.text.as_str()),
    ] {
        let path = folder.join(file);
        if std::fs::read_to_string(&path).ok().as_deref() != Some(content) {
            std::fs::write(&path, content).expect("write generated program");
        }
    }
    let manifest = format!(
        "[package]\nname = \"host-missing-reads-parity\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n\
         [workspace]\n\n\
         [dependencies]\n\
         luagee = {{ path = {:?}, default-features = false }}\n\
         luagee_aot_rt = {{ path = {:?}, default-features = false, features = [\"open\", \"fuel\", \"send\"] }}\n\n\
         [profile.dev]\nopt-level = 1\ndebug = false\n",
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
        .arg(folder.with_file_name("target_host_missing_reads_parity"))
        .output()
        .expect("run missing_reads parity binary");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains("MISSING_READS_PARITY_OK"),
        "host missing reads parity test failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

fn upvalues_90_script() -> String {
    let mut s = String::new();
    for i in 1..=90 {
        s.push_str(&format!("local v{i} = {i}\n"));
    }
    s.push_str("function SumUpvalues()\n  return v1");
    for i in 2..=90 {
        s.push_str(&format!(" + v{i}"));
    }
    s.push_str("\nend\n");
    s
}

const LOAD_LIMITS_SMALL_SCRIPT: &str = r#"
function SmallFn(x)
  return x * 2
end
"#;

const LOAD_LIMITS_NESTED_SCRIPT: &str = r#"
function NestedFn()
  return ((((((((((1 + 2))))))))))
end
"#;

const LOAD_LIMITS_LONG_STR_SCRIPT: &str = r#"
function LongStrFn()
  return "abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ"
end
"#;

const LOAD_LIMITS_MULTILINE_STR_SCRIPT: &str = "local a = 1\nlocal s = [[\n12345678901234567890\n12345678901234567890\n12345678901234567890\n]]\nfunction MultiStrFn()\n  return #s\nend\n";

const LOAD_LIMITS_SHORT_CONT_SCRIPT: &str = "local x = 1\nlocal y = 2\nlocal z = \"1234567890123456\\\n1234567890123456\\\n1234567890123456\"\nfunction ShortContFn()\n  return #z\nend\n";

const LOAD_LIMITS_DEPTH_BEFORE_STR_SCRIPT: &str = r#"
function DepthFirstFn()
  local a = ((((((((((1 + 2))))))))))
  local b = "abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ"
  return a, b
end
"#;

const LOAD_LIMITS_STR_BEFORE_DEPTH_SCRIPT: &str = r#"
function StrFirstFn()
  local b = "abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ"
  local a = ((((((((((1 + 2))))))))))
  return a, b
end
"#;

fn eq_chain_150_script() -> String {
    let mut s = String::from("function EqChainFn(x)\n  return x");
    for _ in 1..150 {
        s.push_str(" == x");
    }
    s.push_str("\nend\n");
    s
}

fn two_upvalue_fns_script() -> String {
    let mut s = String::new();
    for i in 1..=90 {
        s.push_str(&format!("local v{i} = {i}\n"));
    }
    // Line 91: first over-limit function (70 upvalues, capture on line 93).
    s.push_str("function FirstOver()\n  local pad = 1\n  return v1");
    for i in 2..=70 {
        s.push_str(&format!(" + v{i}"));
    }
    s.push_str("\nend\n");
    // Line 95: second over-limit function (90 upvalues, capture on line 97).
    s.push_str("function SecondOver()\n  local pad = 2\n  return v1");
    for i in 2..=90 {
        s.push_str(&format!(" + v{i}"));
    }
    s.push_str("\nend\n");
    s
}

const LOAD_LIMITS_PARITY_RUNNER: &str = r##"
#![forbid(unsafe_code)]

mod closed_prog;
mod open_prog;

const HASH: [u64; 2] = [0x3333_4444_5555_6666, 0x7777_8888_9999_aaaa];

const UPVALUES_90_SRC: &str = include_str!("scripts/upvalues90.lua");
const SMALL_SRC: &str = include_str!("scripts/small.lua");
const NESTED_SRC: &str = include_str!("scripts/nested.lua");
const LONG_STR_SRC: &str = include_str!("scripts/longstr.lua");
const EQ_CHAIN_SRC: &str = include_str!("scripts/eqchain.lua");
const MULTILINE_STR_SRC: &str = include_str!("scripts/multilinestr.lua");
const SHORT_CONT_SRC: &str = include_str!("scripts/shortcont.lua");
const TWO_UPVAL_SRC: &str = include_str!("scripts/twoupval.lua");
const DEPTH_FIRST_SRC: &str = include_str!("scripts/depthfirst.lua");
const STR_FIRST_SRC: &str = include_str!("scripts/strfirst.lua");

fn main() {
    let run_interp = |limits: luagee::Limits, name: &str, src: &[u8]| {
        let mut lua = luagee::Lua::new(
            limits,
            luagee::Keys {
                hash: HASH,
                random: 0,
            },
        )
        .expect("interp");
        lua.load(name, src).map(|_| ())
    };

    let run_open = |limits: luagee_aot_rt::host::Limits, name: &str, src: &[u8]| {
        let mut lua = luagee_aot_rt::host::Lua::open(
            &open_prog::PROGRAM,
            limits,
            luagee_aot_rt::host::Keys {
                hash: HASH,
                random: 0,
            },
        );
        lua.set_stack_bytes(16 << 20);
        lua.load(name, src).map(|_| ())
    };

    let run_closed = |limits: luagee_aot_rt::host::Limits, name: &str, src: &[u8]| {
        let mut lua = luagee_aot_rt::host::Lua::open(
            &closed_prog::PROGRAM,
            limits,
            luagee_aot_rt::host::Keys {
                hash: HASH,
                random: 0,
            },
        );
        lua.set_stack_bytes(16 << 20);
        lua.load(name, src).map(|_| ())
    };

    // 1. 90-upvalue precompiled chunk loaded with function_upvalues = 60 -> exact Err matching luagee!
    let i_up60 = luagee::Limits::DEFAULT.with_function_upvalues(60);
    let a_up60 = luagee_aot_rt::host::Limits::DEFAULT.with_function_upvalues(60);
    let i_err = run_interp(i_up60, "upvalues90", UPVALUES_90_SRC.as_bytes())
        .expect_err("interp must reject 90 upvalues under limit 60");
    let o_err = run_open(a_up60, "upvalues90", UPVALUES_90_SRC.as_bytes())
        .expect_err("open AOT must reject 90 upvalues under limit 60");
    let c_err = run_closed(a_up60, "upvalues90", UPVALUES_90_SRC.as_bytes())
        .expect_err("closed AOT must reject 90 upvalues under limit 60");
    assert_eq!(o_err, i_err, "open AOT 90-upvalue error must match luagee exactly");
    assert_eq!(c_err, i_err, "closed AOT 90-upvalue error must match luagee exactly");

    // 2. Same 90-upvalue chunk succeeds under function_upvalues = 120 with exact output, fuel, and zero deopts!
    let i_up120 = luagee::Limits::DEFAULT.with_function_upvalues(120);
    let a_up120 = luagee_aot_rt::host::Limits::DEFAULT.with_function_upvalues(120);
    let mut i_lua = luagee::Lua::new(
        i_up120,
        luagee::Keys { hash: HASH, random: 0 },
    )
    .expect("interp 120");
    let i_ch = i_lua.load("upvalues90", UPVALUES_90_SRC.as_bytes()).expect("i load");
    i_lua.call(i_ch, &[]).expect("i run");
    let i_fn = i_lua.global("SumUpvalues").expect("i fn");
    i_lua.begin_tick();
    let i_before = i_lua.tick_fuel_left();
    let i_out = i_lua.call(i_fn, &[]).expect("i call");
    let i_spent = i_before - i_lua.tick_fuel_left();
    assert_eq!(i_out, vec![luagee::Value::Number(4095.0)]);

    let mut o_lua = luagee_aot_rt::host::Lua::open(
        &open_prog::PROGRAM,
        a_up120,
        luagee_aot_rt::host::Keys { hash: HASH, random: 0 },
    );
    o_lua.set_stack_bytes(16 << 20);
    o_lua.explain(true);
    let o_ch = o_lua.load("upvalues90", UPVALUES_90_SRC.as_bytes()).expect("o load");
    o_lua.call(o_ch, &[]).expect("o run");
    let o_fn = o_lua.global("SumUpvalues").expect("o fn");
    o_lua.begin_tick();
    let o_before = o_lua.tick_fuel_left();
    let o_out = o_lua.call(o_fn, &[]).expect("o call");
    let o_spent = o_before - o_lua.tick_fuel_left();
    assert_eq!(o_out, vec![luagee_aot_rt::host::Value::Number(4095.0)]);
    assert_eq!(o_spent, i_spent);
    assert!(o_lua.explained().is_empty(), "unexpected deopts: {:?}", o_lua.explained());

    // 3. Valid small precompiled chunk still loads & runs compiled under tighter function_upvalues = 60!
    let mut o_small = luagee_aot_rt::host::Lua::open(
        &open_prog::PROGRAM,
        a_up60,
        luagee_aot_rt::host::Keys { hash: HASH, random: 0 },
    );
    o_small.set_stack_bytes(16 << 20);
    o_small.explain(true);
    let sm = o_small.load("small", SMALL_SRC.as_bytes()).expect("small load under 60");
    o_small.call(sm, &[]).expect("small run");
    let sm_fn = o_small.global("SmallFn").expect("SmallFn");
    let sm_out = o_small
        .call(sm_fn, &[luagee_aot_rt::host::Value::Number(21.0)])
        .expect("SmallFn");
    assert_eq!(sm_out, vec![luagee_aot_rt::host::Value::Number(42.0)]);
    assert!(o_small.explained().is_empty());

    // 4. Tighter syntax_depth rejects deeply nested precompiled chunk with exact luagee Error!
    let i_sd = luagee::Limits::DEFAULT.with_syntax_depth(5);
    let a_sd = luagee_aot_rt::host::Limits::DEFAULT.with_syntax_depth(5);
    let i_sd_err = run_interp(i_sd, "nested", NESTED_SRC.as_bytes()).expect_err("interp syntax_depth");
    let o_sd_err = run_open(a_sd, "nested", NESTED_SRC.as_bytes()).expect_err("open syntax_depth");
    let c_sd_err = run_closed(a_sd, "nested", NESTED_SRC.as_bytes()).expect_err("closed syntax_depth");
    assert_eq!(o_sd_err, i_sd_err, "open syntax_depth mismatch");
    assert_eq!(c_sd_err, i_sd_err, "closed syntax_depth mismatch");
    // Simple chunk passes under syntax_depth = 5 in both open and closed!
    run_open(a_sd, "small", SMALL_SRC.as_bytes()).expect("open small passes syntax_depth=5");
    run_closed(a_sd, "small", SMALL_SRC.as_bytes()).expect("closed small passes syntax_depth=5");

    // 4b. Left-associative `x == x == ...` (150 terms): Checker::enter enforces 2*syntax_depth.
    for depth in [0u32, 20, 100, 140, 200] {
        let i_res = run_interp(
            luagee::Limits::DEFAULT.with_syntax_depth(depth),
            "eqchain",
            EQ_CHAIN_SRC.as_bytes(),
        );
        let o_res = run_open(
            luagee_aot_rt::host::Limits::DEFAULT.with_syntax_depth(depth),
            "eqchain",
            EQ_CHAIN_SRC.as_bytes(),
        );
        let c_res = run_closed(
            luagee_aot_rt::host::Limits::DEFAULT.with_syntax_depth(depth),
            "eqchain",
            EQ_CHAIN_SRC.as_bytes(),
        );
        assert_eq!(o_res, i_res, "open eqchain mismatch at syntax_depth={depth}");
        assert_eq!(c_res, i_res, "closed eqchain mismatch at syntax_depth={depth}");
    }

    // 5. Tighter string_length rejects long string literal AND long chunk name identically!
    let i_sl = luagee::Limits::DEFAULT.with_string_length(32);
    let a_sl = luagee_aot_rt::host::Limits::DEFAULT.with_string_length(32);
    let i_sl_err = run_interp(i_sl, "longstr", LONG_STR_SRC.as_bytes()).expect_err("interp string_length");
    let o_sl_err = run_open(a_sl, "longstr", LONG_STR_SRC.as_bytes()).expect_err("open string_length");
    let c_sl_err = run_closed(a_sl, "longstr", LONG_STR_SRC.as_bytes()).expect_err("closed string_length");
    assert_eq!(o_sl_err, i_sl_err, "open string_length mismatch");
    assert_eq!(c_sl_err, i_sl_err, "closed string_length mismatch");
    let long_name = "a".repeat(32); // '@' + 32 = 33 > 32
    let i_cn_err = run_interp(i_sl, &long_name, b"return 1").expect_err("interp chunk name");
    let o_cn_err = run_open(a_sl, &long_name, b"return 1").expect_err("open chunk name");
    let c_cn_err = run_closed(a_sl, &long_name, b"return 1").expect_err("closed chunk name");
    assert_eq!(o_cn_err, i_cn_err, "open chunk name error mismatch");
    assert_eq!(c_cn_err, i_cn_err, "closed chunk name error mismatch");

    // 5b. Multiline long string & backslash-newline short string report exact overflow line!
    for len in [16usize, 20, 21, 35, 41, 42, 55, 62, 63] {
        let i_lim = luagee::Limits::DEFAULT.with_string_length(len);
        let a_lim = luagee_aot_rt::host::Limits::DEFAULT.with_string_length(len);
        assert_eq!(
            run_open(a_lim, "multilinestr", MULTILINE_STR_SRC.as_bytes()),
            run_interp(i_lim, "multilinestr", MULTILINE_STR_SRC.as_bytes()),
            "open multilinestr mismatch at string_length={len}"
        );
        assert_eq!(
            run_closed(a_lim, "multilinestr", MULTILINE_STR_SRC.as_bytes()),
            run_interp(i_lim, "multilinestr", MULTILINE_STR_SRC.as_bytes()),
            "closed multilinestr mismatch at string_length={len}"
        );
        assert_eq!(
            run_open(a_lim, "shortcont", SHORT_CONT_SRC.as_bytes()),
            run_interp(i_lim, "shortcont", SHORT_CONT_SRC.as_bytes()),
            "open shortcont mismatch at string_length={len}"
        );
        assert_eq!(
            run_closed(a_lim, "shortcont", SHORT_CONT_SRC.as_bytes()),
            run_interp(i_lim, "shortcont", SHORT_CONT_SRC.as_bytes()),
            "closed shortcont mismatch at string_length={len}"
        );
    }

    // 5c. Two over-limit functions name the FIRST over-limit function and exact capture line!
    for up in [0u8, 1, 60, 69, 70, 80, 89, 90] {
        let i_lim = luagee::Limits::DEFAULT.with_function_upvalues(up);
        let a_lim = luagee_aot_rt::host::Limits::DEFAULT.with_function_upvalues(up);
        let i_res = run_interp(i_lim, "twoupval", TWO_UPVAL_SRC.as_bytes());
        assert_eq!(
            run_open(a_lim, "twoupval", TWO_UPVAL_SRC.as_bytes()),
            i_res,
            "open twoupval mismatch at function_upvalues={up}"
        );
        assert_eq!(
            run_closed(a_lim, "twoupval", TWO_UPVAL_SRC.as_bytes()),
            i_res,
            "closed twoupval mismatch at function_upvalues={up}"
        );
    }

    // 5d. Simultaneous depth + string_length violations match exact source-order precedence!
    let i_both = luagee::Limits::DEFAULT
        .with_syntax_depth(5)
        .with_string_length(32);
    let a_both = luagee_aot_rt::host::Limits::DEFAULT
        .with_syntax_depth(5)
        .with_string_length(32);
    for (name, src) in [
        ("depthfirst", DEPTH_FIRST_SRC),
        ("strfirst", STR_FIRST_SRC),
    ] {
        let i_res = run_interp(i_both, name, src.as_bytes());
        assert!(i_res.is_err(), "{name} should fail under combined limits");
        assert_eq!(
            run_open(a_both, name, src.as_bytes()),
            i_res,
            "open {name} precedence mismatch"
        );
        assert_eq!(
            run_closed(a_both, name, src.as_bytes()),
            i_res,
            "closed {name} precedence mismatch"
        );
    }

    // 6. module_size, scripts_size, and module_count enforced on precompiled chunks identically!
    let i_ms = luagee::Limits::DEFAULT.with_module_size(10);
    let a_ms = luagee_aot_rt::host::Limits::DEFAULT.with_module_size(10);
    assert_eq!(
        run_open(a_ms, "small", SMALL_SRC.as_bytes()),
        run_interp(i_ms, "small", SMALL_SRC.as_bytes())
    );
    assert_eq!(
        run_closed(a_ms, "small", SMALL_SRC.as_bytes()),
        run_interp(i_ms, "small", SMALL_SRC.as_bytes())
    );

    let i_mc = luagee::Limits::DEFAULT.with_module_count(1);
    let a_mc = luagee_aot_rt::host::Limits::DEFAULT.with_module_count(1);
    let mut i_mc_lua = luagee::Lua::new(i_mc, luagee::Keys { hash: HASH, random: 0 }).expect("i_mc");
    let mut o_mc_lua = luagee_aot_rt::host::Lua::open(
        &open_prog::PROGRAM,
        a_mc,
        luagee_aot_rt::host::Keys { hash: HASH, random: 0 },
    );
    let mut c_mc_lua = luagee_aot_rt::host::Lua::open(
        &closed_prog::PROGRAM,
        a_mc,
        luagee_aot_rt::host::Keys { hash: HASH, random: 0 },
    );
    i_mc_lua.load("small", SMALL_SRC.as_bytes()).expect("i 1st");
    o_mc_lua.load("small", SMALL_SRC.as_bytes()).expect("o 1st");
    c_mc_lua.load("small", SMALL_SRC.as_bytes()).expect("c 1st");
    let i_mc_err = i_mc_lua.load("small", SMALL_SRC.as_bytes()).expect_err("i 2nd");
    let o_mc_err = o_mc_lua.load("small", SMALL_SRC.as_bytes()).expect_err("o 2nd");
    let c_mc_err = c_mc_lua.load("small", SMALL_SRC.as_bytes()).expect_err("c 2nd");
    assert_eq!(o_mc_err, i_mc_err);
    assert_eq!(c_mc_err, i_mc_err);

    let i_ss = luagee::Limits::DEFAULT.with_scripts_size(SMALL_SRC.len());
    let a_ss = luagee_aot_rt::host::Limits::DEFAULT.with_scripts_size(SMALL_SRC.len());
    let mut i_ss_lua = luagee::Lua::new(i_ss, luagee::Keys { hash: HASH, random: 0 }).expect("i_ss");
    let mut o_ss_lua = luagee_aot_rt::host::Lua::open(
        &open_prog::PROGRAM,
        a_ss,
        luagee_aot_rt::host::Keys { hash: HASH, random: 0 },
    );
    let mut c_ss_lua = luagee_aot_rt::host::Lua::open(
        &closed_prog::PROGRAM,
        a_ss,
        luagee_aot_rt::host::Keys { hash: HASH, random: 0 },
    );
    i_ss_lua.load("small", SMALL_SRC.as_bytes()).expect("i ss 1st");
    o_ss_lua.load("small", SMALL_SRC.as_bytes()).expect("o ss 1st");
    c_ss_lua.load("small", SMALL_SRC.as_bytes()).expect("c ss 1st");
    assert_eq!(
        o_ss_lua.load("small", SMALL_SRC.as_bytes()).expect_err("o ss 2nd"),
        i_ss_lua.load("small", SMALL_SRC.as_bytes()).expect_err("i ss 2nd")
    );
    assert_eq!(
        c_ss_lua.load("small", SMALL_SRC.as_bytes()).expect_err("c ss 2nd"),
        luagee_aot_rt::host::Error::Limit(luagee_aot_rt::host::Limit::ScriptsSize)
    );

    println!("LOAD_LIMITS_PARITY_OK");
}
"##;

#[test]
fn hosted_load_enforces_runtime_compile_limits_on_precompiled_chunks() {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("aot")
        .join("host_load_limits_parity");
    let scripts_dir = folder.join("src/scripts");
    let own = Path::new(env!("CARGO_MANIFEST_DIR"));
    std::fs::create_dir_all(&scripts_dir).expect("create load limits parity dir");

    let upvalues90 = upvalues_90_script();
    let eq_chain = eq_chain_150_script();
    let two_upval = two_upvalue_fns_script();
    for (file, content) in [
        ("src/scripts/upvalues90.lua", upvalues90.as_str()),
        ("src/scripts/small.lua", LOAD_LIMITS_SMALL_SCRIPT),
        ("src/scripts/nested.lua", LOAD_LIMITS_NESTED_SCRIPT),
        ("src/scripts/longstr.lua", LOAD_LIMITS_LONG_STR_SCRIPT),
        ("src/scripts/eqchain.lua", eq_chain.as_str()),
        (
            "src/scripts/multilinestr.lua",
            LOAD_LIMITS_MULTILINE_STR_SCRIPT,
        ),
        ("src/scripts/shortcont.lua", LOAD_LIMITS_SHORT_CONT_SCRIPT),
        ("src/scripts/twoupval.lua", two_upval.as_str()),
        (
            "src/scripts/depthfirst.lua",
            LOAD_LIMITS_DEPTH_BEFORE_STR_SCRIPT,
        ),
        (
            "src/scripts/strfirst.lua",
            LOAD_LIMITS_STR_BEFORE_DEPTH_SCRIPT,
        ),
        ("src/main.rs", LOAD_LIMITS_PARITY_RUNNER),
    ] {
        let path = folder.join(file);
        if std::fs::read_to_string(&path).ok().as_deref() != Some(content) {
            std::fs::write(&path, content).expect("write test source");
        }
    }

    let entries = [
        Entry {
            source: Source {
                name: b"@upvalues90".to_vec(),
                text: upvalues90.as_bytes().to_vec(),
            },
            own_globals: false,
        },
        Entry {
            source: Source {
                name: b"@small".to_vec(),
                text: LOAD_LIMITS_SMALL_SCRIPT.as_bytes().to_vec(),
            },
            own_globals: false,
        },
        Entry {
            source: Source {
                name: b"@nested".to_vec(),
                text: LOAD_LIMITS_NESTED_SCRIPT.as_bytes().to_vec(),
            },
            own_globals: false,
        },
        Entry {
            source: Source {
                name: b"@longstr".to_vec(),
                text: LOAD_LIMITS_LONG_STR_SCRIPT.as_bytes().to_vec(),
            },
            own_globals: false,
        },
        Entry {
            source: Source {
                name: b"@eqchain".to_vec(),
                text: eq_chain.as_bytes().to_vec(),
            },
            own_globals: false,
        },
        Entry {
            source: Source {
                name: b"@multilinestr".to_vec(),
                text: LOAD_LIMITS_MULTILINE_STR_SCRIPT.as_bytes().to_vec(),
            },
            own_globals: false,
        },
        Entry {
            source: Source {
                name: b"@shortcont".to_vec(),
                text: LOAD_LIMITS_SHORT_CONT_SCRIPT.as_bytes().to_vec(),
            },
            own_globals: false,
        },
        Entry {
            source: Source {
                name: b"@twoupval".to_vec(),
                text: two_upval.as_bytes().to_vec(),
            },
            own_globals: false,
        },
        Entry {
            source: Source {
                name: b"@depthfirst".to_vec(),
                text: LOAD_LIMITS_DEPTH_BEFORE_STR_SCRIPT.as_bytes().to_vec(),
            },
            own_globals: false,
        },
        Entry {
            source: Source {
                name: b"@strfirst".to_vec(),
                text: LOAD_LIMITS_STR_BEFORE_DEPTH_SCRIPT.as_bytes().to_vec(),
            },
            own_globals: false,
        },
    ];
    let compile_limits = luagee_core::Limits::DEFAULT
        .with_function_upvalues(120)
        .with_syntax_depth(2_000);
    let takes = vec![
        "SumUpvalues".to_owned(),
        "SmallFn".to_owned(),
        "NestedFn".to_owned(),
        "LongStrFn".to_owned(),
        "EqChainFn".to_owned(),
        "MultiStrFn".to_owned(),
        "ShortContFn".to_owned(),
        "FirstOver".to_owned(),
        "SecondOver".to_owned(),
        "DepthFirstFn".to_owned(),
        "StrFirstFn".to_owned(),
    ];
    let host_closed = Host {
        limits: compile_limits,
        takes: takes.clone(),
        ..Host::default()
    };
    let host_open = Host {
        loads_more: true,
        limits: compile_limits,
        takes,
        ..Host::default()
    };
    let closed = compile_hosted(
        &host_closed,
        None,
        &entries,
        &mut Folders::default(),
        &Options {
            fuel: true,
            closed: true,
            ..Options::default()
        },
    )
    .unwrap_or_else(|e| panic!("closed load_limits program failed to compile: {e:#?}"));
    let open = compile_hosted(
        &host_open,
        None,
        &entries,
        &mut Folders::default(),
        &Options {
            fuel: true,
            open: true,
            ..Options::default()
        },
    )
    .unwrap_or_else(|e| panic!("open load_limits program failed to compile: {e:#?}"));

    for (file, content) in [
        ("src/closed_prog.rs", closed.text.as_str()),
        ("src/open_prog.rs", open.text.as_str()),
    ] {
        let path = folder.join(file);
        if std::fs::read_to_string(&path).ok().as_deref() != Some(content) {
            std::fs::write(&path, content).expect("write generated program");
        }
    }
    let manifest = format!(
        "[package]\nname = \"host-load-limits-parity\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n\
         [workspace]\n\n\
         [dependencies]\n\
         luagee = {{ path = {:?}, default-features = false }}\n\
         luagee_aot_rt = {{ path = {:?}, default-features = false, features = [\"open\", \"fuel\", \"send\"] }}\n\n\
         [profile.dev]\nopt-level = 1\ndebug = false\n",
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
        .arg(folder.with_file_name("target_host_load_limits_parity"))
        .output()
        .expect("run load_limits parity binary");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains("LOAD_LIMITS_PARITY_OK"),
        "host load limits parity test failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

const ADOPTION_BOUNDS_SCRIPT: &str = r#"
Count = 0
function Bump()
  Count = Count + 1
  return Count
end
local meta = getmetatable(getfenv(1))
if meta then
  setmetatable(meta, meta)
end
Bump()
"#;

const ADOPTION_BOUNDS_RUNNER: &str = r##"
mod open_prog;

use std::time::{Duration, Instant};

const HASH: [u64; 2] = [0x1122_3344_5566_7788, 0x99aa_bbcc_ddee_ff00];
const SCRIPT: &str = include_str!("scripts/target.lua");

const CHAIN_ATTACK: &[u8] = br#"
local f, meta, n = ...
local G = meta.__index
local t = { __index = G }
for i = 1, n do
  t = setmetatable({ __index = G }, t)
end
setfenv(f, setmetatable({ Count = 10, Bump = f }, t))
return f()
"#;

const REFUSAL_LOOP_ATTACK: &[u8] = br#"
local f, entries, rounds = ...
local big = {}
for i = 1, entries do
  big["k" .. i] = i
end
big.Count = "bad"
for i = 1, rounds do
  setfenv(f, big)
end
local ok = pcall(f)
return ok
"#;

#[derive(Debug, PartialEq)]
struct AttackRecord {
    chain_result: i64,
    chain_fuel: u64,
    loop_ok: bool,
    loop_fuel: u64,
}

macro_rules! run_adoption_bounds {
    ($engine:path, $make_lua:expr, $check_explain:expr) => {{
        use $engine as engine;

        let setup = |lua: &mut engine::Lua| {
            let chunk = lua.load("target", SCRIPT.as_bytes()).expect("load target");
            let env = lua.vm().new_table().expect("env");
            let meta = lua.vm().new_table().expect("meta");
            let globals = lua.globals();
            lua.vm()
                .raw_set_field(meta, b"__index", engine::Value::Table(globals))
                .expect("__index");
            lua.vm().set_metatable(env, Some(meta)).expect("set_metatable");
            lua.pin(engine::Value::Table(env)).expect("pin env");
            lua.pin(engine::Value::Table(meta)).expect("pin meta");
            lua.set_env(chunk, env).expect("set_env");
            lua.begin_tick();
            lua.call(chunk, &[]).expect("init target");
            let bump = lua.vm().raw_get_field(env, b"Bump").expect("Bump");
            (bump, meta)
        };

        // 1. Deep 200,000-table metatable chain passed to setfenv must never overflow native stack.
        let mut lua1 = ($make_lua)();
        let (bump1, meta1) = setup(&mut lua1);
        $check_explain(&mut lua1, true, "chain setup adopts env and meta");
        let chain = lua1.load("chain_attack", CHAIN_ATTACK).expect("load chain");
        lua1.begin_tick();
        let before_chain = lua1.tick_fuel_left();
        let chain_out = lua1
            .call(
                chain,
                &[
                    bump1,
                    engine::Value::Table(meta1),
                    engine::Value::Number(200_000.0),
                ],
            )
            .expect("chain attack finishes cleanly");
        let chain_fuel = before_chain - lua1.tick_fuel_left();
        let chain_result = match chain_out[0] {
            engine::Value::Number(n) => n as i64,
            other => panic!("expected number, got {other:?}"),
        };
        $check_explain(&mut lua1, false, "deep metatable chain refuses adoption");

        // 2. Repeated refused setfenv calls with a 200,000-entry table must stay bounded in wall time.
        let mut lua2 = ($make_lua)();
        let (bump2, _) = setup(&mut lua2);
        $check_explain(&mut lua2, true, "loop setup adopts env and meta");
        let loop_fn = lua2
            .load("refusal_loop", REFUSAL_LOOP_ATTACK)
            .expect("load refusal loop");
        lua2.begin_tick();
        let before_loop = lua2.tick_fuel_left();
        let loop_start = Instant::now();
        let loop_out = lua2
            .call(
                loop_fn,
                &[
                    bump2,
                    engine::Value::Number(200_000.0),
                    engine::Value::Number(60_000.0),
                ],
            )
            .expect("refusal loop finishes cleanly");
        let loop_elapsed = loop_start.elapsed();
        let loop_fuel = before_loop - lua2.tick_fuel_left();
        let loop_ok = match loop_out[0] {
            engine::Value::Boolean(b) => b,
            other => panic!("expected bool, got {other:?}"),
        };
        $check_explain(&mut lua2, false, "refused large table triggers deopt");

        (
            AttackRecord {
                chain_result,
                chain_fuel,
                loop_ok,
                loop_fuel,
            },
            loop_elapsed,
        )
    }};
}

fn main() {
    let i_limits = luagee::Limits::DEFAULT
        .with_memory(256 << 20)
        .with_fuel_per_call(20_000_000)
        .with_fuel_per_tick(20_000_000);
    let (interp_rec, _) = run_adoption_bounds!(
        luagee,
        || {
            luagee::Lua::new(
                i_limits,
                luagee::Keys {
                    hash: HASH,
                    random: 0,
                },
            )
            .expect("interp")
        },
        |_lua: &mut luagee::Lua, _expect_empty: bool, _label: &str| {}
    );

    let a_limits = luagee_aot_rt::host::Limits::DEFAULT
        .with_memory(256 << 20)
        .with_fuel_per_call(20_000_000)
        .with_fuel_per_tick(20_000_000);
    let stack = luagee_aot_rt::host::stack_size(&a_limits);
    let (aot_rec, aot_loop_elapsed) = std::thread::Builder::new()
        .stack_size(stack)
        .spawn(move || {
            run_adoption_bounds!(
                luagee_aot_rt::host,
                || {
                    let mut lua = luagee_aot_rt::host::Lua::open(
                        &open_prog::PROGRAM,
                        a_limits,
                        luagee_aot_rt::host::Keys {
                            hash: HASH,
                            random: 0,
                        },
                    );
                    lua.explain(true);
                    lua
                },
                |lua: &mut luagee_aot_rt::host::Lua, expect_empty: bool, label: &str| {
                    let notes = lua.explained();
                    if expect_empty {
                        assert!(notes.is_empty(), "{label}: unexpected deopt: {notes:?}");
                    } else {
                        assert!(!notes.is_empty(), "{label}: expected deopt, got none");
                    }
                }
            )
        })
        .expect("spawn")
        .join()
        .expect("join");

    assert_eq!(aot_rec, interp_rec, "adoption bounds diverged from interpreter");
    assert_eq!(aot_rec.chain_result, 11);
    assert!(!aot_rec.loop_ok);
    assert!(
        aot_loop_elapsed < Duration::from_secs(10),
        "repeated refused setfenv took too long: {aot_loop_elapsed:?}"
    );
    println!("ADOPTION_BOUNDS_OK");
}
"##;

#[test]
fn hosted_open_adoption_bounds_prevent_stack_overflow_and_unpaid_refusal_work() {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("aot")
        .join("host_adoption_bounds");
    let own = Path::new(env!("CARGO_MANIFEST_DIR"));
    std::fs::create_dir_all(folder.join("src/scripts")).expect("create adoption_bounds dir");
    for (file, content) in [
        ("src/scripts/target.lua", ADOPTION_BOUNDS_SCRIPT),
        ("src/main.rs", ADOPTION_BOUNDS_RUNNER),
    ] {
        let path = folder.join(file);
        if std::fs::read_to_string(&path).ok().as_deref() != Some(content) {
            std::fs::write(&path, content).expect("write test source");
        }
    }

    let host = Host {
        loads_more: true,
        takes: vec!["Bump".to_owned()],
        ..Host::default()
    };
    let entries = [Entry {
        source: Source {
            name: b"@target".to_vec(),
            text: ADOPTION_BOUNDS_SCRIPT.as_bytes().to_vec(),
        },
        own_globals: true,
    }];
    let options = Options {
        fuel: true,
        open: true,
        ..Options::default()
    };
    let compiled = compile_hosted(&host, None, &entries, &mut Folders::default(), &options)
        .unwrap_or_else(|e| panic!("adoption bounds program failed to compile: {e:#?}"));
    let prog_path = folder.join("src/open_prog.rs");
    if std::fs::read_to_string(&prog_path).ok().as_deref() != Some(compiled.text.as_str()) {
        std::fs::write(&prog_path, &compiled.text).expect("write open_prog");
    }
    let manifest = format!(
        "[package]\nname = \"host-adoption-bounds\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n\
         [workspace]\n\n\
         [dependencies]\n\
         luagee = {{ path = {:?}, default-features = false }}\n\
         luagee_aot_rt = {{ path = {:?}, default-features = false, features = [\"open\", \"fuel\"] }}\n\n\
         [profile.dev]\nopt-level = 1\ndebug = false\n",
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
        .arg(folder.with_file_name("target_host_adoption_bounds"))
        .output()
        .expect("run adoption bounds binary");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains("ADOPTION_BOUNDS_OK"),
        "host adoption bounds test failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

const SELECTIVE_EVAL_SCRIPT: &str = r#"
local base_proto = { inherited = 17, deep = 29 }
function base_proto:scale(v)
    return v * self.factor + self.inherited
end

local deep_proto = setmetatable({ mid = 13 }, { __index = base_proto })

-- Hot-compiled helper calling cold functions and host callbacks.
function HotEntry(x)
    local a = ColdFields(x)
    local b = ColdArithmeticAndCompare(x)
    local c = ColdRecursionAndTail(x)
    local d = ColdCoroutines(x)
    return a + b + c + d
end

-- Cold-evaluated: field-slot hints across monomorphic, polymorphic, slotted, __index table,
-- __index function, numeric/nil/NaN keys, tombstones, and observed missing reads.
function ColdFields(seed)
    local acc = 0
    local objs = {
        setmetatable({ factor = 2, extra = 1 }, { __index = base_proto }),
        setmetatable({ extra = 3, factor = 4 }, { __index = base_proto }),
        setmetatable({ z = 9, factor = 5, inherited = 23 }, { __index = deep_proto }),
    }
    for i = 1, 6 do
        local obj = objs[((i + seed) % 3) + 1]
        acc = acc + obj.factor + obj.inherited + obj:scale(i)
        if obj.deep then
            acc = acc + obj.deep
        end
        if obj.missing_field then
            acc = acc + 1000
        end
    end
    -- Tombstone + re-insertion on the same key must not be fooled by a stale slot hint.
    local dyn = { alpha = 10, beta = 20 }
    acc = acc + dyn.alpha + dyn.beta
    dyn.alpha = nil
    if dyn.alpha ~= nil then
        acc = acc + 10000
    end
    dyn.gamma = 30
    dyn.alpha = 40
    acc = acc + dyn.alpha + dyn.gamma
    -- Function __index metamethod & numeric / nil / NaN keys.
    local fn_meta = setmetatable({ [1] = 11, [2] = 22 }, {
        __index = function(_, k)
            if k == "synth" then return 99 end
            return nil
        end,
    })
    acc = acc + fn_meta[1] + fn_meta[2] + fn_meta.synth
    local nan = 0 / 0
    if fn_meta[nil] ~= nil or fn_meta[nan] ~= nil then
        acc = acc + 100000
    end
    -- Observed missing reads on Watched table: direct miss, __index table hit, __index table miss.
    if Watched.hit then acc = acc + Watched.hit end
    if Watched.miss_direct then acc = acc + 1 end
    if Watched.from_proto then acc = acc + Watched.from_proto end
    if Watched.miss_proto then acc = acc + 1 end
    return acc
end

-- Cold-evaluated: direct numeric/nil fast paths and metamethod fallbacks for arithmetic & comparisons.
function ColdArithmeticAndCompare(seed)
    local a, b = seed + 3.5, 2.0
    local acc = (a + b) - (a * b) + (a / b) + (a % b) + (b ^ 3)
    local nan = 0 / 0
    local flags = 0
    if a == a then flags = flags + 1 end
    if nan == nan then flags = flags + 100 end
    if -0.0 == 0.0 then flags = flags + 2 end
    if nil == nil then flags = flags + 4 end
    if a == nil or nil == a then flags = flags + 200 end
    if "hi" == "hi" then flags = flags + 8 end
    if b < a and b <= a and a > b and a >= b then flags = flags + 16 end
    if nan < a or nan <= a or a < nan or a <= nan then flags = flags + 400 end
    if "abc" < "abd" and "abc" <= "abc" then flags = flags + 32 end
    local mt = {
        __add = function(x, y) return x.v + y.v + 1 end,
        __eq = function(x, y) return x.v == y.v end,
        __lt = function(x, y) return x.v < y.v end,
        __le = function(x, y) return x.v <= y.v end,
    }
    local u1 = setmetatable({ v = 5 }, mt)
    local u2 = setmetatable({ v = 5 }, mt)
    local u3 = setmetatable({ v = 8 }, mt)
    acc = acc + (u1 + u3)
    if u1 == u2 then flags = flags + 64 end
    if u1 < u3 and u1 <= u2 and u2 <= u3 then flags = flags + 128 end
    return math.floor(acc) + flags
end

-- Cold-evaluated: recursion, mutual tail calls between cold & hot functions, and error recovery.
function HotTailTarget(n, acc)
    if n <= 0 then
        return acc
    end
    return ColdTailStep(n - 1, acc + n)
end

function ColdTailStep(n, acc)
    if n <= 0 then
        return acc
    end
    return HotTailTarget(n - 1, acc + n * 2)
end

function ColdRecursionAndTail(seed)
    local function rec(k)
        if k <= 0 then return 1 end
        return rec(k - 1) + k
    end
    local ok, err = pcall(function()
        error("cold_boom_" .. tostring(seed))
    end)
    local bonus = (not ok and string.find(err, "cold_boom_", 1, true)) and 7 or 0
    return rec(12) + ColdTailStep(10, seed) + bonus
end

-- Cold-evaluated: coroutine yield/resume across cold own units and host callback calls.
function ColdCoroutines(seed)
    local co = coroutine.create(function(start)
        local x = HotBump(start)
        local y = coroutine.yield(x + 1)
        return HotBump(y) + x
    end)
    local ok1, v1 = coroutine.resume(co, seed)
    local ok2, v2 = coroutine.resume(co, v1 + 5)
    assert(ok1 and ok2)
    return v2
end

function HotBump(n)
    return HostAdd(n, 3)
end

function ColdPanicCaller(x)
    return HostFlaky(x)
end
"#;

const SELECTIVE_EVAL_RUNNER: &str = r##"
#![forbid(unsafe_code)]

mod selective_prog;

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

const SCRIPT: &str = include_str!("scripts/selective.lua");
const HASH: [u64; 2] = [0x1122_3344_5566_7788, 0x99aa_bbcc_ddee_ff00];

#[derive(Debug, PartialEq)]
struct Snapshot {
    results: Vec<f64>,
    fuels: Vec<u64>,
    misses: Vec<Vec<u8>>,
    replaced_res: f64,
    replaced_after: f64,
}

macro_rules! run_selective_suite {
    ($engine:path, $make_lua:expr, $stress:expr) => {{
        use $engine as engine;

        let mut lua = ($make_lua)();
        lua.set_gc_stress($stress);

        let host_add = lua
            .function(
                "HostAdd",
                Arc::new(|vm, args| {
                    let a = vm.check_number(args, 0)?;
                    let b = vm.check_number(args, 1)?;
                    vm.results(&[engine::Value::Number(a + b)])
                }),
            )
            .expect("HostAdd");
        lua.set_global("HostAdd", host_add).expect("set HostAdd");

        let host_flaky = lua
            .function(
                "HostFlaky",
                Arc::new(|vm, args| {
                    let x = vm.check_number(args, 0)?;
                    vm.results(&[engine::Value::Number(x + 1.0)])
                }),
            )
            .expect("HostFlaky");
        lua.set_global("HostFlaky", host_flaky)
            .expect("set HostFlaky");

        // Watched table with a prototype for observed missing reads.
        let misses: Arc<Mutex<Vec<Vec<u8>>>> = Arc::default();
        let watched = {
            let vm = &mut lua.vm();
            let watched = vm.new_table().expect("watched");
            let proto = vm.new_table().expect("proto");
            let meta = vm.new_table().expect("meta");
            vm.raw_set_field(watched, b"hit", engine::Value::Number(5.0))
                .expect("hit");
            vm.raw_set_field(proto, b"from_proto", engine::Value::Number(7.0))
                .expect("from_proto");
            vm.raw_set_field(meta, b"__index", engine::Value::Table(proto))
                .expect("__index");
            vm.set_metatable(watched, Some(meta)).expect("setmeta");
            vm.pin(engine::Value::Table(watched)).expect("pin watched");
            watched
        };
        lua.set_global("Watched", engine::Value::Table(watched))
            .expect("set Watched");
        let obs_misses = Arc::clone(&misses);
        lua.vm()
            .observe_missing_reads(
                &[watched],
                Some(Arc::new(move |_, key| {
                    obs_misses.lock().expect("misses").push(key.to_vec());
                })),
            )
            .expect("observe");

        let chunk = lua.load("selective", SCRIPT.as_bytes()).expect("load");
        lua.begin_tick();
        lua.call(chunk, &[]).expect("init");

        let entry = lua.global("HotEntry").expect("HotEntry");
        let mut results = Vec::new();
        let mut fuels = Vec::new();
        for seed in 1..=4 {
            lua.begin_tick();
            let before = lua.tick_fuel_left();
            let out = lua
                .call(entry, &[engine::Value::Number(f64::from(seed))])
                .expect("HotEntry");
            fuels.push(before - lua.tick_fuel_left());
            let engine::Value::Number(v) = out[0] else {
                panic!("number expected");
            };
            results.push(v);
        }

        // Self-replacing host function called from both hot compiled code and cold evaluated code.
        let collect = lua.global("collectgarbage").expect("collectgarbage");
        lua.pin(collect).expect("pin collect");
        let sentinel = Arc::new(());
        let keep = Arc::clone(&sentinel);
        let replacing_add = lua
            .function(
                "HostAdd",
                Arc::new(move |vm, args| {
                    let _ = &keep;
                    let a = vm.check_number(args, 0)?;
                    let b = vm.check_number(args, 1)?;
                    let globals = vm.globals();
                    vm.raw_set_field(globals, b"HostAdd", engine::Value::Nil)?;
                    let mode = vm.new_string(b"collect")?;
                    vm.call(collect, &[mode])?;
                    let replacement = vm.new_function(
                        "HostAdd2",
                        Arc::new(|vm, args| {
                            let a = vm.check_number(args, 0)?;
                            let b = vm.check_number(args, 1)?;
                            vm.results(&[engine::Value::Number(a + b + 100.0)])
                        }),
                    )?;
                    vm.raw_set_field(globals, b"HostAdd", replacement)?;
                    let out = vm.call(
                        replacement,
                        &[engine::Value::Number(a), engine::Value::Number(b)],
                    )?;
                    vm.results(&out)
                }),
            )
            .expect("replacing HostAdd");
        lua.set_global("HostAdd", replacing_add)
            .expect("set replacing HostAdd");
        let hot_bump = lua.global("HotBump").expect("HotBump");
        lua.begin_tick();
        let engine::Value::Number(replaced_res) =
            lua.call(hot_bump, &[engine::Value::Number(4.0)]).expect("bump1")[0]
        else {
            panic!("number expected");
        };
        lua.collect().expect("collect");
        assert_eq!(Arc::strong_count(&sentinel), 1, "old HostAdd dropped");
        lua.begin_tick();
        let engine::Value::Number(replaced_after) =
            lua.call(hot_bump, &[engine::Value::Number(4.0)]).expect("bump2")[0]
        else {
            panic!("number expected");
        };

        let misses = misses.lock().expect("misses").clone();
        Snapshot {
            results,
            fuels,
            misses,
            replaced_res,
            replaced_after,
        }
    }};
}

fn main() {
    let i_limits = luagee::Limits::DEFAULT
        .with_call_depth(200)
        .with_fuel_per_call(5_000_000)
        .with_fuel_per_tick(20_000_000);
    let a_limits = luagee_aot_rt::host::Limits::DEFAULT
        .with_call_depth(200)
        .with_fuel_per_call(5_000_000)
        .with_fuel_per_tick(20_000_000);

    let baseline = run_selective_suite!(
        luagee,
        || {
            luagee::Lua::new(
                i_limits,
                luagee::Keys {
                    hash: HASH,
                    random: 0,
                },
            )
            .expect("interp")
        },
        luagee::GcStress::Off
    );
    assert_eq!(baseline.replaced_res, 107.0);
    assert_eq!(baseline.replaced_after, 107.0);
    assert_eq!(
        baseline.misses.len(),
        8,
        "2 misses per seed across 4 seeds"
    );

    let stack = luagee_aot_rt::host::stack_size(&a_limits);
    for (i_stress, a_stress) in [
        (luagee::GcStress::Off, luagee_aot_rt::host::GcStress::Off),
        (
            luagee::GcStress::Incremental,
            luagee_aot_rt::host::GcStress::Incremental,
        ),
        (luagee::GcStress::Full, luagee_aot_rt::host::GcStress::Full),
    ] {
        let interp_snap = run_selective_suite!(
            luagee,
            || {
                luagee::Lua::new(
                    i_limits,
                    luagee::Keys {
                        hash: HASH,
                        random: 0,
                    },
                )
                .expect("interp")
            },
            i_stress
        );
        assert_eq!(interp_snap.results, baseline.results, "interp results ({i_stress:?})");
        assert_eq!(interp_snap.misses, baseline.misses, "interp misses ({i_stress:?})");
        assert_eq!(
            (interp_snap.replaced_res, interp_snap.replaced_after),
            (baseline.replaced_res, baseline.replaced_after),
            "interp replacement ({i_stress:?})"
        );
        if i_stress != luagee::GcStress::Full {
            assert_eq!(interp_snap.fuels, baseline.fuels, "interp fuels ({i_stress:?})");
        }

        let aot_snap = std::thread::Builder::new()
            .stack_size(stack)
            .spawn(move || {
                run_selective_suite!(
                    luagee_aot_rt::host,
                    || {
                        luagee_aot_rt::host::Lua::open(
                            &selective_prog::PROGRAM,
                            a_limits,
                            luagee_aot_rt::host::Keys {
                                hash: HASH,
                                random: 0,
                            },
                        )
                    },
                    a_stress
                )
            })
            .expect("spawn")
            .join()
            .expect("join");
        assert_eq!(
            aot_snap, baseline,
            "selective AOT diverged from interpreter under {a_stress:?}"
        );
    }

    // AOT-only: verify cold own-unit lending self-heals after a caught host panic.
    let panic_ok = std::thread::Builder::new()
        .stack_size(stack)
        .spawn(move || {
            let mut lua = luagee_aot_rt::host::Lua::open(
                &selective_prog::PROGRAM,
                a_limits,
                luagee_aot_rt::host::Keys {
                    hash: HASH,
                    random: 0,
                },
            );
            let should_panic = Arc::new(AtomicBool::new(true));
            let flag = Arc::clone(&should_panic);
            let flaky = lua
                .function(
                    "HostFlaky",
                    Arc::new(move |vm, args| {
                        let x = vm.check_number(args, 0)?;
                        assert!(!flag.swap(false, Ordering::Relaxed), "cold panic");
                        vm.results(&[luagee_aot_rt::host::Value::Number(x + 2.0)])
                    }),
                )
                .expect("flaky");
            lua.set_global("HostFlaky", flaky).expect("set flaky");
            let chunk = lua.load("selective", SCRIPT.as_bytes()).expect("load");
            lua.begin_tick();
            lua.call(chunk, &[]).expect("init");
            let caller = lua.global("ColdPanicCaller").expect("ColdPanicCaller");
            assert!(catch_unwind(AssertUnwindSafe(|| {
                let _ = lua.call(caller, &[luagee_aot_rt::host::Value::Number(10.0)]);
            }))
            .is_err());
            lua.begin_tick();
            let res = lua
                .call(caller, &[luagee_aot_rt::host::Value::Number(10.0)])
                .expect("recovered");
            assert_eq!(res, vec![luagee_aot_rt::host::Value::Number(12.0)]);
            true
        })
        .expect("spawn")
        .join()
        .expect("join");
    assert!(panic_ok);
    println!("SELECTIVE_EVAL_OK");
}
"##;

#[test]
fn hosted_selective_hot_evaluator_field_cache_lending_and_fuel_parity() {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("aot")
        .join("host_selective_eval");
    let own = Path::new(env!("CARGO_MANIFEST_DIR"));
    std::fs::create_dir_all(folder.join("src/scripts")).expect("create selective_eval dir");
    for (file, content) in [
        ("src/scripts/selective.lua", SELECTIVE_EVAL_SCRIPT),
        ("src/main.rs", SELECTIVE_EVAL_RUNNER),
    ] {
        let path = folder.join(file);
        if std::fs::read_to_string(&path).ok().as_deref() != Some(content) {
            std::fs::write(&path, content).expect("write test source");
        }
    }

    // Compile only the `Hot*` functions ahead of time; all `Cold*` functions run in the evaluator.
    let hot_lines: std::collections::BTreeSet<(String, u32)> = SELECTIVE_EVAL_SCRIPT
        .lines()
        .enumerate()
        .filter(|(_, line)| line.trim_start().starts_with("function Hot"))
        .map(|(idx, _)| ("@selective".to_owned(), (idx + 1) as u32))
        .collect();
    assert_eq!(hot_lines.len(), 3, "expected 3 Hot* functions");

    let host = Host {
        loads_more: true,
        gives: [
            ("HostAdd", Given::Function),
            ("HostFlaky", Given::Function),
            ("Watched", Given::Anything),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect(),
        takes: vec![
            "HotEntry".to_owned(),
            "HotBump".to_owned(),
            "ColdPanicCaller".to_owned(),
        ],
        ..Host::default()
    };
    let entries = [Entry {
        source: Source {
            name: b"@selective".to_vec(),
            text: SELECTIVE_EVAL_SCRIPT.as_bytes().to_vec(),
        },
        own_globals: false,
    }];
    let options = Options {
        fuel: true,
        open: true,
        hot: Some(hot_lines),
        ..Options::default()
    };
    let compiled = compile_hosted(&host, None, &entries, &mut Folders::default(), &options)
        .unwrap_or_else(|e| panic!("selective eval program failed to compile: {e:#?}"));
    let prog_path = folder.join("src/selective_prog.rs");
    if std::fs::read_to_string(&prog_path).ok().as_deref() != Some(compiled.text.as_str()) {
        std::fs::write(&prog_path, &compiled.text).expect("write selective_prog");
    }
    let manifest = format!(
        "[package]\nname = \"host-selective-eval\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n\
         [workspace]\n\n\
         [dependencies]\n\
         luagee = {{ path = {:?}, default-features = false }}\n\
         luagee_aot_rt = {{ path = {:?}, default-features = false, features = [\"open\", \"fuel\", \"send\"] }}\n\n\
         [profile.dev]\nopt-level = 1\ndebug = false\n",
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
        .arg(folder.with_file_name("target_host_selective_eval"))
        .output()
        .expect("run selective eval binary");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains("SELECTIVE_EVAL_OK"),
        "selective eval test failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
}
