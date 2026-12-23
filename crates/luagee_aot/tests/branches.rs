//! Control that goes everywhere: nested loops left early, jumps, returns, errors and yields from inside them, closures
//! that keep a round's variables, and variables whose type is told by a test, or by where control came from.

#[allow(dead_code, reason = "each test uses a part of it")]
mod support;

use luagee_aot::compile::emit::Options;
use support::{Batch, Dice, PLAIN, Program, STRESS};

const PROGRAMS: u64 = 24;
/// How deep blocks nest.
const DEEP: usize = 4;

const START: &str = "
local steps = 0
local function step()
  steps = steps + 1
  if steps > 4000 then error('enough', 0) end
end
local function show(...)
  step()
  local shown = {}
  for i = 1, select('#', ...) do
    local x = select(i, ...)
    local t = type(x)
    shown[i] = (t == 'table' or t == 'function' or t == 'thread') and t or tostring(x)
  end
  print(table.concat(shown, ' '))
end
local function pause(...) if coroutine.running() then coroutine.yield(...) end return ... end
local function resumed(f, ...)
  local thread = coroutine.create(f)
  local results = { coroutine.resume(thread, ...) }
  while coroutine.status(thread) ~= 'dead' do
    show('yields', unpack(results, 1, 3))
    results = { coroutine.resume(thread, results[2]) }
  end
  return unpack(results, 1, 3)
