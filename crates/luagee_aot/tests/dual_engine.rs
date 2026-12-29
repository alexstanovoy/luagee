//! Equal-conditions dual-engine parity harness for `crates/luagee/tests/dual_engine/`.
//!
//! Compiles and verifies EVERY script in `crates/luagee/tests/dual_engine/` across:
//! 1. `luagee` interpreter (seed A, seed B, and `GcStress::Incremental` where applicable);
//! 2. `luagee_aot` `closed` mode (whenever closed-capable, seed A + seed B);
//! 3. `luagee_aot` `open` mode (seed A + seed B + `LUAGEE_AOT_STRESS=1` where applicable);
//! 4. `luagee_aot` `left-everywhere` (`exits_everywhere: true`, `LUAGEE_AOT_LEAVE=1`, seed A + seed B);
//!
//! under IDENTICAL limits & fuel budgets, asserting identical stdout/error/limit outcomes AND exact `0` fuel drift
//! (`interp_fuel == aot_fuel`) for every `in_contract` script.
//!
//! Also runs a hosted Rust-callback parity suite verifying identical results, errors, checkpoints, multi-call tick
//! accounting, host userdata, `Send` thread hops, and exact `0` fuel drift between `luagee::Lua` and
//! `luagee_aot_rt::host::Lua` (`closed` + `open`), plus a static guard preventing new pure-Lua regressions from
//! landing interpreter-only.

#![forbid(unsafe_code)]

#[allow(dead_code, reason = "shared with crates/luagee/tests/dual_engine.rs")]
#[path = "../../luagee/tests/support/dual_engine.rs"]
mod shared;
#[allow(dead_code, reason = "each test uses a subset of shared helpers")]
mod support;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use luagee::Limit;
use luagee_aot::compile::emit::Options;
use luagee_aot::compile::{Entry, Folders, Given, Host, Source, compile_hosted};

use shared::{Contract, DualCase, Expectation};
use support::{Batch, Ended, INTERP_SEEDS, PLAIN, Program, SCRUBBED_AOT_ENV, SEEDS, STRESS};

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn dual_engine_dir() -> PathBuf {
    workspace_root().join("crates/luagee/tests/dual_engine")
}

fn to_program(case: &DualCase) -> Program {
    Program {
        name: case.name.clone(),
        folder: case.folder.clone(),
        chunk: case.chunk.clone(),
        text: case.text.clone(),
    }
}

/// Exact set of `crates/luagee/tests/dual_engine/` cases expected to require open mode (refused by `--closed`).
///
/// Pinning this list ensures a compiler regression that starts refusing additional scripts immediately fails the
/// test instead of silently losing closed-mode coverage.
const EXPECTED_OPEN_ONLY: &[&str] = &[
    "conformance_debug_and_tail_builtins",
    "conformance_fenv_levels_mixed",
    "edge_fenv_aot_c_frames",
    "edge_fenv_aot_dynamic_xpcall",
    "edge_fenv_c_cont_native",
    "edge_module_reload_open",
    "edge_module_tail_fenv",
    "edge_table_shape_slotted_scan",
    "edge_tail_fenv_chain",
    "security_gc_uaf_regressions",
    "security_gsub_and_patterns",
    "stdlib_table_extensions",
];

fn classify_closed(program: &Program, limits: luagee::Limits) -> bool {
    let opts = Options {
        closed: true,
        limits,
        ..Options::default()
    };
    program.translate(&opts).is_ok()
}

fn assert_outcome_matches(
    case: &DualCase,
    label: &str,
    interp: &Ended,
    aot: &Ended,
    aot_fuel: u64,
    interp_fuel: u64,
) {
    assert_eq!(
        interp.printed,
        aot.printed,
        "{} ({label}): stdout mismatch\ninterp={:?}\naot={:?}\ninterp_err={:?}\naot_err={:?}",
        case.name,
        String::from_utf8_lossy(&interp.printed),
        String::from_utf8_lossy(&aot.printed),
        interp.error,
        aot.error
    );

    match &case.expectation {
        Expectation::Ok => {
            assert_eq!(
                interp.error, None,
                "{} ({label}): interp failed unexpectedly: {:?}",
                case.name, interp.error
            );
            assert_eq!(
                aot.error, None,
                "{} ({label}): aot failed unexpectedly: {:?}",
                case.name, aot.error
            );
        }
        Expectation::Error(sub) => {
            let i_err = interp.error.as_deref().unwrap_or_default();
            let a_err = aot.error.as_deref().unwrap_or_default();
            assert!(
                i_err.contains(sub),
                "{} ({label}): interp error {i_err:?} missing {sub:?}",
                case.name
            );
            assert!(
                a_err.contains(sub),
                "{} ({label}): aot error {a_err:?} missing {sub:?}",
                case.name
            );
        }
        Expectation::Limit(expected) => {
            let expected_aot = match expected {
                Limit::Memory => "out of memory".to_owned(),
                Limit::FuelPerCall | Limit::FuelPerTick => "out of fuel".to_owned(),
                other => other.to_string(),
            };
            assert_eq!(
                aot.error.as_deref(),
                Some(expected_aot.as_str()),
                "{} ({label}): expected aot limit {expected_aot:?}, got {:?}",
                case.name,
                aot.error
            );
        }
    }

    if case.contract == Contract::InContract {
        assert_eq!(
            aot_fuel,
            interp_fuel,
            "{} ({label}): fuel drift detected (interp={interp_fuel}, aot={aot_fuel}, delta={})",
            case.name,
            aot_fuel as i128 - interp_fuel as i128
        );
    }
}

