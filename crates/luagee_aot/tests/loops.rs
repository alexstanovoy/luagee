//! Loops hold the arrays they work on in variables, and make a read that no round changes once, before they begin.
//! Random programs, whose loops read rows, fields and inherited fields while others are stored, replaced and shared,
//! must end as on the interpreter.

#[allow(dead_code, reason = "each test uses a part of it")]
mod support;

use luagee_aot::compile::emit::Options;
use support::{Batch, Dice, INTERP_SEEDS, PLAIN, Program, SEEDS, STRESS};

const PROGRAMS: u64 = 64;
/// How many statements a program has at most, and how many loops are in one another.
const STATEMENTS: usize = 60;
const NESTED: usize = 3;

const START: &str = "
local none = {}
local function grid(q)
  local rows = {}
  for y = 1, 4 do
    rows[y] = {}
    for x = 1, 5 do rows[y][x] = (x * q + y * 7) % 11 end
  end
  return rows
end
local a, b, c = grid(1), grid(2), grid(3)
local Base, Other = { step = 2, z = 5 }, { step = 9, n = 4 }
local meta = { __index = Base }
local o = setmetatable({ row = { 4, 5, 6 }, n = 3, sub = { row = { 1, 2 }, n = 6, step = 1 } }, meta)
local p = { row = a[2], step = 1, sub = { row = b[1], step = 2 } }
local r = { 2, 4, 6, 8 }
local i, j, k, m = 1, 2, 3, 1
local sum, calls = 0, 0
local function change(q)
  if q % 2 == 0 then a[2] = { q, q + 1 } else o.row = { q } end
  calls = calls + 1
