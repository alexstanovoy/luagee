//! The compiler keeps numbers as integers, leaves out tests and folds results by the range it knows of each. Random
//! programs count, compute and compare with numbers where doubles round, overflow, lose their sign or are not numbers,
//! and must end as on the interpreter.

#[allow(dead_code, reason = "each test uses a part of it")]
mod support;

use luagee::{Limits, MathMode};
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

/// The same as sources that show only when a program runs.
#[test]
fn the_same_programs_end_the_same_when_they_are_loaded_at_run_time() {
    Batch::launcher(false).check(&programs(), Program::interpret, &[PLAIN]);
}

/// Every function the math mode chooses, called in each way there is: by name, as a value, with text for a number, and
/// `^` with exponents that are known and that are not.
const CHOSEN: &str = "
local function show(...)
  local shown = {}
  for i = 1, select('#', ...) do
    local x = select(i, ...)
    shown[i] = x ~= x and 'nan' or string.format(DIGITS, x)
  end
  print(table.concat(shown, ' '))
end
local numbers = { 0, -0.0, 0.5, 1, -1, 1.5, 2, 3, -3, 10, 0.1, 1e-3, 123.456, -7.25, 1e10, 1e300, -1e300, 1e-300,
  1/0, -1/0, 0/0 }
local values = { math.sin, math.cos, math.tan, math.asin, math.acos, math.atan, math.exp, math.log, math.log10,
  math.sinh, math.cosh, math.tanh }
for _, x in ipairs(numbers) do
  show(math.sin(x), math.cos(x), math.tan(x), math.asin(x), math.acos(x), math.atan(x), math.exp(x), math.log(x),
    math.log10(x), math.sinh(x), math.cosh(x), math.tanh(x))
  show(x ^ 2, x ^ 0.5, x ^ -1, x ^ 3, x ^ 1.7, 2 ^ x, math.pow(x, 2), math.pow(x, 0.5), math.pow(x, 1/3))
  show(math.sin(tostring(x)), tostring(x) ^ '2', '1.25' ^ x, math.log(x, 2), math.log(x, x))
  for _, f in ipairs(values) do show(f(x)) end
  for _, y in ipairs(numbers) do show(x ^ y, math.pow(x, y), math.atan2(x, y), (pcall(math.pow, x, y)) and x ^ y) end
end
";

fn chosen(digits: &str) -> Program {
    Program {
        name: format!("chosen {digits}"),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "chosen.lua".to_owned(),
        text: CHOSEN
            .replace("DIGITS", &format!("'{digits}'"))
            .into_bytes(),
    }
}

#[test]
fn both_math_modes_compute_what_the_interpreter_computes_in_them() {
    // The system's functions may be rounded otherwise where a constant argument lets the compiler choose another one.
    let [exact, short] = ["%.17g", "%.12g"].map(chosen);
    let native = Options {
        limits: Limits::DEFAULT.with_math_mode(MathMode::Native),
        ..Options::default()
    };
    let programs = [exact.clone(), short.clone()];
    let by_default = Batch::build("math_deterministic", &programs, &Options::default());
    let natively = Batch::build("math_native", &programs, &native);

    let expected = exact.interpret();
    assert_eq!(expected.error, None);
    let deterministic = by_default.run(&exact, PLAIN);
    assert!(deterministic == expected);
    // The variable has the last word, whatever the program was compiled for.
    assert!(natively.run(&exact, &[("LUAGEE_AOT_MATH", "deterministic")]) == expected);

    let (expected, _) = short.interpret_within(native.limits);
    for (batch, variables) in [
        (&natively, PLAIN),
        (&by_default, &[("LUAGEE_AOT_MATH", "native")]),
    ] {
        assert!(batch.run(&short, variables) == expected);
        assert!(
            batch.run(&exact, variables) != deterministic,
            "some last digit tells the modes apart"
        );
    }
}
