//! What a program compiled to count fuel does when there is none left.

#[allow(dead_code, reason = "each test uses a part of it")]
mod support;

use std::path::PathBuf;

use luagee_aot::compile::emit::Options;
use support::{Batch, PLAIN, Program, SEEDS};

/// Work with no end, or with one too far away to wait for. Each is run by a `pcall`, which must not catch the end of
/// the fuel, and nothing may be printed after it.
const ENDLESS: [(&str, &str); 21] = [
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
        "local t = {}; for i = 1, 90 do t = { t, t } end; require('string.buffer').encode(t)",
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

fn programs() -> Vec<Program> {
    let program = |&(name, body): &(&str, &str)| Program {
        name: name.to_owned(),
        folder: PathBuf::new(),
        chunk: "endless.lua".to_owned(),
        text: format!("print('start')\nprint(pcall(function() {body}\nend))\nprint('after')\n")
            .into_bytes(),
    };
    ENDLESS.iter().map(program).collect()
}

#[test]
fn the_end_of_the_fuel_ends_every_kind_of_endless_work() {
    let options = Options {
        fuel: true,
        ..Options::default()
    };
    let programs = programs();
    let batch = Batch::build("endless", &programs, &options);
    let wrong = support::each(&programs, |program| {
        let (ended, spent) = batch.run_counting(program, &[PLAIN, &[LIMIT]].concat());
        let again = batch.run_counting(program, &[SEEDS[1], &[LIMIT]].concat());
        let stopped = ended.printed == b"start\n"
            && ended.error.as_deref() == Some("out of fuel")
            && spent.to_string() == LIMIT.1;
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
