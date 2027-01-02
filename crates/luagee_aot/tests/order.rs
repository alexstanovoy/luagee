//! Statements whose parts change what their other parts read: variables of every kind, fields, and which table a name
//! stands for. Compiled code keeps values where it likes, and must still read each when the interpreter does; also in
//! a coroutine that yields between them.

#[allow(dead_code, reason = "each test uses a part of it")]
mod support;

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use luagee_aot::compile::emit::Options;
use support::{Batch, Dice, PLAIN, Program, SEEDS, STRESS, check_all_modes, check_half_modes};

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

#[test]
fn selective_half_compilation_preserves_statement_order_and_fuel() {
    let programs = programs();
    let options = Options {
        fuel: true,
        open: true,
        ..Options::default()
    };
    check_half_modes("order", &programs, &options, &[PLAIN, SEEDS[1], STRESS]);
}

/// The same as sources that show only when a program runs.
#[test]
fn the_same_programs_end_the_same_when_they_are_loaded_at_run_time() {
    Batch::launcher(false).check(&programs(), Program::interpret, &[PLAIN, STRESS]);
}

struct TempFolder(PathBuf);

impl TempFolder {
    fn new(prefix: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "luagee_aot_order_{prefix}_{}_{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp test dir");
        Self(path)
    }

    fn write_case(&self, name: &str, files: &[(&str, &str)], main: &str) -> Program {
        let dir = self.0.join(name);
        std::fs::create_dir_all(&dir).expect("create case dir");
        for (file, contents) in files {
            std::fs::write(dir.join(file), contents).expect("write module file");
        }
        Program {
            name: name.to_owned(),
            folder: dir,
            chunk: "main.lua".to_owned(),
            text: main.as_bytes().to_vec(),
        }
    }
}

