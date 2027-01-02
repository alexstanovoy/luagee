//! Compiled code that is left where nothing changed (`left/`): the evaluator goes on with the call, at every place where
//! that is possible. Each kind of library call, operation and statement is a program of its own, so that it is plain
//! which one ends otherwise, or at another price.

#[allow(dead_code, reason = "each test uses a part of it")]
mod support;

use std::path::Path;

use support::Program;

/// The lines of a file, each with its number.
fn lines(file: &str) -> Vec<(String, String)> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/left")
        .join(file);
    let text = std::fs::read_to_string(&path).expect("a file of lines");
    let numbered = text.lines().zip(1..);
    numbered
        .map(|(line, number)| (format!("{file}:{number}: {line}"), line.to_owned()))
        .collect()
}

fn program(name: String, lines: &str) -> Program {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/left");
    let before = Program::read(&folder.join("before.lua"));
    let text = [&before.text, lines.as_bytes(), b"\nprint(s, n, #t)\n"].concat();
    Program {
        name,
        text,
        ..before
    }
}

/// Every expression where one value is wanted, and where all are; every call where none is.
fn expressions() -> Vec<Program> {
    let wanted = |(name, expression): (String, String)| {
        let mut programs = vec![
            (
                "one value",
                format!("local one = {expression} print(shown(one))"),
            ),
            ("all values", format!("print(shown({expression}))")),
        ];
        let is_call = expression.starts_with(char::is_alphabetic) && expression.ends_with(')');
        if is_call && !expression.contains(" .. ") {
            programs.push(("no value", expression));
        }
        let named = programs.into_iter();
        named
            .map(|(what, lines)| program(format!("{name} ({what})"), &lines))
            .collect::<Vec<_>>()
    };
    lines("expressions.txt")
        .into_iter()
        .flat_map(wanted)
        .collect()
}

fn statements() -> Vec<Program> {
    let run = |(name, statement): (String, String)| {
        let lines = match statement.starts_with("return") {
            true => format!("local function last() {statement} end print(last())"),
            false => format!("do {statement} end"),
        };
        program(name, &lines)
    };
    lines("statements.txt").into_iter().map(run).collect()
}

#[test]
fn every_operation_ends_the_same_wherever_compiled_code_is_left() {
    let programs = [expressions(), statements()].concat();
    let ended: Vec<String> = programs
        .iter()
        .filter_map(|program| Some(format!("{}: {}", program.name, program.interpret().error?)))
        .collect();
    assert_eq!(ended, Vec::<String>::new());
    support::check_left_everywhere("left", &programs);
}

#[test]
fn every_operation_does_the_same_where_only_loaded_code_has_it_done() {
    let programs = [expressions(), statements()].concat();
    support::check_where_loaded_code_asks("left", &programs);
}

#[test]
fn leave_every_restores_tail_call_state_across_pcall_error() {
    let cases = [
        Program {
            name: "leave_pcall_error_tail".to_owned(),
            folder: Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/left"),
            chunk: "leave_pcall_error_tail.lua".to_owned(),
            text: br#"
local function down(n, f)
    if n == 0 then return f() end
    return 1 + down(n - 1, f)
end
print(pcall(function() return down(1, error) end))
print(pcall(down, 1, function() return 0 end))
"#
            .to_vec(),
        },
        Program {
            name: "leave_tail_changed_return_shape".to_owned(),
            folder: Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/left"),
            chunk: "leave_tail_changed_return_shape.lua".to_owned(),
            text: br#"
local function run(text) return assert(loadstring(text .. " --" .. tostring(1)))() end
x = 10
local function helper(flip)
    if flip then
        run("x = 'changed'")
        return x, "extra"
    end
    return x
end
local function outer(f, flip)
    if flip then return f(true) end
    return f(false)
end
print(outer(helper, false))
print(outer(helper, true))
"#
            .to_vec(),
        },
        Program {
            name: "leave_tail_in_coroutine".to_owned(),
            folder: Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/left"),
            chunk: "leave_tail_in_coroutine.lua".to_owned(),
            text: br#"
local function down(n, f)
    if n == 0 then return f() end
    return 1 + down(n - 1, f)
end
local co = coroutine.create(function()
    local ok1, e1 = pcall(function() return down(1, error) end)
    coroutine.yield(ok1, e1)
    return pcall(down, 1, function()
        coroutine.yield("mid")
        return 0
    end)
end)
print(coroutine.resume(co))
print(coroutine.resume(co))
print(coroutine.resume(co))
"#
            .to_vec(),
        },
    ];
    let opts = luagee_aot::compile::emit::Options {
        fuel: true,
        open: true,
        exits_everywhere: true,
        ..Default::default()
    };
    let batch = support::Batch::build("leave_tail_regression", &cases, &opts);
    for program in &cases {
        let (interp_end, interp_fuel) = program.interpret_counting();
        assert_eq!(interp_end.error, None, "{}", program.name);
        for every in ["1", "2", "3", "7", "4294967295"] {
            let (aot_end, aot_fuel) = batch.run_counting(program, &[("LUAGEE_AOT_LEAVE", every)]);
            assert_eq!(
                interp_end.difference(&aot_end),
                None,
                "{} every={every}: output mismatch (interp={:?}, aot={:?})",
                program.name,
                String::from_utf8_lossy(&interp_end.printed),
                String::from_utf8_lossy(&aot_end.printed),
            );
            assert_eq!(
                aot_fuel, interp_fuel,
                "{} every={every}: fuel mismatch (interp={interp_fuel}, aot={aot_fuel})",
                program.name,
            );
        }
    }
}

