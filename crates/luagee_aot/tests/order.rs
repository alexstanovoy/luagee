//! Statements whose parts change what their other parts read: variables of every kind, fields, and which table a name
//! stands for. Compiled code keeps values where it likes, and must still read each when the interpreter does; also in
//! a coroutine that yields between them.

#[allow(dead_code, reason = "each test uses a part of it")]
mod support;

use luagee_aot::compile::emit::Options;
use support::{Batch, Dice, PLAIN, Program, STRESS};

const PROGRAMS: u64 = 16;
/// How deep expressions and blocks nest.
const DEEP: usize = 3;

const START: &str = "
local function show(...)
  local shown = {}
  for i = 1, select('#', ...) do
    local x = select(i, ...)
    shown[i] = type(x) == 'table' and 'table' or tostring(x)
  end
  print(table.concat(shown, ' '))
end
local function pause(x) if coroutine.running() then coroutine.yield(x) end return x end
local function second(_, x) return x end
local function two(x, y) return y, x end
local function resumed(f, ...)
  local thread = coroutine.create(f)
  local results = { coroutine.resume(thread, ...) }
  while coroutine.status(thread) ~= 'dead' do results = { coroutine.resume(thread) } end
  return unpack(results, 1, 4)
end
local o = { n = 0 }
function o:m(x, y) self.n = x return y end
local s, w = 1, { 5, 6 }
g = 2
local function set_s(x) s = x return x end
local function set_g(x) g = x return x end
local function new_w(x) w = { x, [3] = x, x = s } return x end
";

/// What each function begins with: `a`, `b` and `t` are changed by functions in it, the others by nobody else.
const INNER: &str = "
  local d, e = c, 1
  local function set_a(x) a = x return x end
  local function add_b(x) b = b + pause(x) return b end
  local function new_t(x) t = { x, a, x = x } return x end
  local function put(k, x) t[k] = x return x end
";

/// Code with places to fill in: `E` a number, `K` a key, `V` a variable that holds a number. The first few numbers and
/// keys have no places but for variables.
const PLAIN_NUMBERS: usize = 8;
const PLAIN_KEYS: usize = 6;
const NUMBERS: &[&str] = &[
    "V",
    "V",
    "V",
    "V",
    "1",
    "2",
    "3",
    "2.5",
    "(E + E)",
    "(E - E)",
    "(E * E % 50)",
    "(E / 4)",
    "-V",
    "pause(E)",
    "set_a(E)",
    "add_b(E)",
    "new_t(E)",
    "put(K, E)",
    "set_s(E)",
    "set_g(E)",
    "new_w(E)",
    "(t[K] or E)",
    "(u[K] or E)",
    "(w[K] or E)",
    "(t.x or E)",
    "#t",
    "#w",
    "(E < E and E or E)",
    "(E == E and E or E)",
    "(E ~= E and E or E)",
    "(E and E)",
    "#(E .. E)",
    "second(E, E)",
    "(two(E, E))",
    "o:m(E, E)",
    "({ E, E, x = E })[2]",
    "({ [K] = E, E, E })[1]",
    "select('#', E, two(E, E))",
    "math.max(E, E)",
    "math.floor(E)",
];
const VARIABLES: &[&str] = &["a", "b", "c", "d", "e", "s", "g", "o.n"];
const KEYS: &[&str] = &["1", "2", "a", "c", "d", "s", "E % 3 + 1", "E"];
const PLACES: &[&str] = &[
    "V", "V", "V", "t[K]", "t[K]", "u[K]", "w[K]", "t.x", "u.x", "w.x",
];
const TABLES: &[&str] = &["t", "u", "w"];
const NEW_TABLES: &[&str] = &["t", "u", "w", "{ E, E }", "{ x = E, E }", "{ [K] = E, E }"];

struct Writer {
    dice: Dice,
    loops: usize,
}

