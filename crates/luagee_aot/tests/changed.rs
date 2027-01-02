//! Loaded code that changes what compiled code relies on (`changed/`): a function a global holds, a field's type, a
//! metatable, the library, an environment, each at a moment when compiled functions are under way. Every case is a
//! program of its own, so that no change is hidden behind an earlier one.

#[allow(dead_code, reason = "each test uses a part of it")]
mod support;

use std::path::Path;
use std::sync::OnceLock;

use luagee_aot::compile::emit::Options;
use support::{Batch, PLAIN, Program, SEEDS, STRESS};

/// The cases of all files: each starts at a line `--- what happens`, and is run after the lines before the first.
fn cases() -> Vec<Program> {
    let folder = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/changed"));
    Program::all(folder).iter().flat_map(split).collect()
}

fn split(file: &Program) -> Vec<Program> {
    let text = std::str::from_utf8(&file.text).expect("cases are written in ASCII");
    let mut parts = text.split("\n--- ");
    let before = parts.next().expect("a text has a first part");
    let case = |part: &str| {
        let (what, lines) = part.split_once('\n').expect("a case has lines");
        Program {
            name: format!("{}: {what}", file.name),
            text: format!("{before}\n{lines}").into(),
            ..file.clone()
        }
    };
    parts.map(case).collect()
}

/// An error that ends a case would hide what comes after it, on both sides alike.
#[test]
fn every_case_runs_to_its_end() {
    let cases = cases();
    let ended: Vec<String> = cases
        .iter()
        .filter_map(|case| Some(format!("{}: {}", case.name, case.interpret().error?)))
        .collect();
    assert_eq!(ended, Vec::<String>::new());
    let mut names: Vec<&String> = cases.iter().map(|case| &case.name).collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), cases.len(), "each has a name of its own");
}

#[test]
fn compiled_code_sees_every_change_as_the_interpreter_does() {
    let cases = cases();
    let batch = Batch::build("changed", &cases, &Options::default());
    let settings = [PLAIN, SEEDS[0], SEEDS[1], STRESS];
    batch.check(&cases, Program::interpret, &settings);
    // Leaving where nothing changed yet must not show either.
    let left = ["1", "2", "3"].map(|every| [("LUAGEE_AOT_LEAVE", every)]);
    batch.check(
        &cases,
        Program::interpret,
        &left.each_ref().map(|one| &one[..]),
    );
}

/// The cases as programs that count fuel, for the tests that ask what that does.
fn counting_fuel(cases: &[Program]) -> &'static Batch {
    static BUILT: OnceLock<Batch> = OnceLock::new();
    BUILT.get_or_init(|| {
        let options = Options {
            fuel: true,
            ..Options::default()
        };
        Batch::build("changed_fuel", cases, &options)
    })
}

#[test]
fn what_is_spent_when_something_changed_depends_on_no_key() {
    let cases = cases();
    let batch = counting_fuel(&cases);
    let wrong = support::each(&cases, |case| {
        let [first, second] = [PLAIN, SEEDS[1]].map(|keys| batch.run_counting(case, keys));
        let differs = case.interpret().difference(&first.0);
        let differs = differs.or_else(|| {
            (first != second).then(|| format!("{} and {} were spent", first.1, second.1))
        });
        differs.map(|what| format!("{}: {what}", case.name))
    });
    let wrong: Vec<String> = wrong.into_iter().flatten().collect();
    assert_eq!(wrong, Vec::<String>::new());
}

/// Wherever the fuel ends, before a change, in the middle of one or after it: nothing happens after that, and a run under
/// another key ends at the same place.
#[test]
fn the_fuel_ends_at_the_same_place_on_every_run() {
    let cases = cases();
    let batch = counting_fuel(&cases);
    let wrong = support::each(&cases, |case| {
        let (whole, all) = batch.run_counting(case, PLAIN);
        let enough = all.to_string();
        let same = batch.run_counting(case, &[("LUAGEE_AOT_FUEL", &enough)]);
        if same != (whole.clone(), all) {
            return Some(format!("{}: what it spends is not enough", case.name));
        }
        let ends = |part: u64| {
            let limit = (all * part / 16).min(all - 1).to_string();
            let fuel = ("LUAGEE_AOT_FUEL", &limit[..]);
            let (ended, spent) = batch.run_counting(case, &[fuel]);
            let stopped = ended.error.as_deref() == Some("out of fuel")
                && whole.printed.starts_with(&ended.printed)
                && spent.to_string() == limit;
            let again = batch.run_counting(case, &[fuel, SEEDS[1][0]]);
            stopped && again == (ended, spent)
        };
        let wrong = (1..=16).find(|part| !ends(*part))?;
        Some(format!("{}: with {wrong}/16 of {all} units", case.name))
    });
    let wrong: Vec<String> = wrong.into_iter().flatten().collect();
    assert_eq!(wrong, Vec::<String>::new());
}

/// Both sides take `^`, sines and logarithms from the same place, whichever that is.
#[test]
fn numbers_are_the_same_on_both_sides_in_either_math_mode() {
    let text = "\
scale = 1
local function row()
  local t = {}
  for i = 1, 40 do
    local x = i * 0.37 * scale
    t[i] = string.format('%.17g %.17g %.17g %.17g', x ^ 1.7, math.sin(x), math.log(x), math.exp(x) % scale)
  end
  return table.concat(t, ' ')
end
local before = row()
assert(loadstring('scale = \"1\" --' .. tostring(1)))()
print(before == row(), type(scale))
print(before)
";
    let programs = [Program {
        name: "math".to_owned(),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "main.lua".to_owned(),
        text: text.as_bytes().to_vec(),
    }];
    let batch = Batch::build("changed_math", &programs, &Options::default());
    let ended = |mode| batch.run(&programs[0], &[("LUAGEE_AOT_MATH", mode)]);
    assert_eq!(
        programs[0].interpret().difference(&ended("deterministic")),
        None
    );
    assert!(ended("native").printed.starts_with(b"true\tstring\n"));
}