const RICH_MIXED_FRAME_LUA: &str = r##"
local function run(code, ...)
    return assert(loadstring(code .. " --" .. tostring(1), "@dyn.lua"))(...)
end

G_TAG = 10
local static_acc = 100
local function bump_static(delta)
    static_acc = static_acc + delta
    return static_acc
end

-- Dynamic closure factory (no fixed function index -> exercises `me` via self_slot + Cell upvalues).
local function make_worker(seed)
    local cell_count = seed
    local cell_bag = { base = seed }
    local function work(n, flag, ...)
        local i1, i2, i3 = n + 1, n + 2, n + 3
        local f1, f2 = n * 0.5 + 0.25, n * 1.5 - 0.125
        local b1, b2 = flag, not flag
        local z1, z2 = nil, nil
        local t1, t2, t3 = { n }, { n + 10 }, { n + 20 }
        local s1, s2, s3 = "a" .. tostring(n), "b" .. tostring(n), "c" .. tostring(n)
        local t4, t5, t6 = { s1 }, { s2 }, { s3 }
        local u1, u2, u3 = i1 + i2, f1 + f2, G_TAG
        local v_cnt = select("#", ...)
        local v_first = select(1, ...)
        cell_count = cell_count + 1
        cell_bag.last = n
        if n <= 0 then
            run("G_TAG = 'deopt'")
            return cell_count, static_acc, v_cnt, tostring(v_first), tostring(G_TAG)
        end
        local r1, r2, r3, r4, r5 = work(n - 1, not flag, "v" .. tostring(n), ...)
        local st = bump_static(i1)
        return r1 + i1 + i2 + i3 + u1,
            string.format("%.3f:%.3f:%.3f", f1, f2, u2),
            tostring(b1) .. ":" .. tostring(b2) .. ":" .. tostring(z1) .. ":" .. tostring(z2),
            t1[1] + t2[1] + t3[1] .. ":" .. t4[1] .. ":" .. t5[1] .. ":" .. t6[1],
            tostring(u3) .. ":" .. tostring(r2) .. ":" .. tostring(r3) .. ":" .. tostring(r4) .. ":" .. tostring(r5)
                .. ":" .. tostring(st) .. ":" .. tostring(cell_count) .. ":" .. tostring(cell_bag.last)
                .. ":" .. tostring(v_cnt) .. ":" .. tostring((select(2, ...))) .. ":" .. s1 .. s2 .. s3
    end
    return work
end

