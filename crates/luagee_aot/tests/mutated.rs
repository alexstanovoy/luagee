//! Random programs, and loaded code that stores random values in random places of theirs while their functions are under
//! way: in the middle of an expression, a loop, a comparator, a metamethod or a coroutine. Whatever compiled code counts
//! on, it must notice, wherever it is.

#[allow(dead_code, reason = "each test uses a part of it")]
mod support;

use luagee_aot::compile::emit::Options;
use support::{Batch, Dice, PLAIN, Program, SEEDS, STRESS, each};

const PROGRAMS: u64 = 96;

/// The places: globals, records of one shape, lists, an object with methods, a variable two functions share. `change` runs
/// the next of the texts that follow, which the compiler knows nothing of. How a call ends is printed without addresses,
/// and how often things happened only if nothing called itself without end: how deep that goes differs.
const START: &str = "
local function kind(x)
  local t = type(x)
  return (t == 'table' or t == 'function' or t == 'userdata' or t == 'thread') and t or tostring(x)
end
-- A change can have functions call each other for ever: how deep that goes is each side's own matter.
local calls = 0
local function show(name, f, ...)
  calls = 0
  local results = { pcall(f, ...) }
  print(kind(name), kind(results[1]), kind(results[2]), kind(results[3]))
end
local at = 0
function change()
  at = at + 1
  local text = texts[at]
  if text then assert(loadstring(text .. ' --' .. at, '@changed'))() end
  return 0
end
count, name, part, on, level = 1, 'two', 2.5, true, 3
local function point(x, y) return { x = x, y = y } end
p, q, list, names = point(1, 2), point(3, 4), { 1, 2, 3 }, { 'a', 'b' }
Class = {}
Class.__index = Class
function Class.new(v) return setmetatable({ value = v }, Class) end
function Class:get() return self.value end
function Class:add(n) self.value = self.value + n return self end
Class.__add = function(a, b) change() return Class.new(a.value + b.value) end
Class.__lt = function(a, b) return a.value < b.value end
object = Class.new(5)
local hidden = 10
function bump(n) hidden = hidden + n return hidden end
function peek() return hidden end
";

