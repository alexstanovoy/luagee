//! Tables as arrays, maps, sets and queues: filled from any place on, with gaps, backwards or all over, written to where
//! they were just read, and then looked at by nobody, or by something to which their length or the order of their keys
//! shows. How the runtime stores them depends on all of that; what a program sees must not.

#[allow(dead_code, reason = "each test uses a part of it")]
mod support;

use luagee_aot::compile::emit::Options;
use support::{Batch, Dice, PLAIN, Program, STRESS};

const PROGRAMS: u64 = 32;
const FUNCTIONS: usize = 16;

const START: &str = "
local words = { 'a', 'of', 'words', 'longer names', 'a name that is longer than thirty-eight bytes' }
local objects = { {}, {}, {}, {}, {} }
local function number(x) return type(x) == 'number' and x or 0 end
local function shown(x)
  local t = type(x)
  return (t == 'table' or t == 'function') and t or tostring(x)
end
local function pass(t) return t end
local function measure(t) return #t end
local crowds = 0
local function crowd(t, x)
  crowds = crowds + 1
  for i = 1, 9 do t[crowds .. 'crowd' .. i] = i end
  return x
end
local function thin(t, x) for i = 1, 9 do t[crowds .. 'crowd' .. i] = nil end return x end
local function list(t)
  local all = {}
  for k, v in pairs(t) do all[#all + 1] = shown(k) .. '=' .. shown(v) end
  return table.concat(all, ' ')
end
local function show(...)
  local all = {}
  for i = 1, select('#', ...) do all[i] = shown((select(i, ...))) end
  print(table.concat(all, ' '))
end
";

/// Code with places to fill in: `T` a table, `K` a key, `V` a value, and `J` a key that is the same everywhere in it.
const MADE: &[&str] = &[
    "{}",
    "{}",
    "{}",
    "{}",
    "{}",
    "{ 5 }",
    "{ 5, nil, 7 }",
    "{ [2] = 1 }",
    "{ [1] = 1, [3] = 3 }",
    "{ [0] = 9 }",
    "{ n = 0 }",
    "pass({})",
    "setmetatable({}, { __index = function(_, k) return type(k) == 'number' and k or nil end })",
    "setmetatable({}, { __index = words })",
    "setmetatable({}, { __newindex = function(t, k, v) rawset(t, k, v) end })",
    "setmetatable({}, { __mode = 'k' })",
];
const KEYS: &[&str] = &[
    "i",
    "i",
    "i",
    "i + 1",
    "i * 2",
    "i * 3",
    "i * 5",
    "i - 4",
    "-i",
    "i / 2",
    "i % 7",
    "30 - i",
    "i + 14",
    "i + 16",
    "0",
    "1",
    "2",
    "k",
    "k",
    "k",
    "2 ^ (i % 8)",
    "(i * 7) % 16 + 1",
    "(i * 7) % 16 + 2",
    "w",
    "w",
    "w",
    "o",
    "o",
    "o",
    "s",
    "s",
    "words[i % 5 + 1]",
    "objects[i % 5 + 1]",
    "i % 2 == 0",
    "'x' .. i % 9",
    "i .. ',' .. k",
    "i % 3 == 0 and 'x' or i",
    "(T[K])",
];
const VALUES: &[&str] = &[
    "i",
    "i",
    "i * 2",
    "i / 4",
    "true",
    "false",
    "nil",
    "nil",
    "'s' .. i",
    "words[i % 5 + 1]",
    "objects[i % 5 + 1]",
    "i % 3 ~= 0 and i or nil",
    "T[K]",
    "k",
];
const STEPS: &[&str] = &[
    "T[K] = V",
    "T[K] = V",
    "T[K] = V",
    "T[K] = V",
    "T[K] = nil",
    "T[J] = number(T[J]) + 1",
    "T[J] = number(T[J]) + 1",
    "T[J] = (T[J] or 0) + 1",
    "T[J] = not T[J]",
    "T[J] = T[J] and nil or V",
    "T[J] = V or T[J]",
    "T[J] = crowd(T, T[J])",
    "T[J] = thin(T, T[J])",
    "T[J] = crowd(T, thin(T, T[J]))",
    "T[J] = crowd(T, thin(T, crowd(T, T[J])))",
    "T[J] = bump() + number(T[J])",
    "T[J] = { T[J], T[K] }",
    "if T[J] == nil then T[J] = V end",
    "sum = sum + number(T[K])",
    "text = text .. shown(T[K]) .. ' '",
    "k = k + 1",
    "k = K",
    "T[J], T[K] = T[K], T[J]",
    "T[K], k = V, number(k) + 1",
    "T.n = number(T.n) + 1 T[T.n] = V",
    "if i % 9 == 0 then O end",
];
/// What looks at a table; the first few do not see its length, nor the order of its keys.
const LOOKS: &[&str] = &[
    "show('raw', rawget(T, K))",
    "show('has', T[K] ~= nil, type(T))",
    "for n, v in ipairs(T) do sum = sum + n end",
    "show('length', #T)",
    "show('list', list(T))",
    "show('next', next(T))",
    "show('called', pcall(next, T))",
    "show('joined', pcall(table.concat, T, ' '))",
    "show('all', pcall(unpack, T))",
    "local a, b, c = unpack(T) show('three', a, b, c)",
    "table.insert(T, V)",
    "show('removed', table.remove(T))",
    "show('measured', measure(T))",
    "show('passed', #pass(T))",
    "local box = { T } show('boxed', #box[1])",
    "show('most', table.maxn(T))",
    "for key in pairs(T) do T[key] = nil end",
];

struct Writer(Dice);

impl Writer {
    /// Fills in the places of some code; what is put there has places of its own, but not for long.
    fn fill(&mut self, code: &str, depth: usize) -> String {
        let mut filled = String::new();
        let same = if code.contains('J') {
            self.fill("K", depth + 1)
        } else {
            String::new()
        };
        let single = |c: Option<char>| c.is_none_or(|c| !c.is_alphanumeric() && c != '_');
        let mut before = None;
        for (at, c) in code.char_indices() {
            let alone = single(before) && single(code[at + 1..].chars().next());
            before = Some(c);
            // Past some depth, only what has no places itself.
            let few =
                |all: &'static [&'static str]| &all[..all.len().min([99, 99, 3][depth.min(2)])];
            let list = match c {
                'T' if alone => &["t", "t", "u"],
                'K' if alone => few(KEYS),
                'V' if alone => few(VALUES),
                'O' if alone => LOOKS,
                'J' if alone => {
                    filled.push_str(&same);
                    continue;
                }
                _ => {
                    filled.push(c);
                    continue;
                }
            };
            let picked = self.0.pick(list);
            filled.push_str(&self.fill(picked, depth + 1));
        }
        filled
    }

    fn looped(&mut self) -> String {
        let from = [1, 1, 1, 0, 2, 2, 3, 5, 16, 17, 18, -3][self.0.roll(12)];
        let to = from + self.0.roll(40) as i64;
        let mut text = match self.0.roll(6) {
            0 => format!("  for i = {to}, {from}, -1 do\n"),
            1 => format!("  for i = {from}, {to}, 2 do\n"),
            _ => format!("  for i = {from}, {to} do\n"),
        };
        // One word in six is none.
        let known = 5 + self.0.roll(6) / 5;
        text.push_str(&format!(
            "    local w, o, s = words[i % {known} + 1], objects[i * 3 % 5 + 1], 's' .. i % 9\n"
        ));
        for _ in 0..=self.0.roll(3) {
            let step = self.0.pick(STEPS);
            text.push_str(&format!("    {}\n", self.fill(step, 0)));
        }
        text + "  end\n"
    }

    fn function(&mut self, f: usize) -> String {
        let made = [self.0.pick(MADE), self.0.pick(MADE)];
        let mut text = format!(
            "local function f{f}()\n  local i, k, sum, text = 3, 1, 0, ''\n  local w, o, s = words[1], objects[1], 's1'\n  local t, u = {}, {}\n  local function bump() k = number(k) + 1 return k end\n",
            made[0], made[1]
        );
        for _ in 0..=self.0.roll(3) {
            text.push_str(&self.looped());
        }
        // Everything a table has under a number shows, whether something looks at the table as a whole or not.
        text.push_str("  for i = -4, 60 do\n    local a, b = t[i], u[i]\n    if a ~= nil then text = text .. i .. '=' .. shown(a) .. ' ' end\n    if b ~= nil then text = text .. i .. ':' .. shown(b) .. ' ' end\n  end\n");
        for _ in 0..self.0.roll(4) {
            let look = self.0.pick(LOOKS);
            text.push_str(&format!("  do {} end\n", self.fill(look, 0)));
        }
        text + &format!("  return sum, text\nend\nshow('f{f}', pcall(f{f}))\n")
    }

    fn program(&mut self) -> String {
        let mut text = START.to_owned();
        (1..=FUNCTIONS).for_each(|f| text.push_str(&self.function(f)));
        text
    }
}