/// Whoever wonders why a program became slower is told which places changed.
#[test]
fn what_changed_is_told_to_those_who_ask() {
    let text = "\
speed = 5
names = { first = 'one', 1, 2, 3 }
function update(n) return n * speed end
local function step() return update(2) + #names, names.first, math.floor(2.5) end
print(step())
local function run(text) return assert(loadstring(text .. ' --' .. tostring(1), '@mod.lua'))() end
run('speed = 5 names[1] = 7')
run('speed = 7')
run('\\n\\nfunction update(n) return n end')
run('names.first = nil rawset(math, \"floor\", print)')
run('setmetatable(names, {})')
print(step())
";
    let program = Program {
        name: "told".to_owned(),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "main.lua".to_owned(),
        text: text.as_bytes().to_vec(),
    };
    let programs = [program];
    let batch = Batch::build("changed_told", &programs, &Options::default());
    let (ended, told) = batch.run_saying(&programs[0], &[("LUAGEE_AOT_EXPLAIN", "1")]);
    assert_eq!(ended.printed, programs[0].interpret().printed);
    assert_eq!(
        told.lines().collect::<Vec<_>>(),
        [
            "luagee: global `speed` was 5, set to 7 at mod.lua:1; 3 functions now run in the evaluator",
            "luagee: global `update` was a function of main.lua:3, set to a function at mod.lua:3; 3 functions now run in the evaluator",
            "luagee: field `first` was \"one\", set to nil at mod.lua:1; 3 functions now run in the evaluator",
            "luagee: field `floor` was the library's `math.floor`, set to a function at mod.lua:1; 3 functions now run in the evaluator",
            "luagee: the metatable of a table was nil, set to a table at mod.lua:1; 3 functions now run in the evaluator",
        ]
    );
    let (_, told) = batch.run_saying(&programs[0], PLAIN);
    assert_eq!(told, "", "nobody asked");
}

/// A change is told of with the line that made it, whichever engine runs that line and whatever it sets.
#[test]
fn a_change_the_program_makes_itself_is_told_with_its_line() {
    let text = "\
local count, limit = 0, 10
function add(n) count = count + n return count end
function most(n) if n then limit = n end return limit end
print(add(1), most(20))
local function run(text) return assert(loadstring(text .. ' --' .. tostring(1), '@mod.lua'))() end
print(run('return add(\\'2\\')'))
print(run('return most(\\'3\\')'))
print(run('setfenv(add, setmetatable({}, { __index = _G })) return add(1)'))
";
    let programs = [Program {
        name: "lines".to_owned(),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "main.lua".to_owned(),
        text: text.as_bytes().to_vec(),
    }];
    let batch = Batch::build("changed_lines", &programs, &Options::default());
    let (ended, told) = batch.run_saying(&programs[0], &[("LUAGEE_AOT_EXPLAIN", "1")]);
    assert_eq!(ended.printed, programs[0].interpret().printed);
    assert_eq!(
        told.lines().collect::<Vec<_>>(),
        [
            "luagee: a variable that functions share was a whole number, set to \"3\" at main.lua:3; 2 functions now run in the evaluator",
            "luagee: the globals of a function was a table the program knows, set to a table at mod.lua:1; 3 functions now run in the evaluator",
        ]
    );
}

/// The first weak table and the first finalizer are told of with the line that made them, also where the mode came from
/// compiled code that did not know what it wrote, or may come from it later.
#[test]
fn what_lets_the_program_see_the_collector_at_work_is_told_with_its_line() {
    let before = "\
local function run(text) return assert(loadstring(text .. ' --' .. tostring(1), '@mod.lua'))() end
notes = {}
local function note(key) notes[key] = 'v' end
local function make(n) local held = { n } notes[1] = held return { n } end
note(tostring(run('return \"other\"')))
print(make(1)[1])
";
    let event = "`__mode` or `__gc` in a table was nil";
    let meta = "the metatable of a table was a table whose names are all known";
    let cases = [
        (
            "run('local meta = {}\\nmeta.__mode = \"k\"')",
            event,
            "\"k\" at mod.lua:2",
        ),
        (
            "note(tostring(run('return \"__mode\"'))) run('setmetatable({}, notes)')",
            event,
            "\"v\" at mod.lua:1",
        ),
        (
            "run('setmetatable({}, notes)') note(tostring(run('return \"__mode\"')))",
            meta,
            "a table at mod.lua:1",
        ),
        (
            "run('getmetatable(newproxy(true)).__gc = print')",
            event,
            "a function at mod.lua:1",
        ),
    ];
    let programs = cases.map(|(change, ..)| Program {
        name: change.to_owned(),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "main.lua".to_owned(),
        text: format!("{before}{change}\nprint(make(2)[1])\n").into(),
    });
    let batch = Batch::build("changed_observed", &programs, &Options::default());
    for (program, (_, place, set)) in programs.iter().zip(cases) {
        let (ended, told) = batch.run_saying(program, &[("LUAGEE_AOT_EXPLAIN", "1")]);
        assert_eq!(ended.printed, program.interpret().printed);
        let line = format!("luagee: {place}, set to {set}; 2 functions now run in the evaluator");
        // The first userdata may change something as well, before it has a finalizer.
        assert_eq!(told.lines().last(), Some(&line[..]));
    }
}

