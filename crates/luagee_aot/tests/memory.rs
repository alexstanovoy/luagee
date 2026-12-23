//! What a compiled program does when it may have no more memory: it ends before it has it, and nothing in it can go on.

#[allow(dead_code, reason = "the interpreter's own tests use the rest")]
#[path = "../../luagee/tests/support/corpus.rs"]
mod corpus;
#[allow(dead_code, reason = "each test uses a part of it")]
mod support;

use std::path::Path;

use corpus::{Expectation, Kind};
use luagee::{Limit, Limits};
use luagee_aot::compile::emit::Options;
use support::{Batch, Ended, Program};

/// What the system maps for any program: its own code, the C library, the first pages of everything.
const SYSTEM: usize = 32 << 20;

/// How much a program may map that may have so many bytes. The sum of what it holds stays below a quarter more than
/// that, but the allocator needs some of its own, and a table that grows is there twice for a moment.
fn room(memory: usize) -> usize {
    2 * memory + SYSTEM
}

fn counting_fuel() -> Options {
    Options {
        fuel: true,
        ..Options::default()
    }
}

fn named(name: &str, text: String) -> Program {
    Program {
        name: name.to_owned(),
        folder: Path::new(env!("CARGO_MANIFEST_DIR")).join("tests"),
        chunk: "memory.lua".to_owned(),
        text: text.into_bytes(),
    }
}

fn told(program: &Program, ended: &Ended) -> String {
    let printed: String = String::from_utf8_lossy(&ended.printed)
        .chars()
        .take(200)
        .collect();
    format!(
        "{}: printed {printed:?}, error {:?}",
        program.name, ended.error
    )
}

// --- the interpreter's hostile corpus -----------------------------------------------------------------------

/// Scripts that end otherwise than on the interpreter once they are loaded at run time.
const LOADED_OTHERWISE: [(&str, &str, &str); 2] = [
    (
        "gc_finalizer_reentrant_recursion",
        "error stack overflow",
        "no native call has a limit of its own",
    ),
    (
        "tostring_recursion",
        "error stack overflow",
        "the library's functions make no calls in tail position",
    ),
];

/// Scripts that end otherwise once they are compiled: with what, and why that is as good.
const OTHERWISE: [(&str, &str, &str); 3] = [
    (
        "coroutine_stack_growth",
        "ok",
        "variables nobody uses take no room: a sixth of the memory is enough",
    ),
    (
        "gc_finalizer_reentrant_recursion",
        "error stack overflow",
        "no native call has a limit of its own",
    ),
    (
        "tostring_recursion",
        "error stack overflow",
        "the library's functions make no calls in tail position",
    ),
];

fn ends_as_told(expectation: &Expectation, ended: &Ended) -> bool {
    let error = ended.error.as_deref();
    match expectation {
        Expectation::Limit(Limit::Memory) => error == Some("out of memory"),
        Expectation::Limit(Limit::FuelPerCall | Limit::FuelPerTick) => error == Some("out of fuel"),
        Expectation::Limit(limit) => error == Some(&limit.to_string()),
        Expectation::Error(text) => error.is_some_and(|error| error.contains(text)),
        Expectation::Ok(text) => {
            let printed = String::from_utf8_lossy(&ended.printed);
            error.is_none() && printed.strip_suffix('\n').unwrap_or(&printed) == text
        }
    }
}

/// The script's own expectation, unless there is another.
fn expected(folder: &Path, script: &Program, otherwise: &[(&str, &str, &str)]) -> Expectation {
    let other = otherwise.iter().find(|(name, ..)| *name == script.name);
    let other = other.map(|(_, end, _)| format!("-- expect: {end}").into_bytes());
    let first = other.as_ref().unwrap_or(&script.text);
    corpus::expectation(&folder.join(&script.chunk), first).expect("an expectation")
}

/// Runs every script of the corpus under its limits.
fn check_hostile(build: impl Fn(&[Program]) -> Batch, otherwise: &[(&str, &str, &str)]) {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../luagee/tests/hostile");
    let scripts = Program::all(&folder);
    let batch = build(&scripts);
    let limits = Kind::Hostile.limits();
    let memory = limits.memory.to_string();
    let wrong = support::each(&scripts, |script| {
        let expectation = expected(&folder, script, otherwise);
        // What it takes to fill the memory, or the stack, is another price here, and no part of what those scripts are
        // about.
        let fuel = match &expectation {
            Expectation::Limit(Limit::Memory) => limits.fuel_per_call * 20,
            Expectation::Error(text) if text == "stack overflow" => limits.fuel_per_call * 20,
            _ => limits.fuel_per_call,
        };
        let limits_given = [
            ("LUAGEE_AOT_MEMORY", &memory[..]),
            ("LUAGEE_AOT_FUEL", &fuel.to_string()),
        ];
        let ended = batch.run_within(room(limits.memory), script, &limits_given);
        (!ends_as_told(&expectation, &ended)).then(|| told(script, &ended))
    });
    let wrong: Vec<String> = wrong.into_iter().flatten().collect();
    assert_eq!(wrong, Vec::<String>::new());
}

