//! Tables get fields and metatables, change and lose them, and take each other's place, while functions compiled long
//! before read them. Whatever the compiler takes for certain about a table must hold whenever that code runs.

#[allow(dead_code, reason = "each test uses a part of it")]
mod support;

use luagee_aot::compile::emit::Options;
use support::{Batch, Dice, PLAIN, Program, STRESS};

const PROGRAMS: u64 = 64;

/// Three plain tables, two metatables and a userdata's, and the last object made; how a call ends is printed without
/// addresses.
const START: &str = "
local clear = require('table.clear')
local function kind(x)
  local t = type(x)
  return (t == 'table' or t == 'function' or t == 'userdata') and t or tostring(x)
end
local function show(name, f, ...)
  local results = { pcall(f, ...) }
  print(name, kind(results[1]), kind(results[2]), kind(results[3]))
end
local steps = 0
local function chance(n) steps = steps + 1 return steps % n == 0 end
local P = newproxy(true)
local M, N, Q = {}, {}, getmetatable(P)
local A, B, C, O = {}, { a = 1 }, { run = function() return 0 end }
local key = 'a'
";

/// Code with places to fill in: `T` a table, `W` a metatable, `F` a field, `E` an event, `K` a key, `V` a value, and `D`
/// a new table or userdata.
const READS: &[&str] = &[
    "T.F",
    "T.F, T.F",
    "T.F()",
    "T:F(1)",
    "T[K]",
    "T + 1",
    "1 - T",
    "-T",
    "#T",
    "T(3)",
    "T == T",
    "T < T",
    "T .. 'x'",
    "T.F and T.F + 1",
    "T.F.F",
    "rawget(T, 'F')",
    "next(T) ~= nil",
    "getmetatable(T) ~= nil",
    "type(T.F)",
    "T.F == T.F",
];
const WRITES: &[&str] = &[
    "T.F = V",
    "T.F = V",
    "T.F = V",
    "W.E = V",
    "W.E = V",
    "W.E = function(x, y) return y end",
    "T.F = nil",
    "W.E = nil",
    "T[K] = V",
    "rawset(T, 'F', V)",
    "clear(T)",
    "clear(W)",
    "for k in pairs(T) do T[k] = nil end",
    "for k, v in pairs(T) do T[k] = v end",
    "setmetatable(T, W)",
    "setmetatable(T, W)",
    "setmetatable(T, nil)",
    "T = T",
    "T = D",
    "key = 'F'",
    "function T.F(x) return x end",
];
const VALUES: &[&str] = &[
    "1",
    "-3",
    "'text'",
    "'7'",
    "true",
    "false",
    "nil",
    "T",
    "D",
    "function() return 5 end",
    "function(x, y) return x, 6 end",
    "function(self) return self.F end",
    "function(self, k) return type(k) == 'number' and k + 7 or 7 end",
];
const TABLES: &[&str] = &[
    "{}",
    "{ F = V, F = V }",
    "{ F = V, V }",
    "setmetatable({ F = V }, W)",
    "setmetatable({ F = V }, W.F)",
    "make0(V)",
    "make1(nil)",
    "newproxy(P)",
];
const FIELDS: &[&str] = &["a", "b", "run", "next"];
const EVENTS: &[&str] = &[
    "__index",
    "__index",
    "__newindex",
    "__add",
    "__sub",
    "__unm",
    "__call",
    "__eq",
    "__lt",
    "__concat",
    "__len",
];
const KEYS: &[&str] = &["key", "key", "'a'", "'next'", "1", "steps % 3"];

struct Writer {
    dice: Dice,
    /// How many functions of the program there are to call by now.
    known: usize,
    shown: usize,
}

