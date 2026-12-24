//! What a program compiled to count fuel does when there is none left.

#[allow(dead_code, reason = "each test uses a part of it")]
mod support;

use std::path::PathBuf;

use luagee_aot::compile::emit::Options;
use support::{Batch, PLAIN, Program, SEEDS};

/// Work with no end, or with one too far away to wait for. Each is run by a `pcall`, which must not catch the end of
/// the fuel, and nothing may be printed after it.
const ENDLESS: [(&str, &str); 27] = [
    ("a while loop", "local n = 1; while n > 0 do end"),
    ("a repeat loop", "repeat local x = 1 until false"),
    ("a goto loop", "::top:: goto top"),
    (
        "a goto loop of several labels",
        "::a:: goto b; ::b:: goto a",
    ),
    (
        "a loop to infinity",
        "local function idle() for i = 1, math.huge do end end; idle()",
    ),
    (
        "a loop to infinity that somebody would count",
        "local function idle() local s = 0; for i = 1, math.huge do s = s + 1 end; return s end; idle()",
    ),
    (
        "a loop where rounding loses the step",
        "local function idle() local s = 0; for i = 2^53, 2^53 + 2 do s = s + 1 end; return s end; idle()",
    ),
    (
        "a loop from infinity",
        "local function idle() local s = 0; for i = -math.huge, 10 do s = s + 1 end; return s end; idle()",
    ),
    (
        "a loop that ends, but whose sum nobody needs",
        "local function idle() local s = 0; for i = 1, 1e9 do s = s + 1 end; return s end; idle()",
    ),
    (
        "a loop whose step is zero",
        "local function idle(step) for i = 1, 2, step do end end; idle(0)",
    ),
    (
        "a loop over a function",
        "for x in function() return 1 end do end",
    ),
    (
        "calls in tail position",
        "local function f(n) return f(n + 1) end; f(1)",
    ),
    (
        "a coroutine",
        "local co = coroutine.wrap(function() while true do coroutine.yield() end end); while true do co() end",
    ),
    (
        "a pattern that gives back",
        "local s = ('a'):rep(400); s:match('^(.-.-.-.-.-.-)x$')",
    ),
    (
        "a pattern made at run time",
        "local s, p = ('a'):rep(400), '.-'; s:match(p:rep(6) .. 'x$')",
    ),
    (
        "a substitution",
        "local s = ('a'):rep(400); s = s:gsub('(.-.-.-.-.-.-)x', '%1')",
    ),
    (
        "substitutions by a function nobody expects",
        "local s, f = ('a'):rep(400), { string.gsub }; while true do pcall(f[1], s, '^(.*)(.-).-%1%1b', '') end",
    ),
    (
        "patterns whose fault shows late",
        "local s = ('a'):rep(300) .. 'b'; while true do pcall(string.gsub, s, '^(.*)(.-).-%1%1b%f', '') end",
    ),
    (
        "a substitution with a pattern made at run time",
        "local s, p = ('a'):rep(400), '.-'; s = s:gsub(p:rep(6) .. 'x$', '')",
    ),
    (
        "a loop over matches",
        "for a in (('a'):rep(400)):gmatch('(.-.-.-.-.-.-)x') do print(a) end",
    ),
    (
        "an insertion far below",
        "table.insert({ 1, 2, 3 }, -2^53, 4)",
    ),
    ("a move of many", "table.move({}, 1, 2^31 - 2, 2)"),
    (
        "a sort",
        "local t = {}; for i = 1, 1e5 do t[i] = i % 97 end; while true do table.sort(t) end",
    ),
    (
        "a sort by an order that is none",
        "local t = {}; for i = 1, 100 do t[i] = i end; while true do pcall(table.sort, t, function() return true end) end",
    ),
    (
        "a table that holds itself often",
        "local t = {}; for i = 1, 90 do t = { t, t } end; while true do pcall(require('string.buffer').encode, t) end",
    ),
    (
        "collections",
        "local t = {}; for i = 1, 1e4 do t[i] = { i } end; while true do collectgarbage() end",
    ),
    (
        "strings compared",
        "local s = ('x'):rep(1e6); local a, b = s .. 'a', s .. 'b'; local n = 0; while true do if a == b or a < b then n = n + 1 end end",
    ),
];

/// Enough to start every one of them, and spent in a moment.
const LIMIT: (&str, &str) = ("LUAGEE_AOT_FUEL", "20000000");

/// The work of one of them, begun by a `pcall`.
fn guarded(&(name, body): &(&str, &str)) -> Program {
    Program {
        name: name.to_owned(),
        folder: PathBuf::new(),
        chunk: "endless.lua".to_owned(),
        text: format!("print('start')\nprint(pcall(function() {body}\nend))\nprint('after')\n")
            .into_bytes(),
    }
}

fn programs() -> Vec<Program> {
    ENDLESS.iter().map(guarded).collect()
}

fn check_endless(programs: &[Program], batch: &Batch, limit: (&str, &str)) {
    let wrong = support::each(programs, |program| {
        let (ended, spent) = batch.run_counting(program, &[PLAIN, &[limit]].concat());
        let again = batch.run_counting(program, &[SEEDS[1], &[limit]].concat());
        let stopped = ended.printed == b"start\n"
            && ended.error.as_deref() == Some("out of fuel")
            && spent.to_string() == limit.1;
        (!stopped || again != (ended.clone(), spent)).then(|| {
            let printed = String::from_utf8_lossy(&ended.printed).into_owned();
            format!(
                "{}: printed {printed:?}, error {:?}, spent {spent}",
                program.name, ended.error
            )
        })
    });
    let wrong: Vec<String> = wrong.into_iter().flatten().collect();
    assert_eq!(wrong, Vec::<String>::new());
}