#[test]
fn hostile_scripts_end_as_on_the_interpreter() {
    let build = |scripts: &[Program]| Batch::build("hostile", scripts, &counting_fuel());
    check_hostile(build, &OTHERWISE);
}

/// The same as sources that show only when a program runs.
#[test]
fn hostile_scripts_loaded_at_run_time_end_as_on_the_interpreter() {
    check_hostile(|_| Batch::launcher(true), &LOADED_OTHERWISE);
}

// --- bombs --------------------------------------------------------------------------------------------------

/// Work that would need all the memory there is, each kind in another way.
const BOMBS: [(&str, &str); 36] = [
    (
        "an array",
        "local t = {}; for i = 1, 1e9 do t[i] = i end; return #t",
    ),
    (
        "an array filled by table.insert",
        "local t = {}; while true do table.insert(t, true) end",
    ),
    (
        "an array filled from its end",
        "local t = {}; for i = 1e9, 1, -1 do t[i] = i end; return #t",
    ),
    (
        "a hash of numbers",
        "local t = {}; for i = 1, 1e9 do t[i + 0.5] = i end; return next(t)",
    ),
    (
        "a hash of strings",
        "local t = {}; for i = 1, 1e9 do t['k' .. i] = i end; return next(t)",
    ),
    (
        "rawset",
        "local t = {}; for i = 1, 1e9 do rawset(t, i * 3, i) end; return next(t)",
    ),
    ("globals", "for i = 1, 1e9 do _G['g' .. i] = i end"),
    ("a chain of tables", "local t; while true do t = { t } end"),
    (
        "tables in a table",
        "local t = {}; for i = 1, 1e9 do t[i] = { i, i, name = i } end; return #t",
    ),
    (
        "tables with constant fields",
        "local t = {}; for i = 1, 1e9 do t[i] = { x = i, y = i } end; return t[1].x",
    ),
    (
        "a table made of varargs",
        "local t = {}; local function f(...) t[#t + 1] = { ... } end; while true do f(1, 2, 3, 4, 5, 6, 7) end",
    ),
    (
        "table.move",
        "local t = { 1, 2, 3, 4 }; while true do table.move(t, 1, #t, #t + 1) end",
    ),
    (
        "a string that doubles",
        "local s = 'x'; while true do s = s .. s end",
    ),
    (
        "a string that grows by a piece",
        "local s = ('x'):rep(1e5); while true do s = s .. 'yyyyyyyyyyyyyyyyyyyy' .. s:sub(1, 1e5) end",
    ),
    (
        "strings kept",
        "local t = {}; for i = 1, 1e9 do t[i] = 'some text that is long enough ' .. i end; return #t",
    ),
    (
        "long strings kept",
        "local t = {}; local s = ('x'):rep(1e5); for i = 1, 1e9 do t[i] = s .. i end; return #t",
    ),
    (
        "string.rep",
        "local n = 3e6; local s = string.rep('x', n); return #string.rep('y', n), s",
    ),
    (
        "strings from string.rep kept",
        "local t = {}; for i = 1, 1e9 do t[i] = ('ab'):rep(5e4 + i) end; return #t",
    ),
    (
        "string.format",
        "local t = {}; for i = 1, 1e9 do t[i] = ('%99d%99d'):format(i, i) end; return #t",
    ),
    (
        "gsub",
        "local s, t = ('x'):rep(1000), {}; for i = 1, 1e9 do t[i] = s:gsub('x', 'xxxxxxxxxx') end; return #t",
    ),
    (
        "table.concat",
        "local s, t = ('x'):rep(1000), {}; for i = 1, 1e9 do t[i] = table.concat({ s, i, s }) end; return #t",
    ),
    (
        "string.char and upper",
        "local t = {}; for i = 1, 1e9 do t[i] = (string.char(i % 256):rep(9000) .. i):upper() end; return #t",
    ),
    (
        "closures",
        "local t = {}; for i = 1, 1e9 do t[i] = function() return i end end; return #t",
    ),
    (
        "closures that share a variable",
        "local f = function() end; for i = 1, 1e9 do local g = f; f = function() return g end end; return f()",
    ),
    (
        "many captured variables",
        "local t = {}; for i = 1, 1e9 do local a, b, c, d = i, i, i, i; t[i] = function() a = a + b + c + d; return a end end; return #t",
    ),
    (
        "coroutines not begun",
        "local t = {}; for i = 1, 1e9 do t[i] = coroutine.create(function() return i end) end; return #t",
    ),
    (
        "coroutines suspended",
        "local t = {}; for i = 1, 1e9 do t[i] = coroutine.wrap(function() coroutine.yield(i) end); t[i]() end; return #t",
    ),
    (
        "coroutines suspended deep inside",
        "local function deep(n, ...) if n == 0 then coroutine.yield() else deep(n - 1, n, ...) end return ... end; local t = {}; for i = 1, 1e9 do t[i] = coroutine.wrap(deep); t[i](100) end; return #t",
    ),
    (
        "values passed on by a recursion",
        "local function f(...) return select('#', ...) + f(1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, ...) end; return f()",
    ),
    (
        "unpack in a recursion",
        "local t = {}; for i = 1, 4000 do t[i] = i end; local function f(...) return f(unpack(t)) + select('#', ...) end; return f()",
    ),
    (
        "string buffers",
        "local new, t = require('string.buffer').new, {}; for i = 1, 1e9 do t[i] = new():put('a text of some length', i) end; return #t",
    ),
    (
        "one string buffer",
        "local b = require('string.buffer').new(); while true do b:put('a text of some length') end",
    ),
    (
        "a table encoded",
        "local t, encode = {}, require('string.buffer').encode; for i = 1, 1e9 do t[i] = encode({ i, tostring(i) }) end; return #t",
    ),
    (
        "userdata",
        "local t = {}; for i = 1, 1e9 do t[i] = newproxy(true) end; return #t",
    ),
    (
        "metatables",
        "local t = {}; for i = 1, 1e9 do t[i] = setmetatable({}, { __index = t }) end; return #t",
    ),
    (
        "objects a finalizer keeps",
        "local kept = {}; while true do local p = newproxy(true); getmetatable(p).__gc = function(o) kept[#kept + 1] = o end end",
    ),
];