-- Function with > 64 live mixed locals (exercises spill_buf reconstruction path in leave.rs).
local function deep_spill_frame(base, ...)
    local a01, a02, a03, a04, a05, a06, a07, a08 = {1}, {2}, {3}, {4}, {5}, {6}, {7}, {8}
    local a09, a10, a11, a12, a13, a14, a15, a16 = {9}, {10}, {11}, {12}, {13}, {14}, {15}, {16}
    local b01, b02, b03, b04, b05, b06, b07, b08 = base+1, base+2, base+3, base+4, base+5, base+6, base+7, base+8
    local b09, b10, b11, b12, b13, b14, b15, b16 = base+9, base+10, base+11, base+12, base+13, base+14, base+15, base+16
    local c01, c02, c03, c04, c05, c06, c07, c08 = 0.5, 1.5, 2.5, 3.5, 4.5, 5.5, 6.5, 7.5
    local d01, d02, d03, d04, d05, d06, d07, d08 = true, false, true, false, nil, nil, true, false
    local s01, s02, s03, s04, s05, s06, s07, s08 = "k1", "k2", "k3", "k4", "k5", "k6", "k7", "k8"
    local e01, e02, e03, e04, e05, e06, e07, e08 = {s01}, {s02}, {s03}, {s04}, {s05}, {s06}, {s07}, {s08}
    local f01, f02, f03, f04, f05, f06, f07, f08 = base*2, base*3, base*4, base*5, base*6, base*7, base*8, base*9
    local res1, res2 = run("G_TAG = 'spill' return 11, 22")
    local sum_a = a01[1]+a02[1]+a03[1]+a04[1]+a05[1]+a06[1]+a07[1]+a08[1]
        + a09[1]+a10[1]+a11[1]+a12[1]+a13[1]+a14[1]+a15[1]+a16[1]
    local sum_b = b01+b02+b03+b04+b05+b06+b07+b08+b09+b10+b11+b12+b13+b14+b15+b16
    local sum_c = c01+c02+c03+c04+c05+c06+c07+c08
    local sum_f = f01+f02+f03+f04+f05+f06+f07+f08
    local tag_d = tostring(d01)..tostring(d02)..tostring(d03)..tostring(d04)..tostring(d05)..tostring(d06)..tostring(d07)..tostring(d08)
    local tag_e = e01[1]..e02[1]..e03[1]..e04[1]..e05[1]..e06[1]..e07[1]..e08[1]
    return sum_a, sum_b, sum_c, sum_f, tag_d, tag_e, res1 + res2, select("#", ...), select(2, ...)
end

-- Unframed primitive-only function leaving across an error and pcall/xpcall.
local function unframed_prim(x, y, boom)
    local a = x + 3
    local b = y * 0.5
    local ok = a > 0
    local v = run("return ...", boom)
    if v then error("prim_boom:" .. tostring(a)) end
    return a, b, ok
end

local w1 = make_worker(5)
local w2 = make_worker(17)
print("w1", w1(2, true, "p0", "p1"))
print("w2", w2(1, false, "q0"))
print("spill", deep_spill_frame(3, "x", "y", "z"))
print("pcall_ok", pcall(unframed_prim, 4, 7, false))
print("pcall_err", pcall(unframed_prim, 4, 7, true))
print("xpcall_err", xpcall(function() return unframed_prim(9, 2, true) end, function(e)
    return "caught:" .. tostring(e)
end))
"##;

const OUTLINED_CALL_GET_LUA: &str = r#"
local function run(code, ...)
    return assert(loadstring(code .. " --" .. tostring(1), "@mod.lua"))(...)
end

local function make_callable(tag, yields)
    local inner = setmetatable({}, {
        __call = function(self, outer, a, b)
            assert(type(self) == "table" and type(outer) == "table")
            if yields then
                local r = coroutine.yield(tag .. ":call:" .. tostring(a))
                return tag .. ":" .. tostring(a) .. ":" .. tostring(b) .. ":" .. tostring(r), "m2"
            end
            if a == "fail" then error("call_meta_err:" .. tag) end
            return tag .. ":" .. tostring(a) .. ":" .. tostring(b), "second"
        end
    })
    return setmetatable({}, { __call = inner })
end

local function call_one(f, x, y)
    local r = f(x, y)
    return r
end

local function call_many(f, x, y)
    local a, b = f(x, y)
    return a, b
end

local function read_indexed(o, k)
    return o[k]
end

local function known_fn(a, b)
    return "known:" .. tostring(a), "known2:" .. tostring(b)
end