/// Code with places to fill in: `E` a value the program computes, `V` one of any kind, `F` a function of the program.
const COMPUTED: &[&str] = &[
    "count",
    "count + 1",
    "part * 2",
    "count % 5",
    "p.x",
    "p.x + q.y",
    "q.y",
    "list[i % 3 + 1]",
    "#list",
    "#names",
    "#name",
    "names[1]",
    "name .. i",
    "object:get()",
    "object:add(1):get()",
    "(object + object).value",
    "bump(1)",
    "peek()",
    "math.floor(part)",
    "math.max(count, i)",
    "name:upper()",
    "('x'):rep(level)",
    "Class.new(i):get()",
    "(on and 1 or 2)",
    "level",
    "F(i)",
    "select('#', unpack(list))",
    "change()",
    "change()",
    "(i == 2 and change() or i)",
];
const STEPS: &[&str] = &[
    "seen[#seen + 1] = E",
    "seen[#seen + 1] = E",
    "seen[#seen + 1] = E",
    "total = total + E",
    "total = total + E * E",
    "local a, b = E, E seen[#seen + 1] = a if b then total = total + 1 end",
    "count = count + 1",
    "part = part * 1.5",
    "name = name .. 'c'",
    "p.x = p.x + 1",
    "q = point(E, E)",
    "list[#list + 1] = i",
    "list[1] = E",
    "names[2] = names[2] .. 'd'",
    "object.value = i",
    "on = not on",
    "change()",
    "change()",
    "change() total = total + count + p.x",
    "if E == E then change() else total = total - 1 end",
    "for k = 1, level do if k > 5 then break end total = total + k * count change() end",
    "for k, v in ipairs(list) do total = total + v if k == 2 then change() end end",
    "for k, v in pairs(p) do seen[#seen + 1] = k .. ':' .. kind(v) end",
    "pcall(function() total = total + E change() total = total + E end)",
    "table.sort(list, function(a, b) if #seen % 3 == 0 then change() end return a < b end)",
    "seen[#seen + 1] = name:gsub('%w', function(c) if c == 'w' then change() end return c .. level end)",
    "for v in coroutine.wrap(function() for k = 1, 3 do coroutine.yield(count + k) end end) do total = total + v change() end",
    "local co = coroutine.create(function(n) change() return n + coroutine.yield(E) end) seen[#seen + 1] = select(2, coroutine.resume(co, 1)) change() seen[#seen + 1] = select(2, coroutine.resume(co, 2))",
    "local get = function() return count, hidden end hidden = hidden + 1 change() seen[#seen + 1] = get()",
    "if i > 9 then return E end",
    "return E, total",
];
const CHANGES: &[&str] = &[
    "count = V",
    "count = V",
    "name = V",
    "part = V",
    "on = V",
    "level = V",
    "p.x = V",
    "p.x = V",
    "q.y = V",
    "p.z = V",
    "p = V",
    "p = q",
    "q = { y = V, x = V }",
    "list[2] = V",
    "list[#list + 1] = V",
    "list[V or 1] = 1",
    "list = V",
    "names[1] = V",
    "names = { V, V }",
    "table.insert(list, 1, V)",
    "table.remove(list, 1)",
    "table.move({ V, V }, 1, 2, 2, list)",
    "require('table.clear')(p)",
    "for k in pairs(p) do p[k] = nil end",
    "rawset(p, 'x', V)",
    "object.value = V",
    "object = V",
    "Class.get = V",
    "function Class:get() return V end",
    "function Class:add(n) return self end",
    "Class.__index = V",
    "Class.__index = function(t, k) return rawget(Class, k) end",
    "Class.__add = V",
    "Class.value = V",
    "setmetatable(object, nil)",
    "setmetatable(p, { __index = function(t, k) return k end, __newindex = function(t, k, v) rawset(t, k, V) end })",
    "setmetatable(list, { __len = function() return 1 end, __index = function() return V end })",
    "setmetatable(_G, { __index = function(_, k) return V end })",
    "bump = V",
    "bump(V)",
    "bump(2)",
    "function bump(n) return n end",
    "peek = bump",
    "F = V",
    "F = F",
    "F = function(...) return ... end",
    "kept = F",
    "if kept then kept(V) end",
    "kept = debug.getinfo(3, 'f').func",
    "F(V)",
    "setfenv(F, setmetatable({ count = V, p = { x = V } }, { __index = _G }))",
    "setfenv(2, setmetatable({ level = V }, { __index = _G, __newindex = _G }))",
    "math.floor = V",
    "math.max = function(a, b) return b end",
    "string.upper = V",
    "string.rep = nil",
    "getmetatable('').__index = function(s, k) return string[k] end",
    "getmetatable('').__add = function(a, b) return V end",
    "unpack = V",
    "error(V)",
    // In a callback of `table.sort` or `string.gsub`, which few seeds lead to, compiled code raises an error for this.
    "coroutine.yield(V)",
    "x = 1",
];
const VALUES: &[&str] = &[
    "0",
    "7",
    "-3",
    "2.5",
    "1e300",
    "0/0",
    "'text'",
    "'12'",
    "''",
    "true",
    "false",
    "nil",
    "nil",
    "{}",
    "{ x = 5, y = 6 }",
    "{ 4, 5 }",
    "p",
    "object",
    "math.sqrt",
    "function(...) return ... end",
    "function(a, b) return b, a end",
    "coroutine.create(function() end)",
    "newproxy()",
    "Class.new(9)",
];

struct Writer {
    dice: Dice,
    functions: usize,
    /// The function being written: it calls those after it, so that calls end.
    current: usize,
}