impl Drop for TempFolder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn lazy_conditional_transitive_require_birth_and_global_index_match_all_modes() {
    let root = TempFolder::new("regressions");
    let programs = vec![
        // Lazy `require` inside a function before a top-level global assignment and later top-level `require`.
        root.write_case(
            "lazy_require_before_global",
            &[(
                "m.lua",
                "local level = LEVEL or 0\nreturn { log = function(msg) print(level, msg) end }\n",
            )],
            "local function log(...) return require('m').log(...) end\n\
             log('a')\n\
             LEVEL = 3\n\
             log('b')\n\
             require('m').log('c')\n",
        ),
        // Lazily loaded module overwriting a global builtin (`tostring`) before a caller uses it.
        root.write_case(
            "lazy_require_overrides_tostring",
            &[(
                "override_ts.lua",
                "local orig = tostring\n\
                 tostring = function(v) return 'custom:' .. orig(v) end\n\
                 return { tag = 'loaded' }\n",
            )],
            "local function load_it() return require('override_ts') end\n\
             load_it()\n\
             print(tostring(42))\n\
             load_it()\n\
             print(require('override_ts').tag, tostring(7))\n",
        ),
        // Conditional `if x then require('m') end` with runtime-true branch and later unconditional `require`.
        root.write_case(
            "conditional_require_taken",
            &[(
                "m.lua",
                "local captured = VAL or 'unset'\n\
                 SEEN = (SEEN or 0) + 1\n\
                 return { val = function() return captured end }\n",
            )],
            "local flags = { true, false }\n\
             local idx = 1\n\
             for i = 1, 2 do if i == 1 then idx = i end end\n\
             if flags[idx] then require('m') end\n\
             VAL = 'late'\n\
             print(require('m').val(), SEEN)\n",
        ),
        // Conditional `if x then require('m') end` with runtime-false branch and later unconditional `require`.
        root.write_case(
            "conditional_require_skipped",
            &[(
                "m.lua",
                "local captured = VAL or 'unset'\n\
                 SEEN = (SEEN or 0) + 1\n\
                 return { val = function() return captured end }\n",
            )],
            "local flags = { true, false }\n\
             local idx = 2\n\
             for i = 1, 2 do if i == 2 then idx = i end end\n\
             if flags[idx] then require('m') end\n\
             VAL = 'late'\n\
             print(require('m').val(), SEEN)\n",
        ),
        // Short-circuit `cond and require('m')` with multiple call sites.
        root.write_case(
            "short_circuit_require",
            &[(
                "m.lua",
                "local seen = FLAG_VAL or 0\nreturn { get = function() return seen end }\n",
            )],
            "local opts = { true, false }\n\
             local take = opts[1]\n\
             for i = 1, 2 do if i == 1 then take = opts[i] end end\n\
             local _ = take and require('m')\n\
             FLAG_VAL = 99\n\
             print(require('m').get())\n",
        ),
        // Transitive multi-module chain (`a -> b -> c`) loaded lazily before global update and later direct `require('c')`.
        root.write_case(
            "transitive_lazy_chain",
            &[
                (
                    "c.lua",
                    "local s = STAGE or 0\n\
                     GLOBAL_FN = function(x) return x + 100 end\n\
                     return { stage = s }\n",
                ),
                (
                    "b.lua",
                    "local c = require('c')\n\
                     return { c_stage = c.stage, b_stage = STAGE or 0 }\n",
                ),
                (
                    "a.lua",
                    "local b = require('b')\n\
                     return { c_stage = b.c_stage, b_stage = b.b_stage }\n",
                ),
            ],
            "GLOBAL_FN = function(x) return x + 1 end\n\
             local function touch() return require('a') end\n\
             local r1 = touch()\n\
             print(r1.c_stage, r1.b_stage, GLOBAL_FN(5))\n\
             STAGE = 9\n\
             local r2 = touch()\n\
             local c = require('c')\n\
             print(r2.c_stage, c.stage, GLOBAL_FN(5))\n",
        ),
        // Conditional transitive chain (`a -> b -> c`) with two conditional `a` sites and a later unconditional `c`.
        root.write_case(
            "transitive_conditional_chain_taken",
            &[
                ("c.lua", "local s = STAGE or 0\nreturn { stage = s }\n"),
                ("b.lua", "return require('c')\n"),
                ("a.lua", "return require('b')\n"),
            ],
            "local opts = { true, false }\n\
             local cond = opts[1]\n\
             for i = 1, 2 do if i == 1 then cond = opts[i] end end\n\
             if cond then require('a') end\n\
             STAGE = 7\n\
             if not cond then require('a') end\n\
             print(require('c').stage)\n",
        ),
        root.write_case(
            "transitive_conditional_chain_skipped",
            &[
                ("c.lua", "local s = STAGE or 0\nreturn { stage = s }\n"),
                ("b.lua", "return require('c')\n"),
                ("a.lua", "return require('b')\n"),
            ],
            "local opts = { true, false }\n\
             local cond = opts[2]\n\
             for i = 1, 2 do if i == 2 then cond = opts[i] end end\n\
             if cond then require('a') end\n\
             STAGE = 7\n\
             if not cond then require('a') end\n\
             print(require('c').stage)\n",
        ),
        // Metatable birth ordering: arguments, callee, extra args, return position, and nested closures observing `o`.
        root.write_case(
            "setmetatable_birth_observations",
            &[],
            "local Meta = { foo = 1 }\n\
             Meta.__index = Meta\n\
             local function make(t)\n\
               print('make', t.foo)\n\
               return Meta\n\
             end\n\
             local o = {}\n\
             setmetatable(o, make(o))\n\
             print('after_stmt', o.foo)\n\
             local function build()\n\
               local r = {}\n\
               return setmetatable(r, make(r))\n\
             end\n\
             print('after_ret', build().foo)\n\
             local function pick(t)\n\
               print('pick', t.foo)\n\
               return setmetatable\n\
             end\n\
             local p = {}\n\
             pick(p)(p, Meta)\n\
             print('after_callee', p.foo)\n\
             local function spy(t)\n\
               print('spy', t.foo)\n\
             end\n\
             local q = {}\n\
             setmetatable(q, Meta, spy(q))\n\
             print('after_extra', q.foo)\n\
             local function run_cb(cb)\n\
               cb()\n\
               return Meta\n\
             end\n\
             local w = {}\n\
             setmetatable(w, run_cb(function() print('cb', w.foo) end))\n\
             print('after_cb', w.foo)\n",
        ),
        // Unused global read with `_G.__index = error` under `pcall`.
        root.write_case(
            "global_index_error",
            &[],
            "setmetatable(_G, { __index = error })\n\
             local function f()\n\
               local x = missing_global\n\
               return 1\n\
             end\n\
             local ok, err = pcall(f)\n\
             print(ok, type(err))\n",
        ),
        // Unused global reads with side-effecting counter `_G.__index` and custom `setfenv` environment.
        root.write_case(
            "global_index_side_effect_and_setfenv",
            &[],
            "local hits = 0\n\
             local log = {}\n\
             setmetatable(_G, {\n\
               __index = function(_, k)\n\
                 hits = hits + 1\n\
                 log[hits] = k\n\
                 return k\n\
               end\n\
             })\n\
             local function read_globals()\n\
               local _ = missing_a\n\
               local _ = missing_b\n\
               return 42\n\
             end\n\
             print(read_globals(), hits, log[1], log[2])\n\
             local env_hits = 0\n\
             local env = setmetatable({ pcall = pcall }, {\n\
               __index = function(_, k)\n\
                 env_hits = env_hits + 1\n\
                 if k == 'boom' then error('env_boom') end\n\
                 return k\n\
               end\n\
             })\n\
             local function in_env()\n\
               local _ = ghost\n\
               local ok, err = pcall(function() local _ = boom return 7 end)\n\
               return ok, err\n\
             end\n\
             setfenv(in_env, env)\n\
             local ok, err = in_env()\n\
             print(ok, err:match('env_boom'), env_hits)\n",
        ),
        // `setfenv` with builtin `__index = table.insert` and dropped call results (direct, unused local, and wrapper).
        root.write_case(
            "setfenv_index_table_insert_dropped",
            &[],
            "local env = setmetatable({}, { __index = table.insert })\n\
             local function f() local _ = ghost return 1 end\n\
             setfenv(f, env)\n\
             f() f()\n\
             local unused = f()\n\
             local function wrap() f() end\n\
             wrap()\n\
             print(#env, env[1], env[2], env[3], env[4])\n",
        ),
        // `setfenv` with builtin `__index = error` and dropped call result.
        root.write_case(
            "setfenv_index_error_dropped",
            &[],
            "local env = setmetatable({}, { __index = error })\n\
             local function f() local _ = ghost return 1 end\n\
             setfenv(f, env)\n\
             f()\n",
        ),
        // `setfenv` with builtin `__index = error` and unused local binding.
        root.write_case(
            "setfenv_index_error_unused_local",
            &[],
            "local env = setmetatable({}, { __index = error })\n\
             local function f() local _ = ghost return 1 end\n\
             setfenv(f, env)\n\
             local unused = f()\n\
             print('unreachable')\n",
        ),
        // `setfenv` with cyclic `__index` table loop and dropped call result.
        root.write_case(
            "setfenv_index_loop_dropped",
            &[],
            "local env = {}\n\
             setmetatable(env, { __index = env })\n\
             local function f() local _ = ghost return 1 end\n\
             setfenv(f, env)\n\
             f()\n",
        ),
    ];

