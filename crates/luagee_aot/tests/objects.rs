//! Objects of every kind, held in every way, while whatever is done makes others, or suspends the coroutine it is done in:
//! each must stay what it was for as long as something can ask it. With a collection at every chance, one that was let
//! go of too early is another by then.

#[allow(dead_code, reason = "each test uses a part of it")]
mod support;

use luagee_aot::compile::emit::Options;
use support::{Batch, Dice, PLAIN, Program, STRESS};

const PROGRAMS: u64 = 12;
/// How deep blocks and expressions nest.
const DEEP: usize = 3;

/// `new(kind, n)` makes an object that says it is `n` when `ask` asks it; all its operators make others.
const START: &str = "
local made, busy = 0, 0
local meta = {}
local function stir() for i = 1, 2 do local garbage = { i, { i } } end end
local function churn() stir() if busy == 0 and coroutine.running() then coroutine.yield() end end
local function still(f) return function(...) busy = busy + 1 local result = f(...) busy = busy - 1 return result end end
local function table_of(n)
  made = made + 1
  return setmetatable({ id = n, inner = { n } }, meta)
end
local function new(kind, n)
  churn()
  if kind == 1 then return table_of(n) end
  if kind == 2 then local own = { n } return function() churn() return own[1] end end
  if kind == 3 then return 'a string of its own, not a short one: ' .. n end
  if kind == 4 then
    local own = { n }
    return coroutine.wrap(function() while true do stir() coroutine.yield(own[1]) end end)
  end
  if kind == 5 then
    local proxy = newproxy(true)
    getmetatable(proxy).__index = { id = n }
    return proxy
  end
  return n
end
local function ask(x)
  local kind = type(x)
  if kind == 'table' then return x.inner and x.id == x.inner[1] and x.id or 'broken' end
  if kind == 'function' then return x() end
  if kind == 'string' then return (x:gsub('a string of its own, not a short one: ', '')) end
  if kind == 'userdata' then return x.id end
  return x
end
local function show(...)
  local shown = {}
  for i = 1, select('#', ...) do shown[i] = tostring(ask((select(i, ...)))) end
  print(table.concat(shown, ' '))
end
local function number(x) return tonumber(ask(x)) or 0 end
local function add(a, b) return table_of((number(a) + number(b)) % 1000) end
for _, event in ipairs({ '__add', '__sub', '__mul', '__concat' }) do meta[event] = add end
meta.__unm = function(a) return table_of(-number(a)) end
meta.__call = function(self, x) churn() return self, x, table_of(number(x)) end
meta.__eq = function(a, b) churn() return a.id == b.id end
meta.__lt = function(a, b) churn() return a.id < b.id end
meta.__tostring = function(self) churn() return 'shown ' .. self.id end
meta.__index = function(self, key) churn() return key == 'other' and table_of(rawget(self, 'id')) or nil end
meta.__newindex = function(self, key, value) churn() rawset(self, key, value) end
local function second(_, x) churn() return x end
local function pair(a, b) churn() return b, a end
local function pass(...) churn() return ... end
local function first(t) churn() return t[1] end
local function fail(x) churn() error(x, 0) end
local function each(...)
  local list, i = { ... }, 0
  return function() i = i + 1 churn() if list[i] ~= nil then return i, list[i] end end
end
local function resumed(f, ...)
  local thread = coroutine.create(f)
  local results = { coroutine.resume(thread, ...) }
  while coroutine.status(thread) ~= 'dead' do stir() results = { coroutine.resume(thread) } end
  return unpack(results, 1, 4)
end
local shared, list = new(1, 100), { new(2, 101), new(3, 102) }
";

