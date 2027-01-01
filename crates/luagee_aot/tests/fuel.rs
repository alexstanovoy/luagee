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
fn the_end_of_the_fuel_ends_every_kind_of_endless_work_of_functions_that_were_left() {
    let options = Options {
        fuel: true,
        ..Options::default()
    };
    let programs = programs();
    let batch = Batch::build_left("endless_left", &programs, &options);
    check_endless(&programs, &batch, LIMIT);
}

/// Work that ends, until loaded code changes what it relies on.
const CHANGED: [(&str, &str); 7] = [
    (
        "a loop whose end is taken away",
        "last = 3 local i = 0 while i < last do i = i + 1 if i == 2 then run('last = math.huge') end end",
    ),
    (
        "a loop in the last call of a function that was left",
        "value = 1 local function f() run('value = {}') return loadstring('while true do end --' .. tostring(value))() end f()",
    ),
    (
        "calls in tail position that lead back",
        "function one() return two() end function two() return 1 end one() run('two = one') one()",
    ),
    (
        "a function compiled code calls in a loop",
        "function step() return 1 end local n = 0 for i = 1, 3 do n = n + step() if i == 1 then run('function step() while true do end end') end end",
    ),
    (
        "a coroutine that waited",
        "function step() return 1 end local co = coroutine.wrap(function() while true do coroutine.yield(step()) end end) co() run('function step() while true do end end') co()",
    ),
    (
        "a comparator",
        "function less(a, b) return a < b end local t = { 3, 1, 2 } table.sort(t, function(a, b) return less(a, b) end) run('function less() while true do end end') table.sort(t, function(a, b) return less(a, b) end)",
    ),
    (
        "a handler",
        "t = setmetatable({}, { __index = function() return nil end }) local n = t.x run('getmetatable(t).__index = function(t, k) return 1 end') while t.x do end",
    ),
];