    check_all_modes("order_regressions", &programs);
    check_half_modes(
        "order_regressions",
        &programs,
        &Options {
            fuel: true,
            open: true,
            ..Options::default()
        },
        &[PLAIN, SEEDS[1], STRESS],
    );
}

/// Deterministic multi-module differential test generator combining top-level, conditional, short-circuit,
/// transitive, and function-scoped `require` calls with interleaved global assignments and builtin overrides.
#[test]
fn generated_multi_module_require_programs_match_interpreter_across_modes() {
    let root = TempFolder::new("diff_modules");
    let mut programs = Vec::new();

    for seed in Dice::seeds(12) {
        let mut dice = Dice::new(seed);
        let mod_count = 4usize;
        let mut files: Vec<(String, String)> = Vec::new();

        for m in 0..mod_count {
            let mut body = String::new();
            body.push_str(&format!(
                "local seen_a, seen_b, seen_c = GA or -1, GB or -1, GC or -1\n\
                 TRACE[#TRACE + 1] = 'm{m}:' .. seen_a .. ',' .. seen_b .. ',' .. seen_c .. ':' .. FMT({m})\n"
            ));
            // Strict DAG edges (`m -> next`) prevent cyclic requires while exercising transitive chains.
            for next in (m + 1)..mod_count {
                match dice.roll(5) {
                    0 => body.push_str(&format!("local d{next} = require('m{next}')\n")),
                    1 => {
                        let pick = dice.roll(4) + 1;
                        body.push_str(&format!("if FLAGS[{pick}] then require('m{next}') end\n"));
                    }
                    _ => {}
                }
            }
            match dice.roll(4) {
                0 => body.push_str(&format!("GA = (GA or 0) + {}\n", m + 10)),
                1 => body.push_str(&format!("GB = (GB or 0) + {}\n", m + 20)),
                2 => body.push_str(&format!(
                    "local prev_fmt = FMT\nFMT = function(v) return 'm{m}(' .. prev_fmt(v) .. ')' end\n"
                )),
                _ => {}
            }
            body.push_str(&format!(
                "return {{ id = {m}, snap = function() return seen_a .. '/' .. seen_b .. '/' .. seen_c end }}\n"
            ));
            files.push((format!("m{m}.lua"), body));
        }

        let mut main = String::new();
        main.push_str(
            "TRACE = {}\n\
             FMT = function(v) return tostring(v) end\n\
             local raw_flags = { true, false, true, false }\n\
             FLAGS = {}\n\
             for i = 1, 4 do FLAGS[i] = raw_flags[((i + ",
        );
        main.push_str(&format!("{}", dice.roll(4)));
        main.push_str(") % 4) + 1] end\n");

        // Define helper functions that lazily require random modules.
        for h in 0..3 {
            let target = dice.roll(mod_count);
            main.push_str(&format!(
                "local function load_{h}(tag)\n\
                 \x20 local mod = require('m{target}')\n\
                 \x20 TRACE[#TRACE + 1] = 'h{h}:' .. tag .. ':' .. mod.snap()\n\
                 \x20 return mod\n\
                 end\n"
            ));
        }

        // Interleave lazy calls, conditional requires, short-circuit requires, global updates, and top-level requires.
        for step in 0..10 {
            match dice.roll(7) {
                0 => {
                    let h = dice.roll(3);
                    main.push_str(&format!("load_{h}('s{step}')\n"));
                }
                1 => {
                    let m = dice.roll(mod_count);
                    let f = dice.roll(4) + 1;
                    main.push_str(&format!("if FLAGS[{f}] then require('m{m}') end\n"));
                }
                2 => {
                    let m = dice.roll(mod_count);
                    let f = dice.roll(4) + 1;
                    main.push_str(&format!("local _ = FLAGS[{f}] and require('m{m}')\n"));
                }
                3 => {
                    let g = dice.pick(&["GA", "GB", "GC"]);
                    let v = dice.roll(50) + 1;
                    main.push_str(&format!("{g} = {v}\n"));
                }
                4 => {
                    let m = dice.roll(mod_count);
                    main.push_str(&format!("require('m{m}')\n"));
                }
                5 => {
                    main.push_str(&format!(
                        "TRACE[#TRACE + 1] = 'fmt{step}:' .. FMT({step})\n"
                    ));
                }
                _ => {
                    let h = dice.roll(3);
                    let f = dice.roll(4) + 1;
                    main.push_str(&format!(
                        "if not FLAGS[{f}] then load_{h}('alt{step}') end\n"
                    ));
                }
            }
        }

        // Touch every helper twice and every module at top level at the end to stress late-pinning hazards.
        for h in 0..3 {
            main.push_str(&format!("load_{h}('end')\n"));
        }
        for m in 0..mod_count {
            main.push_str(&format!(
                "local fin_{m} = require('m{m}')\n\
                 TRACE[#TRACE + 1] = 'fin{m}:' .. fin_{m}.snap()\n"
            ));
        }
        main.push_str("print(table.concat(TRACE, '|'))\n");
        main.push_str("print(GA, GB, GC, FMT(99))\n");

        let file_refs: Vec<(&str, &str)> = files
            .iter()
            .map(|(name, body)| (name.as_str(), body.as_str()))
            .collect();
        programs.push(root.write_case(&format!("diff_mod_{seed}"), &file_refs, &main));
    }

    check_all_modes("order_diff_modules", &programs);
    check_half_modes(
        "order_diff_modules",
        &programs,
        &Options {
            fuel: true,
            open: true,
            ..Options::default()
        },
        &[PLAIN, SEEDS[1], STRESS],
    );
}

