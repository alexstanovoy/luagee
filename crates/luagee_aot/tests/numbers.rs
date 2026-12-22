//! The compiler keeps numbers as integers, leaves out tests and folds results by the range it knows of each. Random
//! programs count, compute and compare with numbers where doubles round, overflow, lose their sign or are not numbers,
//! and must end as on the interpreter.

#[allow(dead_code, reason = "each test uses a part of it")]
mod support;

use luagee_aot::compile::emit::Options;
use support::{Batch, Dice, PLAIN, Program};

const PROGRAMS: u64 = 96;
/// How deep statements, and expressions, are in one another.
const NESTED: usize = 3;

const START: &str = "
local said = 0
local function show(x)
  if type(x) == 'number' then return x ~= x and 'nan' or string.format('%.17g', x) end
  return type(x) == 'string' and x or tostring(x)
end
local function say(...)
  said = said + 1
  if said > 2000 then error('enough', 0) end
  local shown = {}
  for i = 1, select('#', ...) do shown[i] = show((select(i, ...))) end
  print(table.concat(shown, ' '))
end
";

/// The first [`COMMON`] ones are what programs are full of.
const NUMBERS: &[&str] = &[
    "0",
    "1",
    "2",
    "3",
    "5",
    "7",
    "10",
    "16",
    "100",
    "255",
    "256",
    "-1",
    "-2",
    "-7",
    "0.5",
    "1.5",
    "-0.5",
    "0.1",
    "-0",
    "0/0",
    "1/0",
    "-1/0",
    "2147483647",
    "2147483648",
    "-2147483648",
    "4294967295",
    "4294967296",
    "1125899906842624",
    "2251799813685247",
    "2251799813685248",
    "2251799813685249",
    "-2251799813685248",
    "4503599627370496",
    "9007199254740991",
    "9007199254740992",
    "1e18",
    "9223372036854775807",
    "-9223372036854775808",
    "1e100",
    "1e308",
    "5e-324",
    "-1e-310",
];
const COMMON: usize = 18;

struct Writer {
    dice: Dice,
    text: String,
    /// The variables in scope, and how many were made.
    vars: Vec<String>,
    made: usize,
}