-- Seed polymorphic types so `call_one`/`call_many` emit `quick_at`/`call_at` and `read_indexed` emits `get_at`.
local mt_tbl = { __index = { fallback = "from_tbl_meta" } }
local mt_fn = {
    __index = function(self, k)
        if k == "boom" then error("index_fn_err") end
        if k == "yield_key" then
            local got = coroutine.yield("index_yield")
            return "idx:" .. tostring(got)
        end
        return "fn:" .. tostring(k)
    end
}
local t_hit = setmetatable({ hit = "direct" }, mt_tbl)
local t_fn = setmetatable({}, mt_fn)
local t_dyn = run("return { hit = 'dyn_hit', [1] = 'one' }")
local c_plain = make_callable("C", false)
local c_yield = make_callable("Y", true)
local dyn_fn = run("return function(a, b) return 'dyn:' .. tostring(a), 'dyn2:' .. tostring(b) end")
local dyn_err = run("return function() error('dyn_boom') end")

print("quick_known", call_one(known_fn, 7, 8))
print("quick_fn", call_one(dyn_fn, 1, 2))
print("many_fn", call_many(dyn_fn, 3, 4))
print("quick_meta", call_one(c_plain, "x", "y"))
print("many_meta", call_many(c_plain, "p", "q"))
print("get_hit", read_indexed(t_hit, "hit"))
print("get_dyn", read_indexed(t_dyn, "hit"), read_indexed(t_dyn, 1))
print("get_tbl_meta", read_indexed(t_hit, "fallback"))
print("get_fn_meta", read_indexed(t_fn, "alpha"))

-- Non-table get_at errors and non-callable call_at/quick_at errors with exact sites & tracebacks.
local ok_nt1, err_nt1 = pcall(read_indexed, 42, "hit")
local ok_nt2, err_nt2 = pcall(read_indexed, true, "hit")
local ok_nt3, err_nt3 = pcall(read_indexed, nil, "hit")
local ok_nc1, err_nc1 = pcall(call_one, 123, 1, 2)
local ok_nc2, err_nc2 = pcall(call_many, {}, 1, 2)
print("nt_errs", ok_nt1, err_nt1, "|", ok_nt2, err_nt2, "|", ok_nt3, err_nt3)
print("nc_errs", ok_nc1, err_nc1, "|", ok_nc2, err_nc2)

-- Exact stack tracebacks through outlined call_at, quick_at, and get_at.
local ok_tb1, tb1 = xpcall(function() return call_one(c_plain, "fail", 0) end, function(e)
    return tostring(e) .. "\n" .. debug.traceback("", 2)
end)
local ok_tb2, tb2 = xpcall(function() return call_many(dyn_err, 0, 0) end, function(e)
    return tostring(e) .. "\n" .. debug.traceback("", 2)
end)
local ok_tb3, tb3 = xpcall(function() return read_indexed(t_fn, "boom") end, function(e)
    return tostring(e) .. "\n" .. debug.traceback("", 2)
end)
print("tb1", ok_tb1, tb1)
print("tb2", ok_tb2, tb2)
print("tb3", ok_tb3, tb3)

-- Coroutine yields inside outlined call_at, quick_at, and get_at plus deopt across yield.
local co = coroutine.create(function(tag)
    local a = call_one(c_yield, tag, 1)
    local b1, b2 = call_many(c_yield, tag, 2)
    local c = read_indexed(t_fn, "yield_key")
    local d = run("return 'after_yield:' .. ...", tag)
    return a, b1, b2, c, d
end)
print("co1", coroutine.resume(co, "T"))
print("co2", coroutine.resume(co, "R1"))
print("co3", coroutine.resume(co, "R2"))
print("co4", coroutine.resume(co, "R3"))
"#;

fn check_open_modes(
    tag: &str,
    program: &Program,
    exits_everywhere: bool,
    required_snippets: &[&str],
    settings: &[&[(&str, &str)]],
) {
    let (interp_end, interp_fuel) = program.interpret_counting();
    assert_eq!(interp_end.error, None, "{:?}", interp_end.error);

    for (mode, fuel) in [("open", false), ("open_fuel", true)] {
        let opts = luagee_aot::compile::emit::Options {
            fuel,
            open: true,
            trace: true,
            exits_everywhere,
            ..Default::default()
        };
        let emitted = program.translate(&opts).expect("translates");
        for snippet in required_snippets {
            assert!(
                emitted.contains(snippet),
                "{tag}/{mode}: expected emitted code to contain `{snippet}`"
            );
        }
        let batch = support::Batch::build(
            &format!("{tag}_{mode}"),
            std::slice::from_ref(program),
            &opts,
        );
        for &vars in settings {
            if fuel {
                let (aot_end, aot_fuel) = batch.run_counting(program, vars);
                assert_eq!(
                    interp_end.difference(&aot_end),
                    None,
                    "{tag}/{mode} {vars:?}: output mismatch"
                );
                assert_eq!(
                    aot_fuel, interp_fuel,
                    "{tag}/{mode} {vars:?}: fuel drift (aot={aot_fuel}, interp={interp_fuel})"
                );
            } else {
                let aot_end = batch.run(program, vars);
                assert_eq!(
                    interp_end.difference(&aot_end),
                    None,
                    "{tag}/{mode} {vars:?}: output mismatch"
                );
            }
        }
    }
}