impl Writer {
    /// Fills in the places of some code; what is put there has places of its own, but not for long.
    fn fill(&mut self, code: &str, depth: usize) -> String {
        let mut filled = String::new();
        let single = |c: Option<char>| c.is_none_or(|c| !c.is_alphanumeric() && c != '_');
        let mut before = None;
        for (at, c) in code.char_indices() {
            let alone = single(before) && single(code[at + 1..].chars().next());
            before = Some(c);
            let list: &[&str] = match c {
                _ if !alone => &[],
                'T' => &["A", "B", "C", "O"],
                'W' => &["M", "N", "Q"],
                'F' => FIELDS,
                'E' => EVENTS,
                'K' => KEYS,
                'V' if depth > 1 => &VALUES[..7],
                'V' => VALUES,
                'D' => TABLES,
                _ => &[],
            };
            match list {
                [] => filled.push(c),
                list => {
                    let part = self.dice.pick(list);
                    filled.push_str(&self.fill_part(c, part, depth));
                }
            }
        }
        filled
    }

    fn fill_part(&mut self, place: char, part: &str, depth: usize) -> String {
        match place {
            'V' | 'D' => self.fill(part, depth + 1),
            _ => part.to_owned(),
        }
    }

    fn read(&mut self) -> String {
        self.shown += 1;
        let number = self.shown;
        if self.dice.roll(3) == 0 {
            let table = self.fill("T", 0);
            return format!("show({number}, reader{}, {table})", self.dice.roll(4));
        }
        let code = self.dice.pick(READS);
        let code = self.fill(code, 0);
        format!("show({number}, function() return {code} end)")
    }

    fn write(&mut self) -> String {
        let code = self.dice.pick(WRITES);
        self.fill(code, 0)
    }

    fn block(&mut self, size: usize, depth: usize) -> String {
        let mut code = String::new();
        for _ in 0..size {
            let line = match self.dice.roll(20) {
                0 if depth < 2 => format!(
                    "if chance({}) then\n{}end",
                    self.dice.roll(2) + 2,
                    self.block(2, depth + 1)
                ),
                1 if depth < 2 => format!("for _ = 1, 2 do\n{}end", self.block(2, depth + 1)),
                2 | 3 if self.known > 0 => {
                    format!("show('step', step{})", self.dice.roll(self.known))
                }
                4..=11 => self.read(),
                12..=15 => format!("pcall(function() {} end)", self.write()),
                _ => self.write(),
            };
            code.push_str(&line);
            code.push('\n');
        }
        code
    }

    fn program(&mut self) -> String {
        let mut text = START.to_owned();
        for i in 0..4 {
            let code = self
                .dice
                .pick(READS)
                .replace('T', "t")
                .replace("t < t", "t < A");
            let code = self.fill(&code, 0);
            text.push_str(&format!("local function reader{i}(t) return {code} end\n"));
        }
        text.push_str("local make0, make1\n");
        for i in 0..2 {
            let made = self.dice.pick(&TABLES[..5]);
            let (made, more) = (self.fill(made, 1), self.write());
            text.push_str(&format!(
                "function make{i}(n)\nlocal o = {made}\nif n then pcall(function() {more} end) end\nO = o\nreturn o\nend\n"
            ));
        }
        for i in 0..3 {
            let size = self.dice.roll(5) + 2;
            let body = self.block(size, 1);
            text.push_str(&format!("local function step{i}()\n{body}end\n"));
            self.known = i + 1;
        }
        // A part ends with its first error, the program does not.
        for _ in 0..14 {
            let size = self.dice.roll(4) + 1;
            let body = self.block(size, 0);
            text.push_str(&format!("show('part', function()\n{body}end)\n"));
        }
        text
    }
}

fn programs() -> Vec<Program> {
    let program = |seed: u64| {
        let mut writer = Writer {
            dice: Dice::new(seed),
            known: 0,
            shown: 0,
        };
        Program {
            name: format!("states {seed}"),
            folder: env!("CARGO_MANIFEST_DIR").into(),
            chunk: "states.lua".to_owned(),
            text: writer.program().into_bytes(),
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
fn tables_that_change_are_read_as_they_are() {
    check("states", false);
}

#[test]
fn tables_that_change_are_read_as_they_are_when_fuel_is_counted() {
    check("states_fuel", true);
}

/// The same as sources that show only when a program runs.
#[test]
fn the_same_programs_end_the_same_when_they_are_loaded_at_run_time() {
    Batch::launcher(false).check(&programs(), Program::interpret, &[PLAIN, STRESS]);
}
