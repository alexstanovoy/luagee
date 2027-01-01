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
use support::{Batch, Ended, Program, SEEDS};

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

/// Scripts that end otherwise once they are compiled: with what, and why that is as good.
const OTHERWISE: [(&str, &str, &str); 3] = [
    (
        "coroutine_stack_growth",
        "ok",
        "variables nobody uses take no room: a sixth of the memory is enough",
    ),
    (
        "sort_huge",
        "limit fuel_per_call",
        "8-byte values hold twice as many array entries before 16 MiB, exhausting identical 5M fuel first",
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
        let fuel = limits.fuel_per_call;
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
    check_hostile(|_| Batch::launcher(true), &[]);
}

// --- bombs --------------------------------------------------------------------------------------------------

/// Work that would need all the memory there is, each kind in another way.
const BOMBS: [(&str, &str); 48] = [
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
    (
        "a plain text looked for in itself",
        "local s = ('a'):rep(3 * 2 ^ 20); return s:find(s, 1, true)",
    ),
    // Texts under way: code of the program runs in the middle of each, and begins another.
    (
        "substitutions within substitutions",
        "local s = ('x'):rep(5e5); local function f(d) if d == '1' then return s end; string.gsub('12', '.', f); return '' end; f()",
    ),
    (
        "substitutions by a pattern made at run time within others",
        "local s, p = ('x'):rep(5e5), ('.'):rep(1); local function f(d) if d == '1' then return s end; string.gsub('12', p, f); return '' end; f()",
    ),
    (
        "substitutions by a table within others",
        "local s, t = ('x'):rep(5e5), setmetatable({}, {}); getmetatable(t).__index = function(_, d) if d == '1' then return s end; string.gsub('12', '.', t); return '' end; string.gsub('12', '.', t)",
    ),
    (
        "short texts within others, more than nesting has room for",
        "local s = ('x'):rep(6e4); local function f(d) if d == '1' then return s end; string.gsub('12', '.', f); return '' end; f()",
    ),
    (
        "formats within formats",
        "local s, o = ('x'):rep(5e5), setmetatable({}, {}); getmetatable(o).__tostring = function() return string.format('%s%s', s, o) end; return string.format('%s%s', s, o)",
    ),
    (
        "formats made at run time within others",
        "local s, o, f = ('x'):rep(5e5), setmetatable({}, {}), ('%s'):rep(2); getmetatable(o).__tostring = function() return f:format(s, o) end; return f:format(s, o)",
    ),
    (
        "lines printed within lines",
        "local s, o = ('x'):rep(5e5), setmetatable({}, {}); getmetatable(o).__tostring = function() print(s, o) return '' end; print(s, o)",
    ),
    (
        "buffers given objects that give objects to buffers",
        "local new, s, o = require('string.buffer').new, ('x'):rep(5e5), setmetatable({}, {}); getmetatable(o).__tostring = function() new():put(s, o) return '' end; new():put(s, o)",
    ),
    (
        "formats put into buffers within others",
        "local new, s, o = require('string.buffer').new, ('x'):rep(5e5), setmetatable({}, {}); getmetatable(o).__tostring = function() new():putf('%s%s', s, o) return '' end; new():putf('%s%s', s, o)",
    ),
    (
        "sources read within others",
        "local s = '--' .. ('x'):rep(5e5); local function source() local n = 0; return function() n = n + 1; if n == 1 then return s end; load(source()) end end; load(source())",
    ),
    (
        "modules looked for within others",
        "local s, n = ('x'):rep(5e5), 0; package.loaders = { function() return s end, function() n = n + 1; pcall(require, 'm' .. n) end }; require('m')",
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
    check_bombs_within(LITTLE, programs, batch);
    let mut nested = bombs();
    nested.retain(|program| program.name.contains(" within "));
    check_bombs_within(LITTLE / 2, &nested, batch);
}

fn check_bombs_within(memory: usize, programs: &[Program], batch: &Batch) {
    let text = memory.to_string();
    let limits = [("LUAGEE_AOT_MEMORY", &text[..]), ENOUGH];
    let little = Limits::DEFAULT.with_memory(memory);
    let wrong = support::each(programs, |program| {
        let ended = batch.run_within(room(memory), program, &limits);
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
fn whatever_a_function_that_was_left_makes_too_much_of_it_ends_before_it_has_it() {
    let programs = bombs();
    let batch = Batch::build_left("bombs_left", &programs, &counting_fuel());
    check_bombs(&programs, &batch);
}

/// What loaded code makes of a harmless program, by a change of what it relies on.
const CHANGED: [(&str, &str); 7] = [
    (
        "a list goes on once its items are others",
        "item = 1 local list = {}\n\
         while true do list[#list + 1] = { item } if #list == 10 then run('item = {}') end end",
    ),
    (
        "a text grows by another part",
        "part = 'x' local all = {}\n\
         for i = 1, 1e9 do all[i] = part .. i if i == 8 then run('part = (\\'x\\'):rep(1e5)') end end",
    ),
    (
        "functions are made by one that was left",
        "made = 1 local keep = {} run('made = {}')\n\
         while true do local n = {} keep[#keep + 1] = function() return n, made end end",
    ),
    (
        "coroutines wait in one that was left",
        "kind = 1 local keep = {} run('kind = nil')\n\
         while true do local co = coroutine.create(function() local t = { 1, 2, 3 } coroutine.yield(t) return kind end) coroutine.resume(co) keep[#keep + 1] = co end",
    ),
    (
        "loaded code fills a list and asks compiled code for the items",
        "store = {} function count() return #store end count()\n\
         run('while true do store[#store + 1] = { count() } end')",
    ),
    (
        "loaded code gives a table names nobody knew",
        "names = { first = 1 } local function first() return names.first end first()\n\
         run('for i = 1, 1e9 do names[\\'name\\' .. i] = i end') first()",
    ),
    (
        "a handler of loaded code never lets go",
        "t = setmetatable({}, { __index = function() return 1 end }) local n = t.x\n\
         run('local keep = {} getmetatable(t).__index = function(t, k) keep[#keep + 1] = { k } return 1 end')\n\
         while true do n = n + t[n] end",
    ),
];

#[test]
fn whatever_a_change_makes_too_much_of_it_ends_before_it_has_it() {
    let run =
        "local function run(text) return assert(loadstring(text .. ' --' .. tostring(1)))() end";
    let mut programs = Vec::new();
    for (what, body) in CHANGED {
        for (guard, call) in GUARDS {
            let call = call.replace("BOMB", &format!("function() {body}\nend"));
            let text = format!("{run} print('start')\n{call}\nprint('after')\n");
            programs.push(named(&format!("{what} under {guard}"), text));
        }
    }
    let batch = Batch::build("bombs_changed", &programs, &counting_fuel());
    check_bombs_within(LITTLE, &programs, &batch);
}

#[test]
fn whatever_loaded_code_makes_too_much_of_it_ends_before_it_has_it() {
    check_bombs(&bombs(), &Batch::launcher(true));
}

/// A buffer is joined by the other operand's handler, sixty times one within the other: none has begun a text by then.
#[test]
fn a_buffer_that_a_handler_joins_takes_nothing_until_it_does() {
    let text = "local new, n, o = require('string.buffer').new, 0, setmetatable({}, {})\n\
                local b = new():put(('x'):rep(1e6))\n\
                getmetatable(o).__concat = function() n = n + 1; return n < 60 and b .. o or b end\n\
                print(#(b .. o), n, pcall(function() return b .. {} end))\n";
    let programs = [named("joined", text.to_owned())];
    let limits = [("LUAGEE_AOT_MEMORY", &LITTLE.to_string()[..]), ENOUGH];
    let expected = programs[0].interpret_within(Limits::DEFAULT.with_memory(LITTLE));
    let batches = [
        Batch::build("joined", &programs, &counting_fuel()),
        Batch::launcher(true),
    ];
    for batch in &batches {
        let ended = batch.run_within(room(LITTLE), &programs[0], &limits);
        assert_eq!(expected.0.difference(&ended), None);
    }
}

/// Errors made in the middle of code that has just taken more than there may be, before anybody asked whether it did.
const LAST_WORDS: [(&str, &str); 5] = [
    ("a call of nothing", "local none = tonumber('x'); none()"),
    (
        "a call of nothing by a library function",
        "pcall(tonumber('x'))",
    ),
    (
        "a call that goes in a ring",
        "local t = setmetatable({}, {}); getmetatable(t).__call = t; pcall(t)",
    ),
    ("an error of a caller", "pcall(error, 'x', 2)"),
    ("an error of a caller far away", "error('x', 9)"),
];

#[test]
fn an_error_made_when_the_memory_is_gone_does_not_take_the_place_of_its_end() {
    let texts: String = (0..12)
        .map(|i| format!("local s{i} = ('x'):rep(60000 + {i})\n"))
        .collect();
    let programs: Vec<Program> = LAST_WORDS
        .iter()
        .map(|(name, body)| {
            let text = format!(
                "print('start')\npcall(function()\n{texts}{body}\nreturn s0, s1, s2, s3, s4, s5, s6, s7, s8, s9, s10, s11 end)\ncollectgarbage()\nprint('after')\n"
            );
            named(name, text)
        })
        .collect();
    let batches = [
        Batch::build("last_words", &programs, &counting_fuel()),
        Batch::launcher(true),
    ];
    for batch in &batches {
        check_bombs_within(512 << 10, &programs, batch);
    }
}

/// Sources that a function gives in pieces that are numbers, without end.
const NUMBERS: [(&str, &str); 2] = [
    ("short numbers of the library", "load(gcinfo)"),
    (
        "long numbers",
        "load(function() return 123456789012345 end)",
    ),
];

#[test]
fn a_source_given_in_numbers_is_held_to_every_limit() {
    let programs: Vec<Program> = NUMBERS
        .iter()
        .map(|(name, body)| named(name, format!("print('start')\n{body}\nprint('after')\n")))
        .collect();
    let batches = [
        Batch::build("numbers_loaded", &programs, &counting_fuel()),
        Batch::launcher(true),
    ];
    let too_large = Limit::ModuleSize.to_string();
    for (memory, fuel, end) in [
        (2 << 20, "20000", "out of fuel"),
        (512 << 10, ENOUGH.1, "out of memory"),
        (2 << 20, ENOUGH.1, &too_large),
    ] {
        let limits = [
            ("LUAGEE_AOT_MEMORY", &memory.to_string()[..]),
            (ENOUGH.0, fuel),
        ];
        for (batch, program) in batches
            .iter()
            .flat_map(|b| programs.iter().map(move |p| (b, p)))
        {
            let ended = batch.run_within(room(memory), program, &limits);
            assert_eq!(ended.printed, b"start\n", "{}", told(program, &ended));
            assert_eq!(ended.error.as_deref(), Some(end), "{}", program.name);
        }
        if fuel == ENOUGH.1 {
            for program in &programs {
                let given = Limits::DEFAULT.with_memory(memory);
                let error = program.interpret_within(given).0.error.unwrap_or_default();
                let same = error == end || end == "out of memory" && error.contains(end);
                assert!(same, "{}: {error}", program.name);
            }
        }
    }
}

/// Texts far longer than one may be, made of what takes little memory. An error is all there is to see of them.
const FOLDED: [(&str, &str); 5] = [
    (
        "a table met again and again",
        "local t = { 1, 2, 3, 4, 5, 6, 7, 8, 9, 10 }; for i = 1, 21 do t = { t, t } end; return #encode(t)",
    ),
    (
        "a table met again and again, encoded into a buffer",
        "local t = { true, false, true }; for i = 1, 24 do t = { t, a = t } end; return #new():encode(t)",
    ),
    (
        "a text whose every byte is escaped",
        "return #('%q'):format(('\\1'):rep(2 ^ 21))",
    ),
    (
        "a text escaped into a buffer",
        "local f = ('%q'):rep(1); return #new():putf(f, ('\\1'):rep(2 ^ 21))",
    ),
    (
        "a buffer joined with itself",
        "local b = new():put(('x'):rep(2 ^ 21 + 1)); return #(b .. b)",
    ),
];

#[test]
fn a_text_that_would_be_too_long_is_an_error_before_it_is_in_memory() {
    let programs: Vec<Program> = FOLDED
        .iter()
        .map(|(name, body)| {
            let text = format!(
                "local new, encode = require('string.buffer').new, require('string.buffer').encode\nprint(pcall(function() {body} end))\nprint('after')\n"
            );
            named(name, text)
        })
        .collect();
    let memory = 8 << 20;
    let limits = [("LUAGEE_AOT_MEMORY", &memory.to_string()[..]), ENOUGH];
    let batches = [
        Batch::build("folded", &programs, &counting_fuel()),
        Batch::launcher(true),
    ];
    for (batch, program) in batches
        .iter()
        .flat_map(|b| programs.iter().map(move |p| (b, p)))
    {
        let expected = program
            .interpret_within(Limits::DEFAULT.with_memory(memory))
            .0;
        assert!(expected.printed.starts_with(b"false\t"), "{}", program.name);
        let ended = batch.run_within(room(memory), program, &limits);
        let differs = expected.difference(&ended);
        assert_eq!(differs, None, "{}", program.name);
    }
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

/// Calls that are kept for tracebacks take memory as deep as they nest: with less than that a program ends, protected
/// calls or not, and it is the same to the program where they are not kept.
#[test]
fn calls_kept_for_tracebacks_run_out_of_memory_as_everything_else_does() {
    const DEPTH: usize = 6000;
    let deep = format!(
        "\
local last
local function deep(n) if n == 0 then last = {{ n }} return 0 end local r = deep(n - 1) return r + 1 end
print(pcall(deep, {DEPTH}))
"
    );
    let waiting = format!(
        "\
local function wait(n) if n == 0 then return coroutine.yield(0) end local r = wait(n - 1) return r + 1 end
local all, sum = {{}}, 0
for i = 1, 60 do all[i] = coroutine.create(wait) assert(coroutine.resume(all[i], {DEPTH} / 60)) end
for i = 1, 60 do local _, r = coroutine.resume(all[i], i) sum = sum + r end
print(sum)
"
    );
    let programs = [named("deep_calls", deep), named("waiting_calls", waiting)];
    let needs = |name: &str, trace: bool| {
        let options = Options {
            trace,
            closed: true,
            ..counting_fuel()
        };
        let batch = Batch::build(name, &programs, &options);
        support::each(&programs, |program| {
            least(|memory| {
                let limit = memory.to_string();
                let ended = batch.run(program, &[("LUAGEE_AOT_MEMORY", &limit)]);
                if ended.error.is_none() {
                    assert_eq!(ended.printed, program.interpret().printed);
                    return true;
                }
                assert_eq!(ended.error.as_deref(), Some("out of memory"));
                assert_eq!(ended.printed, b"", "nothing goes on after that");
                false
            })
        })
    };
    let (kept, not_kept) = (needs("calls_kept", true), needs("calls_not_kept", false));
    for ((program, kept), not_kept) in programs.iter().zip(kept).zip(not_kept) {
        let calls = kept.saturating_sub(not_kept);
        assert!(
            (16 * DEPTH..80 * DEPTH).contains(&calls),
            "{}: {kept} bytes with its calls and {not_kept} without",
            program.name
        );
    }
}

/// Programs that make far more than they keep, each in a place of its own.
const WASTERS: [(&str, &str); 16] = [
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
        "hexadecimal digits in a loop",
        // Kilobytes: a loop that never looks for garbage has 60,000 of them by then, and ends well for all that.
        "local n = 0; for i = 1, 2e5 do n = n + #bit.tohex(i, 254) end; print(n, collectgarbage('count') < 5120)",
    ),
    (
        "arrays that grow in a loop",
        "local n = 0; for i = 1, 500 do local t = {}; for k = 1, 1000 do t[k] = k end; n = n + #t end; print(n)",
    ),
    (
        "objects removed from a table of those at work",
        "local work, n = {}, 0; for i = 1, 1000 do work[{}] = true end; for k in pairs(work) do work[k] = nil end; for i = 1, 900 do local job = {}; for k = 1, 4000 do job[k] = k end; work[job] = true; work[job] = nil; n = n + 1 end; print(n, next(work))",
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
fn garbage_of_functions_that_were_left_takes_no_memory_wherever_it_is_made() {
    let programs = wasters();
    let batch = Batch::build_left("wasters_left", &programs, &Options::default());
    check_wasters(&programs, &batch);
}

#[test]
fn garbage_of_loaded_code_takes_no_memory_wherever_it_is_made() {
    check_wasters(&wasters(), &Batch::launcher(false));
}

/// The compiler plans no collection in a branch the program never takes, nor in a second run of what runs once.
#[test]
fn garbage_that_only_loaded_code_asks_for_takes_no_memory_wherever_it_is_made() {
    let mut programs = Vec::new();
    for (what, calls) in [("a branch", "waste() waste()"), ("a second run", "waste()")] {
        for (name, body) in WASTERS {
            let text = format!(
                "function waste(all) if all then {body} end end {calls}\n\
                 loadstring('waste(true) --' .. tostring(1))()"
            );
            programs.push(named(&format!("{name} in {what}"), text));
        }
    }
    let batch = Batch::build("wasters_asked", &programs, &Options::default());
    check_wasters(&programs, &batch);
}

/// Texts longer than a string may be, each made in another way; `s` and `t` have half of that.
const LONG: [&str; 19] = [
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
    "require('string.buffer').new():put(s, t):put(1)",
    "require('string.buffer').new():put(s, t) .. 1",
    "1 .. require('string.buffer').new():put(s, t)",
    "debug.traceback(s .. t)",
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

/// 128 texts of 32 MiB have more bytes together than 32 bits can say: the sum must not come out as that of short ones.
#[test]
fn texts_whose_lengths_add_up_to_more_than_32_bits_are_too_long_together() {
    let joined = [128, 129].map(|count| vec!["s"; count].join(" .. "));
    let [least, more] = joined;
    let formatted = format!(
        "('{}'):format({})",
        "%s".repeat(128),
        vec!["s"; 128].join(", ")
    );
    let programs: Vec<Program> = [("joined", least), ("and one more", more), ("formatted", formatted)]
        .iter()
        .map(|(name, made)| {
            let text = format!(
                "local s = ('x'):rep(2 ^ 25)\nprint(pcall(function() return #({made}) end))\nprint(#s)\n"
            );
            named(name, text)
        })
        .collect();
    let options = Options {
        limits: Limits::DEFAULT
            .with_string_length(1 << 26)
            .with_memory(1 << 28),
        ..Options::default()
    };
    let batch = Batch::build("past_32_bits", &programs, &options);
    let expected = |program: &Program| program.interpret_within(options.limits).0;
    batch.check(&programs, expected, &[&[]]);
}

/// Whoever uses it: a text that is too long is an error where it is made, and one that is not is none.
#[test]
fn hexadecimal_digits_nobody_uses_are_an_error_where_they_are_too_many() {
    let programs = [
        ("in the call itself", "bit.tohex(x, COUNT)"),
        ("in a variable", "local unused = bit.tohex(x, COUNT)"),
        ("in a table", "local unused = { bit.tohex(x, COUNT) }"),
        (
            "in a function",
            "local function digits(x) return bit.tohex(x, COUNT) end; digits(x)",
        ),
        ("in a condition", "if bit.tohex(x, COUNT) then end"),
    ]
    .map(|(name, body)| {
        let tried = [200, 101, 100, 8].map(|count| {
            let body = body.replace("COUNT", &count.to_string());
            format!("print(pcall(function(x) {body}; return 'no error' end, #arg))\n")
        });
        named(name, format!("local arg = {{ ... }}\n{}", tried.concat()))
    });
    let options = Options {
        limits: Limits::DEFAULT.with_string_length(100),
        ..Options::default()
    };
    let batch = Batch::build("digits", &programs, &options);
    let expected = |program: &Program| program.interpret_within(options.limits).0;
    batch.check(&programs, expected, &[&[]]);
}

// --- what a program that loads code needs besides -----------------------------------------------------------

/// A program of many functions and globals that then does something, collects garbage a few times, and keeps texts of a
/// thousand bytes until it has no more memory. Each ten are printed.
fn filling(name: &str, does: &str) -> Program {
    const FUNCTIONS: usize = 400;
    let functions: String = (0..FUNCTIONS)
        .map(|i| {
            let body = "s = s .. n .. common if s == n then s = common end ".repeat(4);
            format!("own{i} = {i} function f{i}(n) local s = own{i} {body} return s end f{i}(1) f{i}(2)\n")
        })
        .collect();
    let text = format!(
        "common = 1
{functions}
{does}
for _ = 1, 4 do collectgarbage() end
local texts = {{}}
for i = 1, 1e5 do
  texts[i] = ('x'):rep(990) .. i
  if i % 10 == 0 then collectgarbage() print(i) end
end
"
    );
    named(name, text)
}

/// The runtime reads what the compiler took for granted once something is stored that may not fit, and the code of
/// functions that are left. Both stay, and count for as long as they do, however often the collector has been by.
#[test]
fn what_is_read_for_loaded_code_counts_after_every_collection() {
    let run = "local function run(text) assert(loadstring(text .. ' --' .. tostring(1)))() end";
    let programs = [
        // Nothing comes to any place there: a coroutine is given no value, and gives none.
        (
            "waits",
            "run('local wait = coroutine.wrap(coroutine.yield) wait() wait()')",
        ),
        ("stores", "run('common = 1')"),
        (
            "leaves",
            "run('common = {} for i = 0, 399 do pcall(_G[\"f\" .. i], i) end common = 1')",
        ),
    ];
    let programs = programs.map(|(name, does)| filling(name, &format!("{run} {does}")));
    let batch = Batch::build("facts", &programs, &Options::default());
    let texts = support::each(&programs, |program| {
        let ended = batch.run(program, &[("LUAGEE_AOT_MEMORY", "4194304")]);
        let error = ended.error.as_deref();
        assert_eq!(error, Some("out of memory"), "{}", told(program, &ended));
        ended.printed.iter().filter(|b| **b == b'\n').count() * 10
    });
    let [waits, stores, leaves] = texts[..] else {
        unreachable!("all were run");
    };
    assert!(
        stores + 60 < waits,
        "{stores} texts fit in beside the facts, {waits} without"
    );
    assert!(
        leaves + 500 < stores,
        "{leaves} texts fit in beside the code, {stores} without"
    );
}

/// Userdata whose finalizers the program itself has, which make way for what comes after them.
const FINALIZED: &str = "\
local freed = 0
local function make_proxies()
  local tmp = {}
  for i = 1, 60 do
    local p = newproxy(true)
    local m = getmetatable(p)
    m.blob = string.rep('z', 16384) .. tostring(i)
    m.__gc = function() freed = freed + 1 end
    tmp[i] = p
  end
end
make_proxies()
local keep = {}
for i = 1, 55 do keep[i] = string.rep('a', 16384) .. tostring(i) end
print('done', #keep, freed)
";

/// A program needs no more memory for its own garbage because it may load code: the finalizers it has itself run
/// whenever the collector finds something for them.
#[test]
fn finalizers_of_the_program_make_way_in_one_that_loads_code_as_in_any_other() {
    let loads = format!("loadstring('return 1 --' .. tostring(1))()\n{FINALIZED}");
    let programs = [
        named("knows all", FINALIZED.to_owned()),
        named("loads", loads),
    ];
    let batch = Batch::build("finalized", &programs, &Options::default());
    for program in &programs {
        for memory in ["1400000", "1600000", "2400000", "16000000"] {
            let ended = batch.run(program, &[("LUAGEE_AOT_MEMORY", memory)]);
            let expected = match memory {
                // Nothing has to go.
                "16000000" => ended.printed.clone(),
                _ => b"done\t55\t60\n".to_vec(),
            };
            assert_eq!(ended.error, None, "{memory}: {}", told(program, &ended));
            assert_eq!(ended.printed, expected, "{memory}: {}", program.name);
        }
    }
}

/// Tables that become weak because the program gives their metatable a mode without knowing the name, while the functions
/// that fill them are under way or about to run, or others that need the memory.
const WEAKENED: [(&str, &str); 3] = [
    (
        "a list that a function fills",
        "note(tostring(run('setmetatable(list, notes) return \"__mode\"')))
        local function fill()
          local n = 0
          for i = 1, 4000 do
            local t = { ('x'):rep(1000) .. i }
            rawset(list, i, t)
            n = n + #t[1]
          end
          return n
        end
        print(fill())",
    ),
    (
        "a list that the program fills itself",
        "note(tostring(run('setmetatable(list, notes) return \"__mode\"')))
        local n = 0
        for i = 1, 4000 do
          local t = { ('x'):rep(1000) .. i }
          rawset(list, i, t)
          n = n + #t[1]
        end
        print(n)",
    ),
    (
        "a list that loaded code fills before a function that is not left",
        "note(tostring(run('setmetatable(list, notes) return \"__mode\"')))
        run('rawset(list, 1, { (\"x\"):rep(1100000) })')
        local function make(size)
          return function() local s = '' for i = 1, size do s = s .. ('y'):rep(1000) end return #s end
        end
        local long, short = make(700), make(5)
        print(short(), long())",
    ),
];

/// What nobody but a weak table holds makes way, whoever made the table weak and wherever compiled code is then.
#[test]
fn what_only_a_table_holds_that_became_weak_makes_way() {
    let programs = WEAKENED.map(|(name, does)| {
        let before = "\
local function run(text) return assert(loadstring(text .. ' --' .. tostring(1)))() end
notes, list = {}, {}
local function note(key) notes[key] = 'v' end
note(tostring(run('return \"other\"')))";
        named(name, format!("{before}\n{does}"))
    });
    let batch = Batch::build("weakened", &programs, &Options::default());
    let within = |program: &Program| {
        let limits = Limits::DEFAULT.with_memory(4 << 20);
        program.interpret_within(limits).0
    };
    let memory = ("LUAGEE_AOT_MEMORY", "2097152");
    let settings: [&[(&str, &str)]; 4] = [
        &[memory],
        &[memory, SEEDS[1][0]],
        &[memory, ("LUAGEE_AOT_LEAVE", "1")],
        &[memory, ("LUAGEE_AOT_LEAVE", "3")],
    ];
    batch.check(&programs, within, &settings);
}

#[test]
fn reverse_ephemeron_chain_marks_in_linear_time() {
    let make = |n: usize| {
        format!(
            "\
local n = {n}
local e = setmetatable({{}}, {{ __mode = 'k' }})
local keys = {{}}
for i = 1, n do keys[i] = {{ i }} end
for i = n - 1, 1, -1 do e[keys[i]] = keys[i + 1] end
e[keys[n]] = 'tail_' .. n
local head = keys[1]
keys = nil
for _ = 1, 3 do collectgarbage('collect') end
local cur = head
for i = 1, n - 1 do
  assert(cur and cur[1] == i)
  cur = e[cur]
end
assert(cur and cur[1] == n and e[cur] == 'tail_' .. n)
head, cur = nil, nil
collectgarbage('collect')
assert(next(e) == nil)
print('ok')
"
        )
    };
    let programs = [
        named("reverse_ephemeron_4k", make(4_000)),
        named("reverse_ephemeron_16k", make(16_000)),
        named("reverse_ephemeron_32k", make(32_000)),
    ];
    let batch = Batch::build("ephemeron_linear", &programs, &counting_fuel());
    let mut fuels = [0u64; 3];
    for (i, program) in programs.iter().enumerate() {
        let (ended, spent) = batch.run_counting(program, &[ENOUGH]);
        assert_eq!(ended.error, None, "{}", told(program, &ended));
        assert_eq!(ended.printed, b"ok\n");
        fuels[i] = spent;
    }
    // 4x chain size must scale linearly in fuel (<= 5x), never quadratically (~16x).
    assert!(
        fuels[1] <= fuels[0] * 5,
        "16k fuel ({}) exceeded 5x of 4k fuel ({})",
        fuels[1],
        fuels[0]
    );
    assert!(
        fuels[2] <= fuels[1] * 3,
        "32k fuel ({}) exceeded 3x of 16k fuel ({})",
        fuels[2],
        fuels[1]
    );
}

#[test]
fn power_of_two_ephemeron_waitlist_wake_insert_completes_cleanly() {
    let text = "\
local FULL, CHAIN = 65536, 8000
local mode = { __mode = 'k' }
local function new(i) return { i } end
local function weak() return setmetatable({}, mode) end
local function build(e, live)
  local x, w, t = new(0), {}, {}
  for i = 1, CHAIN + 1 do t[i] = weak() end
  for i = 1, FULL do local k = new(i); w[i] = k; e[k] = t[i + 1] or x end
  for i = 1, CHAIN do
    t[i][live] = w[i]
    if i > 1 then t[i][new(i)] = x end
  end
  return t[1]
end
local e, live = weak(), new(1)
local head = build(e, live)
collectgarbage('collect')
local n = 0
for _ in pairs(e) do n = n + 1 end
print(n, head ~= nil, live ~= nil)
";
    let program = named("ephemeron_pow2_waitlist", text.to_owned());
    let batch = Batch::build(
        "ephemeron_pow2_waitlist",
        std::slice::from_ref(&program),
        &Options::default(),
    );
    let ended = batch.run(&program, &[]);
    assert_eq!(ended.error, None, "{}", told(&program, &ended));
    assert_eq!(ended.printed, b"8000\ttrue\ttrue\n");
}

#[test]
fn open_mode_order_storage_stays_within_memory_limit() {
    let programs = [
        named(
            "orders_large_many_tables",
            "\
local keep, n = {}, 0
local function make(i) return { a = i, b = i } end
local f = assert(loadstring('local t = ... t[true] = 1 --' .. tostring(1)))
while true do n = n + 1 local t = make(n) f(t) keep[n] = t end
"
            .to_owned(),
        ),
        named(
            "orders_large_many_keys",
            "\
local t = { a = 1, b = 2 }
local f = assert(loadstring([[ local t = ... for i = 1, 1e9 do local o = {} t[o] = 1 end --]] .. tostring(1)))
f(t)
"
            .to_owned(),
        ),
        named(
            "orders_compact_many_tables",
            "\
local keep, n = {}, 0
local function make(i, flip)
  local t = {}
  if not flip then t.a = i t.b = i else t.b = i t.a = i end
  return t
end
keep[1] = make(1, false)
local f = assert(loadstring('return ... --' .. tostring(1)))
f(keep[1])
while true do n = n + 1 keep[n + 1] = make(n, true) end
"
            .to_owned(),
        ),
    ];
    let options = Options {
        open: true,
        ..Options::default()
    };
    let batch = Batch::build("orders_memory", &programs, &options);
    let limit = 64 << 20;
    let memory = limit.to_string();
    for program in &programs {
        let ended = batch.run_within(room(limit), program, &[("LUAGEE_AOT_MEMORY", &memory)]);
        assert_eq!(
            ended.error.as_deref(),
            Some("out of memory"),
            "{}",
            told(program, &ended)
        );
    }
}

#[test]
fn plain_find_kmp_admission_matches_interpreter_with_8_bytes_per_slot() {
    let program = named(
        "plain_find_kmp_admission",
        "\
local needle = string.rep('ab', 131072)
local haystack = string.rep('x', 16) .. needle .. string.rep('y', 16)
local a, b = string.find(haystack, needle, 1, true)
print(a, b)
"
        .to_owned(),
    );

    let tight_limit = 2 << 20;
    let roomy_limit = 4 << 20;
    let (interp_tight, _) =
        program.interpret_within(luagee::Limits::DEFAULT.with_memory(tight_limit));
    assert!(
        interp_tight
            .error
            .as_deref()
            .is_some_and(|e| e.contains("out of memory")),
        "interpreter must reject 256 KiB plain KMP table (2 MiB logical scratch) under 2 MiB limit, got: {:?}",
        interp_tight.error
    );
    let (interp_roomy, _) =
        program.interpret_within(luagee::Limits::DEFAULT.with_memory(roomy_limit));
    assert_eq!(interp_roomy.error, None);
    assert_eq!(interp_roomy.printed, b"17\t262160\n");

    let tight_str = tight_limit.to_string();
    let roomy_str = roomy_limit.to_string();
    for (tag, options) in [
        (
            "plain_find_kmp_plain",
            Options {
                closed: true,
                ..Options::default()
            },
        ),
        (
            "plain_find_kmp_fuel",
            Options {
                fuel: true,
                closed: true,
                ..Options::default()
            },
        ),
        (
            "plain_find_kmp_open",
            Options {
                open: true,
                ..Options::default()
            },
        ),
    ] {
        let batch = Batch::build(tag, std::slice::from_ref(&program), &options);
        let ended_tight = batch.run(&program, &[("LUAGEE_AOT_MEMORY", &tight_str)]);
        assert_eq!(
            ended_tight.error.as_deref(),
            Some("out of memory"),
            "{tag}: {}",
            told(&program, &ended_tight)
        );
        let ended_roomy = batch.run(&program, &[("LUAGEE_AOT_MEMORY", &roomy_str)]);
        assert_eq!(
            ended_roomy.error,
            None,
            "{tag}: {}",
            told(&program, &ended_roomy)
        );
        assert_eq!(ended_roomy.printed, interp_roomy.printed, "{tag}");
    }
}

/// A program with many functions that all call through an unknown callback and can all be called
/// through it keeps its facts compact via interned lists and opens cleanly under default and tight
/// memory limits.
#[test]
fn many_functions_with_shared_callers_open_within_memory_limits() {
    const N: usize = 500;
    let mut text = String::from(
        "shared = 1\nlocal fns = { tostring, tonumber, type, next, pairs, ipairs, select, \
         math.abs, math.floor, math.ceil }\n",
    );
    for i in 0..N {
        text.push_str(&format!(
            "function f{i}(k) return k and fns[k](nil) or shared + {i} end\nfns[#fns + 1] = f{i}\n"
        ));
    }
    text.push_str(
        "local function run(code) return assert(loadstring(code .. ' --' .. tostring(1)))() end\n\
         local sum = 0\n\
         for i = 11, #fns do sum = sum + fns[i](i == 11 and 12 or nil) end\n\
         run('shared = 2')\n\
         print(sum, f0(nil), f499(nil))\n",
    );

    let program = named("shared_callers", text);
    let batch = Batch::build(
        "shared_callers_facts",
        std::slice::from_ref(&program),
        &Options::default(),
    );
    let expected = program.interpret();
    assert_eq!(expected.error, None);
    for mem in [&[][..], &[("LUAGEE_AOT_MEMORY", "4194304")]] {
        let ended = batch.run(&program, mem);
        assert_eq!(ended.error, None, "{}", told(&program, &ended));
        assert_eq!(ended.printed, expected.printed);
    }
}

/// A function with a large constant-data table evaluates cleanly near `Limits::memory` using its
/// exact decoded unit size (avoiding false OOM from over-estimating encoded bytes), while real
/// memory pressure past the limit still fails with `out of memory`.
#[test]
fn large_constant_data_function_evaluates_near_memory_limit_without_false_oom() {
    const N: usize = 4_000;
    let items: String = (1..=N).map(|i| format!("{i}.125 + scale, ")).collect();
    let base = format!(
        "scale = 1\n\
         function big_data()\n\
           local t = {{ {items} }}\n\
           return #t, t[1], t[{N}]\n\
         end\n\
         local function run(code) return assert(loadstring(code .. ' --' .. tostring(1)))() end\n\
         run('scale = 2')\n"
    );
    let fill =
        "local hold = {}\nfor i = 1, 820 do hold[i] = ('z'):rep(990) .. i end\ncollectgarbage()\n";
    let room = named("big_data_room", format!("{base}print(big_data())\n"));
    let prefix_only = named("big_data_prefix", format!("{base}{fill}print(#hold)\n"));
    let tight = named(
        "big_data_tight",
        format!("{base}{fill}print(big_data(), #hold)\n"),
    );
    let programs = [room, prefix_only, tight];
    let batch = Batch::build("own_unit_exact_size", &programs, &Options::default());
    let expected = programs[0].interpret();
    assert_eq!(expected.error, None);

    // 1 MiB holds the VM, watched facts, exact decoded unit (~500 KiB), and table, whereas the
    // old `256 + code.len() * 64` heuristic demanded > 5 MiB and falsely OOM'd.
    let (ended_room, explained) = batch.run_saying(
        &programs[0],
        &[
            ("LUAGEE_AOT_MEMORY", "1048576"),
            ("LUAGEE_AOT_EXPLAIN", "1"),
        ],
    );
    assert_eq!(
        ended_room.error,
        None,
        "{}",
        told(&programs[0], &ended_room)
    );
    assert_eq!(ended_room.printed, expected.printed);
    assert!(
        explained.contains("runs in the evaluator") || explained.contains("run in the evaluator"),
        "expected big_data to deopt into the evaluator, got: {explained:?}"
    );

    // The 820 pinned strings fit inside 1 MiB on their own, but decoding `big_data` pushes past
    // the 1 MiB cap and must still enforce Limits::memory.
    let ended_prefix = batch.run(&programs[1], &[("LUAGEE_AOT_MEMORY", "1048576")]);
    assert_eq!(
        ended_prefix.error,
        None,
        "{}",
        told(&programs[1], &ended_prefix)
    );
    let ended_tight = batch.run(&programs[2], &[("LUAGEE_AOT_MEMORY", "1048576")]);
    assert_eq!(
        ended_tight.error.as_deref(),
        Some("out of memory"),
        "{}",
        told(&programs[2], &ended_tight)
    );
}