#[test]
fn dual_engine_corpus_and_test_directory_guard() {
    let dir = dual_engine_dir();
    let cases = shared::discover(&dir).unwrap_or_else(|e| panic!("{e}"));
    assert!(
        cases.len() >= 15,
        "expected comprehensive dual_engine corpus (>= 15 cases), got {}",
        cases.len()
    );
    for case in &cases {
        let observes = shared::case_observes_gc(case);
        assert_eq!(
            case.contract == Contract::ObservesGc,
            observes,
            "{}: contract {:?} disagrees with GC-observation tokens in source",
            case.name,
            case.contract
        );
    }

    let interp_tests_dir = workspace_root().join("crates/luagee/tests");
    shared::audit_interp_test_directory(&interp_tests_dir).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        shared::count_test_attributes(
            r##"
            // #[test]
            /* #[test] /* nested #[test] */ */
            const S: &str = "#[test]";
            const R: &str = r#"#[test]"#;
            #[cfg(test)]
            mod m {
                #[allow(dead_code, reason = "a test helper")]
                #[should_panic(expected = "test")]
                #[test]
                fn a() {}
                #[cfg_attr(test, test)]
                fn b() {}
                #[core::prelude::v1::test]
                fn c() {}
            }
            "##
        ),
        3
    );

    // Self-check: directory guard must reject unknown subdirectories (tests/<name>/main.rs)
    // as well as any `main.rs` placed inside an allowed support/fixture subdirectory.
    let probe_root = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("aot")
        .join(format!("dir_guard_probe_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&probe_root);
    std::fs::create_dir_all(&probe_root).expect("create probe root");
    for &(file, count) in shared::ALLOWED_INTERP_TESTS {
        let mut body = String::new();
        for i in 0..count {
            body.push_str(&format!("#[test]\nfn t{i}() {{}}\n"));
        }
        std::fs::write(probe_root.join(file), body).expect("write stub test file");
    }
    for &sub in shared::ALLOWED_INTERP_TEST_DIRS {
        std::fs::create_dir_all(probe_root.join(sub)).expect("create allowed subdir");
    }
    shared::audit_interp_test_directory(&probe_root)
        .unwrap_or_else(|e| panic!("clean stub directory should pass: {e}"));

    let sneaky = probe_root.join("sneaky_interp_only");
    std::fs::create_dir_all(&sneaky).expect("create sneaky subdir");
    std::fs::write(sneaky.join("main.rs"), "#[test]\nfn bypass() {}\n")
        .expect("write sneaky main.rs");
    let err = shared::audit_interp_test_directory(&probe_root)
        .expect_err("unknown tests/<name>/main.rs subdirectory must be rejected");
    assert!(
        err.contains("sneaky_interp_only"),
        "unexpected error: {err}"
    );
    std::fs::remove_dir_all(&sneaky).expect("remove sneaky subdir");

    let support_main = probe_root.join("support/main.rs");
    std::fs::write(&support_main, "#[test]\nfn bypass() {}\n").expect("write support/main.rs");
    let err = shared::audit_interp_test_directory(&probe_root)
        .expect_err("main.rs inside allowed subdirectory must be rejected");
    assert!(err.contains("support/main.rs"), "unexpected error: {err}");
    let _ = std::fs::remove_dir_all(&probe_root);
}

#[test]
fn dual_engine_pure_lua_parity_equal_limits_and_zero_fuel_drift() {
    let cases = shared::discover(&dual_engine_dir()).unwrap_or_else(|e| panic!("{e}"));
    assert!(!cases.is_empty());

    // Group by compile-time `string_length` limit (memory and fuel caps are supplied per-run at runtime).
    let mut groups: BTreeMap<usize, Vec<(DualCase, Program, bool)>> = BTreeMap::new();
    let mut actual_open_only: Vec<String> = Vec::new();
    for case in cases {
        let prog = to_program(&case);
        let closed_ok = classify_closed(&prog, case.limits);
        if !closed_ok {
            actual_open_only.push(case.name.clone());
        }
        groups
            .entry(case.limits.string_length)
            .or_default()
            .push((case, prog, closed_ok));
    }
    actual_open_only.sort();
    let expected_open_only: Vec<String> = EXPECTED_OPEN_ONLY
        .iter()
        .map(|name| (*name).to_owned())
        .collect();
    assert_eq!(
        actual_open_only, expected_open_only,
        "closed-mode refusal set drifted (actual vs EXPECTED_OPEN_ONLY)"
    );

    for (group_idx, (string_length, items)) in groups.into_iter().enumerate() {
        let base_limits = luagee::Limits::DEFAULT.with_string_length(string_length);
        let all_progs: Vec<Program> = items.iter().map(|(_, p, _)| p.clone()).collect();
        let closed_progs: Vec<Program> = items
            .iter()
            .filter(|(_, _, closed)| *closed)
            .map(|(_, p, _)| p.clone())
            .collect();

        let closed_opts = Options {
            fuel: true,
            closed: true,
            open: false,
            limits: base_limits,
            ..Options::default()
        };
        let open_opts = Options {
            fuel: true,
            closed: false,
            open: true,
            limits: base_limits,
            ..Options::default()
        };
        let left_opts = Options {
            fuel: true,
            closed: false,
            open: true,
            exits_everywhere: true,
            limits: base_limits,
            ..Options::default()
        };

        let closed_batch = (!closed_progs.is_empty()).then(|| {
            Batch::build(
                &format!("dual_engine_closed_{group_idx}"),
                &closed_progs,
                &closed_opts,
            )
        });
        let open_batch = Batch::build(
            &format!("dual_engine_open_{group_idx}"),
            &all_progs,
            &open_opts,
        );
        let left_batch = Batch::build(
            &format!("dual_engine_left_{group_idx}"),
            &all_progs,
            &left_opts,
        );

        let failures: Vec<String> = support::each(&items, |(case, prog, closed_ok)| {
            let (interp_a, interp_a_fuel) = prog.interpret_with_budget_keys_and_stress(
                case.limits,
                luagee::Keys {
                    hash: INTERP_SEEDS[0],
                    random: 0,
                },
                luagee::GcStress::Off,
                case.fuel_budget,
            );
            let (interp_b, interp_b_fuel) = prog.interpret_with_budget_keys_and_stress(
                case.limits,
                luagee::Keys {
                    hash: INTERP_SEEDS[1],
                    random: 0,
                },
                luagee::GcStress::Off,
                case.fuel_budget,
            );
            if interp_a.difference(&interp_b).is_some() || interp_a_fuel != interp_b_fuel {
                return Some(format!(
                    "{}: interpreter seed mismatch ({interp_a_fuel} vs {interp_b_fuel})",
                    case.name
                ));
            }
            if case.gc_stress {
                let (interp_gc, interp_gc_fuel) = prog.interpret_with_budget_keys_and_stress(
                    case.limits,
                    luagee::Keys {
                        hash: INTERP_SEEDS[0],
                        random: 0,
                    },
                    luagee::GcStress::Incremental,
                    case.fuel_budget,
                );
                if interp_a.difference(&interp_gc).is_some() || interp_a_fuel != interp_gc_fuel {
                    return Some(format!(
                        "{}: interpreter GC-stress mismatch ({interp_a_fuel} vs {interp_gc_fuel})",
                        case.name
                    ));
                }
            }

            let mem_str = case.limits.memory.to_string();
            let fuel_str = case.fuel_budget.to_string();
            let base_env = [
                ("LUAGEE_AOT_MEMORY", mem_str.as_str()),
                ("LUAGEE_AOT_FUEL", fuel_str.as_str()),
            ];

            let run_with = |batch: &Batch, extra: &[(&str, &str)]| {
                let env: Vec<(&str, &str)> = base_env
                    .iter()
                    .copied()
                    .chain(extra.iter().copied())
                    .collect();
                batch.run_counting(prog, &env)
            };

            if *closed_ok && let Some(batch) = closed_batch.as_ref() {
                let (end_a, fuel_a) = run_with(batch, PLAIN);
                let (end_b, fuel_b) = run_with(batch, SEEDS[1]);
                assert_outcome_matches(
                    case,
                    "closed_seed_a",
                    &interp_a,
                    &end_a,
                    fuel_a,
                    interp_a_fuel,
                );
                assert_outcome_matches(
                    case,
                    "closed_seed_b",
                    &interp_a,
                    &end_b,
                    fuel_b,
                    interp_a_fuel,
                );
                if case.contract == Contract::ObservesGc && fuel_a != fuel_b {
                    return Some(format!(
                        "{}: closed seed fuel mismatch ({fuel_a} vs {fuel_b})",
                        case.name
                    ));
                }
            }

            let (open_a, open_a_fuel) = run_with(&open_batch, PLAIN);
            let (open_b, open_b_fuel) = run_with(&open_batch, SEEDS[1]);
            assert_outcome_matches(
                case,
                "open_seed_a",
                &interp_a,
                &open_a,
                open_a_fuel,
                interp_a_fuel,
            );
            assert_outcome_matches(
                case,
                "open_seed_b",
                &interp_a,
                &open_b,
                open_b_fuel,
                interp_a_fuel,
            );
            if case.contract == Contract::ObservesGc && open_a_fuel != open_b_fuel {
                return Some(format!(
                    "{}: open seed fuel mismatch ({open_a_fuel} vs {open_b_fuel})",
                    case.name
                ));
            }
            if case.gc_stress {
                let (open_gc, open_gc_fuel) = run_with(&open_batch, STRESS);
                assert_outcome_matches(
                    case,
                    "open_gc_stress",
                    &interp_a,
                    &open_gc,
                    open_gc_fuel,
                    interp_a_fuel,
                );
            }

            let (left_a, left_a_fuel) = run_with(&left_batch, &[("LUAGEE_AOT_LEAVE", "1")]);
            let (left_b, left_b_fuel) =
                run_with(&left_batch, &[("LUAGEE_AOT_LEAVE", "1"), SEEDS[1][0]]);
            assert_outcome_matches(
                case,
                "left_seed_a",
                &interp_a,
                &left_a,
                left_a_fuel,
                interp_a_fuel,
            );
            assert_outcome_matches(
                case,
                "left_seed_b",
                &interp_a,
                &left_b,
                left_b_fuel,
                interp_a_fuel,
            );
            if case.contract == Contract::ObservesGc && left_a_fuel != left_b_fuel {
                return Some(format!(
                    "{}: left seed fuel mismatch ({left_a_fuel} vs {left_b_fuel})",
                    case.name
                ));
            }

            None
        })
        .into_iter()
        .flatten()
        .collect();

        assert_eq!(failures, Vec::<String>::new());
    }
}

// --- Hosted Rust-callback dual-engine equal-conditions parity suite -----------------------------------------

const HOSTED_PARITY_SCRIPT: &str = r#"
function RunScenario(seed)
    Checkpoint("start")
    local t = { base = seed, items = { 10, 20, 30 } }
    local sum, tag = MutateAndSum(t, 5)
    Checkpoint("after_mutate")

    -- Reentrant Rust -> Lua -> Rust callback with fuel checkpoint inside.
    local cb_res = Reenter(function(x)
        Checkpoint("inside_reenter")
        local acc = 0
        for i = 1, 12 do
            acc = acc + x * i
        end
        return acc, "re:" .. tostring(x)
    end, seed + 3)
    Checkpoint("after_reenter")

    -- Host error caught by pcall and xpcall.
    local ok_p, err_p = pcall(FailHost, "denied")
    local ok_x, err_x = xpcall(function()
        return FailHost("boom")
    end, function(e)
        return "xp:" .. tostring(e):gsub("^[^:]*:%d+: ", "")
    end)
    Checkpoint("after_errors")

    -- Host userdata with __index / __len / __tostring metamethods.
    local v = MakeVec(3, 4)
    local vlen = #v
    local vs = tostring(v)
    local vx = v.x + v.y
    Checkpoint("after_userdata")

    -- Host writes through Vm::get_metatable, table mutation, kept tables, and host API fuel accounting.
    local proto = { v = 1 }
    proto.__index = proto
    local e = setmetatable({}, proto)
    local before_meta = e.v
    PokeMeta(e)
    local after_e, after_proto = e.v, proto.v

    local kept_tbl = { hp = 10, inner = { v = 1 } }
    local mt = { __index = { ghost = "boo" } }
    KeepTable(kept_tbl)
    local old_hp = kept_tbl.hp
    MutateKept(mt)
    local new_hp, new_inner, new_ghost = kept_tbl.hp, kept_tbl.inner.v, kept_tbl.ghost

    HostOps({ 1, 2, 3, x = 1 })

    -- Host writes through the string metatable's __index table (string library).
    local str = "abc"
    local pre_up, pre_len = str:upper(), str:len()
    PokeStr(str)
    local post_up, post_lib, post_len, post_ghost = str:upper(), string.upper(str), str:len(), str.ghost
    Checkpoint("after_host_ops")

    print(
        sum, tag, t.extra, cb_res, ok_p, tostring(err_p):match("denied"), ok_x, err_x,
        vlen, vs, vx, before_meta, after_e, after_proto, old_hp, new_hp, new_inner, new_ghost,
        pre_up, pre_len, post_up, post_lib, post_len, post_ghost
    )
    return sum + cb_res + vx, vs
end

function FailLua(x)
    local a = x + 1
    error("lua_fail_" .. tostring(a), 0)
end

function ExhaustHostFuel()
    local ok, err = pcall(function()
        BurnHost(80000)
        return "unreachable"
    end)
    print("MUST_NOT_PRINT", ok, err)
end
"#;

const HOSTED_PARITY_RUNNER: &str = r#"
#![forbid(unsafe_code)]

mod closed_prog;
mod open_prog;

use std::sync::{Arc, Mutex};

const SCRIPT: &str = include_str!("script.lua");
const SEEDS: [[u64; 2]; 2] = [[0, 0], [0x1234_5678_9abc_def0, 0xfedc_ba98_7654_3210]];

#[derive(Clone, Copy)]
struct Vec2 {
    x: f64,
    y: f64,
}

#[derive(Debug, PartialEq, Eq)]
struct HostSnapshot {
    printed: Vec<u8>,
    run1_fuel: u64,
    run2_fuel: u64,
    fail_fuel: u64,
    exhaust_fuel: u64,
    tick_left_after_run2: u64,
    fail_err_msg: String,
    exhaust_is_fuel_limit: bool,
    checkpoints: Vec<(String, u64)>,
    thread_hop_fuel: u64,
}

macro_rules! run_hosted_suite {
    ($engine:path, $make_lua:expr, $limits:expr) => {{
        use $engine as engine;
        let mut lua = $make_lua;
        let printed = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&printed);
        lua.set_print(Box::new(move |bytes| {
            sink.lock().expect("sink").extend_from_slice(bytes);
        }));

        let checkpoints = Arc::new(Mutex::new(Vec::new()));
        let cp_log = Arc::clone(&checkpoints);
        let call_budget: u64 = $limits.fuel_per_call;

        let cp_fn: engine::HostFunction = Arc::new(move |vm, args| {
            let tag_id = vm.check_string(args, 0)?;
            let tag = String::from_utf8_lossy(
                vm.bytes(engine::Value::String(tag_id)).unwrap_or_default(),
            )
            .into_owned();
            let spent = call_budget.saturating_sub(vm.fuel_left());
            cp_log.lock().expect("log").push((tag, spent));
            Ok(0)
        });
        let mutate_fn: engine::HostFunction = Arc::new(|vm, args| {
            let tbl = vm.check_table(args, 0)?;
            let bonus = vm.check_number(args, 1)?;
            let base = match vm.raw_get_field(tbl, b"base")? {
                engine::Value::Number(n) => n,
                _ => 0.0,
            };
            let items = match vm.raw_get_field(tbl, b"items")? {
                engine::Value::Table(t) => t,
                _ => return Err(vm.error("items table expected")),
            };
            let mut total = base + bonus;
            for i in 1..=3 {
                if let engine::Value::Number(n) = vm.raw_get(items, engine::Value::Number(f64::from(i)))? {
                    total += n;
                }
            }
            let extra_key = vm.new_string(b"extra")?;
            vm.raw_set(tbl, extra_key, engine::Value::Number(total * 2.0))?;
            let tag = vm.new_string(b"mut_ok")?;
            vm.results(&[engine::Value::Number(total), tag])
        });
        let reenter_fn: engine::HostFunction = Arc::new(|vm, args| {
            let func = vm.arg(args, 0);
            let x = vm.arg(args, 1);
            let out = vm.call(func, &[x])?;
            vm.results(&out)
        });
        let fail_fn: engine::HostFunction = Arc::new(|vm, args| {
            let msg_id = vm.check_string(args, 0)?;
            let msg = vm.bytes(engine::Value::String(msg_id)).unwrap_or_default().to_vec();
            Err(vm.error(msg))
        });
        let burn_fn: engine::HostFunction = Arc::new(|vm, args| {
            let amount = vm.check_integer(args, 0)?.unsigned_abs();
            vm.charge_fuel(amount)?;
            Ok(0)
        });
        let poke_meta_fn: engine::HostFunction = Arc::new(|vm, args| {
            let v = vm.arg(args, 0);
            if let Some(meta) = vm.get_metatable(v) {
                let text = vm.new_string(b"from_host_meta")?;
                vm.raw_set_field(meta, b"v", text)?;
            }
            Ok(0)
        });
        let poke_str_fn: engine::HostFunction = Arc::new(|vm, args| {
            let v = vm.arg(args, 0);
            if let Some(meta) = vm.get_metatable(v)
                && let engine::Value::Table(lib) = vm.raw_get_field(meta, b"__index")?
            {
                let host_upper: engine::HostFunction = Arc::new(|vm, _| {
                    let s = vm.new_string(b"HOST")?;
                    vm.results(&[s])
                });
                let f = vm.new_function("upper", host_upper)?;
                vm.raw_set_field(lib, b"upper", f)?;
                let ghost = vm.new_string(b"boo")?;
                vm.raw_set_field(lib, b"ghost", ghost)?;
            }
            Ok(0)
        });
        let kept_slot: Arc<Mutex<Option<engine::Value>>> = Arc::new(Mutex::new(None));
        let keep_in = Arc::clone(&kept_slot);
        let keep_fn: engine::HostFunction = Arc::new(move |vm, args| {
            let v = vm.arg(args, 0);
            vm.pin(v)?;
            *keep_in.lock().expect("keep") = Some(v);
            Ok(0)
        });
        let mutate_kept_fn: engine::HostFunction = Arc::new(move |vm, args| {
            let meta = match vm.arg(args, 0) {
                engine::Value::Table(m) => Some(m),
                _ => None,
            };
            if let Some(engine::Value::Table(t)) = kept_slot.lock().expect("kept").take() {
                let text = vm.new_string(b"mutated_hp")?;
                vm.raw_set_field(t, b"hp", text)?;
                if let engine::Value::Table(inner) = vm.raw_get_field(t, b"inner")? {
                    let inner_s = vm.new_string(b"mutated_inner")?;
                    vm.raw_set_field(inner, b"v", inner_s)?;
                }
                vm.set_metatable(t, meta)?;
                vm.unpin(engine::Value::Table(t))?;
            }
            Ok(0)
        });
        let ops_log = Arc::clone(&checkpoints);
        let host_ops_fn: engine::HostFunction = Arc::new(move |vm, args| {
            let t = vm.check_table(args, 0)?;
            let mut last = vm.fuel_left();
            let mut note = |now: u64, what: String| {
                ops_log.lock().expect("ops_log").push((what, last - now));
                last = now;
            };
            for n in [0usize, 1, 15, 16, 40, 256] {
                vm.new_string(&vec![b'q'; n])?;
                note(vm.fuel_left(), format!("string_{n}"));
            }
            vm.new_table()?;
            note(vm.fuel_left(), "table".to_owned());
            vm.raw_get_i(t, 2)?;
            note(vm.fuel_left(), "get_i".to_owned());
            vm.raw_get_field(t, b"x")?;
            note(vm.fuel_left(), "get_field".to_owned());
            vm.raw_set_i(t, 9, engine::Value::Number(1.0))?;
            note(vm.fuel_left(), "set_i".to_owned());
            let nil_err = vm.raw_set(t, engine::Value::Nil, engine::Value::Number(1.0)).is_err();
            note(vm.fuel_left(), format!("nil_key_{nil_err}"));
            let nan_err = vm.raw_set(t, engine::Value::Number(f64::NAN), engine::Value::Number(1.0)).is_err();
            note(vm.fuel_left(), format!("nan_key_{nan_err}"));
            let mut key = engine::Value::Nil;
            while let Some((k, _)) = vm.raw_next(t, key)? {
                key = k;
                note(vm.fuel_left(), "next".to_owned());
            }
            note(vm.fuel_left(), "next_end".to_owned());
            let bad_next = vm.raw_next(t, engine::Value::Number(77.0)).is_err();
            note(vm.fuel_left(), format!("next_bad_{bad_next}"));
            for _ in 0..25 {
                vm.pin(engine::Value::Table(t))?;
            }
            note(vm.fuel_left(), "pins_25".to_owned());
            for _ in 0..26 {
                let was = vm.unpin(engine::Value::Table(t))?;
                note(vm.fuel_left(), format!("unpin_{was}"));
            }
            vm.set_metatable(t, None)?;
            note(vm.fuel_left(), "meta".to_owned());
            vm.userdata(5_u64, None, 64)?;
            note(vm.fuel_left(), "userdata".to_owned());
            let bad_chunk = vm.instantiate_chunk(engine::Value::Nil).is_err();
            note(vm.fuel_left(), format!("chunk_{bad_chunk}"));
            Ok(0)
        });

        let vec_meta = {
            let vm = &mut lua.vm();
            let meta = vm.new_table().expect("meta table");
            vm.pin(engine::Value::Table(meta)).expect("pin meta");
            let index_fn: engine::HostFunction = Arc::new(|vm, args| {
                let u = vm.arg(args, 0);
                let Some(v) = vm.userdata_ref::<Vec2>(u).copied() else {
                    return Err(vm.arg_error(args, 0, "Vec2"));
                };
                let k = vm.check_string(args, 1)?;
                let out = match vm.bytes(engine::Value::String(k)).unwrap_or_default() {
                    b"x" => engine::Value::Number(v.x),
                    b"y" => engine::Value::Number(v.y),
                    _ => engine::Value::Nil,
                };
                vm.results(&[out])
            });
            let len_fn: engine::HostFunction = Arc::new(|vm, args| {
                let u = vm.arg(args, 0);
                let Some(v) = vm.userdata_ref::<Vec2>(u).copied() else {
                    return Err(vm.arg_error(args, 0, "Vec2"));
                };
                vm.results(&[engine::Value::Number((v.x * v.x + v.y * v.y).sqrt())])
            });
            let ts_fn: engine::HostFunction = Arc::new(|vm, args| {
                let u = vm.arg(args, 0);
                let Some(v) = vm.userdata_ref::<Vec2>(u).copied() else {
                    return Err(vm.arg_error(args, 0, "Vec2"));
                };
                let s = vm.new_string(format!("Vec2({},{})", v.x as i64, v.y as i64).as_bytes())?;
                vm.results(&[s])
            });
            let f_idx = vm.new_function("__index", index_fn).expect("__index");
            let f_len = vm.new_function("__len", len_fn).expect("__len");
            let f_ts = vm.new_function("__tostring", ts_fn).expect("__tostring");
            vm.raw_set_field(meta, b"__index", f_idx).expect("set __index");
            vm.raw_set_field(meta, b"__len", f_len).expect("set __len");
            vm.raw_set_field(meta, b"__tostring", f_ts).expect("set __tostring");
            meta
        };
        let make_vec_fn: engine::HostFunction = Arc::new(move |vm, args| {
            let x = vm.check_number(args, 0)?;
            let y = vm.check_number(args, 1)?;
            let u = vm.userdata(Vec2 { x, y }, Some(vec_meta), 16)?;
            vm.results(&[u])
        });

        for (name, func) in [
            ("Checkpoint", cp_fn),
            ("MutateAndSum", mutate_fn),
            ("Reenter", reenter_fn),
            ("FailHost", fail_fn),
            ("BurnHost", burn_fn),
            ("MakeVec", make_vec_fn),
            ("PokeMeta", poke_meta_fn),
            ("PokeStr", poke_str_fn),
            ("KeepTable", keep_fn),
            ("MutateKept", mutate_kept_fn),
            ("HostOps", host_ops_fn),
        ] {
            let f = lua.function(name, func).expect("host fn");
            lua.set_global(name, f).expect("set global");
        }

        let chunk = lua.load("hosted_parity", SCRIPT.as_bytes()).expect("load");
        lua.call(chunk, &[]).expect("init chunk");

        let run_scenario = lua.global("RunScenario").expect("RunScenario");
        let fail_lua = lua.global("FailLua").expect("FailLua");
        let exhaust = lua.global("ExhaustHostFuel").expect("ExhaustHostFuel");

        // 1. Two calls within one tick: verify exact multi-call tick fuel accounting.
        lua.begin_tick();
        let before1 = lua.tick_fuel_left();
        let out1 = lua.call(run_scenario, &[engine::Value::Number(7.0)]).expect("run1");
        let run1_fuel = before1 - lua.tick_fuel_left();
        assert_eq!(out1.len(), 2);

        let before2 = lua.tick_fuel_left();
        let out2 = lua.call(run_scenario, &[engine::Value::Number(11.0)]).expect("run2");
        let run2_fuel = before2 - lua.tick_fuel_left();
        assert_eq!(out2.len(), 2);
        let tick_left_after_run2 = lua.tick_fuel_left();

        // 2. Lua error caught by Rust host + clean recovery.
        lua.begin_tick();
        let before_fail = lua.tick_fuel_left();
        let fail_res = lua.call(fail_lua, &[engine::Value::Number(41.0)]);
        let fail_fuel = before_fail - lua.tick_fuel_left();
        let fail_err_msg = match fail_res {
            Err(engine::Error::Runtime { message, .. }) => message,
            other => panic!("expected runtime error, got {other:?}"),
        };

        // 3. Host vm.charge_fuel exhausting fuel_per_call cannot be caught by Lua pcall.
        lua.begin_tick();
        let before_ex = lua.tick_fuel_left();
        let ex_res = lua.call(exhaust, &[]);
        let exhaust_fuel = before_ex - lua.tick_fuel_left();
        let exhaust_is_fuel_limit = matches!(ex_res, Err(engine::Error::Limit(engine::Limit::FuelPerCall)));

        // 4. Move live Lua state to a scoped OS thread (Send) and continue executing with 0 fuel drift.
        let (lua, thread_hop_fuel) = std::thread::scope(|scope| {
            let stack = 16 << 20;
            std::thread::Builder::new()
                .stack_size(stack)
                .spawn_scoped(scope, move || {
                    lua.begin_tick();
                    let before = lua.tick_fuel_left();
                    let f = lua.global("RunScenario").expect("RunScenario on worker");
                    lua.call(f, &[engine::Value::Number(19.0)]).expect("worker run");
                    let spent = before - lua.tick_fuel_left();
                    (lua, spent)
                })
                .expect("spawn")
                .join()
                .expect("join")
        });

        drop(lua);
        let printed = Arc::into_inner(printed).expect("print").into_inner().expect("lock");
        let checkpoints = Arc::into_inner(checkpoints).expect("cp").into_inner().expect("lock");
        HostSnapshot {
            printed,
            run1_fuel,
            run2_fuel,
            fail_fuel,
            exhaust_fuel,
            tick_left_after_run2,
            fail_err_msg,
            exhaust_is_fuel_limit,
            checkpoints,
            thread_hop_fuel,
        }
    }};
}

