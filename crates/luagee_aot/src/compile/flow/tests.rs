//! What is found does not depend on what the analysis does to take less time and memory.

use std::cell::Cell;
use std::fmt::Write;
use std::path::{Path, PathBuf};

use super::super::emit::{self, Options};
use super::super::plan::Plan;
use super::super::{Folders, Resolver, Source};
use super::builtins::{GUESSED_TEXT, GUESSES};
use super::host::{Given, Host};
use super::*;

/// What is counted of an analysis.
#[derive(Default)]
pub(super) struct Trial {
    /// The functions, over all passes, that nothing changed for since their last walk.
    pub repeated: usize,
    /// How many times `find_known` followed an interned set of objects.
    pub known_sets: usize,
    /// How many times `unset::Search` followed an interned set of tables.
    pub unset_sets: Cell<usize>,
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

/// All that the last pass found, more than the Rust shows.
fn state(flow: &Flow<'_>) -> String {
    let mut text = format!("{:?}\n{:?}\n{:?}\n", flow.types, flow.seen, flow.failures);
    for place in &flow.locs {
        let written = (place.writes, place.write);
        writeln!(text, "{:?} {written:?}", place.ty).expect("text");
    }
    for info in &flow.infos {
        let flags = [info.reached, info.escapes, info.once, info.repeats];
        writeln!(text, "{flags:?} {:?} {:?}", info.callers, info.asked).expect("text");
    }
    for class in &flow.classes {
        let marks = [class.bare, class.needs_meta, class.listed, class.measured];
        let more = [class.dynamic, class.computed, class.once];
        let born: BTreeSet<&Name> = class.born.iter().collect();
        writeln!(text, "{marks:?} {more:?} {born:?}").expect("text");
    }
    let host_calls: BTreeSet<&usize> = flow.host_calls.iter().collect();
    let strangers = flow.strangers.as_ref().map(|s| s.found());
    writeln!(text, "{host_calls:?} {strangers:?}").expect("text");
    text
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

/// `ask` asks for its caller's globals only once it is known that `s.b` is 2: before that, `gate` seems to fail in
/// `caller1`, which seems not to call it either. All else that `caller1` goes by is settled by then.
const LATE_ASKER: &str = "local _ = _G.secret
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
     for i = 1, 2 do step1() step2() print(caller1(i), caller2()) end";

/// Programs whose functions go by more of each other's work than the types of places.
const ENTANGLED: [&str; 10] = [
    LATE_ASKER,
    // What makes a table is walked anew when little else is, and what clears it is not.
    "local clear = require('table.clear')
     local s = { v = 0 }
     local function a() s.a = math.min(s.v + 1, 10) end
     local function b() s.b = s.a + 1 end
     local function c() s.c = s.b * 2 end
     local function d() s.d = s.c + s.b end
     local function make() return { x = 1, y = s.d == 3 } end
     local function wipe(t) clear(t) return t.x end
     for i = 1, 20 do d() c() b() a() s.v = s.d or 0 print(make().x, wipe(make())) end",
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

/// Checks that every program comes out the same whichever of some ways its analysis is prepared in, by what `shown` tells
/// of it in closed and in open mode. Tells of each way how many functions nothing had changed for.
fn check_the_same<const WAYS: usize>(
    ways: [fn(&mut Flow<'_>); WAYS],
    shown: fn(&Flow<'_>, bool) -> String,
) -> [usize; WAYS] {
    let mut repeated = [0; WAYS];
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
            let found = |flow: &Flow<'_>| (shown(flow, open), flow.trial.repeated);
            let made = ways.map(|prepare| analysed((&folder, &text), open, prepare, found));
            for (way, (shown, count)) in made.iter().enumerate() {
                assert!(
                    *shown == made[0].0,
                    "way {way}, open={open}, a program of {}:\n{}",
                    folder.display(),
                    String::from_utf8_lossy(&text)
                );
                repeated[way] += count;
            }
        }
    }
    repeated
}

/// All places that something of the analysis names.
fn named_places(flow: &Flow<'_>) -> Vec<LocId> {
    let mut named: Vec<LocId> = LASTING.to_vec();
    named.extend(&flow.vars);
    for info in &flow.infos {
        named.extend(&info.results);
        named.extend([info.rest, info.extra, info.env]);
    }
    if let Some(outside) = &flow.outside {
        // What a host has and what its tables hold may be in one place.
        let mut held = flow.places_of(outside.class);
        held.extend(outside.places());
        held.sort_unstable();
        held.dedup();
        named.extend(held);
    }
    named.extend(flow.strangers.iter().flat_map(|s| s.places()));
    let is_outside = |c| flow.outside.as_ref().is_some_and(|own| own.class == c);
    let left = (0..flow.classes.len()).filter(|c| flow.class(*c) == *c && !is_outside(*c));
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
    let host = Host {
        gives_its_own: true,
        ..Host::default()
    };
    for (open, hosted) in [(false, false), (false, true), (true, false)] {
        let program = (Path::new(""), text.as_bytes());
        analysed(
            program,
            open,
            |flow| {
                if hosted {
                    flow.open_host(&host, &[]);
                }
            },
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
                    let known = flow.strangers.as_ref().is_some_and(|s| s.names(*loc));
                    assert!(!known, "{loc} is known to strangers");
                }
            },
        );
    }
}

#[test]
fn programs_come_out_the_same_when_no_place_is_given_out_again() {
    check_the_same([|_| {}, |flow| flow.spare.hoards = true], printed);
}

#[test]
fn programs_come_out_the_same_when_every_function_is_walked_in_every_pass() {
    let [walked, checked, performed] = check_the_same(
        [
            |flow| flow.repetition = Repetition::Walk,
            |flow| flow.repetition = Repetition::Check,
            |flow| flow.repetition = Repetition::Perform,
        ],
        |flow, open| printed(flow, open) + &state(flow),
    );
    assert_eq!(walked, 0);
    assert!(checked > 1000, "{checked} functions");
    assert_eq!(checked, performed);
}

/// The functions that `ask` finds to call it, and all it gives them, when the analysis repeats walks so.
fn callers_of_the_late_asker(repetition: Repetition) -> (Vec<FuncId>, Ty) {
    let found = |flow: &Flow<'_>| {
        assert!(flow.failures.is_empty(), "{:?}", flow.failures);
        let mut asking = flow.infos.iter().filter(|info| info.asks_caller);
        let (Some(ask), None) = (asking.next(), asking.next()) else {
            panic!("one function asks");
        };
        let mut asked = ask.asked.clone();
        asked.sort_unstable();
        (asked, flow.locs[ask.results[0]].ty.clone())
    };
    let program = (Path::new(""), LATE_ASKER.as_bytes());
    analysed(program, false, |flow| flow.repetition = repetition, found)
}

#[test]
fn a_function_that_comes_to_ask_for_its_callers_finds_those_walked_before() {
    // The fourth and the sixth function of the program's main one.
    let (caller1, caller2) = (4, 6);
    let walked = callers_of_the_late_asker(Repetition::Walk);
    assert_eq!(walked.0, [caller1, caller2]);
    assert!(walked.1.num.lo <= 0.0);
    assert!(walked.1.num.hi >= 42.0);
    for repetition in [Repetition::Perform, Repetition::Check] {
        assert_eq!(
            callers_of_the_late_asker(repetition),
            walked,
            "{repetition:?}"
        );
    }
}

#[test]
fn a_pass_repeats_the_walks_of_functions_that_nothing_changed_for() {
    let others =
        (0..50).map(|i| format!("local function f{i}(x) return x + {i} end print(f{i}({i}))\n"));
    let text: String = others.chain([ENTANGLED[3].to_owned()]).collect();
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

/// The lines of the functions that are found to run once in a program that may load any code.
fn lines_run_once(text: &str, prepare: impl FnOnce(&mut Flow<'_>)) -> Vec<u32> {
    let program = (Path::new(""), text.as_bytes());
    analysed(program, false, prepare, |flow| {
        assert!(flow.loads_more() && flow.failures.is_empty());
        let functions = flow.hir.funcs.iter().zip(&flow.infos);
        let once = functions.filter(|(_, info)| info.reached && info.once);
        once.map(|(func, _)| func.line).collect()
    })
}

#[test]
fn a_function_with_one_call_runs_once_unless_strangers_can_get_at_it() {
    let text = "local function setup(n) local t = {} for i = 1, n do t[i] = i end return t end
        local function fill(t) t.filled = true return #t end
        local function handed(n) return n + 1 end
        function named(n) return n + 1 end
        local shared = { method = function(n) return n + 1 end }
        local function under_handed(n) return n + 1 end
        local function hands(n) return under_handed(n) end
        local own = setup(3)
        print(fill(own), handed(1), named(2), shared.method(3), hands(4))
        loadstring('return ' .. tostring(os.time()))(handed, shared, hands)";
    let found = lines_run_once(text, |flow| flow.meet_strangers(&[], false));
    // The main chunk, and the two that only prepare what it goes by.
    assert_eq!(found, [0, 1, 2]);
}

#[test]
fn a_function_that_the_main_chunk_gives_its_host_does_not_run_once() {
    let text = "local function setup(n) return { n } end
        local function step(n) return n + 1 end
        local own = setup(1)
        print(step(own[1]))
        return step";
    let meet = |hosted: bool| {
        move |flow: &mut Flow<'_>| {
            if hosted {
                flow.open_host(&Host::default(), &[]);
            }
            flow.meet_strangers(&[], false);
        }
    };
    assert_eq!(lines_run_once(text, meet(true)), [0, 1]);
    // What a program that runs by itself returns goes nowhere.
    assert_eq!(lines_run_once(text, meet(false)), [0, 1, 2]);
}

#[test]
fn of_two_things_that_a_host_says_of_one_name_only_the_last_is_a_promise() {
    let text = |text: &str| Given::Text(text.as_bytes().into());
    let gives = [
        ("Folder", text("scripts")),
        ("Where", text("scripts")),
        ("Folder", Given::Function),
        ("Where", text("elsewhere")),
        ("math.pi", text("scripts")),
    ];
    let host = Host {
        gives: gives.map(|(name, given)| (name.to_owned(), given)).to_vec(),
        loads_more: true,
        ..Host::default()
    };
    let mut hir = Hir::default();
    let main = hir.add_chunk(b"return 1", b"=main").expect("it parses");
    let mut folders = Folders::default();
    let mut flow = Flow::new(hir, main, &mut folders);
    flow.make_host(&host, &[]);
    let promises = super::super::facts::promises(&flow);
    let kept: Vec<_> = promises.iter().map(|(_, name, at)| (*name, *at)).collect();
    assert_eq!(kept, [("Where", 3), ("pi", 0)]);
}

/// A folder with so many files of some size, whose names all begin alike.
struct Crowded {
    files: usize,
    size: usize,
    read: usize,
}

impl Resolver for Crowded {
    fn module(&mut self, _: &str) -> Option<Source> {
        None
    }

    fn file(&mut self, path: &str) -> Option<Source> {
        self.read += 1;
        let mut text = format!("return '{path}'--").into_bytes();
        text.resize(self.size, b'-');
        let name = format!("@{path}").into_bytes();
        Some(Source { name, text })
    }

    fn files(&mut self, stem: &str) -> Option<Vec<String>> {
        Some((0..self.files).map(|i| format!("{stem}{i:07}")).collect())
    }
}

/// How many files of a crowded folder a program is compiled with that asks for two by name and for any by its beginning.
fn compiled_of(files: usize, size: usize) -> usize {
    let text = b"local name = ...
        dofile('part/one') dofile('part/two')
        return dofile('part/' .. name), dofile('part/' .. name .. name)";
    let mut hir = Hir::default();
    let main = hir.add_chunk(text, b"=main").expect("it parses");
    let mut folder = Crowded {
        files,
        size,
        read: 0,
    };
    let mut flow = Flow::new(hir, main, &mut folder);
    flow.meet_strangers(&[], false);
    flow.run();
    assert!(flow.failures.is_empty());
    let compiled = flow.hir.chunks.len() - 1;
    // Those by their full names are there in any case, and each file is read a few times at most.
    let shown = |name: &str| flow.hir.chunks.iter().any(|chunk| chunk.shown == name);
    assert!(shown("part/one") && shown("part/two"));
    drop(flow);
    assert!(folder.read < 40 * (GUESSES + 3), "{} reads", folder.read);
    compiled
}

#[test]
fn a_program_is_compiled_with_no_more_files_than_there_is_room_for_whatever_a_folder_has() {
    assert_eq!(compiled_of(100, 100), 102);
    assert_eq!(compiled_of(100_000, 40), GUESSES + 2);
    assert_eq!(compiled_of(100, GUESSED_TEXT / 10), 10 + 2);
}

#[test]
fn two_thousand_functions_sharing_tables_follow_each_set_once() {
    const FUNCS: usize = 2000;
    const TABLES: usize = 12;
    let mut lua = String::from(
        "local base = { seed = 1 }\n\
         local mt = { __index = base }\n\
         shared = {}\n\
         local obj\n",
    );
    for t in 0..TABLES {
        writeln!(lua, "local t{t} = setmetatable({{ id = {t} }}, mt)").expect("text");
        writeln!(lua, "if shared.pick == {t} then obj = t{t} end").expect("text");
    }
    lua.push_str("obj = obj or t0\n");
    for f in 0..FUNCS {
        writeln!(
            lua,
            "shared[{idx}] = function(x) local h = x.hook if h then return x end return obj end",
            idx = f + 1
        )
        .expect("text");
    }
    lua.push_str(
        "local acc = 0\n\
         for i = 1, 2000 do\n\
           local r = shared[i](obj)\n\
           if r and r.id then acc = acc + r.id end\n\
         end\n\
         for k, v in pairs(obj) do if type(k) == 'string' then acc = acc + 1 end end\n\
         print(acc)\n",
    );
    let program = (Path::new(""), lua.as_bytes());
    let (walks, known_sets, unset_sets, funcs) = analysed(
        program,
        true,
        |_| {},
        |flow| {
            assert!(flow.failures.is_empty(), "{:?}", flow.failures);
            (
                flow.walks,
                flow.trial.known_sets,
                flow.trial.unset_sets.get(),
                flow.infos.iter().filter(|info| info.reached).count(),
            )
        },
    );
    assert!(
        funcs >= FUNCS,
        "expected >= {FUNCS} reached functions, got {funcs}"
    );
    assert!(
        walks < FUNCS * 10,
        "walks={walks} too high for {funcs} functions (known_sets={known_sets}, unset_sets={unset_sets})"
    );
    assert!(
        known_sets < FUNCS / 2,
        "find_known followed {known_sets} sets for {funcs} functions (walks={walks}, unset_sets={unset_sets})"
    );
    assert!(
        unset_sets < 100,
        "unset::Search followed {unset_sets} sets for {funcs} functions (walks={walks}, known_sets={known_sets})"
    );
}

#[test]
fn later_stranger_rounds_walk_only_readers_of_what_changed() {
    const FUNCS: usize = 2000;
    let mut lua = String::from(
        "local s = { n = 1 }\n\
         local function c5() return s.e end\n\
         local function c4() if s.d then return c5() end return 0 end\n\
         local function c3() if s.c then return c4() end return 0 end\n\
         local function c2() if s.b then return c3() end return 0 end\n\
         local function c1() if s.a then return c2() end return 0 end\n\
         shared = { s = s, c1 = c1 }\n\
         local acc = c1()\n",
    );
    for f in 0..FUNCS {
        writeln!(
            lua,
            "do local function indep(x) return x + {f} end acc = acc + indep(1) end",
        )
        .expect("text");
    }
    lua.push_str("print(acc)\n");
    let program = (Path::new(""), lua.as_bytes());
    let (walks, funcs) = analysed(
        program,
        true,
        |_| {},
        |flow| {
            assert!(flow.failures.is_empty(), "{:?}", flow.failures);
            (
                flow.walks,
                flow.infos.iter().filter(|info| info.reached).count(),
            )
        },
    );
    assert!(
        funcs >= FUNCS,
        "expected >= {FUNCS} reached functions, got {funcs}"
    );
    // Intermediate stranger rounds walk only readers of the cascade, not all 2,000 unrelated functions.
    assert!(
        walks < FUNCS * 9,
        "walks={walks} too high for {funcs} functions (expected intermediate rounds to skip unrelated functions)"
    );
}