#[test]
fn compact_exit_tables_preserve_rich_mixed_frames_and_fuel_parity() {
    let program = Program {
        name: "rich_mixed_frames".to_owned(),
        folder: Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/left"),
        chunk: "rich_mixed_frames.lua".to_owned(),
        text: RICH_MIXED_FRAME_LUA.as_bytes().to_vec(),
    };
    let settings: [&[(&str, &str)]; 5] = [
        support::PLAIN,
        support::STRESS,
        &[("LUAGEE_AOT_LEAVE", "1")],
        &[("LUAGEE_AOT_LEAVE", "2")],
        &[("LUAGEE_AOT_LEAVE", "3")],
    ];
    check_open_modes(
        "compact_exit_rich",
        &program,
        true,
        &["static E: luagee_aot_rt::ExitTable", "E.get(", "E.with("],
        &settings,
    );
}

#[test]
fn outlined_call_quick_get_helpers_preserve_metamethods_tracebacks_and_yields() {
    let program = Program {
        name: "outlined_call_quick_get".to_owned(),
        folder: Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/left"),
        chunk: "outlined_call_quick_get.lua".to_owned(),
        text: OUTLINED_CALL_GET_LUA.as_bytes().to_vec(),
    };
    let settings: [&[(&str, &str)]; 4] = [
        support::PLAIN,
        support::STRESS,
        &[("LUAGEE_AOT_LEAVE", "1")],
        &[("LUAGEE_AOT_LEAVE", "2")],
    ];
    check_open_modes(
        "outlined_helpers",
        &program,
        false,
        &[
            "vm.call_at(",
            "vm.quick_at(",
            "vm.get_at(",
            "static E: luagee_aot_rt::ExitTable",
        ],
        &settings,
    );
}

const OUTLINED_CALL_DEPTH_TRACE_LUA: &str = r#"
local function run(code, ...)
    return assert(loadstring(code .. " --" .. tostring(1), "@dyn.lua"))(...)
end

local pass_one = run("return function(f, g, n) return (f(g, n)) end")
local pass_two = run("return function(f, g, n) local a, b = f(g, n) return a, b end")
local fail_leaf = run("return function(a, b) error('leaf:' .. tostring(b)) end")
local function known_pair(a, b, c) return a, b end
local function invoke_one(f, g, h, n) local r = f(g, h, n) return r end
local function invoke_two(f, g, h, n) local a, b = f(g, h, n) return a, b end
print(invoke_one(known_pair, 1, 2), invoke_two(known_pair, 1, 2))

local function relay_one(g, n) local r = invoke_one(g, 0, n) return r end
local function relay_two(g, n) local a, b = invoke_two(g, 0, n) return a, b end
local function format_trace(e)
    return tostring(e) .. debug.traceback("", 2):gsub("\n%s*", ";")
end

-- Nested errors crossing two outlined quick_at / call_at sites must preserve every frame.
print("trace_quick", xpcall(function() local r = invoke_one(pass_one, relay_one, fail_leaf, 5) return r end, format_trace))
print("trace_call", xpcall(function() local a, b = invoke_two(pass_two, relay_two, fail_leaf, 6) return a, b end, format_trace))

-- Recursion through outlined quick_at / call_at must enforce exact depth limits and overflow lines.
local deepest = 0
local function recurse_one(g, n)
    deepest = n
    if n > 9000 then return n end
    local r = invoke_one(pass_one, g, g, n + 1)
    return r
end
local function recurse_two(g, n)
    deepest = n
    if n > 9000 then return n end
    local a, b = invoke_two(pass_two, g, g, n + 1)
    return a, b