impl Writer {
    /// Fills in the places of some code; what is put there has places of its own, but not for long.
    fn fill(&mut self, code: &str, depth: usize) -> String {
        let mut filled = String::new();
        let mut rest = code.chars().peekable();
        let mut before = ' ';
        while let Some(c) = rest.next() {
            let part_of_name = |c: char| c.is_alphanumeric() || c == '_';
            let next = rest.peek().copied().unwrap_or(' ');
            let alone = !part_of_name(before) && !part_of_name(next) && before != '\'';
            before = c;
            match c {
                'E' if alone && depth < 2 => {
                    let part = self.dice.pick(COMPUTED);
                    filled.push_str(&self.fill(part, depth + 1));
                }
                'E' if alone => filled.push_str("count"),
                'V' if alone => filled.push_str(self.dice.pick(VALUES)),
                'F' if alone => {
                    let left = self.functions - self.current;
                    match self.current + 1 + self.dice.roll(left.max(1)) {
                        f if f <= self.functions => filled.push_str(&format!("f{f}")),
                        _ => filled.push_str("tostring"),
                    }
                }
                _ => filled.push(c),
            }
        }
        filled
    }

    fn function(&mut self, f: usize) -> String {
        self.current = f;
        let mut body = String::new();
        for _ in 0..self.dice.roll(4) + 2 {
            let step = self.dice.pick(STEPS);
            let step = self.fill(step, 0);
            // Nothing may follow a `return`.
            body.push_str(&format!("  do {step} end\n"));
        }
        let looped = match self.dice.roll(3) {
            // Adding to a number as large as that would not change it. And a loop's limit is known before its first value
            // is looked at, which compiled code does the other way round.
            0 => format!(
                "  local first = i + 0\n  for i = first, first + 2 do\n  if i > 1e9 then break end\n{body}  end\n"
            ),
            _ => body,
        };
        format!(
            "function f{f}(i)\n  calls = calls + 1\n  if calls > 200 then error('too many calls') end\n  local seen, total = {{}}, 0\n{looped}  for k = 1, #seen do seen[k] = kind(seen[k]) end\n  return table.concat(seen, ' '), total\nend\n"
        )
    }

    fn program(seed: u64) -> Program {
        let mut writer = Writer {
            dice: Dice::new(seed),
            functions: 4,
            current: 0,
        };
        let changes: Vec<String> = (0..writer.dice.roll(30) + 6)
            .map(|_| {
                let change = writer.dice.pick(CHANGES);
                writer.fill(change, 0)
            })
            .collect();
        let list: String = changes
            .iter()
            .map(|text| format!("  [[{text}]],\n"))
            .collect();
        let functions: String = (1..=writer.functions).map(|f| writer.function(f)).collect();
        let calls: String = (1..=writer.functions)
            .map(|f| format!("  show('f{f}', f{f}, round)\n"))
            .collect();
        let text = format!(
            "texts = {{\n{list}}}\n{START}{functions}for round = 1, 4 do\n{calls}  show('change', change)\nend
for _, t in ipairs({{ p, q, object, Class, list, names }}) do
  if type(t) == 'table' then for k, v in next, t do print(kind(k), kind(v)) end end
end
print(kind(count), kind(name), kind(part), kind(on), kind(level), at < 1000 and at)\n"
        );
        Program {
            name: format!("mutated {seed}"),
            folder: env!("CARGO_MANIFEST_DIR").into(),
            chunk: "mutated.lua".to_owned(),
            text: text.into_bytes(),
        }
    }
}

fn programs() -> Vec<Program> {
    Dice::seeds(PROGRAMS).map(Writer::program).collect()
}

#[test]
fn programs_see_whatever_loaded_code_stores_wherever_they_are() {
    let programs = programs();
    let batch = Batch::build("mutated", &programs, &Options::default());
    let settings = [PLAIN, SEEDS[0], SEEDS[1], STRESS];
    batch.check(&programs, Program::interpret, &settings);
}