#[test]
fn the_end_of_the_fuel_ends_every_kind_of_endless_work() {
    let options = Options {
        fuel: true,
        ..Options::default()
    };
    let programs = programs();
    let batch = Batch::build("endless", &programs, &options);
    check_endless(&programs, &batch, LIMIT);
}

#[test]
fn the_end_of_the_fuel_ends_every_kind_of_endless_work_of_loaded_code() {
    check_endless(&programs(), &Batch::launcher(true), LIMIT);
}

/// Work of more steps than 32 bits can count, for a program with more fuel than they can count, too: it is all paid for
/// before the first step.
const FAR: [(&str, &str); 3] = [
    ("an insertion", "table.insert({}, -1e15, 1)"),
    ("a move", "table.move({}, 0, 1e15, 0)"),
    (
        "a move within a table",
        "local t = { 1, 2 }; table.move(t, -1e15, 2, -1e15 + 1)",
    ),
];

#[test]
fn work_of_more_steps_than_32_bits_can_count_is_paid_for_before_it_begins() {
    let programs: Vec<Program> = FAR.iter().map(guarded).collect();
    let options = Options {
        fuel: true,
        ..Options::default()
    };
    let limit = ("LUAGEE_AOT_FUEL", "5000000000");
    let batches = [
        Batch::build("far", &programs, &options),
        Batch::launcher(true),
    ];
    for batch in &batches {
        check_endless(&programs, batch, limit);
    }
}

/// Text far larger than all the program has in memory, each kind made at once. `s` is a megabyte, `t` has it 900 times.
const HUGE: [(&str, &str); 14] = [
    ("a string repeated", "string.rep('a', 900000000)"),
    (
        "a string repeated with another in between",
        "string.rep('a', 900, s)",
    ),
    ("items joined", "table.concat(t)"),
    ("items joined by a long text", "table.concat(short, s)"),
    (
        "matches replaced by a string",
        "('a'):rep(900):gsub('a', s)",
    ),
    (
        "matches of a pattern made at run time replaced by a string",
        "('a'):rep(900):gsub(('a'):rep(1), s)",
    ),
    (
        "a match put into a replacement often",
        "s:gsub('.+', ('%0'):rep(900))",
    ),
    (
        "a match of a pattern made at run time put into a replacement often",
        "s:gsub(('.'):rep(1) .. '+', ('%0'):rep(900))",
    ),
    ("a constant replacement", "s:gsub('.+', '{CAPTURES}')"),
    (
        "matches replaced by a function",
        "('a'):rep(900):gsub('a', function() return s end)",
    ),
    (
        "a format of many strings",
        "(('%s'):rep(900)):format(unpack(t))",
    ),
    ("a line of many strings", "print(unpack(t))"),
    (
        "a buffer given many strings",
        "require('string.buffer').new():put(unpack(t))",
    ),
    (
        "a table with many strings encoded",
        "require('string.buffer').encode(t)",
    ),
];

/// Enough for `s` and `t`, and for little of what is made of them.
const MODEST: (&str, &str) = ("LUAGEE_AOT_FUEL", "3000000");

#[test]
#[cfg(target_os = "linux")]
fn text_that_grows_out_of_nothing_is_paid_for_before_it_is_in_memory() {
    let program = |&(name, body): &(&str, &str)| {
        Program {
        name: name.to_owned(),
        folder: PathBuf::new(),
        chunk: "huge.lua".to_owned(),
        text: format!(
            "local s = ('x'):rep(1e6)\nlocal t, short = {{}}, {{}}\nfor i = 1, 900 do t[i], short[i] = s, 'y' end\nprint('start')\nprint(pcall(function() return #tostring(({})) end))\nprint('after')\n",
            body.replace("{CAPTURES}", &"%0".repeat(900))
        )
        .into_bytes(),
    }
    };
    let programs: Vec<Program> = HUGE.iter().map(program).collect();
    // Nothing but the fuel is short. Pointers of 32 bits can count that much, too.
    let limits = luagee::Limits::DEFAULT
        .with_string_length(1 << 30)
        .with_memory(3 << 30);
    let options = Options {
        fuel: true,
        limits,
        ..Options::default()
    };
    let batches = [
        Batch::build("text", &programs, &options),
        Batch::launcher_with("text_loaded", &options),
    ];
    // A small part of the text above.
    let room = 256 << 20;
    let runs: Vec<_> = batches
        .iter()
        .flat_map(|batch| programs.iter().map(move |program| (batch, program)))
        .collect();
    let wrong = support::each(&runs, |(batch, program)| {
        let ended = batch.run_within(room, program, &[MODEST]);
        let stopped = ended.printed == b"start\n" && ended.error.as_deref() == Some("out of fuel");
        (!stopped).then(|| {
            let printed = String::from_utf8_lossy(&ended.printed).into_owned();
            format!(
                "{}: printed {printed:?}, error {:?}",
                program.name, ended.error
            )
        })
    });
    let wrong: Vec<String> = wrong.into_iter().flatten().collect();
    assert_eq!(wrong, Vec::<String>::new());
}
