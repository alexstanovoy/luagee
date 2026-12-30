//! Exhaustive `0..=exact_cost` fuel budget sweeps and differential native-AOT parity tests.
//!
//! For every representative feature category (branches/`elseif`, short-circuit `and`/`or`, loops, counted-loop
//! batching, tables, long-string `==` and float formatting, constant and runtime patterns, `pcall`/`xpcall`,
//! dynamic `load`/`loadstring`, and mid-segment Rust host callbacks), sweeps every integer budget
//! `b = 0, 1, 2, ..., exact_cost` across `luagee` and `luagee_aot` (`closed`, `open`, and `left-everywhere`) and
//! asserts that every engine exhausts or succeeds on the exact same budget with identical stdout, error status,
//! remaining fuel, and mid-segment host checkpoints.
#![forbid(unsafe_code)]

#[allow(dead_code, reason = "each test uses a subset of shared helpers")]
mod support;

use std::path::Path;
use std::process::Command;

use luagee_aot::compile::emit::Options;
use luagee_aot::compile::{Entry, Folders, Given, Host, Source, compile_hosted};
use support::{Batch, INTERP_SEEDS, PLAIN, Program, SCRUBBED_AOT_ENV, SEEDS, STRESS};

struct SweepCase {
    name: &'static str,
    closed_capable: bool,
    source: &'static str,
}

const SWEEP_CASES: [SweepCase; 10] = [
    SweepCase {
        name: "branches_and_elseif",
        closed_capable: true,
        source: r#"
local s = 0
for i = 1, 6 do
    if i == 1 then
        s = s + 10
    elseif i % 2 == 0 then
        local a = i * 2
        local b = a + 3
        s = s + b
    else
        s = s + 1
    end
end
print(s)
"#,
    },
    SweepCase {
        name: "short_circuit_and_or",
        closed_capable: true,
        source: r#"
local function pick(a, b)
    local x = (a > 0) and (a * 3 + b) or (b * 2 + 1)
    local y = (a == 0) or (b > 2 and (a + b))
    return x, y
end
local x1, y1 = pick(2, 3)
local x2, y2 = pick(0, 4)
local x3, y3 = pick(3, 1)
print(x1, y1, x2, y2, x3, y3)
"#,
    },
    SweepCase {
        name: "loops_while_repeat_generic",
        closed_capable: true,
        source: r#"
local w = 0
while w < 4 do w = w + 1 end
local r = 0
repeat r = r + 2 until r >= 6
local arr = { 3, 5, 7 }
local s1 = 0
for i, v in ipairs(arr) do s1 = s1 + i * v end
local map = { a = 2, b = 4 }
local s2 = 0
for k, v in pairs(map) do s2 = s2 + #k + v end
local function step(lim, i)
    if i < lim then return i + 1, (i + 1) * 10 end
end
local s3 = 0
for i, v in step, 3, 0 do s3 = s3 + i + v end
print(w, r, s1, s2, s3)
"#,
    },
    SweepCase {
        name: "counted_loop_batching",
        closed_capable: true,
        source: r#"
local s = 0
for i = 1, 8, 2 do s = s + i end
for i = 6, 1, -2 do s = s + i end
for i = 5, 1, 1 do s = s + 99 end
local u = 0
local function bump(n)
    for i = 1, n do u = u + i end
    return u
end
local frac = 0
for i = 1, 1.5, 0.25 do frac = frac + 1 end
print(s, bump(5), frac)
"#,
    },
    SweepCase {
        name: "tables_and_stdlib",
        closed_capable: true,
        source: r#"
local function pair(a, b) return a, b end
local t = { 9, pair(3, 1) }
table.insert(t, 2, 5)
local rm = table.remove(t, 3)
table.sort(t)
print(rm, table.concat(t, "-"))
"#,
    },
    SweepCase {
        name: "strings_long_eq_and_float",
        closed_capable: true,
        source: r#"
local a = ("ab"):rep(24)
local b = ("ab"):rep(24)
local c = ("ab"):rep(23) .. "ac"
local eq_self = (a == a)
local eq_same = (a == b)
local eq_diff = (a == c)
print(eq_self, eq_same, eq_diff, tostring(3.14159))
"#,
    },
    SweepCase {
        name: "patterns_const_and_runtime",
        closed_capable: true,
        source: r##"
local s = "foo12bar34"
local i, j = string.find(s, "%d+")
local m = string.match(s, "(%a+)(%d+)")
local g1, n1 = string.gsub(s, "%d+", "X")
local pat = "%a" .. "+"
local g2, n2 = string.gsub(s, pat, "#")
local cnt = 0
for w in string.gmatch(s, "%d+") do cnt = cnt + #w end
print(i, j, m, g1, n1, g2, n2, cnt)
"##,
    },
    SweepCase {
        name: "pcall_xpcall_errors",
        closed_capable: true,
        source: r#"
local ok1, v1 = pcall(function(x) return x + 5 end, 7)
local ok2, e2 = pcall(function() return 1 + nil end)
local ok3, e3 = xpcall(function() error("boom") end, function(e) return "handled:" .. tostring(e) end)
local ok4, e4 = pcall(function() error(0.5) end)
local ok5, e5 = pcall(function() error(1.23456789012345e-100) end)
print(ok1, v1, ok2, type(e2), ok3, e3:find("boom") ~= nil, ok4, e4:find("0.5") ~= nil, ok5, type(e5))
"#,
    },
    SweepCase {
        name: "dynamic_load_open",
        closed_capable: false,
        source: r#"
local f = assert(loadstring("local s = 0; for i = 1, 4 do s = s + i end; return s"))
local parts = { "return ", "10 + 5" }
local idx = 0
local g = assert(load(function() idx = idx + 1; return parts[idx] end))
print(f(), g())
"#,
    },
    SweepCase {
        name: "missing_field_index_chain_toll",
        closed_capable: true,
        source: r#"
local L0 = { a = 1 }
L0.__index = L0
local L1 = setmetatable({ b = 2 }, L0)
L1.__index = L1
local L2 = setmetatable({ c = 3 }, L1)
L2.__index = L2
local L3 = setmetatable({ d = 4 }, L2)
L3.__index = L3
local plain = { own = 5 }
local bare = setmetatable({ own = 10 }, L1)
local deep = setmetatable({ own = 20 }, L3)
local function probe(o)
    local x = o.absent
    if false then return 0 end
    return x == nil and o.own or -1
end
print(probe(plain), probe(bare), probe(deep), deep.absent == nil)
"#,
    },
];