impl Writer {
    fn number(&mut self) -> &'static str {
        match self.dice.roll(3) {
            0 => self.dice.pick(NUMBERS),
            _ => self.dice.pick(&NUMBERS[..COMMON]),
        }
    }

    fn variable(&mut self) -> String {
        let at = self.dice.roll(self.vars.len());
        self.vars[at].clone()
    }

    fn atom(&mut self) -> String {
        match self.dice.roll(3) {
            0 => self.number().to_owned(),
            _ => self.variable(),
        }
    }

    fn value(&mut self, depth: usize) -> String {
        let kind = self.dice.roll(16);
        if depth > NESTED || kind < 6 {
            return self.atom();
        }
        let (a, b) = (self.value(depth + 1), self.value(depth + 1));
        match kind {
            6..12 => {
                let sign = self
                    .dice
                    .pick(&["+", "+", "-", "-", "*", "*", "/", "%", "%", "^"]);
                format!("({a} {sign} {b})")
            }
            12 => format!("(- {a})"),
            13 => {
                let name = self.dice.pick(&["floor", "floor", "ceil", "abs", "sqrt"]);
                format!("math.{name}({a})")
            }
            14 => {
                let name = self.dice.pick(&["max", "min", "fmod"]);
                format!("math.{name}({a}, {b})")
            }
            _ => format!("({} and {a} or {b})", self.test(depth + 1)),
        }
    }

    fn test(&mut self, depth: usize) -> String {
        let (a, b) = (self.value(depth + 1), self.value(depth + 1));
        let sign = self.dice.pick(&["<", "<=", ">", ">=", "==", "~="]);
        format!("{a} {sign} {b}")
    }

    fn line(&mut self, code: &str) {
        self.text.push_str(code);
        self.text.push('\n');
    }

    fn named(&mut self, letter: char) -> String {
        self.made += 1;
        format!("{letter}{}", self.made)
    }

    /// A few statements in a scope of their own, which may see `more`.
    fn block(&mut self, depth: usize, more: Option<&str>) {
        let known = self.vars.len();
        self.vars.extend(more.map(str::to_owned));
        for _ in 0..2 + self.dice.roll(3) {
            self.statement(depth);
        }
        let (var, value) = (self.variable(), self.value(0));
        self.line(&format!("say({var}, {value})"));
        self.vars.truncate(known);
    }

    fn statement(&mut self, depth: usize) {
        match self.dice.roll(12) {
            0..2 => {
                let (name, value) = (self.named('v'), self.value(0));
                self.line(&format!("local {name} = {value}"));
                self.vars.push(name);
            }
            2..5 => {
                let (var, value) = (self.variable(), self.value(0));
                self.line(&format!("{var} = {value}"));
            }
            5..7 if depth < NESTED => {
                let test = self.test(0);
                self.line(&format!("if {test} then"));
                self.block(depth + 1, None);
                self.line("else");
                self.block(depth + 1, None);
                self.line("end");
            }
            7..11 if depth < NESTED => self.counted(depth),
            11 if self.dice.roll(2) == 0 => {
                let (key, value, other) = (self.value(1), self.value(1), self.value(1));
                self.line(&format!(
                    "do local ok, e = pcall(function() t[{key}] = {value} end) say(ok or e, t[{other}], #t) end"
                ));
            }
            _ => {
                let (value, test) = (self.value(0), self.test(0));
                self.line(&format!("say({value}, {test})"));
            }
        }
    }

    /// A loop that ends after a few rounds whatever its bounds are.
    fn counted(&mut self, depth: usize) {
        let (name, rounds) = (self.named('i'), self.named('n'));
        let (first, last) = (self.atom(), self.atom());
        let step = match self.dice.roll(8) {
            0..2 => self.dice.pick(&["1", "-1", "0.5", "-3"]).to_owned(),
            2 => self.number().to_owned(),
            _ => self.variable(),
        };
        let most = self.dice.pick(&["2", "5", "9"]);
        self.line(&format!(
            "local {rounds} = 0\nfor {name} = {first}, {last}, {step} do\n{rounds} = {rounds} + 1\nif {rounds} > {most} then break end"
        ));
        let bound = self.number();
        self.line(&format!("say({name}, {name} > {bound})"));
        self.block(depth + 1, Some(&name));
        self.line(&format!("end\nsay({rounds})"));
    }

    /// A function, and calls of it: with one the compiler knows its numbers, with several their ranges.
    fn function(&mut self) {
        let names = &["a", "b", "c"][..1 + self.dice.roll(3)];
        self.line(&format!(
            "do local t = {{ 1, 2, 3 }}\nlocal function f({})",
            names.join(", ")
        ));
        self.vars = names.iter().map(|name| (*name).to_owned()).collect();
        self.block(0, None);
        self.line("end");
        for _ in 0..1 + self.dice.roll(4) {
            let given: Vec<&str> = names.iter().map(|_| self.number()).collect();
            self.line(&format!("print(pcall(f, {}))", given.join(", ")));
        }
        self.line("end");
    }
}

fn programs() -> Vec<Program> {
    let program = |seed: u64| {
        let mut writer = Writer {
            dice: Dice::new(seed),
            text: START.to_owned(),
            vars: Vec::new(),
            made: 0,
        };
        (0..4).for_each(|_| writer.function());
        Program {
            name: format!("numbers {seed}"),
            folder: env!("CARGO_MANIFEST_DIR").into(),
            chunk: "numbers.lua".to_owned(),
            text: writer.text.into_bytes(),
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
    Batch::build(name, &programs, &options).check(&programs, Program::interpret, &[PLAIN]);
}

#[test]
fn numbers_at_every_edge_of_their_range_end_as_on_the_interpreter() {
    check("numbers", false);
}

#[test]
fn numbers_of_programs_that_count_fuel_end_the_same() {
    check("numbers_fuel", true);
}