/// Leaving some functions besides those that must be left changes nothing either; nor do the keys what is spent.
#[test]
fn programs_do_so_when_they_count_fuel_and_are_left_elsewhere_too() {
    let programs = programs();
    let options = Options {
        fuel: true,
        exits_everywhere: true,
        ..Options::default()
    };
    let batch = Batch::build("mutated_fuel", &programs, &options);
    let left = [("LUAGEE_AOT_LEAVE", "3")];
    batch.check(&programs, Program::interpret, &[PLAIN, &left]);
    let wrong = each(&programs, |program| {
        let [first, second] = [PLAIN, SEEDS[1]].map(|keys| batch.run_counting(program, keys).1);
        (first != second).then(|| format!("{}: {first} and {second} were spent", program.name))
    });
    let wrong: Vec<String> = wrong.into_iter().flatten().collect();
    assert_eq!(wrong, Vec::<String>::new());
}

const TOLERANT_PROGRAMS: u64 = 64;

const TOLERANT_PREFIX: &str = "
local function run_dyn(code) return assert(loadstring(code .. ' --' .. tostring(1), '@dyn'))() end
local dyn_fns = {
  run_dyn('return function(x) return x end'),
  run_dyn('return function(x) return tostring(x) end'),
  run_dyn('return function(x) return (tonumber(x) or 0) + 1 end'),
}
function dispatch(f, x) return f(x) end
function dispatch_pcall(f, ...) return pcall(f, ...) end
local warm_a, warm_b = dispatch(dyn_fns[1], 1), dispatch_pcall(dyn_fns[2], 2)
local _ = warm_a, warm_b
";

/// Programs where compiled tolerant dispatchers invoke functions that randomly deopt, checking
/// 100% result, error, and fuel parity against the interpreter across many seeds.
fn tolerant_programs() -> Vec<Program> {
    Dice::seeds(TOLERANT_PROGRAMS)
        .map(|seed| {
            let mut program = Writer::program(seed);
            program.name = format!("mutated_tolerant {seed}");
            let mut text = String::from_utf8(program.text).expect("utf8");
            let hook = "\nfor round = 1, 4 do\n";
            let extra = "\nfor round = 1, 4 do
  local targets = { f1, f2, f3, f4, dyn_fns[(round % #dyn_fns) + 1] }
  for ti = 1, #targets do
    calls = 0
    local ok, r1, r2 = dispatch_pcall(dispatch, targets[ti], round)
    print('tol', round, ti, kind(ok), kind(r1), kind(r2))
  end
";
            text = format!("{TOLERANT_PREFIX}{}", text.replacen(hook, extra, 1));
            program.text = text.into_bytes();
            program
        })
        .collect()
}

#[test]
fn tolerant_dynamic_callers_match_interpreter_results_errors_and_fuel() {
    let programs = tolerant_programs();
    let options = Options {
        fuel: true,
        ..Options::default()
    };
    let batch = Batch::build("mutated_tolerant", &programs, &options);
    let left = [("LUAGEE_AOT_LEAVE", "3")];
    batch.check(
        &programs,
        Program::interpret,
        &[PLAIN, SEEDS[0], STRESS, &left],
    );
    let wrong = each(&programs, |program| {
        let (expected, expected_fuel) = program.interpret_counting();
        let (ended, spent) = batch.run_counting(program, PLAIN);
        let (_, spent_seeded) = batch.run_counting(program, SEEDS[1]);
        expected
            .difference(&ended)
            .or_else(|| {
                (spent != expected_fuel)
                    .then(|| format!("fuel mismatch: aot={spent} interp={expected_fuel}"))
            })
            .or_else(|| {
                (spent != spent_seeded)
                    .then(|| format!("seed fuel mismatch: {spent} vs {spent_seeded}"))
            })
            .map(|what| format!("{}: {what}", program.name))
    });
    let wrong: Vec<String> = wrong.into_iter().flatten().collect();
    assert_eq!(wrong, Vec::<String>::new());
}
