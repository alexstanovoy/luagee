//! How a table is stored shows nowhere: not the room its storage has, nor what a dead table left behind, nor when a
//! collection ran. Random programs make tables in every way, fill them, let items go in behind and out in front, take
//! names away and give them again, and list what is there, with garbage in between. None of them asks for a collection.

#[allow(dead_code, reason = "each test uses a part of it")]
mod support;

use std::path::Path;

use luagee::GcStress;
use luagee_aot::compile::emit::Options;
use support::{Batch, Dice, INTERP_SEEDS, PLAIN, Program, STRESS, each, source_observes_gc};

const PROGRAMS: u64 = 64;

const START: &str = "
local clone, new, clear = require('table.clone'), require('table.new'), require('table.clear')
local nkeys, isempty, isarray = require('table.nkeys'), require('table.isempty'), require('table.isarray')
local objects, known = {}, {}
for i = 1, 6 do
  objects[i] = {}
  known[objects[i]] = 'object' .. i
end
local function name(i) return 'a name made while the program runs: ' .. i end
local function shown(x)
  return (known[x] or type(x) == 'table' and 'table' or tostring(x):gsub('^a name made .*: ', '#'))
end
local function list(t)
  local all = {}
  for k, v in pairs(t) do all[#all + 1] = shown(k) .. '=' .. shown(v) end
  return #all .. ' { ' .. table.concat(all, ', ') .. ' }'
end
local function tell(...)
  local all = {}
  for i = 1, select('#', ...) do all[i] = shown((select(i, ...))) end
  print(table.concat(all, ' '))
end
local function garbage(count, size)
  local last
  for _ = 1, count do
    last = {}
    for k = 1, size do last[k], last[name(k)] = k, k end
  end
  return last
end
local function pack(...) return { ... } end
local function slide(t, count, width)
  for i = #t + 1, #t + count do
    t[i] = i
    t[i - width] = nil
  end
end
";

/// Code with places to fill in: `T` a table, `K` a key, `V` a value and `N` a number of things.
const MADE: &[&str] = &[
    "{}",
    "{}",
    "{}",
    "{ V, V, V }",
    "{ V, V, V, V, V }",
    "{ V, nil, V }",
    "{ V, V, x = V, y = V, z = nil }",
    "{ x = V, [K] = V, [K] = V, V, [K] = V }",
    "{ V, unpack({ 1, 2, 3, 4, 5, 6, 7, 8, 9, 10 }) }",
    "new(N, 0)",
    "new(0, N)",
    "new(N, N)",
    "pack(V, V, V, V, V)",
    "clone(T)",
    "clone({ 1, 2, 3, 4, 5, 6, 7, x = V })",
];
const KEYS: &[&str] = &[
    "name(N)",
    "name(N)",
    "name(N)",
    "name(i)",
    "'x'",
    "'y'",
    "N",
    "N",
    "-N",
    "N / 2",
    "N > 9",
    "objects[N % 6 + 1]",
    "objects[i % 6 + 1]",
    "T",
    "2 ^ 53",
];
const VALUES: &[&str] = &[
    "i",
    "N",
    "-N",
    "true",
    "false",
    "name(N)",
    "'text'",
    "objects[N % 6 + 1]",
    "{}",
];
const NUMBERS: &[&str] = &[
    "1", "2", "3", "4", "5", "7", "9", "12", "16", "17", "20", "33", "40", "70",
];
const STEPS: &[&str] = &[
    "T[K] = V",
    "T[K] = V",
    "T[K] = V",
    "T[K] = nil",
    "T[K] = nil",
    "T[K] = nil T[K] = V",
    "for n = 1, N do T[n] = n end",
    "for n = #T + 1, N do T[n] = n * i end",
    "for n = N, 1, -1 do T[n] = nil end",
    "for n = 1, N do T[n] = nil end",
    "for n = 1, N do T[name(n)] = V end",
    "for n = 1, N do T[name(n)] = nil end",
    "for n = 1, N do T[name(n)] = n % 3 == 0 and n or nil end",
    "for n = 1, N do T[{}] = n end",
    "for n = 1, N do local object = {} T[object] = n T[object] = nil end",
    "slide(T, N, N)",
    "slide(T, N, 4)",
    "slide(T, N, 5)",
    "table.insert(T, V)",
    "table.insert(T, V)",
    "table.insert(T, math.min(#T + 1, N), V)",
    "if #T > 2 then tell('removed', table.remove(T, 2), table.remove(T)) end",
    "table.move(T, 1, #T, N % 4 + 1, T)",
    "clear(T)",
    "for k in pairs(T) do if type(k) == 'string' then T[k] = nil end end",
    "for k, v in pairs(T) do if type(v) == 'number' then T[k] = nil end end",
    "for k, v in pairs(T) do if type(v) ~= 'number' then T[k] = i end end",
    "for k in pairs(T) do T[k] = nil end",
    "garbage(N, 5)",
    "garbage(N, 20)",
    "garbage(3, N)",
    "tell('list', list(T))",
    "tell('list', list(T))",
    "tell('size', #T, nkeys(T), isempty(T), isarray(T), table.maxn(T))",
    "tell('next', next(T))",
    "tell('after', pcall(next, T, K))",
    "do local copy = clone(T) copy[name(3)] = nil copy[K] = V copy[name(3)] = 'again' tell('copy', list(copy)) end",
];

struct Writer(Dice);

impl Writer {
    /// Fills in the places of some code; only what goes into a table has places of its own.
    fn fill(&mut self, code: &str) -> String {
        let single = |c: Option<char>| c.is_none_or(|c| !c.is_alphanumeric() && c != '_');
        let (mut filled, mut before) = (String::new(), None);
        for (at, c) in code.char_indices() {
            let alone = single(before) && single(code[at + 1..].chars().next());
            before = Some(c);
            let list = match c {
                'T' if alone => &["t", "t", "u", "w"],
                'K' if alone => KEYS,
                'V' if alone => VALUES,
                'N' if alone => NUMBERS,
                _ => {
                    filled.push(c);
                    continue;
                }
            };
            let part = self.0.pick(list);
            filled.push_str(&self.fill(part));
        }
        filled
    }

    fn program(&mut self) -> String {
        let mut text = START.to_owned();
        for f in 1..=4 {
            text.push_str(&format!("local function f{f}()\n  local i = 0\n"));
            for (table, known) in [("t", "{}"), ("u", "t"), ("w", "u")] {
                let made = self.0.pick(MADE).replace('T', known);
                let made = self.fill(&made).replace(" t]", " 1]");
                text.push_str(&format!("  local {table} = {made}\n"));
            }
            text.push_str(&format!("  for i = 1, {} do\n", self.0.roll(4) + 1));
            for _ in 0..self.0.roll(20) + 6 {
                let step = self.0.pick(STEPS);
                text.push_str(&format!("    {}\n", self.fill(step)));
            }
            text.push_str(
                "  end\n  for _, t in ipairs({ t, u, w }) do tell(#t, list(t)) end\nend\n",
            );
            text.push_str(&format!("tell('f{f}', pcall(f{f}))\n"));
        }
        text
    }
}

fn programs() -> Vec<Program> {
    let program = |seed: u64| Program {
        name: format!("storage {seed}"),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "storage.lua".to_owned(),
        text: Writer(Dice::new(seed)).program().into_bytes(),
    };
    Dice::seeds(PROGRAMS).map(program).collect()
}

#[test]
fn programs_print_the_same_whenever_the_interpreter_collects() {
    let differences = each(&programs(), |program| {
        assert!(!source_observes_gc(&program.text), "{}", program.name);
        let run = |stress| {
            program
                .interpret_counting_with_stress(INTERP_SEEDS[0], stress)
                .0
        };
        let expected = run(GcStress::Off);
        let differs = |stress| {
            let what = expected.difference(&run(stress))?;
            Some(format!("{} {stress:?}: {what}", program.name))
        };
        let modes = [GcStress::Incremental, GcStress::Full];
        modes.into_iter().filter_map(differs).collect::<Vec<_>>()
    });
    assert_eq!(differences.concat(), Vec::<String>::new());
}

#[test]
fn compiled_programs_print_the_same_whenever_they_collect() {
    let programs = programs();
    let batch = Batch::build("storage", &programs, &Options::default());
    batch.check(&programs, Program::interpret, &[PLAIN, STRESS]);
}

/// A loop that the evaluator goes on with finds its place by the key it is at, which may be removed and forgotten by then.
#[test]
fn programs_left_everywhere_print_the_same_whenever_they_collect() {
    let mut programs = programs();
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/programs");
    programs.push(Program::read(&folder.join("loops_whose_keys_die.lua")));
    let options = Options {
        open: true,
        exits_everywhere: true,
        ..Options::default()
    };
    let batch = Batch::build("storage_left", &programs, &options);
    let settings: [&[(&str, &str)]; 3] = [
        &[("LUAGEE_AOT_LEAVE", "1")],
        &[("LUAGEE_AOT_LEAVE", "1"), STRESS[0]],
        &[("LUAGEE_AOT_LEAVE", "3"), STRESS[0]],
    ];
    batch.check(&programs, Program::interpret, &settings);
}

/// The same as sources that show only when a program runs.
#[test]
fn programs_loaded_at_run_time_print_the_same_whenever_they_collect() {
    Batch::launcher(false).check(&programs(), Program::interpret, &[PLAIN, STRESS]);
}

/// Where a queue moves decides what the next store costs.
#[test]
fn compiled_programs_spend_what_the_interpreter_does() {
    let programs = programs();
    let options = Options {
        fuel: true,
        ..Options::default()
    };
    let batch = Batch::build("storage_fuel", &programs, &options);
    let differences = each(&programs, |program| {
        let (expected, budget) = program.interpret_counting();
        let (ended, spent) = batch.run_counting(program, PLAIN);
        let what = expected.difference(&ended);
        let what = what.or_else(|| {
            (spent != budget).then(|| format!("{spent} units were spent, and not {budget}"))
        })?;
        Some(format!("{}: {what}", program.name))
    });
    let differences: Vec<String> = differences.into_iter().flatten().collect();
    assert_eq!(differences, Vec::<String>::new());
}
