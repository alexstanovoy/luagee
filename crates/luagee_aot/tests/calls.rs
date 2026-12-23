//! Library functions are given arguments that are missing, nil, too many, or of another kind than they take. However
//! a call is written, a compiled one must give what the interpreter gives, or fail with the same error.

#[allow(dead_code, reason = "each test uses a part of it")]
mod support;

use luagee_aot::compile::emit::Options;
use support::{Batch, Dice, PLAIN, Program};

const PROGRAMS: u64 = 64;
const CALLS: usize = 48;

/// Prints what a call gives, without the addresses of what is in it.
const START: &str = "
local function show(x, inside)
  local t = type(x)
  if t == 'number' then return x ~= x and 'nan' or string.format('%.14g', x) end
  if t == 'string' then return string.format('%q', (x:gsub(': 0x%x+', ''))) end
  if t ~= 'table' then return t == 'boolean' and (x and 'true' or 'false') or t end
  if inside then return t end
  local fields = {}
  for k, v in next, x do fields[#fields + 1] = show(k, true) .. '=' .. show(v, true) end
  table.sort(fields)
  return '{' .. table.concat(fields, ' ') .. '}'
end
local function out(name, ...)
  local shown = {}
  for i = 1, select('#', ...) do shown[i] = show((select(i, ...))) end
  print(name, table.concat(shown, ' '))
end
";

/// A library: its functions, and the kinds the first arguments of most of them are of.
struct Library {
    prefix: &'static str,
    functions: &'static [&'static str],
    kinds: &'static [&'static [&'static str]],
}

const LIBRARIES: [Library; 8] = [
    Library {
        prefix: "string.",
        functions: &[
            "byte", "char", "find", "format", "gmatch", "gsub", "len", "lower", "match", "rep",
            "reverse", "sub", "upper",
        ],
        kinds: &[STRINGS, STRINGS, NUMBERS],
    },
    Library {
        prefix: "string.",
        functions: &["byte", "char", "find", "rep", "sub"],
        kinds: &[STRINGS, NUMBERS],
    },
    Library {
        prefix: "table.",
        functions: &[
            "clear", "concat", "foreach", "foreachi", "getn", "insert", "maxn", "move", "remove",
            "sort", "unpack",
        ],
        kinds: &[TABLES, NUMBERS, STRINGS, NUMBERS],
    },
    Library {
        prefix: "math.",
        functions: &[
            "abs", "acos", "atan2", "ceil", "exp", "floor", "fmod", "frexp", "ldexp", "log", "max",
            "min", "modf", "pow", "sqrt",
        ],
        kinds: &[NUMBERS],
    },
    Library {
        prefix: "bit.",
        functions: &[
            "arshift", "band", "bnot", "bor", "bswap", "bxor", "lshift", "rol", "ror", "rshift",
            "tobit", "tohex",
        ],
        kinds: &[NUMBERS],
    },
    Library {
        prefix: "",
        functions: &[
            "assert",
            "getmetatable",
            "ipairs",
            "next",
            "pairs",
            "pcall",
            "rawequal",
            "rawget",
            "rawset",
            "setmetatable",
            "tostring",
            "type",
            "unpack",
        ],
        kinds: &[TABLES, NUMBERS],
    },
    Library {
        prefix: "",
        functions: &["select", "tonumber"],
        kinds: &[NUMBERS, NUMBERS, STRINGS],
    },
    Library {
        prefix: "utf8.",
        functions: &["char", "codepoint", "len", "offset"],
        kinds: &[STRINGS, NUMBERS],
    },
];

/// The first [`MODEST`] ones are for functions that do as much as they are told.
const NUMBERS: &[&str] = &[
    "0",
    "1",
    "2",
    "3",
    "-1",
    "-2",
    "2.5",
    "-0.5",
    "7",
    "31",
    "33",
    "255",
    "0/0",
    "-0",
    "1e10",
    "-1e10",
    "2^53",
    "1/0",
    "-1/0",
    "4294967296",
];
const MODEST: usize = 14;
const EAGER: [&str; 7] = [
    "concat", "format", "insert", "move", "rep", "unpack", "foreachi",
];
const STRINGS: &[&str] = &[
    "''",
    "'abc'",
    "'hello world'",
    "'12'",
    "' 7 '",
    "'0x1f'",
    "'1e2'",
    "'%d'",
    "'%s|%5.1f'",
    "'(%a+)'",
    "'[a-c]*'",
    "'.'",
    "'%'",
    "'[a'",
    "'#'",
    "'\\0z'",
    "'\\195\\169'",
];
const TABLES: &[&str] = &[
    "{}",
    "{ 1, 2, 3 }",
    "{ 'x', 'y' }",
    "{ 3, 1, 2 }",
    "{ k = 1 }",
    "{ 1, nil, 3 }",
    "setmetatable({}, { __index = { 5, 6 }, __tostring = function() return 'T' end })",
];
const OTHERS: &[&str] = &[
    "nil",
    "nil",
    "true",
    "false",
    "function(a, b) return b, a end",
    "function(a, b) return a < b end",
    "math.max",
    "coroutine.create(print)",
];

struct Writer {
    dice: Dice,
    text: String,
}

impl Writer {
    fn argument(&mut self, library: &Library, name: &str, at: usize) -> &'static str {
        let kinds = [NUMBERS, STRINGS, TABLES, OTHERS];
        let kind = match self.dice.roll(4) {
            0 => kinds[self.dice.roll(kinds.len())],
            _ => library.kinds[at.min(library.kinds.len() - 1)],
        };
        let few = kind == NUMBERS && EAGER.contains(&name);
        self.dice.pick(if few { &kind[..MODEST] } else { kind })
    }

    fn arguments(&mut self, library: &Library, name: &str, count: usize) -> Vec<&'static str> {
        (0..count)
            .map(|at| self.argument(library, name, at))
            .collect()
    }

    fn call(&mut self, number: usize) {
        let library = &LIBRARIES[self.dice.roll(LIBRARIES.len())];
        let name = self.dice.pick(library.functions);
        let count = [0, 1, 1, 2, 2, 2, 3, 3, 4, 5][self.dice.roll(10)];
        let given = self.arguments(library, name, count).join(", ");
        let names = ["a", "b", "c", "d", "e"][..count].join(", ");
        let callee = format!("{}{name}", library.prefix);
        let label = format!("{number} {callee}");
        let comma = if count == 0 { "" } else { ", " };
        let code = match self.dice.roll(6) {
            0 => format!("out('{label}', pcall(function() return {callee}({given}) end))"),
            1 => format!("out('{label}', pcall(function() return ({callee}({given})) end))"),
            2 => format!(
                "out('{label}', pcall(function(...) return {callee}(...) end{comma}{given}))"
            ),
            3 => format!(
                "do\nlocal {} = {}\nout('{label}', pcall(function() local x = {callee}({names}) return x end))\nend",
                if count == 0 { "_" } else { &names },
                if count == 0 { "0" } else { &given },
            ),
            // Nothing uses what it gives.
            4 => format!(
                "out('{label}', pcall(function() local _ = {callee}({given}) return 'done' end))"
            ),
            // Called with arguments of several kinds, the function must take any.
            _ => {
                let other = self.arguments(library, name, count).join(", ");
                format!(
                    "do\nlocal function f({names}) return {callee}({names}) end\nout('{label} a', pcall(f{comma}{other}))\nout('{label} b', pcall(f{comma}{given}))\nend"
                )
            }
        };
        self.text.push_str(&code);
        self.text.push('\n');
    }
}

fn programs() -> Vec<Program> {
    let program = |seed: u64| {
        let mut writer = Writer {
            dice: Dice::new(seed),
            text: START.to_owned(),
        };
        (0..CALLS).for_each(|number| writer.call(number));
        Program {
            name: format!("calls {seed}"),
            folder: env!("CARGO_MANIFEST_DIR").into(),
            chunk: "calls.lua".to_owned(),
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
fn library_calls_with_any_arguments_give_what_the_interpreter_gives() {
    check("calls", false);
}

#[test]
fn library_calls_that_count_fuel_give_the_same() {
    check("calls_fuel", true);
}

/// The same as sources that show only when a program runs.
#[test]
fn the_same_programs_end_the_same_when_they_are_loaded_at_run_time() {
    Batch::launcher(false).check(&programs(), Program::interpret, &[PLAIN]);
}