fn programs() -> Vec<Program> {
    let program = |seed: u64| Program {
        name: format!("tables {seed}"),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "tables.lua".to_owned(),
        text: Writer(Dice::new(seed)).program().into_bytes(),
    };
    Dice::seeds(PROGRAMS).map(program).collect()
}

fn check(name: &str, fuel: bool) {
    let options = Options {
        fuel,
        ..Options::default()
    };
    let programs = programs();
    Batch::build(name, &programs, &options).check(&programs, Program::interpret, &[PLAIN, STRESS]);
}

#[test]
fn tables_hold_what_they_hold_on_the_interpreter() {
    check("tables", false);
}

#[test]
fn tables_hold_the_same_when_fuel_is_counted() {
    check("tables_fuel", true);
}

/// The same as sources that show only when a program runs.
#[test]
fn the_same_programs_end_the_same_when_they_are_loaded_at_run_time() {
    Batch::launcher(false).check(&programs(), Program::interpret, &[PLAIN, STRESS]);
}

#[test]
fn pairs_order_under_memory_pressure_matches_interpreter() {
    let source = "\
local keep = {} for i = 1, 135 do keep[i] = ('x'):rep(1048576 - 40) .. i end
local t = {}
for i = 1, 200 do t['k' .. i] = i end
for i = 11, 200 do t['k' .. i] = nil end
for i = 1, 400 do t['n' .. i] = i t['n' .. i] = nil end
t.k3 = nil
for i = 1, 20 do t['m' .. i] = i t['m' .. i] = nil end
t.k3 = 'again'
local o = {} for k in pairs(t) do o[#o + 1] = k end
print(table.concat(o, ' '))
";
    let program = Program {
        name: "pairs_pressure_135mb".to_owned(),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "pairs_pressure_135mb.lua".to_owned(),
        text: source.as_bytes().to_vec(),
    };
    let expected = b"k1 k2 k3 k4 k5 k6 k7 k8 k9 k10\n";
    let interp = program.interpret();
    assert_eq!(interp.error, None);
    assert_eq!(
        interp.printed,
        expected,
        "interpreter pairs() order drifted under 135 MiB ballast: {:?}",
        String::from_utf8_lossy(&interp.printed)
    );
    let batch = Batch::build(
        "pairs_pressure",
        std::slice::from_ref(&program),
        &Options::default(),
    );
    batch.check(&[program], Program::interpret, &[PLAIN, STRESS]);
}