#[derive(Debug, PartialEq, Eq)]
struct FinalizerParitySnapshot {
    empty_tick_ran: Vec<u8>,
    budget_sweep: Vec<(u64, bool, Vec<u8>, Vec<u8>, u64)>,
}

macro_rules! run_collect_finalizer_parity {
    ($engine:path, $make_lua:expr) => {{
        use $engine as engine;

        // 1. Empty tick: 4 dead userdata, 3 collect() calls with 0 tick fuel, then replenish & collect().
        let empty_limits = engine::Limits::DEFAULT
            .with_fuel_per_call(10_000)
            .with_fuel_per_tick(0);
        let mut lua = ($make_lua)(empty_limits);
        let ran = Arc::new(Mutex::new(Vec::new()));
        let ran_cb = Arc::clone(&ran);
        let gc_fn = lua
            .function(
                "gc_record",
                Arc::new(move |vm, args| {
                    vm.charge_fuel(1)?;
                    let ud = vm.arg(args, 0);
                    let id = *vm.userdata_ref::<u8>(ud).expect("u8");
                    ran_cb.lock().expect("ran").push(id);
                    Ok(0)
                }),
            )
            .expect("gc_record");
        {
            let vm = &mut lua.vm();
            let mt = vm.new_table().expect("mt");
            vm.raw_set_field(mt, b"__gc", gc_fn).expect("__gc");
            vm.pin(engine::Value::Table(mt)).expect("pin");
            for id in 1u8..=4 {
                let _ = vm.userdata(id, Some(mt), 0).expect("ud");
            }
        }
        for _ in 0..3 {
            assert_eq!(
                lua.collect(),
                Err(engine::Error::Limit(engine::Limit::FuelPerTick))
            );
        }
        assert!(ran.lock().expect("ran").is_empty());
        lua.set_limits(
            engine::Limits::DEFAULT
                .with_fuel_per_call(10_000)
                .with_fuel_per_tick(10_000),
        )
        .expect("refill");
        lua.collect().expect("drain all 4");
        let empty_tick_ran = ran.lock().expect("ran").clone();

        // 2. Tight non-zero tick budgets 0..=140 with 3 dead userdata.
        let mut budget_sweep = Vec::with_capacity(141);
        for budget in 0u64..=140 {
            let limits = engine::Limits::DEFAULT
                .with_fuel_per_call(10_000)
                .with_fuel_per_tick(budget);
            let mut lua = ($make_lua)(limits);
            let started = Arc::new(Mutex::new(Vec::new()));
            let started_cb = Arc::clone(&started);
            let gc_fn = lua
                .function(
                    "gc_tight",
                    Arc::new(move |vm, args| {
                        let ud = vm.arg(args, 0);
                        let id = *vm.userdata_ref::<u8>(ud).expect("u8");
                        started_cb.lock().expect("started").push(id);
                        vm.charge_fuel(30)?;
                        Ok(0)
                    }),
                )
                .expect("gc_tight");
            {
                let vm = &mut lua.vm();
                let mt = vm.new_table().expect("mt");
                vm.raw_set_field(mt, b"__gc", gc_fn).expect("__gc");
                vm.pin(engine::Value::Table(mt)).expect("pin");
                for id in 1u8..=3 {
                    let _ = vm.userdata(id, Some(mt), 0).expect("ud");
                }
            }
            let first_ok = lua.collect().is_ok();
            let first_left = lua.tick_fuel_left();
            let first_ran = started.lock().expect("started").clone();
            started.lock().expect("started").clear();

            lua.set_limits(
                engine::Limits::DEFAULT
                    .with_fuel_per_call(10_000)
                    .with_fuel_per_tick(10_000),
            )
            .expect("refill");
            lua.collect().expect("drain remaining");
            let rest_ran = started.lock().expect("started").clone();

            let mut all = first_ran.clone();
            all.extend_from_slice(&rest_ran);
            assert_eq!(all, vec![3, 2, 1], "lost finalizer at tick budget {budget}");
            budget_sweep.push((budget, first_ok, first_ran, rest_ran, first_left));
        }

        FinalizerParitySnapshot {
            empty_tick_ran,
            budget_sweep,
        }
    }};
}

