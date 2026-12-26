//! Lists of values of every length go into calls and come out of them: to functions that take fewer or more, that pass
//! them on, wait before they return, or are one of several things that can be called.

#[allow(dead_code, reason = "each test uses a part of it")]
mod support;

use luagee_aot::compile::emit::Options;
use support::{Batch, Dice, PLAIN, Program, STRESS};

const PROGRAMS: u64 = 24;
const FUNCTIONS: usize = 12;

const START: &str = "
local function shown(x)
  local t = type(x)
  return (t == 'table' or t == 'function') and t or tostring(x)
end
local function show(...)
  local all = {}
  for i = 1, select('#', ...) do all[i] = shown((select(i, ...))) end
  print(select('#', ...), table.concat(all, ' '))
end
local function gives(n) if n > 0 then return n, gives(n - 1) end end
local function same(...) return ... end
local function waits(...)
  if coroutine.running() then coroutine.yield('waits') end
  return ...
end
local callable = setmetatable({}, { __call = function(self, ...) return select('#', ...), ... end })
local lists = { {}, { 1 }, { 1, 2, 3 }, { nil, 2 }, { 1, nil, 3, nil, 5 }, { 1, 2, 3, 4, 5, 6, 7, 8 } }
local text, object = 'key=value', { name = 'object' }
function object:own(...) return self.name, ... end
local function run(f)
  local ok, error = pcall(f)
  if not ok then print(error) end
  local thread = coroutine.create(f)
  while coroutine.status(thread) ~= 'dead' do show('thread', coroutine.resume(thread)) end
end
";

/// Code with places to fill in: `V` a value, `A` arguments, `F` a function there is by now, `M` a method, `N` a number.
const VALUES: &[&str] = &[
    "1",
    "'text'",
    "nil",
    "2.5",
    "true",
    "false",
    "#lists[N]",
    "(gives(N))",
    "(F(A))",
    "{ F(A) }",
    "select('#', F(A))",
];
const LISTS: &[&str] = &[
    "gives(N)",
    "gives(N)",
    "unpack(lists[N])",
    "unpack(lists[N])",
    "unpack(lists[N], 2)",
    "unpack(lists[N], 1, 3)",
    "text:find('=')",
    "text:byte(1, N)",
    "text:match('(%a+)=(%a+)')",
    "next(lists[N])",
    "math.frexp(8)",
    "same(A)",
    "waits(A)",
    "select(N, V, V, V)",
    "pcall(F, A)",
    "callable(A)",
    "object:M(A)",
    "F(A)",
    "F(A)",
];
const ENDS: &[&str] = &[
    "return P",
    "return P",
    "return P, V",
    "return A",
    "return F(A)",
    "return F(P)",
    "return object:M(P)",
    "return (F(P))",
    "return waits(P)",
    "local a, b, c = F(P) return c, b, a",
    "local all = { P, F(P) } return #all, unpack(all, 1, 4)",
    "show(P)",
    "if select('#', P) > 2 then return P end return V",
    "for i = 1, 2 do if i == 2 then return i, P end end",
];

struct Writer {
    dice: Dice,
    functions: usize,
    methods: usize,
    /// The parameters of the function being written, with its `...`.
    params: Vec<&'static str>,
}

impl Writer {
    fn list(&mut self, depth: usize) -> String {
        let mut values: Vec<String> = (0..self.dice.roll(4))
            .map(|_| self.fill("V", depth + 1))
            .collect();
        if self.dice.roll(4) > 0 {
            let last = self.dice.pick(if depth < 3 { LISTS } else { &LISTS[..11] });
            values.push(self.fill(last, depth + 1));
        }
        values.join(", ")
    }

    /// Fills in the places of some code; what is put there has places of its own, but not for long.
    fn fill(&mut self, code: &str, depth: usize) -> String {
        let mut filled = String::new();
        let single = |c: Option<char>| c.is_none_or(|c| !c.is_alphanumeric() && c != '_');
        let mut before = None;
        for (at, c) in code.char_indices() {
            let alone = single(before) && single(code[at + 1..].chars().next());
            before = Some(c);
            let part = match c {
                _ if !alone => None,
                'V' => {
                    let value = self
                        .dice
                        .pick(if depth < 3 { VALUES } else { &VALUES[..8] });
                    Some(self.fill(value, depth + 1))
                }
                'A' => Some(self.list(depth + 1)),
                'P' if self.params.is_empty() => Some("nil".to_owned()),
                'P' => Some(self.params.join(", ")),
                'F' => Some(match self.dice.roll(self.functions + 2) {
                    0 => "same".to_owned(),
                    1 => "gives".to_owned(),
                    f => format!("f{}", f - 1),
                }),
                'M' => Some(match self.dice.roll(self.methods + 1) {
                    0 => "own".to_owned(),
                    m => format!("m{m}"),
                }),
                'N' => Some((1 + self.dice.roll(6)).to_string()),
                _ => None,
            };
            match part {
                Some(part) => filled.push_str(&part),
                None => filled.push(c),
            }
        }
        // What an empty list of arguments leaves.
        filled.replace(", )", ")")
    }