end
local watched = setmetatable({}, { __newindex = function(_, q, v)
  if v % 3 == 0 then b[1] = { v, v, v } end
  o.step = v
end })
";
const END: &str = "
local seen = {}
for _, rows in ipairs({ a, b, c }) do
  for y = 1, 6 do
    for x = 1, 6 do seen[#seen + 1] = tostring(rows[y] and rows[y][x]) end
  end
end
print(sum, calls, i, j, k, m, o.n, o.step, o.z, p.step, table.concat(seen, ' '))
";

const GRIDS: [&str; 3] = ["a", "b", "c"];
const OBJECTS: [&str; 2] = ["o", "p"];
const NUMBERS: [&str; 4] = ["i", "j", "k", "m"];
const FIELDS: [&str; 3] = ["n", "step", "z"];

struct Writer {
    dice: Dice,
    text: String,
    /// The local variables in scope besides those every program has, and how many were made.
    vars: Vec<String>,
    made: usize,
    loops: usize,
    left: usize,
}

impl Writer {
    fn index(&mut self) -> String {
        let at = self.dice.roll(8 + self.vars.len());
        let name = match at {
            0..4 => (1 + at).to_string(),
            4..8 => NUMBERS[at - 4].to_owned(),
            _ => self.vars[at - 8].clone(),
        };
        match self.dice.roll(6) {
            0 => format!("{name} % 4 + 1"),
            1 => format!("{name} + 1"),
            2 => format!("{name} - 1"),
            _ => name,
        }
    }

    /// A table of numbers, or nil.
    fn row(&mut self) -> String {
        match self.dice.roll(20) {
            0..11 => format!("{}[{}]", self.dice.pick(&GRIDS), self.index()),
            11..16 => format!("{}.row", self.dice.pick(&OBJECTS)),
            16..18 => format!("{}.sub.row", self.dice.pick(&OBJECTS)),
            _ => "r".to_owned(),
        }
    }

    fn number(&mut self, depth: usize) -> String {
        match self.dice.roll(20) {
            _ if depth > 2 => self.dice.roll(9).to_string(),
            0..3 => format!("({} - 3)", self.dice.roll(12)),
            3..6 => self.dice.pick(&NUMBERS).to_owned(),
            6..11 => format!("(({} or none)[{}] or 1)", self.row(), self.index()),
            11..14 => {
                let (object, field) = (self.dice.pick(&OBJECTS), self.dice.pick(&FIELDS));
                format!("({object}.{field} or 2)")
            }
            14 => format!("#({} or none)", self.row()),
            15 => format!("({}.sub.step or 1)", self.dice.pick(&OBJECTS)),
            _ => {
                let (left, right) = (self.number(depth + 1), self.number(depth + 1));
                let sign = self.dice.pick(&["+", "-", "*"]);
                format!("({left} {sign} {right}) % 1009")
            }
        }
    }

    fn test(&mut self) -> String {
        let (left, right) = (self.number(1), self.number(1));
        let sign = self.dice.pick(&["<", "<=", "==", "~=", ">"]);
        format!("{left} {sign} {right}")
    }

    fn variable(&mut self) -> String {
        self.made += 1;
        format!("v{}", self.made)
    }

    fn line(&mut self, code: &str) {
        self.text.push_str(code);
        self.text.push('\n');
    }

    /// Up to `most` statements in a scope of their own.
    fn block(&mut self, most: usize) {
        let known = self.vars.len();
        for _ in 0..=self.dice.roll(most) {
            self.statement();
        }
        self.vars.truncate(known);
    }

    fn statement(&mut self) {
        if self.left == 0 {
            return;
        }
        self.left -= 1;
        let code = match self.dice.roll(50) {
            0..10 => format!("sum = (sum * 3 + {}) % 1000003", self.number(0)),
            10..15 => {
                let (row, at, value) = (self.row(), self.index(), self.number(0));
                format!("do local t = {row}; if t then t[{at}] = {value} end end")
            }
            15..18 => {
                let value = match self.dice.roll(3) {
                    0 => "nil".to_owned(),
                    1 => format!("{{ {}, {} }}", self.number(1), self.number(1)),
                    _ => self.row(),
                };
                format!("{}[{}] = {value}", self.dice.pick(&GRIDS), self.index())
            }
            18..21 => {
                let value = self.number(0);
                let value = [value.as_str(), "nil"][usize::from(self.dice.roll(4) == 0)];
                let tables = ["o", "p", "Base", "o.sub"];
                let (table, field) = (self.dice.pick(&tables), self.dice.pick(&FIELDS));
                format!("{table}.{field} = {value}")
            }
            21..23 => format!(
                "{}.row = {} or {{ 7, 8 }}",
                self.dice.pick(&OBJECTS),
                self.row()
            ),
            23 => {
                let (at, value) = (self.index(), self.number(0));
                let object = self.dice.pick(&OBJECTS);
                format!("{object}[({{ 'n', 'step', 'z' }})[{at} % 3 + 1]] = {value}")
            }
            24..26 => format!("{} = {}", self.dice.pick(&NUMBERS), self.index()),
            26 => format!("change({})", self.index()),
            27 => format!("r = {} or r", self.row()),
            28 => format!(
                "{0}, {1} = {1}, {0}",
                self.dice.pick(&GRIDS),
                self.dice.pick(&GRIDS)
            ),
            29 => format!("meta.__index = {}", self.dice.pick(&["Base", "Other"])),
            30 => format!("watched[{}] = {}", self.index(), self.number(0)),
            31 => {
                let (name, value) = (self.variable(), self.number(0));
                self.vars.push(name.clone());
                format!("local {name} = {value}")
            }
            32..37 => {
                let test = self.test();
                self.line(&format!("if {test} then"));
                self.block(3);
                if self.dice.roll(2) == 0 {
                    self.line("else");
                    self.block(2);
                }
                "end".to_owned()
            }
            37 if self.loops > 0 => format!("if {} then break end", self.test()),
            _ if self.loops < NESTED => return self.repeated(),
            _ => format!("sum = sum + {}", self.number(0)),
        };
        self.line(&code);
    }

    fn repeated(&mut self) {
        let (name, known) = (self.variable(), self.vars.len());
        self.loops += 1;
        let end = match self.dice.roll(10) {
            0..5 => {
                let last = self.dice.pick(&["3", "4", "#a", "20", "17"]);
                let first = self.dice.roll(3);
                self.line(&format!("for {name} = {first}, {last} do"));
                "end".to_owned()
            }
            5..7 => {
                let last = self.dice.pick(&["4", "18", "(o.n or 4) % 9"]);
                self.line(&format!(
                    "local {name} = 0\nwhile {name} < {last} do\n{name} = {name} + 1"
                ));
                "end".to_owned()
            }
            7 => {
                self.line(&format!("local {name} = 0\nrepeat\n{name} = {name} + 1"));
                let last = self.dice.pick(&["3", "18", "(p.step or 2) % 7"]);
                format!("until {name} >= {last}")
            }
            _ => {
                let lister = self.dice.pick(&["ipairs", "pairs"]);
                self.line(&format!(
                    "for {name}, w in {lister}({{ 3, 1, 2 }}) do\nsum = sum + w"
                ));
                "end".to_owned()
            }
        };
        self.vars.push(name);
        self.block(5);
        self.vars.truncate(known);
        self.line(&end);
        self.loops -= 1;
    }
}

fn programs() -> Vec<Program> {
    let program = |seed: u64| {
        let mut writer = Writer {
            dice: Dice::new(seed),
            text: String::new(),
            vars: Vec::new(),
            made: 0,
            loops: 0,
            left: STATEMENTS,
        };
        while writer.left > 0 {
            writer.statement();
        }
        let text = format!("{START}{}{END}", writer.text);
        // A chunk's variables have places of their own; a function's are its own.
        let text = match seed % 2 {
            0 => text,
            _ => format!("local function main()\n{text}end\nmain()\n"),
        };
        Program {
            name: format!("loops {seed}"),
            folder: env!("CARGO_MANIFEST_DIR").into(),
            chunk: "loops.lua".to_owned(),
            text: text.into_bytes(),
        }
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
fn loops_over_changing_tables_end_as_on_the_interpreter() {
    check("loops", false);
}

#[test]
fn loops_that_count_fuel_end_the_same() {
    check("loops_fuel", true);
}

/// The same as sources that show only when a program runs.
#[test]
fn the_same_programs_end_the_same_when_they_are_loaded_at_run_time() {
    Batch::launcher(false).check(&programs(), Program::interpret, &[PLAIN, STRESS]);
}

/// Outlined loops that emit `vm.toll` for deep absent `__index` chains must write back cached `_G`
/// slots beforehand so `_G` used as a metatable sees updates to global `__index`.
#[test]
fn outlined_loop_toll_sees_updated_global_index_metamethod() {
    let cases = [
        (
            "g_meta_nil",
            r#"
local B = { b = 7 }
local A = setmetatable({ a = 1 }, _G)
local L1 = setmetatable({ l1 = 1 }, { __index = A })
local o = setmetatable({ o = 1 }, { __index = L1 })
local arr = {}
for i = 1, 200 do arr[i] = 0 end
local function run(n)
  local misses = 0
  for i = 1, n do
    if i == n then __index = B end
    local x = o.missing
    if x == nil then misses = misses + 1 end
    arr[i] = arr[i] + i
  end
  return misses
end
print(run(200))
print(arr[200], A.b, L1.b, o.b)
local function get(t) return t.b end
print(get(A), get(L1), get(o), rawget(_G, "__index") == B)
"#,
        ),
        (
            "g_meta_loop",
            r#"
local C0 = { cc = 1 }
local B = { b = 1 }
local C = setmetatable({ c = 1 }, { __index = C0 })
local A = setmetatable({ a = 1 }, _G)
local L1 = setmetatable({ l1 = 1 }, { __index = A })
local o = setmetatable({ o = 1 }, { __index = L1 })
local arr = {}
for i = 1, 200 do arr[i] = 0 end
local function run(n)
  local misses = 0
  for i = 1, n do
    if i % 2 == 0 then __index = B else __index = C end
    local x = o.missing
    if x == nil then misses = misses + 1 end
    arr[i] = arr[i] + i
  end
  return misses
end
print(run(200))
print(arr[200], A.b, A.c, A.cc)
"#,
        ),
    ];
    let programs: Vec<Program> = cases
        .iter()
        .map(|(name, source)| Program {
            name: (*name).to_owned(),
            folder: env!("CARGO_MANIFEST_DIR").into(),
            chunk: format!("{name}.lua"),
            text: source.as_bytes().to_vec(),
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

    for program in &programs {
        let emitted = program
            .translate(&closed_opts)
            .unwrap_or_else(|e| panic!("{} failed to translate: {e}", program.name));
        assert!(
            emitted.contains("vm.toll("),
            "{}: expected closed --fuel code to emit vm.toll",
            program.name
        );
    }

    let closed = Batch::build("loops_toll_global_meta_closed", &programs, &closed_opts);
    let open = Batch::build("loops_toll_global_meta_open", &programs, &open_opts);
    let left = Batch::build_left("loops_toll_global_meta_left", &programs, &open_opts);

    for program in &programs {
        let (want, exact_cost) = program.interpret_counting_with_hash(INTERP_SEEDS[0]);
        assert_eq!(want.error, None, "{}: interpreter failed", program.name);
        for (mode, batch) in [("closed", &closed), ("open", &open), ("left", &left)] {
            for setting in [PLAIN, SEEDS[1], STRESS] {
                let (got, spent) = batch.run_counting(program, setting);
                assert_eq!(
                    want.difference(&got),
                    None,
                    "{} ({mode}, {setting:?}): output mismatch",
                    program.name
                );
                assert_eq!(
                    spent, exact_cost,
                    "{} ({mode}, {setting:?}): fuel mismatch (got {spent}, want {exact_cost})",
                    program.name
                );
            }
        }
    }
}