end
print("depth_quick", pcall(recurse_one, recurse_one, 1)); print(deepest); deepest = 0
print("depth_call", pcall(recurse_two, recurse_two, 1)); print(deepest); deepest = 0

-- An xpcall handler invoked after a failing direct call that leaves must see the raised error depth.
local function remaining_depth()
    pcall(function()
        local function descend(k)
            deepest = k
            if k > 12000 then return 0 end
            return 1 + descend(k + 1)
        end
        return descend(1)
    end)
    return deepest
end
local function fail_after_dynamic(n)
    run("GLOBAL_PROBE = 1")
    if n == 0 then
        local empty
        return empty.missing
    end
    local r = fail_after_dynamic(n - 1)
    return r
end
print("handler_depth", xpcall(
    function() local r = fail_after_dynamic(40) return r end,
    function(e) return tostring(e) .. ":" .. tostring(remaining_depth()) end
))
"#;

const OUTLINED_GET_DEPTH_LUA: &str = r#"
local function run(code, ...)
    return assert(loadstring(code .. " --" .. tostring(1), "@dyn.lua"))(...)
end

local function read_key(o, k)
    local v = o[k]
    return v
end

-- Seed strange, metatable, and non-table receivers so read_key emits vm.get_at.
print(
    read_key(setmetatable({}, { __index = { x = 1 } }), "x"),
    read_key(run("return { y = 2, [1] = 3 }"), 1),
    pcall(read_key, 5, "x")
)

local deepest = 0
local mt = {}
mt.__index = function(t, k)
    deepest = deepest + 1
    if deepest > 12000 then return deepest end
    local v = read_key(t, k)
    return v
end
print("depth_get", pcall(read_key, setmetatable({}, mt), "missing"))
print(deepest)
"#;

#[test]
fn outlined_call_and_quick_helpers_preserve_nested_tracebacks_and_depths() {
    let program = Program {
        name: "outlined_call_depth_trace".to_owned(),
        folder: Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/left"),
        chunk: "outlined_call_depth_trace.lua".to_owned(),
        text: OUTLINED_CALL_DEPTH_TRACE_LUA.as_bytes().to_vec(),
    };
    let settings: [&[(&str, &str)]; 3] = [
        support::PLAIN,
        &[("LUAGEE_AOT_LEAVE", "1")],
        &[("LUAGEE_AOT_LEAVE", "2")],
    ];
    check_open_modes(
        "outlined_call_depth_trace",
        &program,
        false,
        &["vm.call_at(", "vm.quick_at(", "vm.leave_err("],
        &settings,
    );
}

#[test]
fn outlined_get_helper_enforces_metamethod_recursion_depth() {
    let program = Program {
        name: "outlined_get_depth".to_owned(),
        folder: Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/left"),
        chunk: "outlined_get_depth.lua".to_owned(),
        text: OUTLINED_GET_DEPTH_LUA.as_bytes().to_vec(),
    };
    let settings: [&[(&str, &str)]; 3] = [
        support::PLAIN,
        &[("LUAGEE_AOT_LEAVE", "1")],
        &[("LUAGEE_AOT_LEAVE", "2")],
    ];
    check_open_modes(
        "outlined_get_depth",
        &program,
        false,
        &["vm.get_at("],
        &settings,
    );
}

fn make_sharded_program() -> Program {
    let mut text = String::from(
        "local function run(c) return assert(loadstring(c .. ' --' .. tostring(1)))() end\n\
         local acc = 0\n\
         local fns = {}\n",
    );
    // Generate enough open-mode functions with exits to exceed the 1 MiB shard threshold.
    for i in 0..260 {
        text.push_str(&format!(
            "fns[{idx}] = function(a, b)\n\
             local t1, t2, t3, t4 = {{ a }}, {{ b }}, {{ a + {i} }}, {{ b + {i} }}\n\
             local n1, n2, flag = a + {i}, b * 0.5, (a % 2 == 0)\n\
             local s = run('return {i}')\n\
             if flag then acc = acc + s + t1[1] + t2[1] else acc = acc + n1 + t3[1] + t4[1] end\n\
             return acc + n2, t1[1]\n\
             end\n",
            idx = i + 1
        ));
    }
    text.push_str(
        "local total = 0\n\
         for i = 1, 10 do local r, k = fns[i](i, i + 1) total = total + r + k end\n\
         print(total, acc)\n",
    );
    Program {
        name: "sharded_exit_table".to_owned(),
        folder: Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/left"),
        chunk: "sharded_exit_table.lua".to_owned(),
        text: text.into_bytes(),
    }
}