impl Writer {
    /// Fills in the places of some code; what is put there has places of its own, but not for long.
    fn fill(&mut self, code: &str, depth: usize) -> String {
        let mut filled = String::new();
        for c in code.chars() {
            let list = match c {
                'E' if depth >= DEEP => &NUMBERS[..PLAIN_NUMBERS],
                'E' => NUMBERS,
                'K' if depth >= DEEP => &KEYS[..PLAIN_KEYS],
                'K' => KEYS,
                'V' => VARIABLES,
                _ => {
                    filled.push(c);
                    continue;
                }
            };
            let part = self.dice.pick(list);
            filled.push_str(&self.fill(part, depth + 1));
        }
        filled
    }

    fn assignment(&mut self) -> String {
        let count = self.dice.roll(4) + 1;
        let (mut targets, mut values) = (Vec::new(), Vec::new());
        for _ in 0..count {
            if self.dice.roll(6) == 0 {
                targets.push(self.dice.pick(TABLES).to_owned());
                let table = self.dice.pick(NEW_TABLES);
                values.push(self.fill(table, 1));
            } else {
                let place = self.dice.pick(PLACES);
                targets.push(self.fill(place, 1));
                values.push(self.fill("E", 0));
            }
        }
        format!("{} = {}", targets.join(", "), values.join(", "))
    }

    fn block(&mut self, size: usize, depth: usize) -> String {
        let mut code = String::new();
        for _ in 0..size {
            let line = match self.dice.roll(14) {
                0 if depth < 2 => {
                    let test = self.fill("E < E", 1);
                    let (then, other) = (self.block(2, depth + 1), self.block(1, depth + 1));
                    format!("if {test} then\n{then}else\n{other}end")
                }
                1 if depth < 2 => {
                    let range = self.fill("i = E % 3, E % 3 + 1", 1);
                    format!("for {range} do\nd = d + i\n{}end", self.block(2, depth + 1))
                }
                2 if depth < 2 => {
                    self.loops += 1;
                    let n = format!("n{}", self.loops);
                    let test = self.fill("E % 4", 1);
                    let body = self.block(2, depth + 1);
                    format!(
                        "local {n} = 0\nwhile {n} < {test} and {n} < 3 do\n{n} = {n} + 1\n{body}end"
                    )
                }
                3 if depth < 2 => {
                    let list = self.fill("{ E, E, E }", 1);
                    format!(
                        "for k, x in ipairs({list}) do\ne, c = x, c + k\n{}end",
                        self.block(1, depth + 1)
                    )
                }
                4..=6 => self.fill("show(E, E, E, E)", 0),
                _ => self.assignment(),
            };
            code.push_str(&line);
            code.push_str("\nshow(a, b, c, d, e, s, g, o.n, t[1], t[2], t[3], t.x, u[1], u[2], u.x, w[1], w.x)\n");
        }
        code
    }

    fn program(&mut self) -> String {
        let mut text = START.to_owned();
        for f in 0..4 {
            let body = self.block(6, 0);
            let result = self.fill("return E, E, E", 0);
            text.push_str(&format!(
                "local function f{f}(a, b, c, t, u)\n{INNER}{body}{result}\nend\n"
            ));
            for given in [
                "1, 2, 3, { 1, 2, 3 }, { x = 4 }",
                "3, 1, 0.5, {}, { 7, 8, x = 9 }",
                "2, 2, 2, w, w",
            ] {
                text.push_str(&format!("show('ends', pcall(f{f}, {given}))\n"));
                text.push_str(&format!("show('ends', resumed(f{f}, {given}))\n"));
            }
        }
        text
    }
}

fn programs() -> Vec<Program> {
    let program = |seed: u64| {
        let mut writer = Writer {
            dice: Dice::new(seed),
            loops: 0,
        };
        Program {
            name: format!("order {seed}"),
            folder: env!("CARGO_MANIFEST_DIR").into(),
            chunk: "order.lua".to_owned(),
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
fn what_a_statement_reads_is_read_in_the_interpreters_order() {
    check("order", false);
}

#[test]
fn what_a_statement_reads_is_read_in_the_same_order_when_fuel_is_counted() {
    check("order_fuel", true);
}

/// The same as sources that show only when a program runs.
#[test]
fn the_same_programs_end_the_same_when_they_are_loaded_at_run_time() {
    Batch::launcher(false).check(&programs(), Program::interpret, &[PLAIN, STRESS]);
}
