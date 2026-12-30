//! What is found does not depend on what the analysis does to take less time and memory.

use std::fmt::Write;
use std::path::{Path, PathBuf};

use super::super::Folders;
use super::super::emit::{self, Options};
use super::super::plan::Plan;
use super::*;

/// How an analysis is tried.
#[derive(Default)]
pub(super) struct Trial {
    /// Every function is walked in every pass.
    pub walks_all: bool,
    /// How many were not.
    pub repeated: usize,
}

/// The Rust made of a program, or why there is none.
fn printed(flow: &Flow<'_>, open: bool) -> String {
    if !flow.failures.is_empty() {
        let failures = flow.failures.iter();
        return failures
            .map(|failure| format!("{}\n", failure.what))
            .collect();
    }
    let options = Options {
        open,
        fuel: true,
        trace: true,
        ..Options::default()
    };
    emit::program(flow, &Plan::new(flow), &options).text
}

/// Analyses a program and hands over what was found. `prepare` comes before that.
fn analysed<T>(
    (folder, text): (&Path, &[u8]),
    open: bool,
    prepare: impl FnOnce(&mut Flow<'_>),
    found: impl FnOnce(&Flow<'_>) -> T,
) -> T {
    let mut hir = Hir::default();
    let main = hir.add_chunk(text, b"=main").expect("it parses");
    let mut folders = Folders(vec![folder.to_owned()]);
    let mut flow = Flow::new(hir, main, &mut folders);
    if open {
        flow.meet_strangers(&["shared.changes".to_owned()], false);
    }
    prepare(&mut flow);
    flow.run();
    found(&flow)
}

/// Functions that each fill a table with the records of `makers` constructors, more than are kept apart, and ask each for
/// the fields of all. One in so many is an object, with a method.
fn crowds(functions: usize, makers: usize, one_in: usize) -> String {
    let mut lua = "shared = { changes = 1 }\nlocal total = 0\n".to_owned();
    for f in 0..functions {
        writeln!(lua, "local function fill_{f}()\n  local all = {{}}").expect("text");
        for m in 0..makers {
            let (field, own) = (m % 7, f * makers + m);
            let method = match m % one_in {
                0 => format!(", run = function(self) return self.kind + {own} end"),
                _ => String::new(),
            };
            writeln!(
                lua,
                "  all[#all + 1] = {{ kind = {m}, f{f}_{field} = {own}{method} }}"
            )
            .expect("text");
        }
        let fields: Vec<String> = (0..7).map(|i| format!("(o.f{f}_{i} or 0)")).collect();
        let sum = fields.join(" + ");
        writeln!(
            lua,
            "  for _, o in ipairs(all) do
    total = total + o.kind + {sum}
    if o.run then total = total + o:run() end
  end
  return all
end"
        )
        .expect("text");
    }
    for f in 0..functions {
        writeln!(lua, "shared[{}] = fill_{f}()", f + 1).expect("text");
    }
    lua + "for i, all in ipairs(shared) do total = total + #all end\nprint(total)\n"
}

/// Programs whose functions go by more of each other's work than the types of places.
const ENTANGLED: [&str; 8] = [
    // Which fields a constructor sets counts until some function clears the table.
    "local clear = require('table.clear')
     local function make(x) return { a = x, b = { c = x } } end
     local function wipe(t) clear(t) end
     local kept = make(1)
     wipe(kept)
     for i = 1, 3 do
       local o = make(i)
       if i == 2 then wipe(o) end
       print(o.a, o.b and o.b.c, kept.a)
     end",
    // What is narrower than it seemed becomes known in one function after another.
    "local s = { v = 0 }
     local function a() s.a = math.min(s.v + 1, 10) end
     local function b() s.b = s.a + 1 end
     local function c() s.c = s.b * 2 end
     local function d() s.d = s.c + s.b end
     local function e() s.e = s.d % 7 end
     local function other() return s.v end
     for i = 1, 20 do e() d() c() b() a() e() s.v = s.e or 0 print(other()) end",
    // Fields that are listed before and after others are made.
    "local t = {}
     local function list() local n = 0 for k, v in pairs(t) do n = n + #k end return n end
     local function first() t.one = 1 end
     local function second() if t.one then t.two = 'x' end end
     local function third() if t.two then t.three = {} end end
     print(list()) first() print(list()) second() print(list()) third() print(list())",
    // The function that asks for its caller's globals.
    "local function ask() return getfenv(2) end
     local function one() return ask() end
     local function two() setfenv(1, { x = 1 }) return ask() end
     print(one() == _G, two().x)",
    // Modules under names that are only known in part.
    "package.preload['part.a'] = function(...) return { name = ... } end
     package.preload['part.b'] = function(...) return { name = ..., more = true } end
     for _, last in ipairs({ 'a', 'b', 'c' }) do
       local ok, m = pcall(require, 'part.' .. last)
       print(ok, ok and m.name, ok and m.more)
     end",
    // Metatables that are set late, and one with a finalizer.
    "local class = {}
     class.__index = class
     local function bare() return { n = 1 } end
     local function dress(o) return setmetatable(o, class) end
     local o = bare()
     print(o.get, dress(o).get)
     function class.get(self) return self.n end
     local proxy = newproxy(true)
     getmetatable(proxy).__gc = function() end
     print(o:get(), dress(bare()):get())",
    // One function calls whatever it is given.
    "local function call(f, ...) return pcall(f, ...) end
     local t = { x = 1 }
     for _, f in ipairs({ next, rawget, type, tostring, select, unpack, call, table.insert, string.rep }) do
       print(call(f, t, 'x'))
     end
     for word in ('a b c'):gmatch('%a') do print(word) end
     for a, b in ('a=1 b=2'):gmatch('(%a)=(%d)') do print(a, b) end",
    // A coroutine, and a variable that keeps what `type` said of another.
    "local function kinds(x)
       local kind = type(x)
       return function() if kind == 'number' then return x + 1 end return x end
     end
     local co = coroutine.wrap(function(a) while true do a = coroutine.yield(kinds(a)()) end end)
     print(co(1), co('two'), co(3))",
];

/// The programs of the repository that are compiled without any others.
fn programs() -> Vec<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let folders = [
        "luagee_aot/tests/changed",
        "luagee/tests/conformance",
        "../tools/bench",
    ];
    let mut found: Vec<PathBuf> = Vec::new();
    for folder in folders {
        let entries = std::fs::read_dir(root.join(folder)).expect("a folder");
        found.extend(entries.map(|entry| entry.expect("an entry").path()));
    }
    found.retain(|path| path.extension().is_some_and(|extension| extension == "lua"));
    found.sort();
    assert!(found.len() > 50, "{} programs", found.len());
    found
}

/// Checks that every program comes out the same when the analysis is prepared in another way.
fn check_the_same(prepare: impl Fn(&mut Flow<'_>)) {
    let here = Path::new("");
    let made = [crowds(3, 30, 3), crowds(4, 80, 2), crowds(4, 80, 20)];
    let made = made.into_iter().chain(ENTANGLED.map(str::to_owned));
    let made = made.map(|text| (here.to_owned(), text.into_bytes()));
    let read = programs().into_iter().map(|path| {
        let text = std::fs::read(&path).expect("a program");
        (path.parent().unwrap_or(here).to_owned(), text)
    });
    for (folder, text) in made.chain(read) {
        for open in [false, true] {
            let shown = |flow: &Flow<'_>| printed(flow, open);
            let usual = analysed((&folder, &text), open, |_| {}, shown);
            let other = analysed((&folder, &text), open, &prepare, shown);
            assert!(
                usual == other,
                "open={open}, a program of {}:\n{}",
                folder.display(),
                String::from_utf8_lossy(&text)
            );
        }
    }
}

/// All places that something of the analysis names.
fn named_places(flow: &Flow<'_>) -> Vec<LocId> {
    let mut named: Vec<LocId> = LASTING.to_vec();
    named.extend(&flow.vars);
    for info in &flow.infos {
        named.extend(&info.results);
        named.extend([info.rest, info.extra, info.env]);
    }
    let left = (0..flow.classes.len()).filter(|c| flow.class(*c) == *c && !flow.is_outside(*c));
    for c in left {
        named.extend(flow.places_of(c));
        named.extend(flow.classes[c].given.values().map(|given| given.stored));
    }
    named.extend(flow.carried.values().chain(flow.notes.values()));
    named
}

#[test]
fn places_of_united_classes_are_freed_and_given_out_again() {
    let text = crowds(12, 200, 40);
    for open in [false, true] {
        let program = (Path::new(""), text.as_bytes());
        let (made, there) = analysed(
            program,
            open,
            |_| {},
            |flow| (flow.spare.made as usize, flow.locs.len()),
        );
        assert!(
            there * 2 < made,
            "{there} places for {made} that were made, open={open}"
        );
    }
}

#[test]
fn a_free_place_holds_nothing_and_no_two_things_share_one() {
    let text = crowds(6, 80, 20);
    for open in [false, true] {
        let program = (Path::new(""), text.as_bytes());
        analysed(
            program,
            open,
            |_| {},
            |flow| {
                let mut named = named_places(flow);
                let count = named.len();
                named.sort_unstable();
                named.dedup();
                assert_eq!(named.len(), count, "some place has two names");
                assert!(!flow.spare.free.is_empty());
                for loc in &flow.spare.free {
                    assert!(flow.locs[*loc].is_free && flow.locs[*loc].is_blank());
                    assert!(named.binary_search(loc).is_err(), "{loc} is in use");
                }
            },
        );
    }
}

#[test]
fn programs_come_out_the_same_when_no_place_is_given_out_again() {
    check_the_same(|flow| flow.spare.hoards = true);
}

#[test]
fn programs_come_out_the_same_when_every_function_is_walked_in_every_pass() {
    check_the_same(|flow| flow.trial.walks_all = true);
}

#[test]
fn a_pass_repeats_the_walks_of_functions_that_nothing_changed_for() {
    let others =
        (0..50).map(|i| format!("local function f{i}(x) return x + {i} end print(f{i}({i}))\n"));
    let text: String = others.chain([ENTANGLED[1].to_owned()]).collect();
    for open in [false, true] {
        let program = (Path::new(""), text.as_bytes());
        let (walks, repeated) = analysed(
            program,
            open,
            |_| {},
            |flow| (flow.walks, flow.trial.repeated),
        );
        // As many as there are functions, over all passes but the first.
        assert!(
            repeated > 50,
            "{repeated} besides {walks} walks, open={open}"
        );
    }
}