fn build_sharded_exe(
    program: &Program,
    compiled: &luagee_aot::compile::Compiled,
) -> std::path::PathBuf {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("aot")
        .join("sharded_exit_table");
    let build = luagee_aot::compile::project::Build {
        target: Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join("aot")
            .join("target_fuel_open"),
        folder: root.clone(),
        name: "test-sharded-exit-table".to_owned(),
        level: 1,
        whole: false,
        processor: "native".to_owned(),
        system: std::env::var("LUAGEE_AOT_TARGET").ok(),
        fuel: true,
        open: true,
    };
    build
        .write(&[(program.name.clone(), compiled.text.clone())])
        .expect("writes project");
    let shard_dir = root.join("src");
    for (name, content) in &compiled.files {
        std::fs::write(shard_dir.join(name), content).expect("writes shard");
    }
    build.run().expect("builds sharded project")
}

#[test]
fn sharded_files_with_static_exit_table_compile_and_match_interpreter() {
    let program = make_sharded_program();
    let (interp_end, interp_fuel) = program.interpret_counting();
    assert_eq!(interp_end.error, None, "{:?}", interp_end.error);

    let opts = luagee_aot::compile::emit::Options {
        fuel: true,
        open: true,
        trace: true,
        files: Some("shard".to_owned()),
        ..Default::default()
    };
    let source = luagee_aot::compile::Source {
        name: format!("@{}", program.chunk).into_bytes(),
        text: program.text.clone(),
    };
    let compiled = luagee_aot::compile::compile(
        &source,
        &mut luagee_aot::compile::Folders(vec![program.folder.clone()]),
        &opts,
    )
    .expect("compiles sharded open program");
    assert!(
        compiled.files.len() >= 2,
        "expected >= 2 shard files, got {}",
        compiled.files.len()
    );
    assert!(compiled.text.contains("static E: luagee_aot_rt::ExitTable"));

    let exe = build_sharded_exe(&program, &compiled);
    for vars in [
        support::PLAIN,
        support::STRESS,
        &[("LUAGEE_AOT_LEAVE", "1")],
    ] {
        let mut cmd = std::process::Command::new(&exe);
        for var in support::SCRUBBED_AOT_ENV {
            cmd.env_remove(var);
        }
        let output = cmd
            .envs(vars.iter().copied())
            .env("LUAGEE_BENCH_STATS", "1")
            .output()
            .expect("runs sharded executable");
        assert!(output.status.success(), "{vars:?}");
        assert_eq!(output.stdout, interp_end.printed, "{vars:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        let aot_fuel: u64 = stderr
            .lines()
            .find_map(|line| line.strip_prefix("fuel=")?.parse().ok())
            .expect("fuel reported");
        assert_eq!(aot_fuel, interp_fuel, "{vars:?}");
    }
}

#[test]
fn selective_half_compilation_matches_interpreter_when_left_everywhere() {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/left");
    let mut programs = [expressions(), statements()].concat();
    for (name, text) in [
        ("rich_mixed_frames", RICH_MIXED_FRAME_LUA),
        ("outlined_call_quick_get", OUTLINED_CALL_GET_LUA),
        ("outlined_call_depth_trace", OUTLINED_CALL_DEPTH_TRACE_LUA),
        ("outlined_get_depth", OUTLINED_GET_DEPTH_LUA),
    ] {
        programs.push(Program {
            name: name.to_owned(),
            folder: folder.clone(),
            chunk: format!("{name}.lua"),
            text: text.as_bytes().to_vec(),
        });
    }
    let options = luagee_aot::compile::emit::Options {
        fuel: true,
        open: true,
        exits_everywhere: true,
        ..Default::default()
    };
    let settings: [&[(&str, &str)]; 5] = [
        support::PLAIN,
        support::SEEDS[1],
        support::STRESS,
        &[("LUAGEE_AOT_LEAVE", "1")],
        &[("LUAGEE_AOT_LEAVE", "2")],
    ];
    support::check_half_modes("left", &programs, &options, &settings);
}