fn check_open_with_fuel_parity(tag: &str, programs: &[Program]) {
    let modes = [
        (
            "open",
            Options {
                open: true,
                ..Options::default()
            },
            false,
        ),
        (
            "open_fuel",
            Options {
                open: true,
                fuel: true,
                ..Options::default()
            },
            true,
        ),
    ];
    let expected: Vec<_> = programs.iter().map(Program::interpret_counting).collect();
    for (mode, options, check_fuel) in modes {
        let batch = Batch::build(&format!("{tag}_{mode}"), programs, &options);
        for (program, (want_end, want_fuel)) in programs.iter().zip(&expected) {
            if check_fuel {
                let (got_end, got_fuel) = batch.run_counting(program, PLAIN);
                assert_eq!(
                    want_end.difference(&got_end),
                    None,
                    "{tag}/{mode}/{}: output mismatch",
                    program.name
                );
                assert_eq!(
                    got_fuel, *want_fuel,
                    "{tag}/{mode}/{}: fuel mismatch (aot={got_fuel}, interp={want_fuel})",
                    program.name
                );
            }
            for env in [PLAIN, STRESS] {
                let got_end = batch.run(program, env);
                assert_eq!(
                    want_end.difference(&got_end),
                    None,
                    "{tag}/{mode}/{}: output mismatch",
                    program.name
                );
            }
        }
    }
    check_half_modes(
        tag,
        programs,
        &Options {
            open: true,
            fuel: true,
            ..Options::default()
        },
        &[PLAIN, SEEDS[1], STRESS],
    );
}