#[test]
fn exhaustive_zero_to_exact_cost_budget_sweep() {
    let all_programs: Vec<Program> = SWEEP_CASES
        .iter()
        .map(|case| Program {
            name: format!("sweep_{}", case.name),
            folder: env!("CARGO_MANIFEST_DIR").into(),
            chunk: format!("sweep_{}.lua", case.name),
            text: case.source.as_bytes().to_vec(),
        })
        .collect();
    let closed_programs: Vec<Program> = SWEEP_CASES
        .iter()
        .zip(&all_programs)
        .filter(|(case, _)| case.closed_capable)
        .map(|(_, prog)| prog.clone())
        .collect();

    let closed_opts = Options {
        fuel: true,
        closed: true,
        ..Options::default()
    };
    let open_opts = Options {
        fuel: true,
        open: true,
        ..Options::default()
    };
    let closed_batch = Batch::build("budget_sweep_closed", &closed_programs, &closed_opts);
    let open_batch = Batch::build("budget_sweep_open", &all_programs, &open_opts);
    let left_batch = Batch::build_left("budget_sweep_left", &all_programs, &open_opts);

    for (case, program) in SWEEP_CASES.iter().zip(&all_programs) {
        let (interp_end, exact_cost) = program.interpret_counting_with_hash(INTERP_SEEDS[0]);
        assert_eq!(
            interp_end.error, None,
            "{}: interpreter failed: {:?}",
            program.name, interp_end.error
        );
        assert!(
            exact_cost > 0 && exact_cost <= 500,
            "{}: expected compact sweep cost in 1..=500, got {exact_cost}",
            program.name
        );

        let budgets: Vec<u64> = (0..=exact_cost).collect();
        let failures: Vec<String> = support::each(&budgets, |&budget| {
            let lim = budget.to_string();
            let env_plain = [("LUAGEE_AOT_FUEL", lim.as_str())];
            let env_left = [("LUAGEE_AOT_FUEL", lim.as_str()), ("LUAGEE_AOT_LEAVE", "1")];

            let (i_end, i_spent) = program.interpret_with_fuel_budget(budget);
            let expect_ok = budget == exact_cost;
            if expect_ok {
                if i_end.error.is_some() || i_spent != exact_cost {
                    return Some(format!(
                        "{} b={budget}: interp expected ok with spent={exact_cost}, got ({:?}, {i_spent})",
                        program.name, i_end.error
                    ));
                }
            } else if !i_end
                .error
                .as_deref()
                .is_some_and(|e| e.contains("out of fuel"))
                || i_spent != budget
            {
                return Some(format!(
                    "{} b={budget}: interp expected out of fuel with spent={budget} (exact={exact_cost}), got ({:?}, {i_spent})",
                    program.name, i_end.error
                ));
            }

            let mut runs = Vec::with_capacity(3);
            if case.closed_capable {
                let (end, spent) = closed_batch.run_counting(program, &env_plain);
                runs.push(("closed", end, spent));
            }
            let (o_end, o_spent) = open_batch.run_counting(program, &env_plain);
            runs.push(("open", o_end, o_spent));
            let (l_end, l_spent) = left_batch.run_counting(program, &env_left);
            runs.push(("left", l_end, l_spent));

            for (label, end, spent) in runs {
                let status_matches = if expect_ok {
                    end.error.is_none()
                } else {
                    end.error.as_deref() == Some("out of fuel")
                };
                if !status_matches || end.printed != i_end.printed || spent != i_spent {
                    return Some(format!(
                        "{} b={budget} {label}: interp=({:?},{:?},{i_spent}) vs {label}=({:?},{:?},{spent})",
                        program.name,
                        String::from_utf8_lossy(&i_end.printed),
                        i_end.error,
                        String::from_utf8_lossy(&end.printed),
                        end.error
                    ));
                }
            }
            None
        })
        .into_iter()
        .flatten()
        .collect();
        assert_eq!(failures, Vec::<String>::new(), "{}", program.name);
    }
}