/// An object, with places to fill in: `O` another, `X` a variable that holds one, `N` a number of its own, `T` one that is
/// a table. The first few have no other places than variables and numbers.
const PLAIN_OBJECTS: usize = 11;
const OBJECTS: &[&str] = &[
    "X",
    "X",
    "X",
    "X",
    "new(1, N)",
    "new(2, N)",
    "new(3, N)",
    "new(4, N)",
    "new(5, N)",
    "table_of(N)",
    "(...)",
    "second(O, O)",
    "(pair(O, O))",
    "(select(2, pass(O, O)))",
    "(T + O)",
    "(O - T)",
    "(-T)",
    "(T .. O)",
    "(T .. T .. O)",
    "T.other",
    "(select(3, T(O)))",
    "(select(2, T(O)))",
    "(O == O and O or O)",
    "(T < T and O or O)",
    "({ O, O })[2]",
    "({ O, k = O, O }).k",
    "(select(2, pcall(second, O, O)))",
    "(select(2, pcall(fail, O)))",
    "(function(a, b) churn() return b or a end)(O, O)",
    "(function(...) local a = O churn() return select(1, ...) end)(O, O)",
    "coroutine.wrap(function(a) local b = coroutine.yield() churn() return a end)(O) or X",
    "(tostring(T):sub(1, 5) == 'shown' and O or 0)",
    // The last thing to use a variable is a closure, made after others came and went.
    "(function(a, ...) local own = O churn() return function() churn() return own or a end end)(O)()",
    "(function(a, b) churn() return pcall(function() churn() return a end) and (function() return b end)() end)(O, O)",
    "(function(a, b) churn() return coroutine.wrap(function() churn() return b end)() end)(O, O)",
    "(list[1 + N % 3] or O)",
];
const TABLES: &[&str] = &["table_of(N)", "add(X, X)", "add(N, X)"];

/// Statements of small functions, most of which call nothing: `T` a table in sight, `S` a string, `F` a function, `N` a
/// number. `t`, `s` and `f` stand for new ones.
const QUIET: &[&str] = &[
    "local t = { N }",
    "local t = { N, T }",
    "local t = T",
    "local s = 'a string made here, and not a short one: ' .. N .. T[1]",
    "local f = function() return T[1] end",
    "local f = function() n = n + T[1] return S end",
    "local f = function() T = { N } return T[1] end",
    "T = { N }",
    "T = { N, T }",
    "T = T",
    "T, T = T, { N }",
    "T[1] = N",
    "T[2] = T",
    "S = S .. T[1]",
    "n = n + T[1]",
    "n = n + #S",
    "do local other = { N } n = n + other[1] end",
];
const LOUD: &[&str] = &[
    "churn()",
    "churn()",
    "pcall(churn)",
    "n = n + first(T)",
    "T = pass(T)",
    "S = pass(S)",
    "n = n + number(F())",
    "T, S = pass({ N }, S)",
    "n = n + #(S .. pass('x')) + T[1]",
    "T = { first(T), pass(T) }",
];

/// A program that can tell when something is collected has its variables let go of what they hold as soon as they can.
const WATCHES: &str = "local watches = setmetatable({}, { __mode = 'k' })\n";

struct Writer {
    dice: Dice,
    /// The variables that can be seen, and the functions.
    seen: Vec<String>,
    closures: Vec<String>,
    names: usize,
    functions: usize,
}

impl Writer {
    fn name(&mut self, letter: char) -> String {
        self.names += 1;
        format!("{letter}{}", self.names)
    }