/// What the library does for the program itself is part of what the compiler reckoned with.
#[test]
fn what_the_program_has_the_library_store_breaks_nothing() {
    let text = "\
local function run(text) return assert(loadstring(text .. ' --' .. tostring(1)))() end
word = 'found'
local own, list, slots = setmetatable({}, {}), { 1, 2 }, { first = 1 }
package.seeall(own)
package.preload.cfg = function() return { count = 7 } end
local cfg = require('cfg')
table.insert(list, 3) table.insert(list, 1, 0) table.insert(slots, #slots + 3, 'far')
table.move(list, 1, 2, 3)
rawset(own, 'name', 'own')
print(own.word, own.name, cfg.count, #list, list[4], slots[3], slots.first)
run('return 1')
print(own.word, own.name, require('cfg').count, #list, list[4], slots[3], slots.first)
";
    let mut modules = Program::read(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/programs/modules/main.lua"),
    );
    modules.name = "modules_open".to_owned();
    let programs = [
        Program {
            name: "library".to_owned(),
            folder: env!("CARGO_MANIFEST_DIR").into(),
            chunk: "main.lua".to_owned(),
            text: text.as_bytes().to_vec(),
        },
        modules,
    ];
    let options = Options {
        open: true,
        ..Options::default()
    };
    let batch = Batch::build("changed_library", &programs, &options);
    for program in &programs {
        let (ended, told) = batch.run_saying(program, &[("LUAGEE_AOT_EXPLAIN", "1")]);
        assert_eq!(ended.printed, program.interpret().printed);
        assert_eq!(told, "", "{} broke an assumption", program.name);
    }
}

/// Coroutines that loaded code can get at are compiled for whatever that starts and resumes them with, and those it cannot
/// get at do not mind what it does with others.
#[test]
fn what_loaded_code_passes_to_coroutines_leaves_all_code_compiled() {
    let cases = cases();
    let batch = counting_fuel(&cases);
    let passed: Vec<&Program> = (cases.iter())
        .filter(|case| case.name.starts_with("passed: "))
        .collect();
    assert_eq!(passed.len(), 10);
    let wrong = support::each(&passed, |case| {
        let (expected, spent) = case.interpret_counting();
        let (ended, told) = batch.run_saying(case, &[("LUAGEE_AOT_EXPLAIN", "1")]);
        let differs = expected.difference(&ended);
        let differs = differs.or_else(|| (!told.is_empty()).then_some(told));
        let differs = differs.or_else(|| {
            let runs = [PLAIN, SEEDS[1]].map(|keys| batch.run_counting(case, keys).1);
            (runs != [spent; 2]).then(|| format!("{runs:?} were spent and not {spent}"))
        });
        differs.map(|what| format!("{}: {what}", case.name))
    });
    let wrong: Vec<String> = wrong.into_iter().flatten().collect();
    assert_eq!(wrong, Vec::<String>::new());
}

/// A function that is left goes on relying on what its coroutine is given, also if that is the first thing of all that
/// anybody looks at: nobody has read by then what is known of the program.
#[test]
fn a_coroutine_that_is_left_before_anything_was_looked_at_goes_by_what_it_is_given() {
    let before = "\
Hold = {}
local function touch(n) return n end
local function wait(n)
  KEEP local x = touch(n)
  local got = coroutine.yield(x)
  return got
end
local function never(n) return n end
local own = coroutine.create(function()
  local sum = 0
  while true do
    local got = (#tostring(sum) < 9 and wait or never)(sum)
    sum = sum + (type(got) == 'table' and 100 or got)
  end
end)
";
    let rest = "\
print('r1', coroutine.resume(own))
print('r2', send(2))
local f = assert(loadstring('return GO --' .. tostring(1)))
Hold[2] = f
print('r3', f())
print('r4', send(4))
";
    let ways = [
        (
            "found",
            "Hold[1] = coroutine.running()",
            "local function send(x) return coroutine.resume(own, x) end\n",
            "coroutine.resume(Hold[1], {})",
        ),
        (
            "passed on",
            "Hold[1] = n",
            "function send(x) return coroutine.resume(own, x) end\n",
            "send({})",
        ),
    ];
    let programs = ways.map(|(name, keep, send, go)| Program {
        name: name.to_owned(),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "main.lua".to_owned(),
        text: format!("{before}{send}{rest}")
            .replace("KEEP", keep)
            .replace("GO", go)
            .into(),
    });
    let options = Options {
        open: true,
        fuel: true,
        exits_everywhere: true,
        ..Options::default()
    };
    let batch = Batch::build("changed_unread", &programs, &options);
    let every: Vec<String> = (1..=24).map(|every: u32| every.to_string()).collect();
    let settings: Vec<_> = every
        .iter()
        .map(|every| [("LUAGEE_AOT_LEAVE", every.as_str())])
        .collect();
    let settings: Vec<&[(&str, &str)]> = settings.iter().map(|setting| &setting[..]).collect();
    batch.check(&programs, Program::interpret, &settings);
}

/// What a program with a coroutine is compiled to, if it also loads code that may do anything with its globals.
fn compiled_beside_loaded_code(coroutine: &str) -> String {
    let program = Program {
        name: "waits".to_owned(),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "main.lua".to_owned(),
        text: format!("{coroutine}\nassert(loadstring('return 1 --' .. tostring(1)))()\n").into(),
    };
    program.translate(&Options::default()).expect("it compiles")
}

/// Only where loaded code may resume a coroutine is nothing known of what it is given.
#[test]
fn a_coroutine_that_loaded_code_cannot_get_at_is_compiled_for_what_the_program_passes() {
    let waits = |of: &str| {
        let code = compiled_beside_loaded_code(&format!(
            "{of} = coroutine.wrap(function(n) while true do n = n + coroutine.yield(n) end end)\n\
             print(task(1), task(2))"
        ));
        ["vm.part(", "vm.part_for_any("].map(|part| code.contains(part))
    };
    assert_eq!(waits("local task"), [true, false]);
    assert_eq!(waits("task"), [false, true]);
}

/// It may also where a coroutine that the program made is kept among values that loaded code put there.
#[test]
fn a_coroutine_of_the_program_among_values_of_loaded_code_is_compiled_for_whatever_that_passes() {
    let program = |keep: &str| {
        compiled_beside_loaded_code(&format!(
            "Kept = {{}}
             Kept[1] = assert(loadstring('return coroutine.create(print) --' .. tostring(2)))()
             local own = coroutine.create(function(n) while true do n = n + coroutine.yield(n) end end)
             {keep}
             print(coroutine.resume(own, 1), coroutine.resume(own, 2))"
        ))
    };
    let waits = |keep| program(keep).contains("vm.part_for_any(");
    assert_eq!(
        ["", "Kept[1] = own", "Kept[2] = own"].map(waits),
        [false, true, true]
    );
}

/// Where it may, what the program itself passes is still known: the functions that this leads to are compiled.
#[test]
fn what_the_program_passes_to_a_coroutine_that_loaded_code_can_get_at_is_known() {
    let task = "\
         task = coroutine.wrap(function(t) while true do print(tostring(t)) t = coroutine.yield() end end)\n\
         task(setmetatable({}, { __tostring = function() return 'begun' end }))\n\
         task(setmetatable({}, { __tostring = function() return 'resumed' end }))";
    let [code, without] = [task, ""].map(compiled_beside_loaded_code);
    assert!(code.contains("vm.part_for_any("));
    let uncalled = |code: &str| code.matches("uncalled").count();
    assert_eq!(uncalled(&code), uncalled(&without));
}

/// What the program's author says varies is a change nobody needs to be told of.
#[test]
fn a_change_of_what_varies_breaks_nothing() {
    let text = "\
speed, Config = 5, { debug = false, level = 1 }
function update(n) return n * speed end
local function step() if Config.debug then return 'debug' end return update(2) end
print(step(), Config.level)
local function run(text) return assert(loadstring(text .. ' --' .. tostring(1), '@mod.lua'))() end
run('speed = 7.5')
print(step())
run('function update(n) return -n end')
print(step())
run('Config.debug = 1')
print(step())
run('update = nil Config.debug = nil')
print(pcall(step))
run('Config.level = \"high\"')
print(Config.level)
";
    let program = Program {
        name: "varies".to_owned(),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "main.lua".to_owned(),
        text: text.as_bytes().to_vec(),
    };
    let programs = [program];
    let options = Options {
        varies: ["speed", "update", "Config.debug"]
            .map(str::to_owned)
            .to_vec(),
        ..Options::default()
    };
    let batch = Batch::build("changed_varies", &programs, &options);
    let (ended, told) = batch.run_saying(&programs[0], &[("LUAGEE_AOT_EXPLAIN", "1")]);
    assert_eq!(ended.printed, programs[0].interpret().printed);
    assert_eq!(
        told.lines().collect::<Vec<_>>(),
        [
            "luagee: field `level` was 1, set to \"high\" at mod.lua:1; 1 function now runs in the evaluator"
        ]
    );
}

/// Who calls what may be anybody's function takes whatever comes of it: it stays compiled when that function does not.
#[test]
fn a_function_that_breaks_leaves_those_compiled_that_call_anybodys_function() {
    let text = "\
Config = { level = 1 }
function read_level() return Config.level end
function call_any(f, ...) return f(...) end
function call_twice(f) return call_any(f), call_any(call_any, f) end
print(call_twice(read_level))
local function run(text) return assert(loadstring(text .. ' --' .. tostring(1), '@mod.lua'))() end
run('Config.level = \"high\"')
print(call_twice(read_level))
print(run('return call_twice(function() return Config.level .. 1 end)'))
print(pcall(call_twice, run('return function() return Config.level + 1 end')))
run('Config.level = nil')
print(call_twice(read_level))
";
    let program = Program {
        name: "tolerant".to_owned(),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "main.lua".to_owned(),
        text: text.as_bytes().to_vec(),
    };
    let programs = [program];
    let batch = Batch::build("changed_tolerant", &programs, &Options::default());
    batch.check(&programs, Program::interpret, &[PLAIN, SEEDS[0], STRESS]);
    let (_, told) = batch.run_saying(&programs[0], &[("LUAGEE_AOT_EXPLAIN", "1")]);
    assert_eq!(
        told.lines().collect::<Vec<_>>(),
        [
            "luagee: field `level` was 1, set to \"high\" at mod.lua:1; 1 function now runs in the evaluator"
        ]
    );
}

/// Whether a part of a split function asks whether the function must be left.
fn has_part_that_asks(code: &str) -> bool {
    let lines: Vec<&str> = code.lines().collect();
    lines.windows(2).any(|pair| {
        let name = pair[0]
            .strip_prefix("fn f")
            .and_then(|rest| rest.split('(').next());
        name.is_some_and(|name| name.contains('_')) && pair[1].starts_with("let mut epoch = ")
    })
}

/// The cases of one file.
fn cases_of(file: &str) -> Vec<Program> {
    let folder = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/changed"));
    split(&Program::read(&folder.join(file)))
}

/// Every case prints what it does on the interpreter and spends as much, wherever and however often it is left. What a
/// collection costs that the program asks for is each engine's own.
fn check_to_the_unit(name: &str, cases: &[Program], options: &Options) {
    let batch = Batch::build(name, cases, options);
    let settings = [
        PLAIN,
        SEEDS[1],
        STRESS,
        &[("LUAGEE_AOT_LEAVE", "1")],
        &[("LUAGEE_AOT_LEAVE", "2")],
    ];
    let wrong = support::each(cases, |case| {
        let (expected, spent) = case.interpret_counting();
        let counts = !support::source_observes_gc(&case.text);
        let differs = |setting: &&[(&str, &str)]| {
            let (ended, units) = batch.run_counting(case, setting);
            let what = expected.difference(&ended);
            let what = what.or_else(|| {
                (counts && units != spent).then(|| format!("{units} units were spent, not {spent}"))
            })?;
            Some(format!("{name}, {} {setting:?}: {what}", case.name))
        };
        settings.iter().filter_map(differs).collect::<Vec<_>>()
    });
    assert_eq!(wrong.concat(), Vec::<String>::new());
}

/// What was found when a function was last called through its value holds until something it goes by changes, and never
/// longer: its globals, its facts, and what it is given.
#[test]
fn functions_called_through_their_values_notice_what_changed_since_the_last_call() {
    let cases = cases_of("warmed.lua");
    for (name, trace) in [("changed_warmed", false), ("changed_warmed_traced", true)] {
        let options = Options {
            fuel: true,
            trace,
            ..Options::default()
        };
        // One result comes in a register, several on the stack.
        let code = cases[0].translate(&options).expect("compiles");
        assert!(code.contains("vm.quick_at(") && code.contains("vm.call_at("));
        check_to_the_unit(name, &cases, &options);
    }
}

/// The cases in which facts break one after another, with functions as long as they are and in many parts: every call
/// under way finds out in time, spends what the interpreter does, and those that go by none of it stay compiled.
#[test]
fn calls_under_way_notice_each_of_many_changes_in_whole_and_split_functions() {
    let cases = cases_of("marks.lua");
    for (name, longest) in [("changed_marks", None), ("changed_marks_split", Some(400))] {
        let options = Options {
            fuel: true,
            trace: true,
            longest,
            ..Options::default()
        };
        let asks_in_parts = cases
            .iter()
            .any(|case| has_part_that_asks(&case.translate(&options).expect("compiles")));
        assert_eq!(asks_in_parts, longest.is_some());
        check_to_the_unit(name, &cases, &options);
    }
}

/// A change of what a function does not go by costs it one look: it stays compiled, however often others change.
#[test]
fn a_loop_stays_compiled_while_facts_of_others_break_one_by_one() {
    let text = "\
local function run(text) return assert(loadstring(text .. ' --' .. tostring(1), '@mod.lua'))() end
first, second, own = 1, 1, 1
function reads_first() return first + 1 end
function reads_second() return second + 1 end
function loop(n, f)
  local sum = 0
  for i = 1, n do
    if i == 10 then run('first = true') end
    if i == 20 then run('second = true') end
    sum = sum + own + f(i)
  end
  return sum
end
for i = 1, 2 do reads_first() reads_second() end
print(loop(30, run('return function(x) return x end')))
run('own = true')
print(pcall(loop, 1, run('return function(x) return x end')))
";
    let program = Program {
        name: "others".to_owned(),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "main.lua".to_owned(),
        text: text.as_bytes().to_vec(),
    };
    let programs = [program];
    let batch = Batch::build("changed_others", &programs, &Options::default());
    let (ended, told) = batch.run_saying(&programs[0], &[("LUAGEE_AOT_EXPLAIN", "1")]);
    assert_eq!(programs[0].interpret().difference(&ended), None);
    assert_eq!(
        told.lines().collect::<Vec<_>>(),
        [
            "luagee: global `first` was 1, set to a boolean at mod.lua:1; 2 functions now run in the evaluator",
            "luagee: global `second` was 1, set to a boolean at mod.lua:1; 3 functions now run in the evaluator",
            "luagee: global `own` was 1, set to a boolean at mod.lua:1; 4 functions now run in the evaluator",
        ],
        "the loop is the last to go"
    );
}

/// Runs the cases of a file: each does what it does on the interpreter and spends as much, and nothing in it is told to
/// go on in the evaluator.
fn check_that_nothing_is_told(file: &str, least: usize) {
    let cases = cases();
    let batch = counting_fuel(&cases);
    let own: Vec<&Program> = cases
        .iter()
        .filter(|case| case.name.starts_with(&format!("{file}:")))
        .collect();
    assert!(own.len() >= least, "{} cases", own.len());
    let wrong = support::each(&own, |case| {
        let (expected, fuel) = case.interpret_counting();
        let settings = [("LUAGEE_AOT_EXPLAIN", "1")];
        let (ended, told) = batch.run_saying(case, &settings);
        let spent = batch.run_counting(case, PLAIN).1;
        let differs = expected.difference(&ended);
        let differs = differs.or_else(|| (!told.is_empty()).then_some(told));
        let differs =
            differs.or_else(|| (fuel != spent).then(|| format!("{spent} units, not {fuel}")));
        differs.map(|what| format!("{}: {what}", case.name))
    });
    let wrong: Vec<String> = wrong.into_iter().flatten().collect();
    assert_eq!(wrong, Vec::<String>::new());
}

/// A function the program calls once itself is no function that runs once if unknown code has its value: its later calls
/// would all run in the evaluator, which whoever asks is told of.
#[test]
fn a_function_that_was_given_away_runs_as_compiled_however_often_it_is_called() {
    check_that_nothing_is_told("escaping", 11);
}

/// What the program asks for and never sets is there for unknown code to set: that ends nothing that is compiled.
#[test]
fn what_the_program_asks_for_in_vain_may_be_set_and_all_stays_compiled() {
    check_that_nothing_is_told("unset", 13);
}

/// Whoever calls a function that takes any number of values gives it as many as there are.
#[test]
fn functions_that_get_another_number_of_values_than_from_the_program_stay_compiled() {
    check_that_nothing_is_told("given", 8);
}

/// How often compiled code calls what may be anybody's function.
fn calls_of_anybody(program: &Program) -> usize {
    let code = program.translate(&Options::default()).expect("compiles");
    let calls = [
        "vm.call_at(",
        "vm.quick_at(",
        "vm.call_any(",
        "vm.quick_any(",
    ];
    calls.iter().map(|call| code.matches(call).count()).sum()
}

/// A table that unknown code never gets is known to lack what the program never puts there, and code that asks for it is
/// left out. With the same table among the globals there is one more call of whatever others may put there.
#[test]
fn what_only_the_program_has_is_still_known_to_lack_a_field() {
    let program = |shares: &str| {
        Program {
        name: "private".to_owned(),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "main.lua".to_owned(),
        text: format!(
            "local hooks = {{ count = 0 }}\n{shares}\n\
             function think(n) if hooks.before then hooks.before(n) end hooks.count = hooks.count + n return hooks.count end\n\
             print(think(1))\n\
             assert(loadstring('print(think(2)) --' .. tostring(1)))()\n"
        )
        .into_bytes(),
    }
    };
    let [private, shared] = ["", "Hooks = hooks"].map(program);
    assert_eq!(calls_of_anybody(&shared), calls_of_anybody(&private) + 1);
}

/// Unknown code finds a function in a way nobody reckoned with: among the calls under way.
#[test]
fn a_function_that_was_to_run_once_and_is_called_again_is_told_of() {
    let text = "\
local function run(text, ...) return assert(loadstring(text .. ' --' .. tostring(1), '@mod.lua'))(...) end
local function setup(n)
  local made = { n }
  local again = run('return debug.getinfo(2, \"f\").func')
  return made[1], again
end
local first, again = setup(1)
print(first, (again(2)), (again(3)), run('return 4'))
";
    let programs = [Program {
        name: "again".to_owned(),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "main.lua".to_owned(),
        text: text.as_bytes().to_vec(),
    }];
    let batch = Batch::build("changed_again", &programs, &Options::default());
    let (ended, told) = batch.run_saying(&programs[0], &[("LUAGEE_AOT_EXPLAIN", "1")]);
    assert_eq!(programs[0].interpret().difference(&ended), None);
    assert_eq!(
        told.lines().collect::<Vec<_>>(),
        [
            "luagee: a function of main.lua:2 was compiled to run once and is called again; from now on it runs in the evaluator"
        ]
    );
}

/// The code of a module is compiled for the one time it runs. Where that has globals of its own the evaluator runs it,
/// but nothing runs again.
#[test]
fn a_module_that_runs_for_the_first_time_is_not_told_of_as_one_that_runs_again() {
    let first = "run('setfenv(0, setmetatable({}, { __index = _G }))')\nprint(area())";
    let again = "print(area())\nrun('package.loaded[\"modules.shapes\"] = nil')\nprint(area())";
    let programs = [("first", first), ("again", again)].map(|(name, text)| Program {
        name: name.to_owned(),
        folder: Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/host/scripts"),
        chunk: "main.lua".to_owned(),
        text: format!(
            "local function area() return require('modules.shapes').area(3, 4) end\n\
             local function run(text) return assert(loadstring(text .. ' --' .. tostring(1)))() end\n\
             {text}\n"
        )
        .into_bytes(),
    });
    let batch = Batch::build("changed_first", &programs, &Options::default());
    let told = programs.each_ref().map(|program| {
        let (ended, told) = batch.run_saying(program, &[("LUAGEE_AOT_EXPLAIN", "1")]);
        assert_eq!(program.interpret().difference(&ended), None);
        let lines = told.lines();
        lines
            .filter(|line| line.contains("compiled to run once"))
            .count()
    });
    assert_eq!(told, [0, 1]);
}

const ADVERSARIAL_TOLERANT_LUA: &str = "\
Cfg = { level = 1 }
Other = { tag = 10 }
function victim(x) return Cfg.level + (x or 0) end
function mutate_other(x)
  local v = Cfg.level
  if type(v) ~= 'number' then Other.tag = 'mutated' end
  return v, x
end
function tolerant_call(f, ...) return f(...) end
function tolerant_pcall(f, ...) return pcall(f, ...) end
function tolerant_xpcall(f, h) return xpcall(f, h) end
function tolerant_sort(t, cmp) table.sort(t, cmp) return t[1], t[#t] end
function tolerant_gsub(s, repl) return (s:gsub('%a', repl)) end
function tolerant_resume(co, x) return coroutine.resume(co, x) end
function tolerant_then_read_other(f)
  local r = f(1)
  return r, Other.tag + 1
end
function mixed_caller(f)
  local a = f(2)
  local b = victim(3)
  return a, b
end
local callable = setmetatable({}, { __call = function(_, x) return Cfg.level + x end })
local function coro_body(x)
  local a = Cfg.level
  local y = coroutine.yield(a + x)
  return Cfg.level, y
end
local function cmp_fn(a, b) return (a + Cfg.level) < (b + Cfg.level) end
local function repl_fn(c) return c .. tostring(Cfg.level) end
local function run(code, ...) return assert(loadstring(code .. ' --' .. tostring(1), '@adv.lua'))(...) end

-- Warm compiled paths with both known and strange callables.
local strange = run('return function(x) return x or 0 end')
local strange_cmp = run('return function(a, b) return a < b end')
local strange_repl = run('return function(c) return c end')
local strange_co = coroutine.create(run('return function(x) return coroutine.yield(x) end'))
print('warm', tolerant_call(victim, 5), tolerant_call(strange, 5), tolerant_call(callable, 5))
print('warm_p', tolerant_pcall(victim, 1), tolerant_pcall(strange, 1))
print('warm_x', tolerant_xpcall(function() return victim(1) end, strange), tolerant_xpcall(strange, strange))
print('warm_s', tolerant_sort({ 3, 1, 2 }, cmp_fn), tolerant_sort({ 3, 1, 2 }, strange_cmp))
print('warm_g', tolerant_gsub('ab', repl_fn), tolerant_gsub('ab', strange_repl))
local co1 = coroutine.create(coro_body)
print('warm_c', tolerant_resume(co1, 4), tolerant_resume(strange_co, 4))
print('warm_m', mixed_caller(strange), tolerant_then_read_other(mutate_other))

-- Break Cfg.level: victim/cmp/repl/coro/callable/mixed_caller deopt; tolerant dispatchers stay compiled.
run('Cfg.level = \"high\"')
print('brk_p', tolerant_pcall(victim, 1))
print('brk_call', pcall(tolerant_call, callable, 5))
print('brk_x', tolerant_xpcall(victim, run('return function(e) return \"h:\" .. tostring(e) end')))
print('brk_s', pcall(tolerant_sort, { 3, 1, 2 }, cmp_fn))
print('brk_g', tolerant_gsub('ab', repl_fn))
print('brk_c', tolerant_resume(co1, 9))
print('brk_mix', pcall(mixed_caller, strange))
-- Evaluated callee behind tolerant call mutates Other.tag -> reliant caller MUST exit immediately after call!
print('brk_other', pcall(tolerant_then_read_other, mutate_other))
-- setfenv on callee behind tolerant call edge.
run('setfenv(victim, setmetatable({ Cfg = { level = 100 } }, { __index = _G }))')
print('brk_env', tolerant_call(victim, 7))
";

/// Adversarial deopt scenarios behind tolerant call edges: direct dynamic calls, pcall/xpcall,
/// `__call` metamethods, `table.sort`, `string.gsub`, coroutines, `setfenv`, reliant-after-call
/// exits, and mixed direct+tolerant callers all preserve exact results, errors, and fuel parity.
#[test]
fn adversarial_deopt_behind_tolerant_call_edges_preserves_soundness_and_fuel() {
    let program = Program {
        name: "tolerant_adversarial".to_owned(),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "main.lua".to_owned(),
        text: ADVERSARIAL_TOLERANT_LUA.as_bytes().to_vec(),
    };
    let programs = [program];
    let options = Options {
        fuel: true,
        ..Options::default()
    };
    let batch = Batch::build("changed_tolerant_adversarial", &programs, &options);
    let (expected, expected_fuel) = programs[0].interpret_counting();
    assert_eq!(expected.error, None);
    for settings in [PLAIN, SEEDS[0], SEEDS[1], STRESS] {
        let (ended, spent) = batch.run_counting(&programs[0], settings);
        assert_eq!(expected.difference(&ended), None);
        assert_eq!(spent, expected_fuel, "fuel drift under {settings:?}");
    }
    let (_, told) = batch.run_saying(&programs[0], &[("LUAGEE_AOT_EXPLAIN", "1")]);
    let lines: Vec<&str> = told.lines().collect();
    assert!(
        lines.len() >= 2 && lines[0].contains("field `level`"),
        "expected level break explanation, got: {lines:?}"
    );
    assert!(
        lines.iter().any(|line| line.contains("field `tag`")),
        "expected Other.tag break when evaluated callee mutated it, got: {lines:?}"
    );
}

/// A module that is not there when a program is built counts as absent, unless the author says that it may come.
#[test]
fn a_module_that_varies_may_turn_up_and_breaks_nothing() {
    let text = "\
local function fast() local ok, m = pcall(require, 'extra.fast') return ok and m.name or 'without' end
print(fast())
assert(loadstring('package.preload[\"extra.fast\"] = function() return { name = 5 } end --' .. tostring(1)))()
print(fast())
";
    let programs = [Program {
        name: "varying module".to_owned(),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "main.lua".to_owned(),
        text: text.as_bytes().to_vec(),
    }];
    let told = |group: &str, varies: &[&str]| {
        let options = Options {
            varies: varies.iter().map(|name| (*name).to_owned()).collect(),
            ..Options::default()
        };
        let batch = Batch::build(group, &programs, &options);
        let (ended, told) = batch.run_saying(&programs[0], &[("LUAGEE_AOT_EXPLAIN", "1")]);
        assert_eq!(ended.printed, programs[0].interpret().printed);
        told.lines().count()
    };
    assert_eq!(
        told("changed_module_absent", &[]),
        2,
        "it is there, and is loaded"
    );
    let varies = ["package.loaded.extra.fast"];
    assert_eq!(told("changed_module_varies", &varies), 0);
}

/// Open-mode tables and globals keep direct slots while preserving exact interpreter `pairs`/`next`,
/// `table.clone`, and `string.buffer.encode` order, tombstone semantics, and invalid-key errors when
/// inspected by loaded code.
#[test]
fn open_mode_slotted_tables_and_globals_preserve_exact_iteration_order() {
    let text = "\
local function run(code, ...) return assert(loadstring(code .. ' --' .. tostring(1)))(...) end
local inspect = [[
  local tag, t = ...
  local function dump(x)
    local out = {}
    for k, v in pairs(x) do
      out[#out + 1] = tostring(k) .. '=' .. tostring(v)
    end
    return table.concat(out, ' ')
  end
  local buf = require('string.buffer')
  local clone = require('table.clone')
  local cloned = clone(t)
  local decoded = buf.decode(buf.encode(t))
  print(tag, dump(t), '|', dump(cloned), '|', dump(decoded))
]]

-- 1. Canonical constructor order (never listed by compiled code -> slotted!).
local canon = { a = 1, b = 2, c = 3 }
canon.b = 20
run(inspect, 'canon', canon)

-- 2. Branch-dependent slot write order.
local function build(flip)
  local t = {}
  if false then t.b = 0 end
  if flip then
    t.c = 3; t.b = 2; t.a = 1
  else
    t.a = 1; t.b = 2; t.c = 3
  end
  return t
end
run(inspect, 'branch_f', build(false))
run(inspect, 'branch_t', build(true))

-- 3. Tombstone reuse before rehash vs move-to-end after rehash.
local d1 = { a = 1, b = 2, c = 3 }
d1.a = nil
d1.d = 4
d1.a = 5
run(inspect, 'reuse', d1)

local d2 = { a = 1, b = 2 }
d2.a = nil
d2.c = 3; d2.d = 4; d2.e = 5
d2.a = 9
run(inspect, 'rehash', d2)

-- 4. Interleaved array, slotted string, and non-string hash keys.
local m = { 10, 20, a = 1 }
m[1.5] = 2
m.b = 3
m[true] = 4
m.c = 5
run(inspect, 'mixed', m)

-- 5. Never-inserted field vs deleted tombstone in next().
local g = { a = 1 }
if false then g.ghost = 1 end
g.gone = 2
g.gone = nil
g.b = 3
run([[
  local g = ...
  local ok_ghost = pcall(next, g, 'ghost')
  local ok_gone, nk, nv = pcall(next, g, 'gone')
  print('next_check', ok_ghost, ok_gone, nk, nv)
]], g)

-- 6. Static globals in _G: stdlib order, new globals, delete + re-assign, no duplicates.
g_first = 100
g_second = 200
g_first = nil
g_third = 300
g_first = 101
run([[
  local out, seen = {}, {}
  for k, v in pairs(_G) do
    assert(not seen[k], 'duplicate global key: ' .. tostring(k))
    seen[k] = true
    if type(k) == 'string' and k:sub(1, 2) == 'g_' then
      out[#out + 1] = k .. '=' .. tostring(v)
    end
  end
  print('globals', table.concat(out, ' '))
]])
";
    let program = Program {
        name: "slotted_open_order".to_owned(),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "slotted_open_order.lua".to_owned(),
        text: text.as_bytes().to_vec(),
    };
    let options = Options {
        open: true,
        ..Options::default()
    };
    let compiled = luagee_aot::compile::compile(
        &luagee_aot::compile::Source {
            name: format!("@{}", program.chunk).into_bytes(),
            text: program.text.clone(),
        },
        &mut luagee_aot::compile::Folders::default(),
        &options,
    )
    .expect("compiles open-mode slotted program");
    assert!(
        compiled.text.contains(".set_prefix(") && compiled.text.contains("vm.set_slot("),
        "open-mode slotted program must emit direct slot accesses"
    );
    assert!(
        compiled.text.contains("vm.set_global("),
        "open-mode globals must keep static slots"
    );
    let batch = Batch::build(
        "changed_slotted_open",
        std::slice::from_ref(&program),
        &options,
    );
    let (ended, told) = batch.run_saying(&program, &[("LUAGEE_AOT_EXPLAIN", "1")]);
    assert_eq!(ended.error, None, "{:?}", ended.error);
    assert_eq!(ended.printed, program.interpret().printed);
    assert_eq!(told, "", "open-mode slotted inspection broke an assumption");
}

#[test]
fn hot_option_rejects_missing_functions_and_closed_programs() {
    use std::collections::BTreeSet;

    use luagee_aot::compile::{Entry, Folders, Host, Source, compile, compile_hosted};

    let closed_source = Source {
        name: b"@closed.lua".to_vec(),
        text: b"local function hot_fn(x) return x + 1 end\nprint(hot_fn(41))\n".to_vec(),
    };
    let open_source = Source {
        name: b"@open.lua".to_vec(),
        text: b"local function hot_fn(x) return x + 1 end\n\
                local function cold_fn(x) return hot_fn(x) * 2 end\n\
                local f = assert(loadstring('return 1 --' .. tostring(1)))\n\
                print(cold_fn(20), f())\n"
            .to_vec(),
    };

    // 1. Explicit closed mode rejects `Options::hot` (even with an empty set).
    let closed_explicit = Options {
        closed: true,
        hot: Some(BTreeSet::new()),
        ..Options::default()
    };
    let err = compile(&closed_source, &mut Folders::default(), &closed_explicit)
        .expect_err("explicit closed mode must reject hot list");
    assert!(
        err.iter()
            .any(|e| e.message.contains("open") && e.message.contains("hot")),
        "expected clear error about open mode, got: {err:?}"
    );

    // 2. Implicitly closed program (no dynamic loads, `open: false`) also rejects `Options::hot`.
    let closed_implicit = Options {
        hot: Some(BTreeSet::from([("closed.lua".to_owned(), 1)])),
        ..Options::default()
    };
    let err = compile(&closed_source, &mut Folders::default(), &closed_implicit)
        .expect_err("closed program without open:true must reject hot list");
    assert!(
        err.iter()
            .any(|e| e.message.contains("open") && e.message.contains("hot")),
        "expected clear error about open mode, got: {err:?}"
    );

    // 3. Hosted closed program (`loads_more: false`, `open: false`) rejects `Options::hot`.
    let hosted_entry = Entry {
        source: closed_source.clone(),
        own_globals: false,
    };
    let err = compile_hosted(
        &Host::default(),
        None,
        std::slice::from_ref(&hosted_entry),
        &mut Folders::default(),
        &closed_implicit,
    )
    .expect_err("closed hosted build must reject hot list");
    assert!(
        err.iter()
            .any(|e| e.message.contains("open") && e.message.contains("hot")),
        "expected clear error about open mode, got: {err:?}"
    );

    // 4. An entry naming no function (wrong line or wrong source) is rejected with its source:line.
    let missing_opts = Options {
        open: true,
        hot: Some(BTreeSet::from([
            ("open.lua".to_owned(), 1),
            ("open.lua".to_owned(), 99),
            ("nonexistent.lua".to_owned(), 3),
        ])),
        ..Options::default()
    };
    let err = compile(&open_source, &mut Folders::default(), &missing_opts)
        .expect_err("hot entry naming no function must be rejected");
    assert_eq!(err.len(), 2, "expected 2 missing entries, got: {err:?}");
    assert_eq!(err[0].file, "nonexistent.lua");
    assert_eq!(err[0].line, 3);
    assert_eq!(err[1].file, "open.lua");
    assert_eq!(err[1].line, 99);

    // 5. Valid hot list on an open program compiles the hot function and evaluates the cold one.
    let valid_opts = Options {
        open: true,
        hot: Some(BTreeSet::from([("open.lua".to_owned(), 1)])),
        ..Options::default()
    };
    let compiled =
        compile(&open_source, &mut Folders::default(), &valid_opts).expect("valid selective build");
    assert!(compiled.open);
    assert!(
        compiled.text.contains("evaluated, spill"),
        "cold function must dispatch through `evaluated`"
    );
    assert!(
        compiled.text.contains("/// open.lua:1\n"),
        "hot function must still be compiled to Rust"
    );
    assert!(
        !compiled.text.contains("/// open.lua:2\n"),
        "cold function must not emit compiled Rust body"
    );
}

#[test]
fn selective_half_compilation_matches_interpreter_on_changed_cases() {
    let cases = cases();
    let options = Options {
        fuel: true,
        open: true,
        ..Options::default()
    };
    let settings: [&[(&str, &str)]; 6] = [
        PLAIN,
        SEEDS[0],
        SEEDS[1],
        STRESS,
        &[("LUAGEE_AOT_LEAVE", "1")],
        &[("LUAGEE_AOT_LEAVE", "2")],
    ];
    support::check_half_modes("changed", &cases, &options, &settings);
}

#[test]
fn selective_half_compilation_preserves_traces_coroutines_weak_tables_and_error_levels() {
    let cases = [
        (
            "coro_trace_isolation",
            "\
local function run(text, ...) return assert(loadstring(text .. ' --' .. tostring(1)))(...) end
local function body() coroutine.yield(1) end
local function inner() return coroutine.resume(coroutine.create(body)) end
function outer() local _, v = inner() return v end
for i = 1, 3 do outer() end
run(\"print(debug.traceback('a'))\")
",
        ),
        (
            "evaluated_tail_weak_release",
            "\
local function run(text, ...) return assert(loadstring(text .. ' --' .. tostring(1)))(...) end
local meta = {}
local function make(n) return setmetatable({ f = function() return n end, { n } }, meta) end
held = make(10)
local other = make(20)
local function call() return held.f() end
print(call(), other.f())
run(\"getmetatable(held).__mode = 'v' collectgarbage() collectgarbage()\")
print(pcall(call))
",
        ),
        (
            "coro_levels_after_deopt",
            "\
local function run(text, ...) return assert(loadstring(text .. ' --' .. tostring(1)))(...) end
state = 1
function callback() return 0 end
function levels() run(\"local lines = {} for level = 2, 9 do local i = debug.getinfo(level, 'S') if not i then break end lines[#lines + 1] = i.linedefined end print(table.concat(lines, ' '))\") end
local function body() callback() coroutine.yield(1) end
local function inner() return coroutine.resume(coroutine.create(body)) end
function outer()
  local _, v = inner()
  if state == 1 then return v end
  levels()
  return v
end
print(outer())
run([[
  callback = function() state = 2 return 0 end
  local function own() local v = outer() return v end
  print(own())
]])
",
        ),
        (
            "coro_step_lines",
            "\
local function run(text, ...) return assert(loadstring(text .. ' --' .. tostring(1)))(...) end
function step(n) return n end
local co = coroutine.wrap(function() local s = 0 while true do s = s + step(1) coroutine.yield(s) end end)
print(co(), co())
run(\"function step(n) local lines = {} for level = 1, 3 do local i = debug.getinfo(level, 'l') lines[#lines + 1] = i and i.currentline or '-' end print(table.concat(lines, ' ')) return n * 100 end\")
print(co(), co())
",
        ),
        (
            "protected_error_levels",
            "\
local function at(level) local _, m = pcall(error, '@', level) return m end
local function outer(level) local m = at(level) return m end
for level = 0, 6 do print(level, at(level), (outer(level))) end
local function by_x(level) return select(2, xpcall(function() error('x', level) end, function(m) return m end)) end
for level = 0, 4 do print('x', level, by_x(level)) end
local raise = error
local function alias(level) local ok, m = pcall(raise, 'a', level) return m end
print(alias(2), alias(3))
print(select(2, pcall(pcall, error, 'p', 2)), select(3, pcall(pcall, error, 'p', 3)))
local co = coroutine.wrap(function() return (at(2)), (at(3)), (at(4)) end)
print(co())
print(select(2, pcall(error, { 1 }, 2)) ~= nil, select(2, pcall(error, nil, 2)), select(2, pcall(error, 5, 2)))
",
        ),
        ("tolerant_adversarial_half", ADVERSARIAL_TOLERANT_LUA),
    ];
    let programs: Vec<Program> = cases
        .iter()
        .map(|(name, text)| Program {
            name: (*name).to_owned(),
            folder: env!("CARGO_MANIFEST_DIR").into(),
            chunk: format!("{name}.lua"),
            text: text.as_bytes().to_vec(),
        })
        .collect();
    let options = Options {
        fuel: true,
        open: true,
        ..Options::default()
    };
    support::check_half_modes(
        "changed_selective_regressions",
        &programs,
        &options,
        &[PLAIN, SEEDS[1], STRESS],
    );
}