const HOST_SWEEP_SCRIPT: &str = r#"
ObserveFuel("start")
local s = 0
for i = 1, 5 do
    if i % 2 == 0 then
        s = s + i * 2
    else
        s = s + 1
    end
end
ObserveFuel("after_loop")
local ok = pcall(function() return 1 + nil end)
ObserveFuel("after_pcall")
print(s, ok)
ObserveFuel("end")
"#;

const HOST_SWEEP_RUNNER: &str = r#"
#![forbid(unsafe_code)]

mod closed_prog;
mod open_prog;

use std::sync::{Arc, Mutex};

const CHUNK_NAME: &str = "host_sweep";
const SCRIPT: &str = include_str!("script.lua");
const HASH: [u64; 2] = [0, 0];

#[derive(Debug, PartialEq, Eq)]
struct Outcome {
    ok: bool,
    out_of_fuel: bool,
    printed: Vec<u8>,
    spent: u64,
    checkpoints: Vec<(String, u64)>,
}

macro_rules! run_budget {
    ($engine:path, $make_lua:expr, $budget:expr) => {{
        use $engine as engine;
        let mut lua = $make_lua;
        let printed = Arc::new(Mutex::new(Vec::new()));
        let sink = printed.clone();
        lua.set_print(Box::new(move |bytes| {
            sink.lock().expect("sink").extend_from_slice(bytes);
        }));
        let checkpoints = Arc::new(Mutex::new(Vec::new()));
        let log = checkpoints.clone();
        let budget = $budget;
        let observe: engine::HostFunction = Arc::new(move |vm, args| {
            let tag_id = vm.check_string(args, 0)?;
            let tag = String::from_utf8_lossy(
                vm.bytes(engine::Value::String(tag_id)).unwrap_or_default(),
            )
            .into_owned();
            let spent = budget.saturating_sub(vm.fuel_left());
            log.lock().expect("log").push((tag, spent));
            Ok(0)
        });
        let observe = lua.function("ObserveFuel", observe).expect("host function");
        lua.set_global("ObserveFuel", observe).expect("set global");
        let chunk = lua.load(CHUNK_NAME, SCRIPT.as_bytes()).expect("load chunk");
        let (res, spent) = lua.call_with_budget(chunk, &[], budget, engine::Limit::FuelPerCall, false);
        let ok = res.is_ok();
        let out_of_fuel = matches!(res, Err(engine::Error::Limit(engine::Limit::FuelPerCall)));
        drop(lua);
        let printed = Arc::into_inner(printed).expect("print").into_inner().expect("lock");
        let checkpoints = Arc::into_inner(checkpoints).expect("cp").into_inner().expect("lock");
        Outcome { ok, out_of_fuel, printed, spent, checkpoints }
    }};
}

fn interp(budget: u64) -> Outcome {
    let limits = luagee::Limits::DEFAULT
        .with_call_depth(200)
        .with_fuel_per_call(budget)
        .with_fuel_per_tick(budget);
    run_budget!(
        luagee,
        luagee::Lua::new(limits, luagee::Keys { hash: HASH, random: 0 }).expect("interp"),
        budget
    )
}

fn aot(program: &'static luagee_aot_rt::rt::Program, budget: u64) -> Outcome {
    let limits = luagee_aot_rt::host::Limits::DEFAULT
        .with_call_depth(200)
        .with_fuel_per_call(budget)
        .with_fuel_per_tick(budget);
    run_budget!(
        luagee_aot_rt::host,
        luagee_aot_rt::host::Lua::open(
            program,
            limits,
            luagee_aot_rt::host::Keys { hash: HASH, random: 0 },
        ),
        budget
    )
}