    fn variable(&mut self) -> String {
        let at = self.dice.roll(self.seen.len());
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
                'N' => {
                    self.names += 1;
                    Some(self.names.to_string())
                }
                'T' => {
                    let part = self.dice.pick(TABLES);
                    Some(self.fill(part, depth + 1))
                }
                'O' => {
                    let count = if depth >= DEEP {
                        PLAIN_OBJECTS
                    } else {
                        OBJECTS.len()
                    };
                    let part = self.dice.pick(&OBJECTS[..count]);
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

    fn block(&mut self, size: usize, depth: usize) -> String {
        let (seen, closures) = (self.seen.len(), self.closures.len());
        let mut code = String::new();
        for _ in 0..size {
            code.push_str(&self.statement(depth));
            code.push('\n');
        }
        code.push_str(&self.fill("show(X, X, X)\n", 1));
        self.seen.truncate(seen);
        self.closures.truncate(closures);
        code
    }

    /// A block in which some more variables can be seen.
    fn block_with(&mut self, own: &[&str], size: usize, depth: usize) -> String {
        let seen = self.seen.len();
        self.seen.extend(own.iter().map(|name| (*name).to_owned()));
        let code = self.block(size, depth);
        self.seen.truncate(seen);
        code
    }

    fn statement(&mut self, depth: usize) -> String {
        match self.dice.roll(24) {
            0..=4 => {
                let name = self.name('x');
                let line = self.fill(&format!("local {name} = O"), 0);
                self.seen.push(name);
                line
            }
            5 | 6 => self.fill("X = O", 0),
            7 => self.fill("X, X = X, O", 1),
            8 => self.fill("X, X = pair(O, O)", 1),
            9 => self.fill("list[1 + N % 3] = O", 0),
            10 => self.fill("list = { O, O, unpack(list, 1, 2) }", 1),
            11 => self.fill("table.insert(list, 1, O) show(table.remove(list), O)", 1),
            12 => self.fill("show(O, O, O)", 0),
            13 => self.fill("table.sort(list, still(function(a, b) churn() return number(a) < number(b) end)) show(unpack(list))", 0),
            14 => {
                let given = self.fill("(('ab'):gsub('.', still(function(c, ...) churn() return c .. number(O) end)))", 1);
                format!("show({given})")
            }
            // A closure that takes what can be seen now, and is called at once, later, or by another.
            15 | 16 => {
                let name = self.name('f');
                let body = self.block_with(&["p"], 1, DEEP);
                let result = self.fill("X", 1);
                let line = format!("local function {name}(p, ...)\nchurn()\n{body}return {result}\nend");
                let called = self.fill(&format!("show({name}(O), select(2, pcall({name}, O)))"), 1);
                self.closures.push(name);
                format!("{line}\n{called}")
            }
            17 if depth < DEEP => {
                let name = self.name('i');
                let body = self.block(2, depth + 1);
                format!("for {name} = 1, 2 do\n{body}end")
            }
            18 if depth < DEEP => {
                let values = self.fill("O, O", 1);
                let body = self.block_with(&["v"], 2, depth + 1);
                let by = self.dice.pick(&["each(", "ipairs({ "]);
                let end = if by == "each(" { ")" } else { " })" };
                format!("for k, v in {by}{values}{end} do\n{body}end")
            }
            19 if depth < DEEP => {
                let test = self.fill("number(O) % 2 == 0", 1);
                let (then, other) = (self.block(2, depth + 1), self.block(1, depth + 1));
                format!("if {test} then\n{then}else\n{other}end")
            }
            20 if depth < DEEP => {
                let name = self.name('n');
                let body = self.block(2, depth + 1);
                format!("local {name} = 0\nrepeat\n{name} = {name} + 1\n{body}until {name} == 2")
            }
            21 if self.functions > 0 => {
                let f = self.dice.roll(self.functions);
                self.fill(&format!("show(work{f}(O, O, O))"), 1)
            }
            22 => {
                let name = self.name('t');
                let body = self.block_with(&["a"], 1, DEEP);
                let line = self.fill(&format!("local {name} = coroutine.create(function(a, ...)\ncoroutine.yield(X)\n{body}return a, X\nend)"), 1);
                let uses = self.fill(&format!("show(select(2, coroutine.resume({name}, O, O)))\nX = O\nshow(select(2, coroutine.resume({name})))"), 1);
                format!("{line}\n{uses}")
            }
            _ if self.closures.is_empty() => self.fill("show(X, X)", 0),
            _ => {
                let at = self.dice.roll(self.closures.len());
                let name = self.closures[at].clone();
                self.fill(&format!("X = {name}(O, O) show(X)"), 1)
            }
        }
    }

    /// Some of a small function's statements; `seen` are its variables, by the letter their names begin with.
    fn few(&mut self, size: usize, depth: usize, seen: &mut Vec<String>) -> String {
        let mut code = String::new();
        let before = seen.len();
        for _ in 0..size {
            let line = match self.dice.roll(12) {
                0..=6 => self.dice.pick(QUIET),
                7 | 8 => self.dice.pick(LOUD),
                _ if depth == 2 => self.dice.pick(QUIET),
                way => {
                    let (i, body) = (self.name('i'), self.few(3, depth + 1, seen));
                    code.push_str(&match (way, self.dice.roll(4)) {
                        (9, _) => format!("if n % 2 == {} then\n{body}end\n", self.dice.roll(2)),
                        (_, 0) => format!("for {i} = 1, 3 do\n{body}end\n"),
                        (_, 1) => format!(
                            "for {i} = 1, 3 do\n{body}if n % 3 == {i} then break end\nend\n"
                        ),
                        (_, 2) => {
                            format!("local {i} = 0\nwhile {i} < 3 do\n{i} = {i} + 1\n{body}end\n")
                        }
                        _ => {
                            format!("local {i} = 0\nrepeat\n{i} = {i} + 1\n{body}until {i} == 3\n")
                        }
                    });
                    continue;
                }
            };
            let mut own = None;
            let mut filled = String::new();
            for (at, c) in line.char_indices() {
                let next = line[at + 1..].chars().next();
                let is_name = matches!(c, 't' | 's' | 'f')
                    && next == Some(' ')
                    && line[..at].ends_with("local ");
                match c {
                    _ if is_name => {
                        let name = self.name(c);
                        filled.push_str(&name);
                        own = Some(name);
                    }
                    'T' | 'S' | 'F' => {
                        let letter = c.to_ascii_lowercase();
                        let fit: Vec<&String> = seen
                            .iter()
                            .filter(|name| name.starts_with(letter))
                            .collect();
                        filled.push_str(fit[self.dice.roll(fit.len())]);
                    }
                    'N' => {
                        self.names += 1;
                        filled.push_str(&(self.names % 90 + 10).to_string());
                    }
                    c => filled.push(c),
                }
            }
            seen.extend(own);
            code.push_str(&filled);
            code.push('\n');
        }
        seen.truncate(before);
        code
    }

    /// A function with few statements, so that little else keeps what a mistake lets go of.
    fn small(&mut self) -> String {
        let f = self.name('w');
        let mut seen: Vec<String> = ["t", "t0", "s0", "f0"].map(str::to_owned).to_vec();
        let size = self.dice.roll(5) + 2;
        let body = self.few(size, 0, &mut seen);
        let end = [
            "return n, t[1], f0()",
            "return n, t0[1], s0",
            "return n",
            "return n, function() return t[1], s0 end",
        ];
        let end = self.dice.pick(&end);
        format!(
            "local function {f}(n, t, t0, s0, f0)\n{body}{end}\nend\nfor n = 0, 1 do\nlocal own = {{ n }}\n\
             local a, b, c = {f}(n, {{ 1 }}, {{ 2 }}, 'given ' .. n, function() return own[1] end)\n\
             if type(b) == 'function' then b, c = b() end\nprint(a, b, c)\nend\n\
             show(resumed({f}, 1, {{ 1 }}, {{ 2 }}, 'given', function() return 5 end))\n"
        )
    }

    fn program(&mut self) -> String {
        let mut text = START.to_owned();
        for _ in 0..24 {
            // So many local variables of the chunk are too many.
            text.push_str(&format!("do\n{}end\n", self.small()));
        }
        for f in 0..4 {
            let body = self.block_with(&["a", "b", "shared"], 9, 0);
            let results = self.fill("return X, O, X", 1);
            // The function's own variables are gone where it ends: only its parameters can be told.
            text.push_str(&format!(
                "local function work{f}(a, b, ...)\n{body}{results}\nend\n"
            ));
            self.functions = f + 1;
            text.push_str(&self.fill(
                &format!("show(pcall(work{f}, new(1, N), new(2, N), new(3, N)))\n"),
                0,
            ));
            text.push_str(&format!("show(pcall(work{f}, 1, 'two', new(4, 3), nil))\n"));
            text.push_str(&format!(
                "show(resumed(work{f}, new(1, 1), new(2, 2), new(3, 3)))\n"
            ));
        }
        text.push_str("show(shared, unpack(list)) print(made)\n");
        text
    }
}

fn programs() -> Vec<Program> {
    let program = |seed: u64| {
        let mut writer = Writer {
            dice: Dice::new(seed),
            seen: vec!["shared".to_owned()],
            closures: Vec::new(),
            names: 0,
            functions: 0,
        };
        Program {
            name: format!("objects {seed}"),
            folder: env!("CARGO_MANIFEST_DIR").into(),
            chunk: "objects.lua".to_owned(),
            text: match seed % 2 {
                0 => writer.program().into_bytes(),
                _ => (WATCHES.to_owned() + &writer.program()).into_bytes(),
            },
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
fn objects_stay_what_they_are_while_others_come_and_go() {
    check("objects", false);
}

#[test]
fn objects_stay_what_they_are_when_fuel_is_counted() {
    check("objects_fuel", true);
}

/// The same as sources that show only when a program runs.
#[test]
fn the_same_programs_end_the_same_when_they_are_loaded_at_run_time() {
    Batch::launcher(false).check(&programs(), Program::interpret, &[PLAIN, STRESS]);
}