fn interp(hash: [u64; 2]) -> HostSnapshot {
    let limits = luagee::Limits::DEFAULT
        .with_call_depth(200)
        .with_fuel_per_call(50_000)
        .with_fuel_per_tick(250_000);
    run_hosted_suite!(
        luagee,
        luagee::Lua::new(limits, luagee::Keys { hash, random: 0 }).expect("interp"),
        limits
    )
}

fn aot(program: &'static luagee_aot_rt::rt::Program, hash: [u64; 2]) -> HostSnapshot {
    let limits = luagee_aot_rt::host::Limits::DEFAULT
        .with_call_depth(200)
        .with_fuel_per_call(50_000)
        .with_fuel_per_tick(250_000);
    let stack = luagee_aot_rt::host::stack_size(&limits);
    std::thread::Builder::new()
        .stack_size(stack)
        .spawn(move || {
            run_hosted_suite!(
                luagee_aot_rt::host,
                luagee_aot_rt::host::Lua::open(
                    program,
                    limits,
                    luagee_aot_rt::host::Keys { hash, random: 0 },
                ),
                limits
            )
        })
        .expect("spawn")
        .join()
        .expect("join")
}

fn main() {
    let i_a = interp(SEEDS[0]);
    let i_b = interp(SEEDS[1]);
    assert_eq!(i_a, i_b, "interpreter hash-seed mismatch");
    assert!(i_a.exhaust_is_fuel_limit, "expected fuel limit on BurnHost");
    assert!(i_a.fail_err_msg.contains("lua_fail_42"), "unexpected err: {}", i_a.fail_err_msg);
    assert!(!String::from_utf8_lossy(&i_a.printed).contains("MUST_NOT_PRINT"));

    let c_a = aot(&closed_prog::PROGRAM, SEEDS[0]);
    let c_b = aot(&closed_prog::PROGRAM, SEEDS[1]);
    assert_eq!(c_a, i_a, "aot closed seed A diverged from interpreter");
    assert_eq!(c_b, i_a, "aot closed seed B diverged from interpreter");

    let o_a = aot(&open_prog::PROGRAM, SEEDS[0]);
    let o_b = aot(&open_prog::PROGRAM, SEEDS[1]);
    assert_eq!(o_a, i_a, "aot open seed A diverged from interpreter");
    assert_eq!(o_b, i_a, "aot open seed B diverged from interpreter");

    let i_fin = run_collect_finalizer_parity!(luagee, |limits| {
        luagee::Lua::new(limits, luagee::Keys { hash: SEEDS[0], random: 0 }).expect("interp")
    });
    assert_eq!(i_fin.empty_tick_ran, vec![4, 3, 2, 1]);
    let c_fin = run_collect_finalizer_parity!(luagee_aot_rt::host, |limits| {
        luagee_aot_rt::host::Lua::open(
            &closed_prog::PROGRAM,
            limits,
            luagee_aot_rt::host::Keys { hash: SEEDS[0], random: 0 },
        )
    });
    let o_fin = run_collect_finalizer_parity!(luagee_aot_rt::host, |limits| {
        luagee_aot_rt::host::Lua::open(
            &open_prog::PROGRAM,
            limits,
            luagee_aot_rt::host::Keys { hash: SEEDS[0], random: 0 },
        )
    });
    assert_eq!(c_fin, i_fin, "aot closed collect() finalizer parity diverged");
    assert_eq!(o_fin, i_fin, "aot open collect() finalizer parity diverged");

    println!(
        "HOSTED_DUAL_ENGINE_OK run1={} run2={} fail={} exhaust={} hop={}",
        i_a.run1_fuel, i_a.run2_fuel, i_a.fail_fuel, i_a.exhaust_fuel, i_a.thread_hop_fuel
    );
}
"#;