fn main() {
    let stack = luagee_aot_rt::host::stack_size(&luagee_aot_rt::host::Limits::DEFAULT);
    std::thread::Builder::new()
        .stack_size(stack)
        .spawn(|| {
            let full = interp(100_000);
            assert!(full.ok, "full run failed: {full:?}");
            let exact = full.spent;
            assert!(exact > 0 && exact <= 400, "unexpected exact cost {exact}");
            for budget in 0..=exact {
                let i = interp(budget);
                let c = aot(&closed_prog::PROGRAM, budget);
                let o = aot(&open_prog::PROGRAM, budget);
                if budget == exact {
                    assert!(i.ok && i.spent == exact, "b={budget}: interp={i:?}");
                } else {
                    assert!(
                        i.out_of_fuel && i.spent == budget,
                        "b={budget} (exact={exact}): interp={i:?}"
                    );
                }
                assert_eq!(c, i, "closed mismatch at b={budget} (exact={exact})");
                assert_eq!(o, i, "open mismatch at b={budget} (exact={exact})");
            }
            println!("HOST_SWEEP_OK={exact}");
        })
        .expect("spawn")
        .join()
        .expect("join");
}
"#;

fn write_if_changed(path: &Path, content: &str) {
    if std::fs::read_to_string(path).ok().as_deref() != Some(content) {
        std::fs::write(path, content).expect("write generated host sweep file");
    }
}

