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

const SWEEP_CASES: [SweepCase; 9] = [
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
        "local a, b, c = 1, 2, 3\nlocal t = { 4, 2, 7, 1, 5 }\nlocal s = (\"xy\"):rep(22)\n",
    );
    let helper_k = (rng.range(5) + 1) as i64;
    src.push_str(&format!(
        "local function helper(x, y)\n  local r = (x > 0) and (x * {helper_k} + y) or (y - x)\n  return r, r + 1\nend\n"
    ));
    for _ in 0..8 {
        match rng.range(7) {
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
            _ => {
                src.push_str("local g, n = string.gsub(s, \"xy\", \"Z\", 3); a = a + #g + n\n");
            }
        }
    }
    src.push_str("print(a, b, c, #t, table.concat(t, \",\"))\n");
    src
}

#[test]
fn aot_compiled_generated_programs_zero_drift_parity() {
    let programs: Vec<Program> = (1u64..=16)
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
            ("open_gc", open_batch.run_counting(program, STRESS)),
            ("left_a", left_batch.run_counting(program, PLAIN)),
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
