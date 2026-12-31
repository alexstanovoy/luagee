//! What the compiler refuses when a program must know all its code, and how it says so: every refusal names the file,
//! the line and the expression. For any other program the same are the reasons why it brings along what loads code at run
//! time. Nothing here is built or run.

use std::path::PathBuf;

use luagee_aot::compile::emit::Options;
use luagee_aot::compile::{Folders, Resolver, Source, compile};

/// Modules by name, files by path.
struct Files(&'static [(&'static str, &'static str)]);

impl Files {
    fn source(&self, name: &str) -> Option<Source> {
        let (_, text) = self.0.iter().find(|(known, _)| *known == name)?;
        Some(Source {
            name: format!("@{name}").into_bytes(),
            text: text.as_bytes().to_vec(),
        })
    }

    fn beginning(&self, stem: &str) -> Option<Vec<String>> {
        Some(
            self.0
                .iter()
                .filter(|(name, _)| name.starts_with(stem))
                .map(|(name, _)| (*name).to_owned())
                .collect(),
        )
    }
}

impl Resolver for Files {
    fn module(&mut self, name: &str) -> Option<Source> {
        self.source(name)
    }
    fn file(&mut self, path: &str) -> Option<Source> {
        self.source(path)
    }
    fn modules(&mut self, stem: &str) -> Option<Vec<String>> {
        self.beginning(stem)
    }
    fn files(&mut self, stem: &str) -> Option<Vec<String>> {
        self.beginning(stem)
    }
}

fn compiled(
    text: &str,
    files: &'static [(&'static str, &'static str)],
    options: &Options,
) -> Result<String, Vec<String>> {
    let main = Source {
        name: b"@main.lua".to_vec(),
        text: text.as_bytes().to_vec(),
    };
    let options = Options {
        closed: true,
        ..options.clone()
    };
    let result = compile(&main, &mut Files(files), &options).map(|compiled| compiled.text);
    let refused: Result<String, Vec<String>> =
        result.map_err(|errors| errors.iter().map(ToString::to_string).collect());
    // Unless it is told not to, it compiles the program all the same, and gives the same reasons.
    let options = Options {
        closed: false,
        ..options
    };
    if let Ok(compiled) = compile(&main, &mut Files(files), &options) {
        let told = compiled.loads.iter().map(ToString::to_string);
        let told: Vec<String> = told.collect();
        assert_eq!(told, refused.clone().err().unwrap_or_default());
        let loads = compiled.text.contains("LOADING");
        assert_eq!(
            loads,
            refused.is_err(),
            "it brings that only if it needs it"
        );
    }
    refused
}

fn refusals(text: &str, files: &'static [(&'static str, &'static str)]) -> Vec<String> {
    compiled(text, files, &Options::default())
        .err()
        .unwrap_or_default()
}

#[track_caller]
fn refuses(text: &str, expected: &str) {
    assert_eq!(refusals(text, &[]), [expected], "{text}");
}

#[test]
fn source_text_that_a_run_computes_is_refused_where_it_is_loaded() {
    refuses(
        "local n = tostring(os)\nreturn loadstring('return ' .. n)()",
        "main.lua:2: source text that is not a constant: `\"return \" .. n`",
    );
    refuses(
        "load(function() return nil end)",
        "main.lua:1: source text that is not a constant: `function`",
    );
    refuses(
        "loadstring('return 1', tostring(math.random(3)))",
        "main.lua:1: a chunk name that is not a constant: `tostring(math.random(3))`",
    );
}

#[test]
fn a_refusal_in_a_module_names_the_modules_file_and_line() {
    let files = &[(
        "eval",
        "local M = {}\nfunction M.run(text)\n  return loadstring('return ' .. text)()\nend\nreturn M",
    )];
    assert_eq!(
        refusals(
            "print(require('eval').run(tostring(math.random(9))))",
            files
        ),
        ["eval:3: source text that is not a constant: `\"return \" .. text`"]
    );
}

#[test]
fn modules_and_files_whose_names_nobody_knows_are_refused() {
    refuses(
        "require(tostring(math.random(3)))",
        "main.lua:1: require of a module whose name is not a constant: `tostring(math.random(3))`",
    );
    refuses(
        "dofile(tostring(math.random(3)))",
        "main.lua:1: dofile of a file whose name is not a constant: `tostring(math.random(3))`",
    );
}

/// The modules beginning with the text were taken for all there are.
#[test]
fn a_module_whose_name_begins_with_a_number_or_known_text_is_refused() {
    let refused = refusals(
        "local function name(i) if i > 1 then return i end return 'm' .. tostring(i) end\nfor i = 1, 2 do print(require(name(i) .. 'x')) end",
        &[("m1x", "return 'first'"), ("2x", "return 'second'")],
    );
    assert_eq!(
        refused,
        ["main.lua:2: require of a module whose name is not a constant: `name(i) .. \"x\"`"]
    );
}

#[test]
fn a_file_that_is_not_there_is_refused() {
    refuses(
        "dofile('config.lua')",
        "main.lua:1: dofile of a file that is not there: config.lua: `dofile(\"config.lua\")`",
    );
    refuses(
        "local f = loadfile('config.lua')",
        "main.lua:1: loadfile of a file that is not there: config.lua: `loadfile(\"config.lua\")`",
    );
}

#[test]
fn no_name_leads_out_of_the_programs_folders() {
    let folder = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("folders");
    let inside = folder.join("program");
    std::fs::create_dir_all(inside.join("part")).expect("a folder");
    for (path, text) in [
        ("secret.lua", "return 1"),
        ("program/part/a.lua", "return 2"),
    ] {
        std::fs::write(folder.join(path), text).expect("a file");
    }
    let absolute = folder.join("secret.lua").to_string_lossy().into_owned();
    let mut folders = Folders(vec![inside.clone()]);
    for name in ["part/a.lua", "part/a", "./part/a.lua"] {
        assert!(folders.file(name).is_some(), "{name}");
    }
    for name in ["../secret.lua", "part/../../secret", &absolute, ""] {
        assert!(folders.file(name).is_none(), "{name}");
        assert!(folders.module(name).is_none(), "{name}");
        assert_eq!(folders.files(name), Some(Vec::new()), "{name}");
    }
    #[cfg(unix)]
    {
        let link = inside.join("part/link.lua");
        if !link.exists() {
            std::os::unix::fs::symlink(folder.join("secret.lua"), &link).expect("a link");
        }
        assert!(folders.file("part/link.lua").is_none());
    }
}

#[test]
fn a_file_named_without_a_folder_has_its_modules_beside_it() {
    let mut here = Folders(vec![PathBuf::new()]);
    assert!(here.file("tests/programs/closures.lua").is_some());
    assert!(here.module("tests.programs.closures").is_some());
    let files = here.files("tests/programs/clos").expect("a list");
    assert!(files.contains(&"tests/programs/closures.lua".to_owned()));
}

#[test]
fn a_module_that_is_not_there_is_left_to_the_run_as_a_program_may_do_without_it() {
    assert_eq!(
        refusals(
            "print(pcall(require, 'socket')) local ok = pcall(require, 'socket.' .. tostring(os))",
            &[]
        ),
        Vec::<String>::new()
    );
}

#[test]
fn sources_that_do_not_parse_are_refused_with_their_own_place() {
    refuses(
        "local t = {\n  1, 2\nprint(t)",
        "main.lua:3: '}' expected (to close '{' at line 1) near 'print'",
    );
    let files = &[("broken", "local x = 1\nlocal y = = 2")];
    let expected = "main.lua:2: a file that does not compile: broken:2: unexpected symbol near '=': `require(\"broken\")`";
    assert_eq!(
        refusals("local a = 1\nrequire('broken')", files),
        [expected]
    );
}

#[test]
fn loaders_called_through_other_functions_are_refused_unless_they_show_what_they_load() {
    refuses(
        "print(pcall(loadstring, 'return ' .. tostring(os)))",
        "main.lua:1: loadstring called by another function, which does not show what it loads: \
         `pcall(loadstring, \"return \" .. tostring(os))`",
    );
    let files = &[("a", "return 1")];
    assert_eq!(
        refusals("print(pcall(require, 'a'))", files),
        Vec::<String>::new()
    );
}

#[test]
fn environments_of_levels_nobody_knows_are_refused() {
    refuses(
        "print(getfenv(3))",
        "main.lua:1: getfenv of a level other than 0, 1 and 2: `getfenv(3)`",
    );
    refuses(
        "local function set(n) setfenv(n, {}) end\nset(1) set(2)",
        "main.lua:1: setfenv of a level other than 0, 1 and 2: `setfenv(n, {})`",
    );
    refuses(
        "local function asks()\n  return getfenv(2)\nend\nprint(pcall(asks))",
        "main.lua:2: getfenv of the calling function, which may be one of the library or the host: `getfenv(2)`",
    );
}

/// A number, or a text that is one: `pcall` and others that call for the program are functions with a level, too.
#[test]
fn levels_that_go_through_other_functions_are_refused() {
    let programs = [
        ("getfenv", "print(pcall(getfenv, '999'))"),
        (
            "getfenv",
            "local get = getfenv; local function f() setfenv(1, {X = 1, get = get, pcall = pcall}); return pcall(get, '2') end; print(f())",
        ),
        ("getfenv", "print(pcall(getfenv, ' 0x1 '))"),
        ("getfenv", "print(pcall(getfenv, '1.5'))"),
        ("getfenv", "print(pcall(getfenv, 1.5))"),
        (
            "getfenv",
            "print(pcall(getfenv, math.random() > 2 and 'bad' or '3'))",
        ),
        (
            "getfenv",
            "local level = tostring(math.random(0, 1)); print(pcall(getfenv, level))",
        ),
        (
            "getfenv",
            "for _, level in ipairs({'0', '1'}) do print(pcall(getfenv, level)) end",
        ),
        ("setfenv", "print(pcall(setfenv, '1', {}))"),
        // The globals of everything cannot be replaced.
        ("setfenv", "print(pcall(setfenv, 0, {}))"),
        ("setfenv", "print(pcall(setfenv, '0', {}))"),
        ("setfenv", "print(pcall(setfenv, '-0.5', {}))"),
    ];
    for (name, text) in programs {
        let told = refusals(text, &[]);
        let what = format!("main.lua:1: {name} of a level, called by another function");
        assert!(
            told.iter().any(|line| line.starts_with(&what)),
            "{text}: {told:?}"
        );
    }
}

#[test]
fn levels_that_may_be_something_else_are_refused() {
    let set = "local function set(level) setfenv(level, {}) end; ";
    let get = "local function get(level) return getfenv(level) end; ";
    for text in [
        format!("{get}get(2) get(nil)"),
        format!("{get}get(0) get('1')"),
        format!("{get}get(1) get({{}})"),
        format!("{set}set(1) set('1')"),
        format!("{set}set(nil)"),
        format!("{set}set(0)"),
    ] {
        let told = refusals(&text, &[]);
        assert!(
            told.iter()
                .any(|line| line.contains("of a level other than 0, 1 and 2")),
            "{text}: {told:?}"
        );
    }
}

#[test]
fn the_globals_of_a_function_that_may_be_nil_are_refused_where_there_are_several() {
    let what = "main.lua:1: getfenv of what may be nil, where the globals may be others";
    refuses(
        "local get = getfenv; local function f(g) setfenv(1, {}); return get(g) end; f(nil) f(function() end)",
        &format!("{what}: `get(g)`"),
    );
    refuses(
        "local get = getfenv; local function f() setfenv(1, {}); for env in get do return env end end; f()",
        what,
    );
}

#[test]
fn searchers_for_modules_are_refused() {
    refuses(
        "table.insert(package.loaders, function() end)",
        "main.lua:1: a searcher added to package.loaders, though modules are found when the program is compiled: \
         `table.insert(package.loaders, function)`",
    );
    let what = "main.lua:1: package.loaders replaced, though modules are found when the program is compiled";
    refuses("package.loaders = {}", &format!("{what}: `{{}}`"));
    refuses(
        "for _, k in ipairs({ ... }) do package[k] = 1 end",
        &format!("{what}: `1`"),
    );
}

/// What else is in `package` changes nothing about where modules come from.
#[test]
fn a_path_for_modules_is_no_searcher() {
    let told = refusals(
        "package.path = './?.lua' package.cpath = '' print(package.path)",
        &[],
    );
    assert_eq!(told, Vec::<String>::new());
}

/// A refused call seems never to return, so the code after it seems not to run: what only that code makes must not turn
/// the refusal into code for less than the program does.
#[test]
fn a_refusal_does_not_go_because_of_what_it_hides() {
    let text = "local f = {}\n\
                for i = 1, 3 do f[i] = function(x) A = (A or 8) + 1 return A, getfenv(x) end end\n\
                local n, env = f[2](1)\n\
                assert(env.A == 9)\n\
                n, env = f[2](0)\n\
                print(env.A)";
    refuses(
        text,
        "main.lua:2: getfenv of a level other than 0, 1 and 2: `getfenv(x)`",
    );
}

/// Values nobody knows make many calls doubtful: as long as something is certain to fail, only that is told.
#[test]
fn doubts_are_told_only_when_nothing_is_certain() {
    let doubt =
        "local f = math.random() > 0.5 and loadstring or print\nlocal t = {f}\nt[1]('return 1')";
    let told = refusals(doubt, &[]);
    assert!(
        !told.is_empty() && told.iter().all(|line| line.starts_with("main.lua:3: ")),
        "{told:?}"
    );
    let certain = format!("{doubt}\nloadstring('return ' .. tostring(os))");
    assert_eq!(
        refusals(&certain, &[]),
        ["main.lua:4: source text that is not a constant: `\"return \" .. tostring(os)`"]
    );
}

#[test]
fn a_call_its_author_vouches_for_is_compiled() {
    let text = "local function eval(text)\n  return loadstring(text)()\nend\nif select('#', ...) > 5 then print(eval(tostring(...))) end";
    refuses(
        text,
        "main.lua:2: source text that is not a constant: `text`",
    );
    let options = Options {
        unreached: vec![("main.lua".to_owned(), 2)],
        ..Options::default()
    };
    assert!(compiled(text, &[], &options).is_ok());
}

/// A large program that is refused is refused at thousands of places. They are told of in the order of their lines, each
/// once, though every pass over the program comes by them; finding out which are new takes no look at all the others.
#[test]
fn thousands_of_refusals_are_told_once_each_and_in_order() {
    const FUNCTIONS: usize = 150;
    const SITES: usize = 200;
    let (mut lines, mut expected) = (vec!["local n = tostring(os)".to_owned()], Vec::new());
    for f in 0..FUNCTIONS {
        lines.push(format!("local function load_{f}()"));
        for site in 0..SITES {
            let source = format!("n .. {}", f * SITES + site);
            // What follows a call that is refused seems not to run.
            lines.push(format!("if n == '{site}' then loadstring({source}) end"));
            expected.push(format!(
                "main.lua:{}: source text that is not a constant: `{source}`",
                lines.len()
            ));
        }
        lines.push(format!("end load_{f}() load_{f}()"));
    }
    let main = Source {
        name: b"@main.lua".to_vec(),
        text: lines.join("\n").into_bytes(),
    };
    let options = Options {
        closed: true,
        ..Options::default()
    };
    let refused = compile(&main, &mut Files(&[]), &options).expect_err("it loads sources");
    let refused: Vec<String> = refused.iter().map(ToString::to_string).collect();
    assert_eq!(refused.len(), FUNCTIONS * SITES);
    assert!(refused == expected);
}

const LOOPS: &str = "local s = 0\nlocal function add(n) for i = 1, n do s = s + i end while s > 10 do s = s - 1 end return s end\nprint(add(10))";

#[test]
fn fuel_is_counted_only_when_asked_for() {
    let plain = compiled(LOOPS, &[], &Options::default()).expect("it compiles");
    assert!(!plain.contains("burn") && !plain.contains("fuel"));
    let options = Options {
        fuel: true,
        ..Options::default()
    };
    let counting = compiled(LOOPS, &[], &options).expect("it compiles");
    // The main chunk, function entry, `for` body, `while` header, `while` body, and trailing `return s`.
    assert_eq!(counting.matches("vm.burn(").count(), 6);
}

/// Nothing of the compiler's own hashing or timing shows in what it prints.
#[test]
fn the_same_program_always_gives_the_same_rust() {
    let text = include_str!("programs/tables_from_data.lua");
    let print = || compiled(text, &[], &Options::default()).expect("it compiles");
    let first = print();
    for _ in 0..3 {
        // Each thread has hash keys of its own.
        assert!(
            std::thread::scope(|scope| scope.spawn(print).join().expect("it compiles")) == first
        );
    }
}

#[test]
fn generated_code_forbids_unsafe_code() {
    let text = compiled(LOOPS, &[], &Options::default()).expect("it compiles");
    assert!(text.lines().any(|line| line == "#![forbid(unsafe_code)]"));
}

#[test]
fn tail_chained_fenv_levels_are_refused_in_closed_mode() {
    refuses(
        "local function asks() return getfenv(1) end\nlocal function mid() return asks() end\nlocal function outer() local e = mid() return e end\nprint(outer())",
        "main.lua:1: getfenv of the calling function, reached through a tail call: `getfenv(1)`",
    );
    refuses(
        "local function sets(e) return setfenv(1, e) end\nlocal function mid(e) return sets(e) end\nlocal function outer() local f = mid({}) return f end\nprint(outer())",
        "main.lua:1: setfenv of the calling function, reached through a tail call: `setfenv(1, e)`",
    );
    refuses(
        "local function asks() local e = getfenv(2) return e end\nlocal function mid() return asks() end\nlocal function outer() local e = mid() return e end\nprint(outer())",
        "main.lua:1: getfenv of the calling function, reached through a tail call: `getfenv(2)`",
    );
    refuses(
        "return getfenv(1)",
        "main.lua:1: getfenv of the calling function, which may be one of the library or the host: `getfenv(1)`",
    );
}

#[test]
fn module_chunk_fenv_levels_are_refused_in_closed_mode() {
    assert_eq!(
        refusals(
            "local function outer() local e = require('mod_tail') return e end\nprint(outer())",
            &[("mod_tail", "return getfenv(1)")],
        ),
        [
            "mod_tail:1: getfenv of the calling function, which may be one of the library or the host: `getfenv(1)`"
        ]
    );
    assert_eq!(
        refusals(
            "print(pcall(function() local f = require('mod_set') return f end))",
            &[("mod_set", "return setfenv(1, {})")],
        ),
        [
            "mod_set:1: setfenv of the calling function, which may be one of the library or the host: `setfenv(1, {})`"
        ]
    );
    assert_eq!(
        refusals(
            "local function outer() local e = require('mod_get2') return e end\nprint(outer())",
            &[("mod_get2", "local e = getfenv(2)\nreturn e")],
        ),
        [
            "mod_get2:1: getfenv of the calling function, which may be one of the library or the host: `getfenv(2)`"
        ]
    );
}