#[test]
fn tolerant_call_does_not_assume_once_function_set_local_variable() {
    let root = TempFolder::new("tolerant_order_local");
    let programs = vec![
        root.write_case(
            "stranger_taken",
            &[],
            "local id = assert(loadstring('return function(...) return ... end --' .. tostring(1)))()\n\
             local late\n\
             local function setup() late = 41 end\n\
             local pick = tostring(1) == '1' and id or setup\n\
             pick()\n\
             print(late)\n",
        ),
        root.write_case(
            "known_taken",
            &[],
            "local id = assert(loadstring('return function(...) return ... end --' .. tostring(1)))()\n\
             local late\n\
             local function setup() late = 41 end\n\
             local pick = tostring(2) == '1' and id or setup\n\
             pick()\n\
             print(late)\n",
        ),
    ];
    check_open_with_fuel_parity("tolerant_order_local", &programs);
}

#[test]
fn tolerant_call_does_not_assume_once_function_set_table_field() {
    let root = TempFolder::new("tolerant_order_field");
    let programs = vec![
        root.write_case(
            "stranger_taken",
            &[],
            "local id = assert(loadstring('return function(...) return ... end --' .. tostring(1)))()\n\
             local box = {}\n\
             local function setup() box.v = 41 end\n\
             local pick = tostring(1) == '1' and id or setup\n\
             pick()\n\
             print(box.v)\n",
        ),
        root.write_case(
            "known_taken",
            &[],
            "local id = assert(loadstring('return function(...) return ... end --' .. tostring(1)))()\n\
             local box = {}\n\
             local function setup() box.v = 41 end\n\
             local pick = tostring(2) == '1' and id or setup\n\
             pick()\n\
             print(box.v)\n",
        ),
    ];
    check_open_with_fuel_parity("tolerant_order_field", &programs);
}