#[test]
fn hosted_callback_exhaustive_zero_to_exact_cost_budget_sweep() {
    let translate = |loads_more: bool| {
        let host = Host {
            gives_its_own: false,
            loads_more,
            gives: [("ObserveFuel".to_owned(), Given::Function)]
                .into_iter()
                .collect(),
            takes: Vec::new(),
            ..Host::default()
        };
        let entry = Entry {
            source: Source {
                name: b"@host_sweep".to_vec(),
                text: HOST_SWEEP_SCRIPT.as_bytes().to_vec(),
            },
            own_globals: false,
        };
        let options = Options {
            fuel: true,
            closed: !loads_more,
            open: loads_more,
            ..Options::default()
        };
        compile_hosted(&host, None, &[entry], &mut Folders::default(), &options)
            .unwrap_or_else(|errors| panic!("host sweep probe failed to compile: {errors:#?}"))
            .text
    };

    let group = std::env::var("LUAGEE_AOT_GROUP").unwrap_or_default();
    let base = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("aot")
        .join(group);
    let folder = base.join("fuel_budget_sweep_host");
    let target_dir = base.join("target_fuel_sweep_host");
    let own = Path::new(env!("CARGO_MANIFEST_DIR"));
    std::fs::create_dir_all(folder.join("src")).expect("create host sweep dir");

    write_if_changed(&folder.join("src/closed_prog.rs"), &translate(false));
    write_if_changed(&folder.join("src/open_prog.rs"), &translate(true));
    write_if_changed(&folder.join("src/script.lua"), HOST_SWEEP_SCRIPT);
    write_if_changed(&folder.join("src/main.rs"), HOST_SWEEP_RUNNER);

    let manifest = format!(
        "[package]\nname = \"fuel-budget-sweep-host\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n\
         [workspace]\n\n\
         [dependencies]\n\
         luagee = {{ path = {:?}, default-features = false }}\n\
         luagee_aot_rt = {{ path = {:?}, default-features = false, features = [\"fuel\", \"open\"] }}\n\n\
         [profile.dev]\nopt-level = 1\ndebug = false\n",
        own.join("../luagee"),
        own.join("../luagee_aot_rt")
    );
    write_if_changed(&folder.join("Cargo.toml"), &manifest);

    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut cmd = Command::new(cargo);
    for var in SCRUBBED_AOT_ENV {
        cmd.env_remove(var);
    }
    let output = cmd
        .args(["run", "--offline", "--quiet", "--manifest-path"])
        .arg(folder.join("Cargo.toml"))
        .arg("--target-dir")
        .arg(&target_dir)
        .output()
        .expect("run host callback budget sweep");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains("HOST_SWEEP_OK="),
        "host callback budget sweep failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

/// Deterministic pseudo-random generator producing diverse in-contract Lua programs to stress real native AOT
/// codegen (`closed`, `open`, and `left-everywhere`) against `luagee` interpreter for zero-drift fuel parity.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0
    }

    fn range(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

fn synth_program(seed: u64) -> String {
    let mut rng = Rng(seed ^ 0x9e37_79b9_7f4a_7c15);
    let mut src = String::from(
        "local bufmod = require(\"string.buffer\")\n\
         local a, b, c = 1, 2, 3\n\
         local t = { 4, 2, 7, 1, 5 }\n\
         local s = (\"xy\"):rep(22)\n",
    );
    let helper_k = (rng.range(5) + 1) as i64;
    src.push_str(&format!(
        "local function helper(x, y)\n  local r = (x > 0) and (x * {helper_k} + y) or (y - x)\n  return r, r + 1\nend\n\
         local function pack_open(...) return {{ ... }} end\n\
         local obj = setmetatable({{ v = {helper_k} }}, {{\n\
           __tostring = function(self) return \"O\" .. self.v end,\n\
           __index = function(self, k) return k == \"z\" and self.v * 2 or nil end,\n\
         }})\n"
    ));
    for _ in 0..10 {
        match rng.range(12) {
            0 => {
                let lim = rng.range(8) + 2;
                let step = rng.range(3) + 1;
                src.push_str(&format!(
                    "for i = 1, {lim}, {step} do a = a + i; b = b + (i % 3) end\n"
                ));
            }
            1 => {
                let lim = rng.range(6) + 2;
                src.push_str(&format!(
                    "for i = {lim}, 1, -1 do if i % 2 == 0 then c = c + i * 2 else c = c + 1 end end\n"
                ));
            }
            2 => {
                let k = rng.range(5) + 1;
                src.push_str(&format!(
                    "local x, y = helper(a % 7 - 2, {k}); a = a + x; b = b + y\n"
                ));
            }
            3 => {
                let v = rng.range(20) + 1;
                src.push_str(&format!(
                    "table.insert(t, {v}); table.sort(t); a = a + t[1] + t[#t]\n"
                ));
            }
            4 => {
                src.push_str(
                    "local u = s .. \"z\"; if u == (s .. \"z\") and s == s then b = b + #u end\n",
                );
            }
            5 => {
                src.push_str(
                    "local ok, r = pcall(function() if a % 2 == 0 then error(\"e\") end return a + b end); c = c + (ok and r or 1)\n",
                );
            }
            6 => {
                src.push_str("local g, n = string.gsub(s, \"xy\", \"Z\", 3); a = a + #g + n\n");
            }
            7 => {
                src.push_str(
                    "local co = coroutine.create(function(n) local x = { coroutine.yield(n, n+1, n+2, n+3, n+4, n+5, n+6, n+7, n+8) } return #x end)\n\
                     local _, r1 = coroutine.resume(co, a)\n\
                     local _, r2 = coroutine.resume(co, 1, 2, 3, 4, 5, 6, 7, 8, 9)\n\
                     b = b + (r1 or 0) + (r2 or 0)\n",
                );
            }
            8 => {
                src.push_str(
                    "local p = pack_open(1, 2, 3, 4, 5, 6, 7, 8, 9, a)\n\
                     c = c + #p + p[#p]\n",
                );
            }
            9 => {
                src.push_str(
                    "local bf = bufmod.new(); bf:encode({ a, obj.z, s }); local dec = bf:decode(); a = a + dec[1] + dec[2]\n",
                );
            }
            10 => {
                src.push_str(
                    "local sf = string.format(\"%s|%q\", obj, obj); local gi = debug.getinfo(1); b = b + #sf + gi.linedefined\n",
                );
            }
            _ => {
                src.push_str(
                    "local okx, vx = xpcall(function() local nil_long_callee_ident_123456 = nil; return nil_long_callee_ident_123456() end, function(e) return #tostring(e) end)\n\
                     c = c + (okx and 0 or vx)\n",
                );
            }
        }
    }
    src.push_str("print(a, b, c, #t, table.concat(t, \",\"))\n");
    src
}

#[test]
fn aot_compiled_generated_programs_zero_drift_parity() {
    let programs: Vec<Program> = (1u64..=32)
        .map(|seed| Program {
            name: format!("synth_{seed:02}"),
            folder: env!("CARGO_MANIFEST_DIR").into(),
            chunk: format!("synth_{seed:02}.lua"),
            text: synth_program(seed).into_bytes(),
        })
        .collect();

    let closed_opts = Options {
        fuel: true,
        closed: true,
        ..Options::default()
    };
    let open_opts = Options {
        fuel: true,
        open: true,
        ..Options::default()
    };
    let closed_batch = Batch::build("synth_parity_closed", &programs, &closed_opts);
    let open_batch = Batch::build("synth_parity_open", &programs, &open_opts);
    let left_batch = Batch::build_left("synth_parity_left", &programs, &open_opts);

    let failures: Vec<String> = support::each(&programs, |program| {
        let (ia, fa) = program.interpret_counting_with_hash(INTERP_SEEDS[0]);
        let (ib, fb) = program.interpret_counting_with_hash(INTERP_SEEDS[1]);
        let (igc, fgc) =
            program.interpret_counting_with_stress(INTERP_SEEDS[0], luagee::GcStress::Incremental);
        if ia.error.is_some() || ia != ib || ia != igc || fa != fb || fa != fgc {
            return Some(format!(
                "{}: interp mismatch fa={fa} fb={fb} fgc={fgc} err={:?}",
                program.name, ia.error
            ));
        }
        let checks = [
            ("closed_a", closed_batch.run_counting(program, PLAIN)),
            ("closed_b", closed_batch.run_counting(program, SEEDS[1])),
            ("open_a", open_batch.run_counting(program, PLAIN)),
            ("open_b", open_batch.run_counting(program, SEEDS[1])),
            ("open_gc", open_batch.run_counting(program, STRESS)),
            ("left_a", left_batch.run_counting(program, PLAIN)),
            ("left_b", left_batch.run_counting(program, SEEDS[1])),
        ];
        for (label, (end, spent)) in checks {
            if ia.difference(&end).is_some() || spent != fa {
                return Some(format!(
                    "{} {label}: interp=({:?},{fa}) vs {label}=({:?},{:?},{spent})",
                    program.name,
                    String::from_utf8_lossy(&ia.printed),
                    String::from_utf8_lossy(&end.printed),
                    end.error
                ));
            }
        }
        None
    })
    .into_iter()
    .flatten()
    .collect();
    assert_eq!(failures, Vec::<String>::new());
}

/// Permanent DoS regression probes verifying exact interp/AOT fuel parity and O(1)/linear cost bounds on:
/// 1. 1 MiB long-string table key lookups/writes/`next` (must not re-hash or copy the string on every lookup);
/// 2. 1 MiB `buffer.decode(s)` and `buf:decode()` repeated 1-byte decodes (must not copy unread bytes);
/// 3. Tight-cap `string.buffer` in-place compaction (`buffer_relocate` billed identically before memmove);
/// 4. Deep-stack (9,600 frames) `debug.getinfo`, `debug.traceback`, `getfenv`, and `error` introspection;
/// 5. Invalid-key `pcall(next, t, missing)` and near-cap 60k-table captured-local churn.
#[test]
fn aot_dos_regression_probes_match_fuel_and_stay_fast() {
    let probes = [
        (
            "dos_long_string_key",
            true,
            r#"
local s1 = string.rep("a", 1024 * 1024)
local s2 = string.rep("a", 1024 * 1024 - 1) .. "a"
local t = { [s1] = 1 }
local miss = {}
local acc = 0
for i = 1, 4000 do
    acc = acc + (t[s2] or 0) + (miss[s1] or 0)
    t[s1] = i
    local k = next(t, s1)
    if k ~= nil then acc = acc + 1 end
end
print(acc, t[s1])
"#,
            Some("500000"),
            Some("16777216"),
        ),
        (
            "dos_buffer_decode_1b",
            true,
            r#"
local buffer = require("string.buffer")
local s = string.rep("\0", 1024 * 1024)
local b_cow = buffer.new():set(s)
local b_own = buffer.new():put(s)
local n = 0
for i = 1, 5000 do
    local ok = pcall(buffer.decode, s)
    if not ok then n = n + 1 end
    if b_cow:decode() == nil then n = n + 1 end
    if b_own:decode() == nil then n = n + 1 end
end
print(n)
"#,
            Some("500000"),
            Some("16777216"),
        ),
        (
            "dos_buffer_relocate_near_cap",
            true,
            r#"
local buffer = require("string.buffer")
local b = buffer.new()
local chunk = string.rep("x", 1024)
for i = 1, 1024 do b:put(chunk) end
for i = 1, 100 do
    b:skip(262144)
    b:put("y")
    b:put(string.rep("z", 262143))
end
print(#b)
"#,
            Some("500000"),
            Some("3145728"),
        ),
        (
            "dos_deep_stack_getinfo",
            true,
            r#"
local function deep(n)
    if n == 0 then
        local c = 0
        for i = 1, 100000 do
            if debug.getinfo(20000) == nil then c = c + 1 end
        end
        return c
    end
    local r = deep(n - 1)
    return r
end
print(deep(9600))
"#,
            Some("500000"),
            Some("16777216"),
        ),
        (
            "dos_deep_stack_traceback",
            true,
            r#"
local function deep(n)
    if n == 0 then
        local c = 0
        for i = 1, 100000 do
            c = c + #debug.traceback("", 20000)
        end
        return c
    end
    local r = deep(n - 1)
    return r
end
print(deep(9600))
"#,
            Some("500000"),
            Some("16777216"),
        ),
        (
            "dos_deep_stack_getfenv",
            false,
            r#"
local function deep(n)
    if n == 0 then
        local c = 0
        for i = 1, 100000 do
            if getfenv(9000) ~= nil then c = c + 1 end
        end
        return c
    end
    local r = deep(n - 1)
    return r
end
print(deep(9600))
"#,
            Some("500000"),
            Some("16777216"),
        ),
        (
            "dos_deep_stack_error",
            true,
            r#"
local function deep(n)
    if n == 0 then
        local c = 0
        for i = 1, 100000 do
            local ok = pcall(error, "x", 9000)
            if not ok then c = c + 1 end
        end
        return c
    end
    local r = deep(n - 1)
    return r
end
print(deep(9600))
"#,
            Some("500000"),
            Some("16777216"),
        ),
        (
            "dos_pcall_next_missing_key",
            true,
            r#"
local t = { a = 1, b = 2 }
local n = 0
for i = 1, 50000 do
    local ok = pcall(next, t, "missing")
    if not ok then n = n + 1 end
end
print(n)
"#,
            Some("500000"),
            Some("16777216"),
        ),
        (
            "dos_captured_local_churn",
            true,
            r#"
local live = {}
for i = 1, 60000 do live[i] = {} end
local c = 0
for i = 1, 20000 do
    local a, b, d, e, f, g, h, j = i, i, i, i, i, i, i, i
    if false then
        return function() return a + b + d + e + f + g + h + j end
    end
    c = c + a
end
print(c)
"#,
            Some("500000"),
            Some("10000000"),
        ),
    ];

    let programs: Vec<Program> = probes
        .iter()
        .map(|(name, _, src, _, _)| Program {
            name: (*name).to_owned(),
            folder: env!("CARGO_MANIFEST_DIR").into(),
            chunk: format!("{name}.lua"),
            text: src.as_bytes().to_vec(),
        })
        .collect();
    let closed_programs: Vec<Program> = probes
        .iter()
        .zip(&programs)
        .filter(|((_, closed_capable, _, _, _), _)| *closed_capable)
        .map(|(_, prog)| prog.clone())
        .collect();
    let closed_opts = Options {
        fuel: true,
        closed: true,
        ..Options::default()
    };
    let open_opts = Options {
        fuel: true,
        open: true,
        ..Options::default()
    };
    let closed_batch = Batch::build("dos_probes_closed", &closed_programs, &closed_opts);
    let open_batch = Batch::build("dos_probes_open", &programs, &open_opts);

    for ((name, closed_capable, _, fuel_lim, mem_lim), program) in probes.iter().zip(&programs) {
        let budget: u64 = fuel_lim.expect("fuel budget").parse().expect("u64");
        let memory: usize = mem_lim.expect("memory cap").parse().expect("usize");
        let limits = luagee::Limits::DEFAULT
            .with_memory(memory)
            .with_fuel_per_call(budget)
            .with_fuel_per_tick(budget);
        let mut lua = luagee::Lua::new(
            limits,
            luagee::Keys {
                hash: INTERP_SEEDS[0],
                random: 0,
            },
        )
        .expect("interp");
        let printed = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = printed.clone();
        lua.set_print(Box::new(move |bytes| {
            sink.lock().unwrap().extend_from_slice(bytes);
        }));
        let chunk = lua.load(&program.chunk, &program.text).expect("load");
        let started = std::time::Instant::now();
        let (res, i_spent) =
            lua.call_with_budget(chunk, &[], budget, luagee::Limit::FuelPerCall, false);
        let i_elapsed = started.elapsed();
        assert!(
            i_elapsed < std::time::Duration::from_secs(2),
            "{name}: interpreter took {i_elapsed:?} for {i_spent} fuel"
        );
        let i_oom_or_fuel = match res {
            Ok(_) => None,
            Err(luagee::Error::Limit(luagee::Limit::FuelPerCall)) => Some("out of fuel"),
            Err(other) => panic!("{name}: unexpected interpreter error {other}"),
        };
        drop(lua);
        let i_printed = std::sync::Arc::into_inner(printed)
            .unwrap()
            .into_inner()
            .unwrap();

        let env = [
            ("LUAGEE_AOT_FUEL", fuel_lim.unwrap()),
            ("LUAGEE_AOT_MEMORY", mem_lim.unwrap()),
        ];
        let mut batches: Vec<(&str, &Batch)> = Vec::with_capacity(2);
        if *closed_capable {
            batches.push(("closed", &closed_batch));
        }
        batches.push(("open", &open_batch));
        for (label, batch) in batches {
            let started = std::time::Instant::now();
            let (end, spent) = batch.run_counting(program, &env);
            let elapsed = started.elapsed();
            assert!(
                elapsed < std::time::Duration::from_secs(2),
                "{name} ({label}): AOT took {elapsed:?} for {spent} fuel"
            );
            assert_eq!(
                end.error.as_deref(),
                i_oom_or_fuel,
                "{name} ({label}): error mismatch"
            );
            assert_eq!(end.printed, i_printed, "{name} ({label}): stdout mismatch");
            assert_eq!(spent, i_spent, "{name} ({label}): fuel mismatch");
        }
    }
}

#[test]
fn slotted_table_clone_and_slot_scans_budget_sweep_parity() {
    let cases: &[(&str, bool, &str)] = &[
        (
            "open_slotted_table_clone_repro",
            false,
            r#"
local function run(code, ...) return assert(loadstring(code .. ' --' .. tostring(1)))(...) end
local t = { f3 = 0 }
run([[ local t = ... for i = 1, 5 do t['h' .. i] = i end for i = 1, 5 do t['h' .. i] = nil end t[4] = 'i' t[2] = 'j' t[1.5] = true ]], t)
run([[ local t = ... local c = require('table.clone')(t) print(c[4], c.f3) ]], t)
"#,
        ),
        (
            "open_slotted_table_scans_after_order_compaction",
            false,
            r#"
local function run(code, ...) return assert(loadstring(code .. ' --' .. tostring(1)))(...) end
local t = { f3 = 0 }
run([[ local t = ... for i = 1, 5 do t['h' .. i] = i end for i = 1, 5 do t['h' .. i] = nil end t[4] = 'i' t[2] = 'j' t[1.5] = true ]], t)
run([[
  local t = ...
  local nkeys = require('table.nkeys')
  local clone = require('table.clone')
  local clear = require('table.clear')
  local c = clone(t)
  local n1 = nkeys(t)
  local m1 = table.maxn(t)
  t.h1 = 99
  local c2 = clone(t)
  local n2 = nkeys(t)
  clear(t)
  print(c[4], c[2], c[1.5], c.f3, n1, m1, c2.h1, n2, nkeys(t))
]], t)
"#,
        ),
        (
            "closed_and_open_table_clone_after_hash_deletes",
            true,
            r#"
local t = { f3 = 0 }
for i = 1, 5 do t['h' .. i] = i end
for i = 1, 5 do t['h' .. i] = nil end
t[4] = 'i'
t[2] = 'j'
t[1.5] = true
local clone = require('table.clone')
local nkeys = require('table.nkeys')
local c = clone(t)
print(c[4], c[2], c[1.5], c.f3, nkeys(t), nkeys(c))
"#,
        ),
    ];

    let programs: Vec<Program> = cases
        .iter()
        .map(|(name, _, src)| Program {
            name: (*name).to_owned(),
            folder: env!("CARGO_MANIFEST_DIR").into(),
            chunk: format!("{name}.lua"),
            text: src.as_bytes().to_vec(),
        })
        .collect();
    let closed_programs: Vec<Program> = cases
        .iter()
        .zip(&programs)
        .filter(|((_, closed_capable, _), _)| *closed_capable)
        .map(|(_, prog)| prog.clone())
        .collect();

    let closed_opts = Options {
        fuel: true,
        closed: true,
        ..Options::default()
    };
    let open_opts = Options {
        fuel: true,
        open: true,
        ..Options::default()
    };
    let closed_batch = Batch::build("slotted_clone_closed", &closed_programs, &closed_opts);
    let open_batch = Batch::build("slotted_clone_open", &programs, &open_opts);
    let left_batch = Batch::build_left("slotted_clone_left", &programs, &open_opts);

    for ((name, closed_capable, _), program) in cases.iter().zip(&programs) {
        let (interp_end, exact_cost) = program.interpret_counting_with_hash(INTERP_SEEDS[0]);
        assert_eq!(
            interp_end.error, None,
            "{name}: interpreter failed: {:?}",
            interp_end.error
        );
        assert!(exact_cost > 0, "{name}: expected non-zero fuel cost");

        let budgets: Vec<u64> = (0..=exact_cost).collect();
        let failures: Vec<String> = support::each(&budgets, |&budget| {
            let lim = budget.to_string();
            let env_plain = [("LUAGEE_AOT_FUEL", lim.as_str())];
            let env_left = [("LUAGEE_AOT_FUEL", lim.as_str()), ("LUAGEE_AOT_LEAVE", "1")];

            let (i_end, i_spent) = program.interpret_with_fuel_budget(budget);
            let expect_ok = budget == exact_cost;
            let mut runs = Vec::with_capacity(3);
            if *closed_capable {
                let (end, spent) = closed_batch.run_counting(program, &env_plain);
                runs.push(("closed", end, spent));
            }
            let (o_end, o_spent) = open_batch.run_counting(program, &env_plain);
            runs.push(("open", o_end, o_spent));
            let (l_end, l_spent) = left_batch.run_counting(program, &env_left);
            runs.push(("left", l_end, l_spent));

            for (label, end, spent) in runs {
                let status_matches = if expect_ok {
                    end.error.is_none()
                } else {
                    end.error.as_deref() == Some("out of fuel")
                };
                if !status_matches || end.printed != i_end.printed || spent != i_spent {
                    return Some(format!(
                        "{name} b={budget}/{exact_cost} {label}: interp=({:?},{:?},{i_spent}) vs {label}=({:?},{:?},{spent})",
                        i_end.error, i_end.printed, end.error, end.printed
                    ));
                }
            }
            None
        })
        .into_iter()
        .flatten()
        .collect();

        assert!(
            failures.is_empty(),
            "{name} budget sweep mismatches ({} total, first 10):\n{}",
            failures.len(),
            failures
                .iter()
                .take(10)
                .cloned()
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
}