/// What tries to go on after its memory is gone. `BOMB` is a function.
const GUARDS: [(&str, &str); 4] = [
    ("pcall", "print(pcall(BOMB))"),
    (
        "xpcall",
        "print(xpcall(BOMB, function(e) print('handled') return e end))",
    ),
    (
        "a coroutine",
        "print(coroutine.resume(coroutine.create(BOMB)))",
    ),
    ("nothing", "print((BOMB)())"),
];

/// The fuel that none of them needs: one that would go on forever ends for want of it.
const ENOUGH: (&str, &str) = ("LUAGEE_AOT_FUEL", "4000000000");

/// Little enough to be used up in a moment.
const LITTLE: usize = 4 << 20;

fn bombs() -> Vec<Program> {
    let mut programs = Vec::new();
    for (what, body) in BOMBS {
        for (guard, call) in GUARDS {
            let call = call.replace("BOMB", &format!("function() {body}\nend"));
            let text = format!("print('start')\n{call}\nprint('after')\n");
            programs.push(named(&format!("{what} under {guard}"), text));
        }
    }
    programs
}

fn check_bombs(programs: &[Program], batch: &Batch) {
    let memory = LITTLE.to_string();
    let limits = [("LUAGEE_AOT_MEMORY", &memory[..]), ENOUGH];
    let little = Limits::DEFAULT.with_memory(LITTLE);
    let wrong = support::each(programs, |program| {
        let ended = batch.run_within(room(LITTLE), program, &limits);
        let stopped =
            ended.printed == b"start\n" && ended.error.as_deref() == Some("out of memory");
        if !stopped {
            return Some(told(program, &ended));
        }
        // The interpreter takes no more of it, either.
        let ended = program.interpret_within(little).0;
        let error = ended.error.as_deref().unwrap_or_default();
        let stopped = ended.printed == b"start\n" && error.contains("ran out of memory");
        (!stopped).then(|| format!("on the interpreter, {}", told(program, &ended)))
    });
    let wrong: Vec<String> = wrong.into_iter().flatten().collect();
    assert_eq!(wrong, Vec::<String>::new());
}

#[test]
fn whatever_a_program_makes_too_much_of_it_ends_before_it_has_it() {
    let programs = bombs();
    let batch = Batch::build("bombs", &programs, &counting_fuel());
    check_bombs(&programs, &batch);
}

#[test]
fn whatever_loaded_code_makes_too_much_of_it_ends_before_it_has_it() {
    check_bombs(&bombs(), &Batch::launcher(true));
}