    /// A function or a method, which the code after it can call.
    fn function(&mut self) -> String {
        self.params = ["p", "q", "r", "s", "t"][..self.dice.roll(6)].to_vec();
        if self.dice.roll(3) == 0 {
            self.params.push("...");
        }
        let params = self.params.join(", ");
        let body = self.dice.pick(ENDS);
        let body = self.fill(body, 0);
        if self.dice.roll(4) == 0 {
            self.methods += 1;
            return format!("function object:m{}({params}) {body} end\n", self.methods);
        }
        self.functions += 1;
        format!("local function f{}({params}) {body} end\n", self.functions)
    }

    fn call(&mut self) -> String {
        let code = self.dice.pick(&[
            "show(F(A))",
            "show(F(A))",
            "show(object:M(A))",
            "local a, b, c = F(A) show(a, b, c)",
            "local a, b, c = V, A show(a, b, c)",
            // The callee is one of several things.
            "for turn = 1, 3 do local f = turn == 1 and F or turn == 2 and callable or F show(f(A)) end",
            "for turn = 1, 2 do local f = turn == 1 and F or callable show(f(gives(N))) end",
        ]);
        format!("run(function() {} end)\n", self.fill(code, 0))
    }

    fn program(&mut self) -> String {
        let mut text = START.to_owned();
        (0..FUNCTIONS).for_each(|_| text.push_str(&self.function()));
        self.params.clear();
        (0..3 * FUNCTIONS).for_each(|_| text.push_str(&self.call()));
        text
    }
}

fn programs() -> Vec<Program> {
    let program = |seed: u64| Program {
        name: format!("values {seed}"),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "values.lua".to_owned(),
        text: Writer {
            dice: Dice::new(seed),
            functions: 0,
            methods: 0,
            params: Vec::new(),
        }
        .program()
        .into_bytes(),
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
fn calls_get_and_give_the_values_they_do_on_the_interpreter() {
    check("values", false);
}

#[test]
fn calls_that_count_fuel_get_and_give_the_same() {
    check("values_fuel", true);
}

/// The same as sources that show only when a program runs.
#[test]
fn the_same_programs_end_the_same_when_they_are_loaded_at_run_time() {
    Batch::launcher(false).check(&programs(), Program::interpret, &[PLAIN, STRESS]);
}

/// `tostring` and `%p` for every heap object kind must format with identical character widths and
/// prefixes across the interpreter and AOT (closed, left, and open/loaded).
#[test]
fn tostring_and_pointer_format_widths_match_across_interpreter_and_aot() {
    let closed_src = r#"
local function check(label, val, expected_prefix, expected_len)
    local s = tostring(val)
    local p = string.format("%p", val)
    assert(s:sub(1, #expected_prefix) == expected_prefix, label .. " prefix: " .. s)
    assert(#s == expected_len, label .. " tostring len: " .. #s .. " vs " .. expected_len .. " (" .. s .. ")")
    assert(s:match("^" .. expected_prefix .. "0x[1-5]%x%x%x%x%x%x%x%x%x%x%x%x%x%x%x%x$"), label .. " format: " .. s)
    assert(#p == 19, label .. " %p len: " .. #p .. " (" .. p .. ")")
    assert(p:match("^0x[1-5]%x%x%x%x%x%x%x%x%x%x%x%x%x%x%x%x$"), label .. " %p format: " .. p)
    print(label, #s, #p)
end
local tbl = { 1, 2, 3 }
local lua_fn = function(x) return x + 1 end
local ud = newproxy(true)
local co = coroutine.create(lua_fn)
check("table", tbl, "table: ", 26)
check("lua_fn", lua_fn, "function: ", 29)
check("builtin_fn", print, "function: builtin: ", 38)
check("userdata", ud, "userdata: ", 29)
check("thread", co, "thread: ", 27)
local str_p = string.format("%p", "hello")
assert(#str_p == 19 and str_p:match("^0x1%x%x%x%x%x%x%x%x%x%x%x%x%x%x%x%x$"), "str %p: " .. str_p)
assert(string.format("%p", nil) == "NULL")
assert(string.format("%p", true) == "NULL")
assert(string.format("%p", 42) == "NULL")
print("str_p", #str_p)
"#;
    let open_src = format!(
        "{closed_src}\nlocal dyn = assert(loadstring('return 1'))\ncheck('loaded_fn', dyn, 'function: ', 29)\n"
    );
    let closed_prog = Program {
        name: "tostring_widths_closed".to_owned(),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "tostring_widths.lua".to_owned(),
        text: closed_src.as_bytes().to_vec(),
    };
    let open_prog = Program {
        name: "tostring_widths_open".to_owned(),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "tostring_widths_open.lua".to_owned(),
        text: open_src.as_bytes().to_vec(),
    };
    let options = Options {
        fuel: true,
        ..Options::default()
    };
    let closed_slice = std::slice::from_ref(&closed_prog);
    Batch::build("tostring_widths", closed_slice, &options).check(
        closed_slice,
        Program::interpret,
        &[PLAIN],
    );
    Batch::build_left("tostring_widths_left", closed_slice, &options).check(
        closed_slice,
        Program::interpret,
        &[PLAIN],
    );
    Batch::launcher(true).check(&[open_prog], Program::interpret, &[PLAIN]);
}