fn write_if_changed(path: &Path, content: &str) {
    if std::fs::read_to_string(path).ok().as_deref() != Some(content) {
        std::fs::write(path, content).expect("write generated hosted dual-engine file");
    }
}

#[test]
fn dual_engine_hosted_callbacks_equal_conditions() {
    let translate = |loads_more: bool| {
        let gives = [
            ("Checkpoint", Given::Function),
            ("MutateAndSum", Given::Function),
            ("Reenter", Given::Function),
            ("FailHost", Given::Function),
            ("BurnHost", Given::Function),
            ("MakeVec", Given::Function),
            ("PokeMeta", Given::Function),
            ("PokeStr", Given::Function),
            ("KeepTable", Given::Function),
            ("MutateKept", Given::Function),
            ("HostOps", Given::Function),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect();
        let host = Host {
            gives_its_own: false,
            loads_more,
            changes_strings: true,
            gives,
            takes: vec![
                "RunScenario".to_owned(),
                "FailLua".to_owned(),
                "ExhaustHostFuel".to_owned(),
            ],
            ..Host::default()
        };
        let entry = Entry {
            source: Source {
                name: b"@hosted_parity".to_vec(),
                text: HOSTED_PARITY_SCRIPT.as_bytes().to_vec(),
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
            .unwrap_or_else(|errors| {
                panic!("hosted dual-engine script failed to compile: {errors:#?}")
            })
            .text
    };

    let group = std::env::var("LUAGEE_AOT_GROUP").unwrap_or_default();
    let base = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("aot")
        .join(group);
    let folder = base.join("dual_engine_hosted");
    let target_dir = base.join("target_dual_engine_hosted");
    let own = Path::new(env!("CARGO_MANIFEST_DIR"));
    std::fs::create_dir_all(folder.join("src")).expect("create hosted dual-engine dir");

    write_if_changed(&folder.join("src/closed_prog.rs"), &translate(false));
    write_if_changed(&folder.join("src/open_prog.rs"), &translate(true));
    write_if_changed(&folder.join("src/script.lua"), HOSTED_PARITY_SCRIPT);
    write_if_changed(&folder.join("src/main.rs"), HOSTED_PARITY_RUNNER);

    let manifest = format!(
        "[package]\nname = \"dual-engine-hosted\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n\
         [workspace]\n\n\
         [dependencies]\n\
         luagee = {{ path = {:?}, default-features = false }}\n\
         luagee_aot_rt = {{ path = {:?}, default-features = false, features = [\"fuel\", \"open\", \"send\"] }}\n\n\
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
        .expect("run hosted dual-engine parity suite");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains("HOSTED_DUAL_ENGINE_OK"),
        "hosted dual-engine parity suite failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
}