// --- what fits ----------------------------------------------------------------------------------------------

/// Programs that keep so many of something at once.
const KEEPERS: [(&str, &str); 12] = [
    (
        "numbers in an array",
        "local t = {}; for i = 1, 1e5 do t[i] = i end",
    ),
    (
        "numbers in a hash",
        "local t = {}; for i = 1, 5e4 do t[i * 7 + 0.5] = i end",
    ),
    (
        "strings in an array",
        "local t = {}; for i = 1, 2e4 do t[i] = 'a text of some length ' .. i end",
    ),
    (
        "strings as keys",
        "local t = {}; for i = 1, 2e4 do t['a key ' .. i] = true end",
    ),
    (
        "small tables",
        "local t = {}; for i = 1, 2e4 do t[i] = { i } end",
    ),
    (
        "tables with fields",
        "local t = {}; for i = 1, 1e4 do t[i] = { x = i, y = i, name = 'n' } end",
    ),
    (
        "closures",
        "local t = {}; for i = 1, 2e4 do t[i] = function() return i end end; assert(t[5]() == 5)",
    ),
    (
        "coroutines not begun",
        "local t = {}; for i = 1, 5e3 do t[i] = coroutine.create(function() return i end) end; assert(coroutine.resume(t[5]))",
    ),
    (
        "coroutines suspended",
        "local t = {}; for i = 1, 2e3 do t[i] = coroutine.wrap(function() coroutine.yield(i) return i end); t[i]() end; assert(t[5]() == 5)",
    ),
    ("one long text", "local t = ('x'):rep(3e6) .. #arg"),
    (
        "a string buffer",
        "local t = require('string.buffer').new(); for i = 1, 1e5 do t:put('a text of some length') end",
    ),
    (
        "userdata",
        "local t = {}; for i = 1, 5e3 do t[i] = newproxy(true) end",
    ),
];

/// The least memory a program ends well with, to a sixteenth.
fn least(passes: impl Fn(usize) -> bool) -> usize {
    let (mut fails, mut enough) = (Limits::MIN_MEMORY, 64 << 20);
    assert!(passes(enough), "it needs more than anybody thought");
    while enough - fails > enough / 16 {
        let middle = fails + (enough - fails) / 2;
        if passes(middle) {
            enough = middle;
        } else {
            fails = middle;
        }
    }
    enough
}

#[test]
fn a_program_fits_into_about_as_much_memory_as_on_the_interpreter() {
    let programs: Vec<Program> = KEEPERS
        .iter()
        .map(|(name, body)| {
            let text = format!("local arg = {{ ... }}\n{body}\ncollectgarbage()\nprint(type(t))\n");
            named(name, text)
        })
        .collect();
    let batch = Batch::build("keepers", &programs, &Options::default());
    let wrong = support::each(&programs, |program| {
        let compiled = least(|memory| {
            let memory = memory.to_string();
            let ended = batch.run(program, &[("LUAGEE_AOT_MEMORY", &memory)]);
            assert!(
                matches!(ended.error.as_deref(), None | Some("out of memory")),
                "{}",
                told(program, &ended)
            );
            ended.error.is_none()
        });
        let interpreted = least(|memory| {
            let limits = Limits::DEFAULT.with_memory(memory);
            program.interpret_within(limits).0.error.is_none()
        });
        let near = compiled <= interpreted * 2 && interpreted <= compiled * 5;
        (!near).then(|| format!("{}: {compiled} and {interpreted}", program.name))
    });
    let wrong: Vec<String> = wrong.into_iter().flatten().collect();
    assert_eq!(wrong, Vec::<String>::new());
}