end
local function count(n) local i = 0 return function() i = i + 1 if i <= n then return i, i * 2 end end end
local kept = {}
local function call(...)
  step()
  local f = kept[#kept]
  kept[#kept] = nil
  if f then return f(...) end
end
local outer, other = 0, nil
";

/// Values and tests with places to fill in: `X` a variable, `V` a value, `C` a test. The first few have no other places
/// than variables.
const PLAIN_VALUES: usize = 12;
const VALUES: &[&str] = &[
    "X",
    "X",
    "X",
    "X",
    "1",
    "2.5",
    "-1",
    "'text'",
    "'5'",
    "nil",
    "true",
    "false",
    "(X and V)",
    "(X or V)",
    "(X and V or V)",
    "(not X)",
    "(C)",
    "type(X)",
    "tostring(X)",
    "(tonumber(X) or V)",
    "(type(X) == 'number' and X + 1 or V)",
    "(type(X) == 'string' and #X or V)",
    "(pause(V))",
    "(select(2, V, V))",
    "({ V, V })[2]",
    "#kept",
];
const PLAIN_TESTS: usize = 7;
const TESTS: &[&str] = &[
    "X",
    "not X",
    "X == nil",
    "X ~= nil",
    "type(X) == 'number'",
    "type(X) == 'string'",
    "X == X",
    "X == V",
    "X ~= V",
    "type(X) == 'number' and X > 1",
    "type(X) ~= 'number' or X < 2",
    "C and C",
    "C or C",
    "not (C)",
    "steps % 2 == 0",
];

struct Writer {
    dice: Dice,
    /// The variables that can be seen, the innermost last.
    seen: Vec<String>,
    /// For each loop around the code, what is there to jump to, if it has a label.
    loops: Vec<Option<usize>>,
    names: usize,
    functions: usize,
}

impl Writer {
    fn new(seed: u64) -> Writer {
        Writer {
            dice: Dice::new(seed),
            seen: vec!["outer".to_owned(), "other".to_owned()],
            loops: Vec::new(),
            names: 0,
            functions: 0,
        }
    }

    fn number(&mut self) -> usize {
        self.names += 1;
        self.names
    }

    fn variable(&mut self) -> String {
        // Those near by, more often than not.
        let from = match self.dice.roll(3) {
            0 => 0,
            _ => self.seen.len().saturating_sub(4),
        };
        let at = from + self.dice.roll(self.seen.len() - from);
        self.seen[at].clone()
    }

    fn fill(&mut self, code: &str, depth: usize) -> String {
        let mut filled = String::new();
        let single = |c: Option<char>| c.is_none_or(|c| !c.is_alphanumeric() && c != '_');
        let mut before = None;
        for (at, c) in code.char_indices() {
            let alone = single(before) && single(code[at + 1..].chars().next());
            before = Some(c);
            let part = match c {
                _ if !alone => None,
                'X' => Some(self.variable()),
                'V' => {
                    let count = if depth > 2 {
                        PLAIN_VALUES
                    } else {
                        VALUES.len()
                    };
                    let part = self.dice.pick(&VALUES[..count]);
                    Some(self.fill(part, depth + 1))
                }
                'C' => {
                    let count = if depth > 2 { PLAIN_TESTS } else { TESTS.len() };
                    let part = self.dice.pick(&TESTS[..count]);
                    Some(self.fill(part, depth + 1))
                }
                _ => None,
            };
            match part {
                Some(part) => filled.push_str(&part),
                None => filled.push(c),
            }
        }
        filled
    }

    fn show(&mut self) -> String {
        let number = self.number();
        let values = self.fill("V, X, X", 1);
        format!("show({number}, {values})")
    }

    /// A block with variables of its own.
    fn block(&mut self, depth: usize) -> String {
        let seen = self.seen.len();
        let mut code = String::new();
        let least = if depth <= 1 { 6 } else { 2 };
        for _ in 0..self.dice.roll(3) + least {
            code.push_str(&self.statement(depth));
            code.push('\n');
        }
        self.seen.truncate(seen);
        code
    }

    /// The rounds of a loop, whose variables are `own`; it may have a label at its end, to jump to.
    fn rounds(&mut self, own: &[String], depth: usize) -> String {
        let seen = self.seen.len();
        self.seen.extend_from_slice(own);
        let label = (self.dice.roll(3) == 0).then(|| self.number());
        self.loops.push(label);
        let body = self.block(depth + 1);
        self.loops.pop();
        self.seen.truncate(seen);
        match label {
            Some(label) => format!("do\n{body}end\n::l{label}::\n"),
            None => body,
        }
    }

    fn function(&mut self, params: &[&str], depth: usize) -> String {
        let seen = self.seen.len();
        let loops = std::mem::take(&mut self.loops);
        self.seen.extend(params.iter().map(|p| (*p).to_owned()));
        let body = self.block(depth + 1);
        let given = self.fill("return V, X", 1);
        self.loops = loops;
        self.seen.truncate(seen);
        format!("({}, ...)\n{body}{given}\nend", params.join(", "))
    }

    fn looped(&mut self, depth: usize) -> String {
        let n = self.number();
        match self.dice.roll(6) {
            0 => {
                let test = self.fill("C", 2);
                let body = self.rounds(&[], depth);
                format!(
                    "local n{n} = 0\nwhile n{n} < 3 and ({test}) do\nn{n} = n{n} + 1\n{body}end"
                )
            }
            1 => {
                let round = format!("x{n}");
                let body = self.rounds(std::slice::from_ref(&round), depth);
                // The test sees the variables of the round.
                self.seen.push(round);
                let test = self.fill("C", 2);
                self.seen.pop();
                format!(
                    "local n{n} = 0\nrepeat\nn{n} = n{n} + 1\nlocal x{n} = n{n}\n{body}until n{n} >= 3 or ({test})"
                )
            }
            2 => {
                let range = self.dice.pick(&[
                    "1, 3",
                    "3, 1, -1",
                    "0.5, 2",
                    "1, #kept",
                    "2, 1",
                    "0, 1, 0.5",
                ]);
                let body = self.rounds(&[format!("i{n}")], depth);
                format!("for i{n} = {range} do\n{body}end")
            }
            3 => {
                let list = self.fill("{ V, V, V }", 1);
                let body = self.rounds(&[format!("k{n}"), format!("v{n}")], depth);
                let by = self.dice.pick(&["ipairs", "pairs"]);
                format!("for k{n}, v{n} in {by}({list}) do\n{body}end")
            }
            4 => {
                let body = self.rounds(&[format!("k{n}"), format!("v{n}")], depth);
                format!("for k{n}, v{n} in count(3) do\n{body}end")
            }
            _ => {
                let test = self.fill("C", 2);
                let body = self.block(depth + 1);
                format!(
                    "do\nlocal n{n} = 0\n::b{n}::\nn{n} = n{n} + 1\ndo\n{body}end\nif n{n} < 3 and ({test}) then goto b{n} end\nend"
                )
            }
        }
    }

    fn leave(&mut self) -> String {
        let test = self.fill("C", 1);
        let labels: Vec<usize> = self.loops.iter().flatten().copied().collect();
        let way = match self.dice.roll(8) {
            0..=2 if !self.loops.is_empty() => "break".to_owned(),
            3 | 4 if !labels.is_empty() => {
                format!("goto l{}", labels[self.dice.roll(labels.len())])
            }
            5 => self.fill("error(V, 0)", 2),
            6 if self.functions > 0 => {
                let f = self.dice.roll(self.functions);
                self.fill(&format!("return f{f}(V, X)"), 2)
            }
            _ => self.fill("return V, X, V", 1),
        };
        format!("if {test} then {way} end")
    }

    fn statement(&mut self, depth: usize) -> String {
        match self.dice.roll(22) {
            0..=2 => {
                let n = self.number();
                let line = self.fill(&format!("local x{n} = V"), 0);
                self.seen.push(format!("x{n}"));
                line
            }
            3 => {
                let n = self.number();
                self.seen.push(format!("x{n}"));
                let test = self.fill("C", 1);
                let line = self.fill(&format!("if {test} then x{n} = V end"), 1);
                format!("local x{n}\n{line}")
            }
            4..=6 => self.fill("X = V", 0),
            7 => self.fill("X, X = X, V", 1),
            8 if depth < DEEP => {
                let test = self.fill("C", 0);
                let (then, other) = (self.block(depth + 1), self.block(depth + 1));
                let more = match self.dice.roll(2) {
                    0 => format!(
                        "elseif {} then\n{}",
                        self.fill("C", 1),
                        self.block(depth + 1)
                    ),
                    _ => String::new(),
                };
                format!("if {test} then\n{then}{more}else\n{other}end")
            }
            9 if depth < DEEP => {
                let test = self.fill("C", 0);
                format!("if {test} then\n{}end", self.block(depth + 1))
            }
            10..=12 if depth < DEEP => self.looped(depth),
            13 if depth < DEEP => {
                format!("kept[#kept + 1] = function{}", self.function(&["p"], depth))
            }
            14 => self.fill("show('called', call(V, X))", 1),
            15 if depth < DEEP => {
                let body = self.function(&[], depth).replacen("(, ...)", "(...)", 1);
                format!("show('caught', pcall(function{body}))")
            }
            16 | 17 => self.leave(),
            18 => self.fill("X = ...", 0),
            19 => self.fill("show('rest', select('#', ...), ...)", 0),
            _ => self.show(),
        }
    }

    fn program(&mut self) -> String {
        let mut text = START.to_owned();
        for f in 0..4 {
            let body = self.function(&["a", "b"], 0);
            text.push_str(&format!("local function f{f}{body}\n"));
            self.functions = f + 1;
            for given in ["", "1, 'b', 3", "'a', nil, false, 4", "false, 2.5"] {
                text.push_str(
                    &format!("steps = 0\nshow('ends', pcall(f{f}, {given}))\n").replace(", )", ")"),
                );
            }
            text.push_str(&format!(
                "steps = 0\nshow('ends', pcall(resumed, f{f}, 1, 'b', 3))\n"
            ));
        }
        text.push_str("steps = 0\nwhile #kept > 0 do show('kept', pcall(call, 1, 2)) end\n");
        text
    }
}

fn programs() -> Vec<Program> {
    let program = |seed: u64| Program {
        name: format!("branches {seed}"),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "branches.lua".to_owned(),
        text: Writer::new(seed).program().into_bytes(),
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
fn control_goes_where_it_goes_on_the_interpreter() {
    check("branches", false);
}

#[test]
fn control_goes_the_same_ways_when_fuel_is_counted() {
    check("branches_fuel", true);
}

/// The same as sources that show only when a program runs.
#[test]
fn the_same_programs_end_the_same_when_they_are_loaded_at_run_time() {
    Batch::launcher(false).check(&programs(), Program::interpret, &[PLAIN, STRESS]);
}
