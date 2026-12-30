//! Programs with more functions and tables than the analysis follows one by one. Compiled, they do what they do in the
//! interpreter, and spend the same fuel.

#![cfg(feature = "compiler")]

#[allow(dead_code, reason = "each test uses a part of it")]
mod support;

use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use luagee_aot::compile::Folders;
use luagee_aot::compile::emit::{self, Options};
use luagee_aot::compile::flow::{Flow, Repetition};
use luagee_aot::compile::hir::Hir;
use luagee_aot::compile::plan::Plan;
use luagee_aot::compile::project::Build;
use support::{Program, SCRUBBED_AOT_ENV, check_all_modes};

fn program(name: &str, text: String) -> Program {
    Program {
        name: name.to_owned(),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: format!("{name}.lua"),
        text: text.into_bytes(),
    }
}

/// Calls that may reach any of `count` functions, those of two tables or library functions among them.
fn many_functions(count: usize) -> String {
    let mut lua = "local plain, picked = {}, {}\n".to_owned();
    for i in 0..count {
        writeln!(lua, "plain[{}] = function(x) return x + {i} end", i + 1).expect("text");
        if i % 3 == 0 {
            writeln!(
                lua,
                "picked[#picked + 1] = function(x) return x * 2 - {i} end"
            )
            .expect("text");
        }
    }
    lua + "picked[#picked + 1] = math.abs
local function pick(i)
  if i % 2 == 0 then return plain[i % #plain + 1] end
  return picked[i % #picked + 1]
end
local total = 0
for i = 1, 5000 do total = (total + pick(i)(i)) % 1000003 end
print(total, #plain, #picked)
local seen = {}
for _, f in ipairs(plain) do seen[f] = true end
for _, f in ipairs(picked) do seen[f] = true end
local count = 0
for f in pairs(seen) do count = count + (type(f) == 'function' and 1 or 0) end
print(count)
"
}

#[test]
fn calls_that_may_reach_hundreds_of_functions_reach_the_right_one() {
    let programs = [("few", 20), ("many", 250)]
        .map(|(name, count)| program(&format!("functions_{name}"), many_functions(count)));
    check_all_modes("analysis_functions", &programs);
}

/// Functions that each fill a table with what `makers` constructors make, records and a few objects, ask all of them for
/// the fields of each, and change some.
fn many_constructors(functions: usize, makers: usize) -> String {
    let mut lua = "local total, kept = 0, {}\n".to_owned();
    for f in 0..functions {
        writeln!(lua, "kept[{}] = function(all)", f + 1).expect("text");
        for m in 0..makers {
            let own = f * makers + m;
            let method = match m % 9 {
                0 => format!(", run = function(self, x) return self.kind * x + {own} end"),
                1 => ", name = 'x', next = {}".to_owned(),
                _ => String::new(),
            };
            let field = m % 5;
            writeln!(
                lua,
                "  all[#all + 1] = {{ kind = {m}, f{f}_{field} = {own}{method} }}"
            )
            .expect("text");
        }
        writeln!(
            lua,
            "  for i, o in ipairs(all) do
    total = total + o.kind + (o.f{f}_0 or 1) + (o.f{f}_1 or 2) + (o.f{f}_2 or 3) + (o.f{f}_3 or 4) + (o.f{f}_4 or 5)
    if o.run then total = total + o:run(i) end
    if o.next then o.next.last = o.name .. i end
    if i % 4 == 0 then o.kind, o.late_{f} = o.kind + 0.5, i end
  end
  return all
end"
        )
        .expect("text");
    }
    lua + "for round = 1, 3 do
  for i, fill in ipairs(kept) do
    local all = fill({})
    for _, o in ipairs(all) do
      total = total + o.kind
      if o.next then total = total + #o.next.last end
    end
    print(round, i, #all, total)
  end
end
"
}

#[test]
fn tables_of_more_constructors_than_are_kept_apart_keep_their_own_fields() {
    let programs = [("some", 1, 40), ("many", 2, 80)].map(|(name, functions, makers)| {
        let text = many_constructors(functions, makers);
        program(&format!("constructors_{name}"), text)
    });
    check_all_modes("analysis_constructors", &programs);
}

/// Programs in which much seems possible that is not, which turns out in one function after another.
const NARROWED: [(&str, &str); 6] = [
    (
        "late_asker",
        "local _ = _G.secret
local s = { a = 1, b = 2 }
local function step1()
  if not s.flag then s.a = 99 end
  s.a = 1
end
local function step2() s.b = s.a + 1 end
local function gate() local e = getfenv(s.a) return e end
local ask
local function caller1(k)
  setfenv(1, { secret = 42, setfenv = setfenv })
  if k == 1 then return 0 end
  local _ = gate()
  if _ then local r = ask() return r end
  return 0
end
ask = function()
  local e = getfenv(s.b)
  return e and e.secret or 0
end
local function caller2() local r = ask() return r end
s.flag = true
for i = 1, 2 do step1() step2() print(caller1(i), caller2()) end
",
    ),
    (
        "chain",
        "local s = { v = 0 }
local function a() s.a = math.min(s.v + 1, 10) end
local function b() s.b = s.a + 1 end
local function c() s.c = s.b * 2 end
local function d() s.d = s.c + s.b end
local function e() s.e = s.d % 7 end
s.a, s.b, s.c, s.d, s.e = 0, 0, 0, 0, 0
for i = 1, 40 do
  e() d() c() b() a() e()
  s.v = s.e
  if i % 10 == 0 then print(s.a, s.b, s.c, s.d, s.e, s.v) end
end
",
    ),
    (
        "cleared",
        "local clear = require('table.clear')
local function make(x) return { a = x, b = { c = x } } end
local function wipe(t) clear(t) end
local kept = make(1)
print(kept.a, kept.b.c)
wipe(kept)
print(kept.a, kept.b)
for i = 1, 4 do
  local o = make(i)
  if i % 2 == 0 then wipe(o) end
  print(o.a, o.b and o.b.c, kept.a)
end
",
    ),
    (
        "listed",
        "local t = {}
local function list() local n, k = 0, 0 for name, v in pairs(t) do n, k = n + #name, k + 1 end return n, k end
local function first() t.one = 1 end
local function second() if t.one then t.second = 'x' end end
local function third() if t.second then t.thirdly = {} end end
print(list()) first() print(list()) second() print(list()) third() print(list())
t.one = nil
second() print(list())
",
    ),
    (
        "dressed",
        "local class = {}
class.__index = class
local function bare() return { n = 1 } end
local function dress(o) return setmetatable(o, class) end
local o = bare()
print(o.get, dress(o).get)
function class.get(self) return self.n end
print(o:get(), dress(bare()):get())
local other = bare()
print(other.get, pcall(function() return other:get() end) == false)
",
    ),
    (
        "kinds",
        "local function kinds(x)
  local kind = type(x)
  return function() if kind == 'number' then return x + 1 end return x end
end
local co = coroutine.wrap(function(a) while true do a = coroutine.yield(kinds(a)()) end end)
print(co(1), co('two'), co(3.5))
for word in ('a bc d'):gmatch('%a+') do print(word) end
for a, b in ('a=1 b=2'):gmatch('(%a)=(%d)') do print(a, b + 1) end
",
    ),
];

fn narrowed() -> [Program; NARROWED.len()] {
    NARROWED.map(|(name, text)| program(&format!("narrowed_{name}"), text.into()))
}

#[test]
fn programs_that_turn_out_narrower_than_they_seemed_do_the_same() {
    check_all_modes("analysis_narrowed", &narrowed());
}

fn options(open: bool) -> Options {
    Options {
        open,
        closed: !open,
        ..Options::default()
    }
}

/// The Rust made of a program by an analysis that does so about functions nothing changed for.
fn translated(program: &Program, open: bool, repetition: Repetition) -> String {
    let mut hir = Hir::default();
    let chunk = format!("@{}", program.chunk);
    let main = hir.add_chunk(&program.text, chunk.as_bytes());
    let mut folders = Folders(vec![program.folder.clone()]);
    let mut flow = Flow::new(hir, main.expect("it parses"), &mut folders);
    if open {
        flow.meet_strangers(&[], false);
    }
    flow.repetition = repetition;
    flow.run();
    assert!(flow.failures.is_empty(), "{:?}", flow.failures);
    emit::program(&flow, &Plan::new(&flow), &options(open)).text
}

#[test]
fn programs_come_out_the_same_whether_walks_are_repeated_or_not() {
    for program in narrowed() {
        for open in [false, true] {
            let usual = program.translate(&options(open)).expect("it compiles");
            for repetition in [Repetition::Walk, Repetition::Check, Repetition::Perform] {
                assert!(
                    translated(&program, open, repetition) == usual,
                    "{}, open={open}, {repetition:?}",
                    program.name
                );
            }
        }
    }
}

/// Builds programs from their Rust into one executable, which is told the name of one.
fn built(name: &str, programs: &[(String, String)], open: bool) -> PathBuf {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join("aot");
    let build = Build {
        name: format!("test-{name}"),
        folder: folder.join(name),
        target: folder.join(if open { "target_open" } else { "target" }),
        level: 1,
        whole: false,
        processor: "native".to_owned(),
        system: None,
        fuel: false,
        open,
    };
    build.write(programs).expect("the project's files");
    build.run().expect("the generated code builds")
}

#[test]
fn programs_do_the_same_when_the_deeds_of_walks_are_performed_without_them() {
    let programs = narrowed();
    for (mode, open) in [("closed", false), ("open", true)] {
        let performed = |program: &Program| {
            let text = translated(program, open, Repetition::Perform);
            (program.name.clone(), text)
        };
        let texts: Vec<(String, String)> = programs.iter().map(performed).collect();
        let executable = built(&format!("analysis_performed_{mode}"), &texts, open);
        for program in &programs {
            let mut command = Command::new(&executable);
            for name in SCRUBBED_AOT_ENV {
                command.env_remove(name);
            }
            let output = command.arg(&program.name).output().expect("it runs");
            let (expected, name) = (program.interpret(), &program.name);
            assert_eq!(expected.error, None, "{mode}/{name}");
            assert_eq!(
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&expected.printed),
                "{mode}/{name}"
            );
            assert!(output.status.success(), "{mode}/{name}: {output:?}");
        }
    }
}