/// Programs that make far more than they keep, each in a place of its own.
const WASTERS: [(&str, &str); 14] = [
    (
        "in a loop",
        "local n = 0; for i = 1, 3e5 do local t = { i, i }; n = n + #t end; print(n)",
    ),
    (
        "text in a loop",
        "local n = 0; for i = 1, 2e5 do local s = 'some text ' .. i; n = n + #s end; print(n)",
    ),
    (
        "long text in a loop",
        "local n = 0; for i = 1, 2e3 do local s = ('x'):rep(1e5 + i); n = n + #s end; print(n)",
    ),
    (
        "arrays that grow in a loop",
        "local n = 0; for i = 1, 500 do local t = {}; for k = 1, 1000 do t[k] = k end; n = n + #t end; print(n)",
    ),
    (
        "closures in a loop",
        "local n = 0; for i = 1, 3e5 do local f = function() return i end; n = n + f() end; print(n)",
    ),
    (
        "coroutines in a loop",
        "local n = 0; for i = 1, 5e4 do local f = coroutine.wrap(function(a) coroutine.yield(a) end); n = n + f(i) end; print(n)",
    ),
    (
        "coroutines that end in a loop",
        "local n = 0; for i = 1, 5e4 do local f = coroutine.wrap(function(a) return a end); n = n + f(i) end; print(n)",
    ),
    (
        "buffers in a loop",
        "local new, n = require('string.buffer').new, 0; for i = 1, 5e4 do local b = new(); b:put('text', i); n = n + #b end; print(n)",
    ),
    (
        "one buffer filled and read",
        "local b, n = require('string.buffer').new(), 0; for i = 1, 2e5 do b:put('some text'); n = n + #b:get(9) end; print(n)",
    ),
    (
        "going down a recursion",
        "local function down(n) local s = 'text ' .. n; if n == 0 then return 0 end; return down(n - 1) + #s end; local n = 0; for i = 1, 50 do n = n + down(5000) end; print(n)",
    ),
    (
        "coming back from a recursion",
        "local function up(n) if n == 0 then return '' end; return up(n - 1) .. 'x' .. n end; print(#up(9000))",
    ),
    (
        "several values coming back from a recursion",
        "local function up(n, ...) if n == 0 then return '', ... end; local s, k = up(n - 1, ...); return s .. 'x' .. n, k + 1, ... end; print(#up(9000, 1, 2), select('#', up(9, 1, 2)))",
    ),
    (
        "errors that go through protected calls",
        "local function up(n) if n == 0 then error('x') end; local ok, e = pcall(up, n - 1); error(e .. 'yyyyyyyy', 0) end; print(#select(2, pcall(up, 4000)))",
    ),
    (
        "errors that go through handlers",
        "local try = xpcall; local function up(n) if n == 0 then error('x') end; local ok, e = try(function() return up(n - 1) end, function(e) return e .. 'yy' end); error(e .. 'yyyyyyyy', 0) end; print(#select(2, pcall(up, 1500)))",
    ),
];

fn wasters() -> Vec<Program> {
    let programs = WASTERS.iter();
    programs
        .map(|(name, body)| named(name, (*body).to_owned()))
        .collect()
}

fn check_wasters(programs: &[Program], batch: &Batch) {
    batch.check(
        programs,
        |program| {
            program
                .interpret_within(Limits::DEFAULT.with_memory(4 << 20))
                .0
        },
        &[
            &[("LUAGEE_AOT_MEMORY", "4194304")],
            &[("LUAGEE_AOT_MEMORY", "2097152")],
        ],
    );
}

#[test]
fn garbage_takes_no_memory_wherever_it_is_made() {
    let programs = wasters();
    let batch = Batch::build("wasters", &programs, &Options::default());
    check_wasters(&programs, &batch);
}

#[test]
fn garbage_of_loaded_code_takes_no_memory_wherever_it_is_made() {
    check_wasters(&wasters(), &Batch::launcher(false));
}

/// Texts longer than a string may be, each made in another way; `s` and `t` have half of that.
const LONG: [&str; 15] = [
    "s .. t .. 'x'",
    "s:rep(3)",
    "('x'):rep(3e6, 'yy')",
    "table.concat({ s, t, s })",
    "table.concat({ s, s }, t)",
    "s:gsub('x', 'xxx')",
    "s:gsub('.+', '%0%0%0')",
    "s:gsub('x', function() return 'xxx' end)",
    "s:gsub(('x'):rep(1), 'xxx')",
    "('%s%s%s'):format(s, t, s)",
    "('%q'):format(('\\n'):rep(3e6))",
    "tostring(setmetatable({}, { __tostring = function() return s .. t .. s end }))",
    "require('string.buffer').encode({ s, t, s })",
    "require('string.buffer').new():put(s, t, s)",
    "require('string.buffer').new():put(s, t):put(s):tostring()",
];

#[test]
fn a_text_that_is_too_long_is_an_error_in_the_interpreters_words() {
    let programs: Vec<Program> = LONG
        .iter()
        .enumerate()
        .map(|(i, made)| {
            let text = format!(
                "local s, t = ('x'):rep(2 ^ 21), ('y'):rep(2 ^ 21)\nprint(pcall(function() return #tostring(({made})) end))\nprint(#(s .. t))\n"
            );
            named(&format!("long {i}"), text)
        })
        .collect();
    let batch = Batch::build("long", &programs, &Options::default());
    batch.check(&programs, Program::interpret, &[&[]]);
    Batch::launcher(false).check(&programs, Program::interpret, &[&[]]);
}