#[test]
fn the_end_of_the_fuel_ends_every_kind_of_work_that_a_change_makes_endless() {
    let run =
        "local function run(text) return assert(loadstring(text .. ' --' .. tostring(1)))() end";
    let guarded = CHANGED.iter().map(guarded).map(|program| Program {
        text: [run.as_bytes(), b" ", &program.text].concat(),
        ..program
    });
    let programs: Vec<Program> = guarded.collect();
    let options = Options {
        fuel: true,
        ..Options::default()
    };
    let batch = Batch::build("endless_changed", &programs, &options);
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

/// `gsub` writes a number out as the replacement before it finds fault with the count, on either engine.
#[test]
fn a_numeric_replacement_is_paid_for_before_a_bad_count_fails() {
    const PRICES: [(&str, u64); 2] = [("1 / 3", 25), ("1e300", 145)];
    let of = |by: &str, calls: u64| Program {
        name: format!("{calls} of {by}"),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "bad_count.lua".to_owned(),
        text: format!("for i = 1, {calls} do pcall(string.gsub, 'abc', 'b', {by}, {{}}) end\n")
            .into_bytes(),
    };
    let programs: Vec<Program> = PRICES
        .iter()
        .flat_map(|(by, _)| [of(by, 20), of(by, 40)])
        .collect();
    let options = Options {
        fuel: true,
        ..Options::default()
    };
    let compiled = Batch::build("bad_counts", &programs, &options);
    let loaded = Batch::launcher(true);
    let check = |engine: &str, spent: &dyn Fn(&Program) -> u64| {
        for (by, price) in PRICES {
            let round = (spent(&of(by, 40)) - spent(&of(by, 20))) / 20;
            assert_eq!(round, price, "{engine}: a call with {by}");
        }
    };
    check("interpreter", &|program| program.interpret_counting().1);
    check("compiled", &|program| {
        compiled.run_counting(program, PLAIN).1
    });
    check("loaded", &|program| loaded.run_counting(program, PLAIN).1);
}

#[test]
fn next_on_open_mode_tables_charges_for_skipped_dead_slots() {
    let text = "\
local function run(code, ...) return assert(loadstring(code .. ' --' .. tostring(1)))(...) end
local t = { a = 1, b = 2 }
for i = 1, 2000 do t[i] = i end
for i = 1, 2000 do t[i] = nil end
t.a = nil
local keep = t.b
run([[
  local t = ...
  local last_k, last_v
  for _ = 1, 400 do
    last_k, last_v = next(t)
  end
  print(last_k, last_v)
]], t)
print(keep)
";
    let program = Program {
        name: "next_skip_open".to_owned(),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "next_skip_open.lua".to_owned(),
        text: text.as_bytes().to_vec(),
    };
    let options = Options {
        fuel: true,
        open: true,
        ..Options::default()
    };
    let batch = Batch::build("next_skip_open", std::slice::from_ref(&program), &options);
    let (ended, spent) = batch.run_counting(&program, &[]);
    assert_eq!(ended.error, None, "{:?}", ended.error);
    assert_eq!(ended.printed, program.interpret().printed);
    // 400 calls of next(t) skipping 2000 nil array slots + 1 dead field must spend >= 800,000 fuel.
    assert!(
        spent >= 800_000,
        "next(t) over 2000 nil slots in open mode spent only {spent} fuel (expected >= 800,000)"
    );
}

#[test]
fn open_mode_order_tracking_handles_negative_large_and_fractional_number_keys() {
    let make = |n: usize| {
        format!(
            "\
local function run(code, ...) return assert(loadstring(code .. ' --' .. tostring(1)))(...) end
local t = {{ a = 1, b = 2 }}
for i = 1, {n} do
  t[-i] = i
  t[1000000 + i * 7] = i + 1
  t[i + 0.25] = i + 2
end
run([[
  local g, n = ...
  for i = 1, n do
    g[-i] = i
    g[1000000 + i * 7] = i + 1
    g[i + 0.25] = i + 2
  end
]], _G, {n})
print(t.a + t.b, t[-{n}], t[1000000 + {n} * 7], t[{n} + 0.25], _G[-{n}], _G[1000000 + {n} * 7], _G[{n} + 0.25])
"
        )
    };
    let programs = [
        Program {
            name: "order_number_keys_5k".to_owned(),
            folder: env!("CARGO_MANIFEST_DIR").into(),
            chunk: "order_number_keys.lua".to_owned(),
            text: make(5_000).into_bytes(),
        },
        Program {
            name: "order_number_keys_20k".to_owned(),
            folder: env!("CARGO_MANIFEST_DIR").into(),
            chunk: "order_number_keys.lua".to_owned(),
            text: make(20_000).into_bytes(),
        },
    ];
    let options = Options {
        fuel: true,
        open: true,
        ..Options::default()
    };
    let batch = Batch::build("order_number_keys", &programs, &options);
    let mut fuels = [0u64; 2];
    for (i, program) in programs.iter().enumerate() {
        let (ended, spent) = batch.run_counting(program, &[]);
        assert_eq!(ended.error, None, "{}: {:?}", program.name, ended.error);
        assert_eq!(ended.printed, program.interpret().printed);
        fuels[i] = spent;
    }
    assert!(
        fuels[1] <= fuels[0] * 5,
        "4x number keys spent {} fuel vs {} (> 5x)",
        fuels[1],
        fuels[0]
    );
}

#[test]
fn dynamic_loadstring_charges_goto_propagation_and_capture_fuel() {
    // 25,000 `goto a` statements nested 180 blocks deep (~176 KB) require ~4.5M goto-propagation fuel
    // (~180 * 25,000), far above the 250,000 call budget.
    let many_gotos = Program {
        name: "loadstring_many_gotos".to_owned(),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "loadstring_many_gotos.lua".to_owned(),
        text: br#"
local src = ("do "):rep(180) .. ("goto a "):rep(25000) .. ("end "):rep(180) .. " ::a::"
print("start")
local f = loadstring(src)
print("loaded", type(f))
"#
        .to_vec(),
    };
    // 30 locals captured through 90 nested functions require 30 * 90 * 4 = 10,800 capture fuel.
    let deep_captures = Program {
        name: "loadstring_deep_captures".to_owned(),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "loadstring_deep_captures.lua".to_owned(),
        text: br#"
local names, uses = {}, {}
for i = 1, 30 do
    names[i] = "u" .. i
    uses[i] = "_ = u" .. i
end
local src = "local " .. table.concat(names, ",") .. "\n"
    .. ("local function f() "):rep(90)
    .. table.concat(uses, " ")
    .. (" end"):rep(90)
print("start")
local f = loadstring(src)
print("loaded", type(f))
"#
        .to_vec(),
    };
    let options = Options {
        fuel: true,
        open: true,
        ..Options::default()
    };
    let batch = Batch::build(
        "loadstring_syntax_fuel",
        &[many_gotos.clone(), deep_captures.clone()],
        &options,
    );

    let goto_end = batch.run(&many_gotos, &[("LUAGEE_AOT_FUEL", "250000")]);
    assert_eq!(
        goto_end.error.as_deref(),
        Some("out of fuel"),
        "many-goto loadstring must exhaust fuel instead of compiling unpaid transfers: error={:?}",
        goto_end.error
    );
    assert_eq!(goto_end.printed, b"start\n");

    let cap_end = batch.run(&deep_captures, &[("LUAGEE_AOT_FUEL", "8000")]);
    assert_eq!(
        cap_end.error.as_deref(),
        Some("out of fuel"),
        "deep-capture loadstring must exhaust fuel: error={:?}",
        cap_end.error
    );
    assert_eq!(cap_end.printed, b"start\n");

    // With ample fuel, deep captures compile and print cleanly, matching the interpreter.
    let cap_ok = batch.run(&deep_captures, &[("LUAGEE_AOT_FUEL", "250000")]);
    assert_eq!(cap_ok.error, None);
    assert_eq!(cap_ok.printed, b"start\nloaded\tfunction\n");
}

#[test]
fn large_and_inline_adversarial_patterns_are_metered_in_aot() {
    let huge_class_chain = Program {
        name: "aot_huge_class_chain".to_owned(),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "aot_huge_class_chain.lua".to_owned(),
        text: br#"
print("start")
local s = ("a"):rep(200000)
local p = ("%a"):rep(150000) .. "1"
print(string.find(s, p))
"#
        .to_vec(),
    };
    let empty_many_sets = Program {
        name: "aot_empty_many_sets".to_owned(),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "aot_empty_many_sets.lua".to_owned(),
        text: br#"
local p = ("[ab]"):rep(250000)
for i = 1, 100 do
    assert(string.match("", p) == nil)
end
print("ok")
"#
        .to_vec(),
    };
    let inline_31_classes_const = Program {
        name: "aot_inline_31_classes_const".to_owned(),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "aot_inline_31_classes_const.lua".to_owned(),
        text: br#"
print("start")
local s = ("a"):rep(100000)
print(string.match(s, "%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a1"))
"#
        .to_vec(),
    };
    let options = Options {
        fuel: true,
        ..Options::default()
    };
    let batch = Batch::build(
        "adversarial_patterns",
        &[
            huge_class_chain.clone(),
            empty_many_sets.clone(),
            inline_31_classes_const.clone(),
        ],
        &options,
    );

    let chain_end = batch.run(&huge_class_chain, &[("LUAGEE_AOT_FUEL", "500000")]);
    assert_eq!(chain_end.error.as_deref(), Some("out of fuel"));
    assert_eq!(chain_end.printed, b"start\n");

    let (sets_end, sets_spent) =
        batch.run_counting(&empty_many_sets, &[("LUAGEE_AOT_FUEL", "500000")]);
    assert_eq!(sets_end.error, None);
    assert_eq!(sets_end.printed, b"ok\n");
    assert!(
        sets_spent < 200_000,
        "100 empty matches on 250k sets should stay bounded, spent {sets_spent}"
    );

    let inline_end = batch.run(&inline_31_classes_const, &[("LUAGEE_AOT_FUEL", "500000")]);
    assert_eq!(inline_end.error.as_deref(), Some("out of fuel"));
    assert_eq!(inline_end.printed, b"start\n");
}

#[test]
fn pattern_set_out_of_fuel_across_adjacent_budgets_does_not_abort() {
    let program = Program {
        name: "aot_pattern_set_fuel_boundary".to_owned(),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "aot_pattern_set_fuel_boundary.lua".to_owned(),
        text: br#"
local p = ("a"):rep(15) .. "[ab]" .. ("a"):rep(60)
print("start")
print(pcall(function()
    while true do string.match("x", p) end
end))
print("after")
"#
        .to_vec(),
    };
    let padded = Program {
        name: "aot_pattern_set_fuel_boundary_padded".to_owned(),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "aot_pattern_set_fuel_boundary_padded.lua".to_owned(),
        text: br#"
local p = ("a"):rep(15) .. "[ab]" .. ("a"):rep(60)
for i = 1, 11 do end
print("start")
print(pcall(function()
    while true do string.match("x", p) end
end))
print("after")
"#
        .to_vec(),
    };
    let options = Options {
        fuel: true,
        ..Options::default()
    };
    let batch = Batch::build(
        "pattern_set_fuel_boundary",
        &[program.clone(), padded.clone()],
        &options,
    );

    let budgets: Vec<u64> = (500_000u64..500_060).collect();
    let wrong: Vec<String> = support::each(&budgets, |&budget| {
        let limit_val = budget.to_string();
        for target in [&program, &padded] {
            let (ended, spent) = batch.run_counting(
                target,
                &[PLAIN, &[("LUAGEE_AOT_FUEL", &limit_val)]].concat(),
            );
            if ended.printed != b"start\n"
                || ended.error.as_deref() != Some("out of fuel")
                || spent != budget
            {
                let printed = String::from_utf8_lossy(&ended.printed).into_owned();
                return Some(format!(
                    "{} budget={budget}: printed={printed:?} error={:?} spent={spent}",
                    target.name, ended.error
                ));
            }
        }
        None
    })
    .into_iter()
    .flatten()
    .collect();
    assert_eq!(wrong, Vec::<String>::new());
}

#[test]
fn pow2_minus_one_table_delete_insert_stays_amortized_in_aot() {
    let program = Program {
        name: "aot_pow2_table_thrash_65535".to_owned(),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "aot_pow2_table_thrash_65535.lua".to_owned(),
        text: br#"
local t = {}
for i = 1, 65535 do t[-i] = i end
for i = 1, 16384 do
    t[-i] = nil
    t[-(65535 + i)] = i
end
print(t[-1], t[-16384], t[-16385], t[-(65535 + 16384)])
"#
        .to_vec(),
    };
    let options = Options {
        fuel: true,
        ..Options::default()
    };
    let expected = program.interpret();
    assert_eq!(expected.error, None);
    for batch in [
        Batch::build(
            "pow2_table_thrash_65535",
            std::slice::from_ref(&program),
            &options,
        ),
        Batch::launcher(true),
    ] {
        let (ended, spent) = batch.run_counting(&program, PLAIN);
        assert_eq!(ended.error, None, "{:?}", ended.error);
        assert_eq!(ended.printed, expected.printed);
        // Without 25% growth slack, 16,384 delete+inserts at 2^16-1 rehash 16,384 times (> 67M fuel).
        // With 25% slack, the table doubles once to 131,072 slots and total fuel stays < 2.5M.
        assert!(
            spent < 2_500_000,
            "65,535 delete+insert thrash spent {spent} fuel (expected < 2,500,000)"
        );
    }
}

#[test]
fn tight_cap_heap_churn_stays_bounded_in_aot() {
    let program = Program {
        name: "aot_tight_cap_churn".to_owned(),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "aot_tight_cap_churn.lua".to_owned(),
        text: br#"
local live = {}
for i = 1, 20000 do live[i] = {} end
for i = 1, 80000 do live[1] = {} end
print(#live)
"#
        .to_vec(),
    };
    let options = Options {
        fuel: true,
        ..Options::default()
    };
    let batch = Batch::build("tight_cap_churn", std::slice::from_ref(&program), &options);
    // Find minimum passing AOT memory cap via binary search, then verify 1.05x, 1.10x, 1.20x, 2.00x
    // all pass monotonically with tightly bounded fuel.
    let fits = |cap: usize| -> Option<u64> {
        let cap_str = cap.to_string();
        let (ended, spent) = batch.run_counting(
            &program,
            &[
                PLAIN,
                &[
                    ("LUAGEE_AOT_MEMORY", cap_str.as_str()),
                    ("LUAGEE_AOT_FUEL", "100000000"),
                ],
            ]
            .concat(),
        );
        (ended.error.is_none() && ended.printed == b"20000\n").then_some(spent)
    };
    let (mut lo, mut hi) = (1usize << 20, 8usize << 20);
    assert!(fits(hi).is_some(), "8 MiB must fit 20k tables");
    while hi - lo > (16 << 10) {
        let mid = lo + (hi - lo) / 2;
        if fits(mid).is_some() {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    let min_cap = hi;
    let fuel_2x = fits(min_cap * 2).expect("2x cap must pass");
    for pct in [100usize, 105, 110, 120, 150, 200] {
        let cap = min_cap * pct / 100;
        let spent = fits(cap).unwrap_or_else(|| {
            panic!("non-monotonic AOT failure at {pct}% (cap={cap}, min_cap={min_cap})")
        });
        assert!(
            spent <= fuel_2x.saturating_mul(3),
            "tight-cap AOT fuel spike at {pct}% (cap={cap}): {spent} vs 2x-cap {fuel_2x}"
        );
    }
}

#[test]
fn reverse_ephemeron_chain_scales_linearly_in_aot() {
    let make = |n: usize| Program {
        name: format!("aot_ephemeron_reverse_{n}"),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: format!("aot_ephemeron_reverse_{n}.lua"),
        text: format!(
            "\
local e = setmetatable({{}}, {{ __mode = 'k' }})
local keys = {{}}
for i = 1, {n} + 1 do keys[i] = {{ i }} end
for i = {n}, 1, -1 do e[keys[i]] = keys[i + 1] end
local head = keys[1]
keys = nil
collectgarbage('collect')
local cur, hops = head, 0
while e[cur] do cur = e[cur]; hops = hops + 1 end
print(hops, cur[1])
"
        )
        .into_bytes(),
    };
    let programs = [make(4096), make(16384)];
    let options = Options {
        fuel: true,
        ..Options::default()
    };
    let batch = Batch::build("ephemeron_reverse_linear", &programs, &options);
    let mut fuels = [0u64; 2];
    for (i, program) in programs.iter().enumerate() {
        let (ended, spent) = batch.run_counting(program, PLAIN);
        assert_eq!(ended.error, None, "{}: {:?}", program.name, ended.error);
        assert_eq!(ended.printed, program.interpret().printed);
        fuels[i] = spent;
    }
    assert!(
        fuels[1] <= fuels[0] * 5,
        "4x reverse ephemeron chain spent {} fuel vs {} (> 5x, expected linear)",
        fuels[1],
        fuels[0]
    );
}

#[test]
fn table_clone_of_pow2_hash_table_plus_insert_does_not_rehash_in_aot() {
    let program = Program {
        name: "aot_table_clone_pow2_plus_insert".to_owned(),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "aot_table_clone_pow2_plus_insert.lua".to_owned(),
        text: br#"
local clone = require('table.clone')
local t = {}
for i = 1, 4096 do t[-i] = i end
local sum = 0
for i = 1, 200 do
    local c = clone(t)
    c[-999999] = i
    sum = sum + c[-1] + c[-999999]
end
print(sum)
"#
        .to_vec(),
    };
    let options = Options {
        fuel: true,
        ..Options::default()
    };
    let expected = program.interpret();
    assert_eq!(expected.error, None);
    let batch = Batch::build(
        "table_clone_pow2_plus_insert",
        std::slice::from_ref(&program),
        &options,
    );
    let (ended, spent) = batch.run_counting(&program, PLAIN);
    assert_eq!(ended.error, None, "{:?}", ended.error);
    assert_eq!(ended.printed, expected.printed);
    // Without clone growth slack, each clone+insert rehashes 4096 entries (extra ~820k fuel + double alloc).
    // With slack, 200 clones of 4096 entries stay well within linear cloning cost (< 5M fuel).
    assert!(
        spent < 5_000_000,
        "table.clone(4096) + 1 insert x200 spent {spent} fuel (expected < 5,000,000)"
    );
}

#[test]
fn counted_loop_batching_elides_inner_burn_and_guards_observable_state() {
    let options = Options {
        fuel: true,
        closed: true,
        ..Options::default()
    };

    // Pure local counted loop: upfront `try_burn_batch` + `exhaust_fuel`, zero `vm.burn` inside the hot loop.
    let pure_src = "\
local function sum(n)
    local s = 0
    for i = 1, n do
        s = s + i
    end
    return s
end
print(sum(100))
";
    let pure = Program {
        name: "batch_pure".to_owned(),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "batch_pure.lua".to_owned(),
        text: pure_src.as_bytes().to_vec(),
    };
    let pure_rs = pure.translate(&options).expect("pure loop translates");
    assert!(
        pure_rs.contains("vm.try_burn_batch(") && pure_rs.contains("vm.exhaust_fuel()"),
        "expected upfront batch + exhaust_fuel for pure counted loop:\n{pure_rs}"
    );
    // Main chunk entry + function entry + trailing `return s` = 3 burns (0 inside the `for` loop).
    assert_eq!(
        pure_rs.matches("vm.burn(").count(),
        3,
        "pure counted loop should not emit an inner vm.burn:\n{pure_rs}"
    );

    // State-writing counted loop (captured numeric upvalue): upfront `try_burn_batch` + fallback metered loop
    // (no immediate `exhaust_fuel`), so exhaustion stops on the exact same iteration and state.
    let obs_src = "\
local s = 0
local function add(n)
    for i = 1, n do
        s = s + i
    end
    return s
end
print(add(100))
";
    let obs = Program {
        name: "batch_observable".to_owned(),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "batch_observable.lua".to_owned(),
        text: obs_src.as_bytes().to_vec(),
    };
    let obs_rs = obs.translate(&options).expect("observable loop translates");
    assert!(
        obs_rs.contains("vm.try_burn_batch(") && !obs_rs.contains("vm.exhaust_fuel()"),
        "expected upfront batch with metered fallback for observable loop:\n{obs_rs}"
    );
    // Global whose type includes `nil` (`G = 0; G = G + i`) can raise `not_number`, so batching must decline it.
    let maybe_raise_src = "G = 0\nfor i = 1, 100 do G = G + i end\nprint(G)\n";
    let maybe_raise = Program {
        name: "batch_maybe_raise".to_owned(),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "batch_maybe_raise.lua".to_owned(),
        text: maybe_raise_src.as_bytes().to_vec(),
    };
    let maybe_raise_rs = maybe_raise
        .translate(&options)
        .expect("maybe-raising loop translates");
    assert!(
        !maybe_raise_rs.contains("vm.try_burn_batch("),
        "loop with potentially raising global arithmetic must not be batched:\n{maybe_raise_rs}"
    );
}

#[test]
fn counted_loop_batching_exact_parity_and_budget_sweep() {
    let cases: [(&str, &str); 9] = [
        (
            "pos_step",
            "local s = 0; for i = 1, 15, 2 do s = s + i * 3 end; print(s)",
        ),
        (
            "neg_step",
            "local s = 0; for i = 15, 1, -3 do s = s + i end; print(s)",
        ),
        (
            "zero_trip",
            "local s = 7; for i = 10, 1, 1 do s = s + i end; print(s)",
        ),
        (
            "dynamic_bounds",
            "local function f(a, b, d) local s = 0; for i = a, b, d do s = s + i end; return s end; print(f(1, 10, 1), f(10, 1, -2), f(5, 1, 1))",
        ),
        (
            "near_2p53_exact",
            "local base = 2^53 - 5; local n = 0; for i = base, base + 2, 1 do n = n + 1 end; print(n)",
        ),
        (
            "cross_2p53_fallback",
            "local base = 2^53 - 2; local n = 0; for i = base, base + 1, 1 do n = n + 1 end; print(n)",
        ),
        (
            "fractional_step_excluded",
            "local n = 0; for i = 1, 2, 0.1 do n = n + 1 end; print(n)",
        ),
        (
            "balanced_if_inside",
            "local s = 0; for i = 1, 12 do if i % 2 == 0 then s = s + i else s = s - i end end; print(s)",
        ),
        (
            "writes_global_and_upvalue",
            "G = 0; local u = 0; local function peek() return u end; for i = 1, 12 do G = G + i; u = u + 2 end; print(G, peek())",
        ),
    ];

    let programs: Vec<Program> = cases
        .iter()
        .map(|&(name, src)| Program {
            name: format!("batch_{name}"),
            folder: env!("CARGO_MANIFEST_DIR").into(),
            chunk: format!("batch_{name}.lua"),
            text: src.as_bytes().to_vec(),
        })
        .collect();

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
    let closed_batch = Batch::build("batch_sweep_closed", &programs, &closed_opts);
    let open_batch = Batch::build("batch_sweep_open", &programs, &open_opts);
    let left_batch = Batch::build_left("batch_sweep_left", &programs, &open_opts);

    for program in &programs {
        let (interp_end, exact_cost) =
            program.interpret_counting_with_hash(support::INTERP_SEEDS[0]);
        assert_eq!(
            interp_end.error, None,
            "{} failed in interpreter: {:?}",
            program.name, interp_end.error
        );
        // Verify fractional step runs exact Lua 5.1 IEEE-754 count (10 iterations, not 11).
        if program.name == "batch_fractional_step_excluded" {
            assert_eq!(interp_end.printed, b"10\n");
        }

        // Sweep every single budget from 0 through exact_cost inclusive across all 4 engines.
        let budgets: Vec<u64> = (0..=exact_cost).collect();
        let failures: Vec<String> = support::each(&budgets, |&budget| {
            let lim = budget.to_string();
            let env_plain = [("LUAGEE_AOT_FUEL", lim.as_str())];
            let env_left = [("LUAGEE_AOT_FUEL", lim.as_str()), ("LUAGEE_AOT_LEAVE", "1")];

            let (i_end, i_spent) = program.interpret_with_fuel_budget(budget);
            let (c_end, c_spent) = closed_batch.run_counting(program, &env_plain);
            let (o_end, o_spent) = open_batch.run_counting(program, &env_plain);
            let (l_end, l_spent) = left_batch.run_counting(program, &env_left);

            let expect_ok = budget == exact_cost;
            if expect_ok {
                if i_end.error.is_some() || i_spent != exact_cost {
                    return Some(format!(
                        "{} b={budget}: expected ok with spent={exact_cost}, got ({:?}, {i_spent})",
                        program.name, i_end.error
                    ));
                }
            } else if !i_end
                .error
                .as_deref()
                .is_some_and(|e| e.contains("out of fuel"))
                || i_spent != budget
            {
                return Some(format!(
                    "{} b={budget}: expected out of fuel with spent={budget} below exact_cost={exact_cost}, got ({:?}, {i_spent})",
                    program.name, i_end.error
                ));
            }
            for (label, end, spent) in [
                ("closed", &c_end, c_spent),
                ("open", &o_end, o_spent),
                ("left", &l_end, l_spent),
            ] {
                let status_matches = if expect_ok {
                    end.error.is_none()
                } else {
                    end.error.as_deref() == Some("out of fuel")
                };
                if !status_matches || end.printed != i_end.printed || spent != i_spent {
                    return Some(format!(
                        "{} b={budget} {label}: interp=({:?},{:?},{i_spent}) vs {label}=({:?},{:?},{spent})",
                        program.name,
                        String::from_utf8_lossy(&i_end.printed),
                        i_end.error,
                        String::from_utf8_lossy(&end.printed),
                        end.error
                    ));
                }
            }
            None
        })
        .into_iter()
        .flatten()
        .collect();
        assert_eq!(failures, Vec::<String>::new(), "{}", program.name);
    }
}

/// An unoptimized (`-O 0`) fuel-counting executable must start cleanly without overflowing 32-bit
/// stack-size arithmetic on `wasm32` targets (and match interpreter output and fuel natively and
/// under `wasmtime`).
#[test]
fn unoptimized_fuel_binary_runs_basic_program() {
    let program = Program {
        name: "o0_basic".to_owned(),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "o0_basic.lua".to_owned(),
        text: b"print('hi')\nlocal s = 0\nfor i = 1, 10 do s = s + i end\nprint(s)\n".to_vec(),
    };
    let options = Options {
        fuel: true,
        ..Options::default()
    };
    let (expected, expected_fuel) = program.interpret_counting_with_hash(support::INTERP_SEEDS[0]);
    assert_eq!(expected.error, None);
    assert_eq!(expected.printed, b"hi\n55\n");

    let batch = Batch::build_at("o0_basic", std::slice::from_ref(&program), &options, 0);
    let (ended, spent) = batch.run_counting(&program, PLAIN);
    assert_eq!(ended.error, None, "{:?}", ended.error);
    assert_eq!(ended.printed, expected.printed);
    assert_eq!(spent, expected_fuel);
}
