//! Corpus selection and targeted diagnostic probes for cross-engine fuel parity measurement.
//!
//! Covers both representative real corpus programs (conformance scripts + fast micro-benchmarks) and focused diagnostic
//! probes for each drift source, explicitly classified into `in_contract` vs `observes_gc`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use luagee_aot::compile::emit::Options;

use crate::support::Program;

use super::report::ContractClass;

/// Whether a program can be compiled with `--closed` or requires `--open` (dynamic `load`/`loadstring`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClosedSupport {
    ClosedCapable,
    OpenOnly,
}

/// Whether a program runs under GC stress (`GcStress::Incremental` and `LUAGEE_AOT_STRESS=1`).
/// Multi-million-fuel benchmarks are skipped to keep harness runtime fast.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GcStressSupport {
    Measured,
    SkippedBenchmark,
}

pub use crate::support::source_observes_gc;

/// One corpus entry or diagnostic probe to measure across engines and modes.
#[derive(Clone, Debug)]
pub struct Entry {
    pub program: Program,
    pub contract: ContractClass,
    pub closed: ClosedSupport,
    pub gc_stress: GcStressSupport,
    /// True when source writes `"__mode"` on plain tables without metatables or GC calls, so `source_observes_gc`'s
    /// token heuristic does not imply `ContractClass::ObservesGc`.
    pub plain_mode_key: bool,
}

impl Entry {
    fn with_plain_mode_key(mut self) -> Self {
        self.plain_mode_key = true;
        self
    }
}

/// Returns the repository workspace root (`crates/luagee_aot/../..`).
#[must_use]
pub fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn repo_program(
    display_name: &str,
    relative_path: &str,
    contract: ContractClass,
    closed: ClosedSupport,
    gc_stress: GcStressSupport,
) -> Entry {
    let path = workspace_root().join(relative_path);
    let mut program = Program::read(&path);
    program.name = display_name.to_owned();
    Entry {
        program,
        contract,
        closed,
        gc_stress,
        plain_mode_key: false,
    }
}

fn inline_probe(
    name: &str,
    chunk: &str,
    source: &str,
    contract: ContractClass,
    closed: ClosedSupport,
) -> Entry {
    Entry {
        program: Program {
            name: name.to_owned(),
            folder: Path::new(env!("CARGO_MANIFEST_DIR")).join("tests"),
            chunk: chunk.to_owned(),
            text: source.as_bytes().to_vec(),
        },
        contract,
        closed,
        gc_stress: GcStressSupport::Measured,
        plain_mode_key: false,
    }
}

/// Returns the complete deterministic list of process-level corpus entries and diagnostic probes.
///
/// Discovers every non-GC in-repo conformance script (`crates/luagee/tests/conformance/*.lua`) and AOT test program
/// (`crates/luagee_aot/tests/programs/*.lua` plus multi-file modules), alongside representative GC-observing programs,
/// fast benchmark kernels, and targeted diagnostic probes.
pub fn entries() -> Vec<Entry> {
    let mut all = Vec::new();
    let mut seen = BTreeSet::new();
    for entry in real_corpus_entries() {
        seen.insert(entry.program.name.clone());
        all.push(entry);
    }
    for entry in discovered_non_gc_entries(&seen) {
        seen.insert(entry.program.name.clone());
        all.push(entry);
    }
    all.extend(diagnostic_probes());
    all
}

/// Explicitly documented exclusions from the strict non-GC parity sweep (kept empty unless a program's output or fuel
/// legitimately differs by design, such as printing raw object pointer addresses).
const EXCLUDED_NON_GC: &[(&str, &str)] = &[];

fn is_excluded(name: &str) -> bool {
    EXCLUDED_NON_GC.iter().any(|(n, _)| *n == name)
}

fn classify_closed(program: &Program) -> ClosedSupport {
    let closed_opts = Options {
        closed: true,
        ..Options::default()
    };
    if program.translate(&closed_opts).is_ok() {
        ClosedSupport::ClosedCapable
    } else {
        ClosedSupport::OpenOnly
    }
}

fn discovered_non_gc_entries(already_included: &BTreeSet<String>) -> Vec<Entry> {
    let root = workspace_root();
    let mut out = Vec::new();

    // 1. Every non-GC conformance script in `crates/luagee/tests/conformance/*.lua`.
    let conf_dir = root.join("crates/luagee/tests/conformance");
    for mut program in Program::all(&conf_dir) {
        if source_observes_gc(&program.text) {
            continue;
        }
        let display = format!("corpus/conformance/{}", program.name);
        if already_included.contains(&display) || is_excluded(&display) {
            continue;
        }
        program.name = display;
        let closed = classify_closed(&program);
        out.push(Entry {
            program,
            contract: ContractClass::InContract,
            closed,
            gc_stress: GcStressSupport::Measured,
            plain_mode_key: false,
        });
    }

    // 2. Every non-GC AOT program in `crates/luagee_aot/tests/programs/` (single-file and multi-file modules).
    let prog_dir = root.join("crates/luagee_aot/tests/programs");
    let mut aot_programs = Program::all(&prog_dir);
    for multi in ["modules", "circles", "module_order"] {
        let mut program = Program::read(&prog_dir.join(multi).join("main.lua"));
        program.name = multi.to_owned();
        aot_programs.push(program);
    }
    for mut program in aot_programs {
        if source_observes_gc(&program.text) {
            continue;
        }
        let display = format!("corpus/programs/{}", program.name);
        if already_included.contains(&display) || is_excluded(&display) {
            continue;
        }
        program.name = display;
        let closed = classify_closed(&program);
        out.push(Entry {
            program,
            contract: ContractClass::InContract,
            closed,
            gc_stress: GcStressSupport::Measured,
            plain_mode_key: false,
        });
    }

    out
}

fn real_corpus_entries() -> Vec<Entry> {
    use ClosedSupport::{ClosedCapable, OpenOnly};
    use ContractClass::{InContract, ObservesGc};
    use GcStressSupport::{Measured, SkippedBenchmark};

    vec![
        // Representative conformance scripts spanning algorithms, OOP/metatables, text/patterns, coroutines,
        // tables, errors, bit ops, dynamic loading, and GC observation.
        repo_program(
            "corpus/conformance/prog_algorithms",
            "crates/luagee/tests/conformance/prog_algorithms.lua",
            InContract,
            ClosedCapable,
            Measured,
        ),
        repo_program(
            "corpus/conformance/prog_classes",
            "crates/luagee/tests/conformance/prog_classes.lua",
            InContract,
            ClosedCapable,
            Measured,
        ),
        repo_program(
            "corpus/conformance/prog_text",
            "crates/luagee/tests/conformance/prog_text.lua",
            InContract,
            ClosedCapable,
            Measured,
        ),
        repo_program(
            "corpus/conformance/expr_arithmetic",
            "crates/luagee/tests/conformance/expr_arithmetic.lua",
            InContract,
            ClosedCapable,
            Measured,
        ),
        repo_program(
            "corpus/conformance/stmt_loops",
            "crates/luagee/tests/conformance/stmt_loops.lua",
            InContract,
            ClosedCapable,
            Measured,
        ),
        repo_program(
            "corpus/conformance/func_closures",
            "crates/luagee/tests/conformance/func_closures.lua",
            InContract,
            ClosedCapable,
            Measured,
        ),
        repo_program(
            "corpus/conformance/coroutine_basics",
            "crates/luagee/tests/conformance/coroutine_basics.lua",
            InContract,
            ClosedCapable,
            Measured,
        ),
        repo_program(
            "corpus/conformance/string_patterns",
            "crates/luagee/tests/conformance/string_patterns.lua",
            InContract,
            ClosedCapable,
            Measured,
        ),
        repo_program(
            "corpus/conformance/string_format",
            "crates/luagee/tests/conformance/string_format.lua",
            InContract,
            ClosedCapable,
            Measured,
        ),
        repo_program(
            "corpus/conformance/table_semantics",
            "crates/luagee/tests/conformance/table_semantics.lua",
            InContract,
            ClosedCapable,
            Measured,
        ),
        repo_program(
            "corpus/conformance/table_sort",
            "crates/luagee/tests/conformance/table_sort.lua",
            InContract,
            ClosedCapable,
            Measured,
        ),
        repo_program(
            "corpus/conformance/meta_operators",
            "crates/luagee/tests/conformance/meta_operators.lua",
            InContract,
            ClosedCapable,
            Measured,
        ),
        repo_program(
            "corpus/conformance/errors_basic",
            "crates/luagee/tests/conformance/errors_basic.lua",
            InContract,
            ClosedCapable,
            Measured,
        ),
        repo_program(
            "corpus/conformance/bit_library",
            "crates/luagee/tests/conformance/bit_library.lua",
            InContract,
            ClosedCapable,
            Measured,
        ),
        repo_program(
            "corpus/conformance/base_load_reader",
            "crates/luagee/tests/conformance/base_load_reader.lua",
            InContract,
            OpenOnly,
            Measured,
        ),
        // Errors about callers, with calls that only the run knows.
        repo_program(
            "corpus/loaded/levels_of_a_reader",
            "crates/luagee_aot/tests/loaded/levels_of_a_reader.lua",
            InContract,
            OpenOnly,
            Measured,
        ),
        repo_program(
            "corpus/loaded/level_two_in_a_tail_call_of_a_reader",
            "crates/luagee_aot/tests/loaded/level_two_in_a_tail_call_of_a_reader.lua",
            InContract,
            OpenOnly,
            Measured,
        ),
        repo_program(
            "corpus/loaded/level_two_of_a_tostring_under_loaded_code",
            "crates/luagee_aot/tests/loaded/level_two_of_a_tostring_under_loaded_code.lua",
            InContract,
            OpenOnly,
            Measured,
        ),
        repo_program(
            "corpus/loaded/level_two_under_loaded_code",
            "crates/luagee_aot/tests/loaded/level_two_under_loaded_code.lua",
            InContract,
            OpenOnly,
            Measured,
        ),
        repo_program(
            "corpus/conformance/base_gc_calls",
            "crates/luagee/tests/conformance/base_gc_calls.lua",
            ObservesGc,
            ClosedCapable,
            Measured,
        ),
        repo_program(
            "corpus/conformance/gc_finalizers",
            "crates/luagee/tests/conformance/gc_finalizers.lua",
            ObservesGc,
            ClosedCapable,
            Measured,
        ),
        // Fast representative benchmark kernels already tracked in `tools/bench` (GC stress skipped to keep runtime bounded).
        repo_program(
            "corpus/bench/awfy_sieve",
            "tools/bench/awfy/run_sieve.lua",
            InContract,
            ClosedCapable,
            SkippedBenchmark,
        ),
        repo_program(
            "corpus/bench/awfy_queens",
            "tools/bench/awfy/run_queens.lua",
            InContract,
            ClosedCapable,
            SkippedBenchmark,
        ),
        repo_program(
            "corpus/bench/awfy_towers",
            "tools/bench/awfy/run_towers.lua",
            InContract,
            ClosedCapable,
            SkippedBenchmark,
        ),
        repo_program(
            "corpus/bench/dellingr_queue",
            "tools/bench/dellingr/queue.lua",
            InContract,
            ClosedCapable,
            SkippedBenchmark,
        ),
        repo_program(
            "corpus/bench/dellingr_closure",
            "tools/bench/dellingr/closure.lua",
            InContract,
            ClosedCapable,
            SkippedBenchmark,
        ),
        repo_program(
            "corpus/bench/gc_churn",
            "tools/bench/gc_churn.lua",
            ObservesGc,
            ClosedCapable,
            SkippedBenchmark,
        ),
    ]
}

fn diagnostic_probes() -> Vec<Entry> {
    use ClosedSupport::{ClosedCapable, OpenOnly};
    use ContractClass::{InContract, ObservesGc};

    vec![
        inline_probe(
            "probe/counted_loops",
            "counted_loops.lua",
            r#"
local s = 0
for i = 1, 4000 do
    s = (s + i * 3 - (i % 7)) % 1000003
end
for i = 1, 2000, 3 do
    s = (s + i) % 1000003
end
for i = 1000, 1, -2 do
    s = (s + i) % 1000003
end
for i = 1, 80 do
    for j = 1, 80 do
        s = (s + i * j) % 1000003
    end
end
print(s)
"#,
            InContract,
            ClosedCapable,
        ),
        inline_probe(
            "probe/unbalanced_branches",
            "unbalanced_branches.lua",
            r#"
local acc = 0
for i = 1, 5000 do
    local m = i % 100
    if m ~= 0 then
        acc = acc + 1
    elseif m == 50 then
        local a, b, c = i * 2, i * 3, i * 5
        acc = acc + a + b + c
    else
        local t = { i, i + 1, i + 2, i + 3, i + 4, i + 5 }
        local sum = 0
        for k = 1, #t do
            sum = sum + t[k] * k
        end
        acc = acc + sum + (i * 7) % 19 + (i * 11) % 23
    end
end
print(acc)
"#,
            InContract,
            ClosedCapable,
        ),
        inline_probe(
            "probe/short_circuit_and_or",
            "short_circuit_and_or.lua",
            r#"
local function expensive(n)
    local r = n
    r = r * 3 + 1
    r = r % 97
    return r + 1
end
local tbl = {}
local sum = 0
for i = 1, 3000 do
    local cond_a = (i % 4 == 0)
    local cond_b = (i % 5 == 0)
    local key = (cond_a and expensive(i)) or (cond_b and expensive(i + 1)) or ((i % 16) + 1)
    local val = (i % 3 ~= 0) and (i * 2) or expensive(i + 2)
    tbl[key] = val
    sum = (sum + tbl[key]) % 1000003
end
print(sum, #tbl)
"#,
            InContract,
            ClosedCapable,
        ),
        inline_probe(
            "probe/table_rehash_churn",
            "table_rehash_churn.lua",
            r#"
local t = {}
for i = 1, 255 do
    t["k" .. i] = i
end
for i = 1, 200 do
    t["k" .. i] = nil
    t["n" .. i] = i * 2
end
local arr = {}
for i = 1, 300 do
    arr[i] = i
end
for i = 1, 250 do
    arr[i] = nil
end
local h_sum, h_cnt = 0, 0
for _, v in pairs(t) do
    h_sum = h_sum + v
    h_cnt = h_cnt + 1
end
local a_sum, a_cnt = 0, 0
for _, v in pairs(arr) do
    a_sum = a_sum + v
    a_cnt = a_cnt + 1
end
print(h_cnt, h_sum, a_cnt, a_sum)
"#,
            InContract,
            ClosedCapable,
        ),
        inline_probe(
            "probe/table_slotted_pairs_next",
            "table_slotted_pairs_next.lua",
            r#"
local function make_record(n)
    local r = {}
    r.first = n
    r.second = n + 1
    r.third = n + 2
    r.fourth = n + 3
    return r
end
local rec = make_record(10)
for i = 1, 200 do
    rec[i] = i
end
for i = 1, 200 do
    rec[i] = nil
end
rec.second = nil
local order = {}
for k, v in pairs(rec) do
    order[#order + 1] = tostring(k) .. "=" .. tostring(v)
end
local skips = 0
for _ = 1, 100 do
    local k, v = next(rec)
    skips = skips + v
    assert(k == "first")
end
print(table.concat(order, ","), skips)
"#,
            InContract,
            ClosedCapable,
        ),
        inline_probe(
            "probe/string_concat_and_long_eq",
            "string_concat_and_long_eq.lua",
            r#"
local base = ("abcdefghij"):rep(30)
local a = base .. "1"
local b = base .. "1"
local c = base .. "2"
local same_eq, diff_eq, self_eq = 0, 0, 0
for _ = 1, 400 do
    if a == b then same_eq = same_eq + 1 end
    if a == c then diff_eq = diff_eq + 1 end
    if a == a then self_eq = self_eq + 1 end
end
local long_keys = {}
for i = 1, 40 do
    local k = base .. string.format("%04d", i)
    long_keys[k] = i
end
local hit_sum = 0
for i = 1, 40 do
    local k = base .. string.format("%04d", i)
    hit_sum = hit_sum + long_keys[k]
end
local parts = {}
local joined_len = 0
for i = 1, 80 do
    local piece = "seg_" .. i .. "_" .. base:sub(1, 20)
    parts[i] = piece
    joined_len = joined_len + #piece
end
local joined = table.concat(parts, ":")
print(same_eq, diff_eq, self_eq, hit_sum, joined_len, #joined)
"#,
            InContract,
            ClosedCapable,
        ),
        inline_probe(
            "probe/tostring_tables_and_funcs",
            "tostring_tables_and_funcs.lua",
            r#"
-- Do not print raw pointer hex or `#tostring(obj)` because formatting width may differ across engines;
-- verify pattern shape while exercising `tostring` and downstream string operations on the result.
local ok_tbl, ok_fn, ok_concat = 0, 0, 0
local tbls, fns = {}, {}
for i = 1, 100 do
    tbls[i] = { i }
    fns[i] = function() return i end
end
for i = 1, 100 do
    local ts = tostring(tbls[i])
    local fs = tostring(fns[i])
    if ts:match("^table: 0x%x+$") then ok_tbl = ok_tbl + 1 end
    if fs:match("^function: 0x%x+$") then ok_fn = ok_fn + 1 end
    local combined = ts .. "|" .. fs
    if combined:find("|function: 0x", 1, true) then ok_concat = ok_concat + 1 end
end
print(ok_tbl, ok_fn, ok_concat)
"#,
            InContract,
            ClosedCapable,
        ),
        inline_probe(
            "probe/pattern_constant",
            "pattern_constant.lua",
            r#"
local hay = ("aaaaaaaaaa "):rep(25) .. "abc123 " .. ("bbbbbb "):rep(15) .. "  trim_me  "
local hits = 0
for _ = 1, 120 do
    local s1, e1 = string.find(hay, "%a+%d")
    local s2, e2 = string.find(hay, "%f[%w]abc")
    local s3, e3 = string.find(hay, "abc")
    local trimmed = string.match("   hello world   ", "^%s*(.-)%s*$")
    local replaced, count = string.gsub(hay, "%a+%d+", "X")
    hits = hits + (s1 or 0) + (e1 or 0) + (s2 or 0) + (e2 or 0) + (s3 or 0) + (e3 or 0) + #trimmed + #replaced + count
end
print(hits)
"#,
            InContract,
            ClosedCapable,
        ),
        inline_probe(
            "probe/pattern_runtime",
            "pattern_runtime.lua",
            r#"
-- Prefix patterns with a runtime value (`...` is empty at run time) so AOT cannot constant-fold them into `Pattern<N>`.
local arg = { ... }
local empty = arg[1] or ""
local hay = ("aaaaaaaaaa "):rep(25) .. "abc123 " .. ("bbbbbb "):rep(15) .. "  trim_me  "
local p_ad = empty .. "%a+%d"
local p_front = empty .. "%f[%w]abc"
local p_lit = empty .. "abc"
local p_trim = empty .. "^%s*(.-)%s*$"
local p_sub = empty .. "%a+%d+"
local hits = 0
for _ = 1, 120 do
    local s1, e1 = string.find(hay, p_ad)
    local s2, e2 = string.find(hay, p_front)
    local s3, e3 = string.find(hay, p_lit)
    local trimmed = string.match("   hello world   ", p_trim)
    local replaced, count = string.gsub(hay, p_sub, "X")
    hits = hits + (s1 or 0) + (e1 or 0) + (s2 or 0) + (e2 or 0) + (s3 or 0) + (e3 or 0) + #trimmed + #replaced + count
end
print(hits)
"#,
            InContract,
            ClosedCapable,
        ),
        inline_probe(
            "probe/pcall_xpcall_errors",
            "pcall_xpcall_errors.lua",
            r#"
local ok_count, err_count, xp_count = 0, 0, 0
local function trap_mid_segment(flag)
    local a = 10
    local b = flag and (a + nil) or (a + 5)
    local c = b * 2 + 3
    local d = c * 4 + 5
    return d
end
local function handler(msg)
    return "handled:" .. tostring(msg):gsub("^[^:]*:%d+: ", "")
end
for i = 1, 300 do
    local ok1, v1 = pcall(trap_mid_segment, i % 2 == 0)
    if ok1 then ok_count = ok_count + v1 else err_count = err_count + 1 end
    local ok2, v2 = pcall(function()
        if i % 3 == 0 then error("explicit_fail") end
        return i
    end)
    if ok2 then ok_count = ok_count + v2 else err_count = err_count + 1 end
    local ok3, v3 = xpcall(function()
        if i % 4 == 0 then local t = nil; return t.missing end
        return 7
    end, handler)
    if ok3 then xp_count = xp_count + v3 elseif v3:find("^handled:") then xp_count = xp_count + 1 end
end
print(ok_count, err_count, xp_count)
"#,
            InContract,
            ClosedCapable,
        ),
        inline_probe(
            "probe/uncaught_error_trap",
            "uncaught_error_trap.lua",
            r#"
local sum = 0
for i = 1, 200 do
    sum = sum + i
end
print("before_trap", sum)
error("intentional_uncaught_trap", 0)
"#,
            InContract,
            ClosedCapable,
        ),
        inline_probe(
            "probe/dynamic_load_chunks",
            "dynamic_load_chunks.lua",
            r#"
local total = 0
for i = 1, 40 do
    local src = "local x = ... local s = 0 for j = 1, 25 do s = s + x + j end return s"
    local fn = assert(loadstring(src, "=dyn_" .. i))
    total = total + fn(i)
end
local parts = { "local a, b = ... ", "local c = a * 2 + b ", "return c + 1" }
local idx = 0
local loaded = assert(load(function()
    idx = idx + 1
    return parts[idx]
end, "=reader_chunk"))
local bad_fn, bad_err = loadstring("local x = = 1", "=bad")
print(total, loaded(10, 5), bad_fn == nil, type(bad_err))
"#,
            InContract,
            OpenOnly,
        ),
        inline_probe(
            "probe/coroutines_resume_yield",
            "coroutines_resume_yield.lua",
            r#"
local function worker(seed)
    local x = seed
    for i = 1, 150 do
        local inc = coroutine.yield(x, i)
        x = (x * 5 + inc + i) % 65521
    end
    return x
end
local co_a = coroutine.create(worker)
local co_b = coroutine.create(worker)
local acc = 0
local ok, v1, _ = coroutine.resume(co_a, 7)
assert(ok)
local ok2, v2, _ = coroutine.resume(co_b, 13)
assert(ok2)
for step = 1, 150 do
    local a_ok, a_val = coroutine.resume(co_a, v2 % 17)
    assert(a_ok)
    local b_ok, b_val = coroutine.resume(co_b, a_val % 19)
    assert(b_ok)
    v1, v2 = a_val, b_val
    acc = (acc + v1 + v2) % 1000003
end
local fail_co = coroutine.create(function() error("co_boom", 0) end)
local fok, ferr = coroutine.resume(fail_co)
print(acc, v1, v2, coroutine.status(co_a), coroutine.status(co_b), fok, ferr)
"#,
            InContract,
            ClosedCapable,
        ),
        inline_probe(
            "probe/coroutine_gsub_yield_fuel",
            "coroutine_gsub_yield_fuel.lua",
            r#"
local max_str = ("0"):rep(400) .. "2"
local meta_tbl = setmetatable({}, {
    __index = function(_, k)
        coroutine.yield(k)
        return "M"
    end,
})
local reps = {
    "x",
    99,
    function(cap)
        coroutine.yield(cap)
        return "y"
    end,
    meta_tbl,
}
local co = coroutine.create(function()
    local total = 0
    local out_len = 0
    for i = 1, 80 do
        local rep = reps[(i - 1) % #reps + 1]
        local ok, res, count = pcall(string.gsub, "abcabcabc", "b", rep, max_str)
        assert(ok)
        total = total + count
        out_len = out_len + #res
        local direct, dcount = string.gsub("ababa", "a", rep, max_str)
        total = total + dcount
        out_len = out_len + #direct
    end
    return total, out_len
end)
local yields = 0
local last_a, last_b
while coroutine.status(co) ~= "dead" do
    local ok, a, b = coroutine.resume(co)
    assert(ok)
    if coroutine.status(co) == "suspended" then
        yields = yields + 1
    else
        last_a, last_b = a, b
    end
end
print(yields, last_a, last_b)
"#,
            InContract,
            ClosedCapable,
        ),
        inline_probe(
            "probe/stdlib_and_recursion_parity",
            "stdlib_and_recursion_parity.lua",
            r#"
-- Covers tostring/print/%s/%q, coroutine multi-return (>= 8), nil-call long names, require/module,
-- open SETLIST (>= 8), anchored gsub miss on >= 40B string, debug.traceback, and recursion depth parity.
local obj = setmetatable({}, { __tostring = function() return "OBJ" end })
print(obj, string.format("%s", obj), string.format("%q", obj))

local function nine() return 1, 2, 3, 4, 5, 6, 7, 8, 9 end
local co = coroutine.create(function()
    local a = { coroutine.yield(1, 2, 3, 4, 5, 6, 7, 8, 9) }
    return unpack(a)
end)
local ok1, r1, r2, r3, r4, r5, r6, r7, r8, r9 = coroutine.resume(co)
local ok2, s1, s2, s3, s4, s5, s6, s7, s8, s9 = coroutine.resume(co, 10, 20, 30, 40, 50, 60, 70, 80, 90)
print(ok1, r1, r9, ok2, s1, s9)
print(coroutine.wrap(nine)())

local very_long_nil_callee_name_12345 = nil
local ok_nil, err_nil = pcall(function() return very_long_nil_callee_name_12345() end)
print(ok_nil, err_nil:match("very_long_nil_callee_name_12345"))

local bufmod = require("string.buffer")
local tnew = require("table.new")
local tclr = require("table.clear")
local ok_miss, err_miss = pcall(require, "no_such_module_xyz")
local b = bufmod.new()
b:put("hi", 42)
local t = tnew(4, 2)
t[1] = b:tostring()
tclr(t)
print(t[1], ok_miss, err_miss:match("not found"))

local open_list = { nine() }
print(#open_list, open_list[1], open_list[9])

local long_hay = string.rep("abcdefghij", 8)
local out_g, cnt_g = long_hay:gsub("^k", function() return "Z" end)
print(#out_g, cnt_g)

local function tb_inner() return debug.traceback("msg_tb", 1) end
local tb = tb_inner()
print(tb:match("msg_tb") ~= nil, tb:match("stack traceback:") ~= nil)

local function recurse() return 1 + recurse() end
local function tail_entry() return recurse() end
local ok_tail, err_tail = pcall(tail_entry)
local idx_t = setmetatable({}, { __index = function(self, k) return self[k] end })
local ok_idx, err_idx = pcall(function() return idx_t.x end)
local function gsub_rec(s) return string.gsub(s, "a", gsub_rec) end
local ok_gsub, err_gsub = pcall(gsub_rec, "a")
print(ok_tail, err_tail:match("stack overflow"), ok_idx, err_idx:match("stack overflow"), ok_gsub, err_gsub:match("stack overflow"))
"#,
            InContract,
            ClosedCapable,
        ),
        inline_probe(
            "probe/recursion_native_tail",
            "recursion_native_tail.lua",
            r#"
local function r_foreachi() return table.foreachi({ 1 }, r_foreachi) end
local function r_foreach() return table.foreach({ 1 }, r_foreach) end
local function r_sort_tail() return table.sort({ 1, 2 }, r_sort_tail) end
local function r_sort_nontail()
    table.sort({ 1, 2 }, r_sort_nontail)
    return false
end
local ok1, e1 = pcall(r_foreachi)
local ok2, e2 = pcall(r_foreach)
local ok3, e3 = pcall(r_sort_tail)
local ok4, e4 = pcall(r_sort_nontail)
print(ok1, e1)
print(ok2, e2)
print(ok3, e3)
print(ok4, e4)
"#,
            InContract,
            ClosedCapable,
        ),
        inline_probe(
            "probe/recursion_c_stack_reentry",
            "recursion_c_stack_reentry.lua",
            r#"
local buffer = require("string.buffer")

local t_fmt
t_fmt = setmetatable({}, { __tostring = function() return ("%s"):format(t_fmt) end })
local ok_fmt, e_fmt = pcall(tostring, t_fmt)

local t_print
t_print = setmetatable({}, { __tostring = function() return print(t_print) end })
local ok_print, e_print = pcall(tostring, t_print)

local b = buffer.new()
local t_buf
t_buf = setmetatable({}, { __tostring = function() b:put(t_buf) return "" end })
local ok_buf, e_buf = pcall(tostring, t_buf)

package.preload.self_req_loop = function()
    package.loaded.self_req_loop = nil
    return require("self_req_loop")
end
local ok_req, e_req = pcall(require, "self_req_loop")

local function r_wrap()
    return coroutine.wrap(r_wrap)()
end
local ok_wrap, e_wrap = pcall(r_wrap)

print(ok_fmt, e_fmt)
print(ok_print, e_print)
print(ok_buf, e_buf)
print(ok_req, e_req)
print(ok_wrap, e_wrap)
"#,
            InContract,
            ClosedCapable,
        ),
        inline_probe(
            "probe/tail_call_depth_and_traceback_arg",
            "tail_call_depth_and_traceback_arg.lua",
            r#"
local function r() return 1 + r() end
local function v(x)
    if x <= 0 then return 0 end
    pcall(r)
    return v(x - 1)
end
print(v(5))
print(pcall(debug.traceback, "m", "x"))
"#,
            InContract,
            ClosedCapable,
        ),
        inline_probe(
            "probe/tail_call_600k_callable",
            "tail_call_600k_callable.lua",
            r#"
local t
t = setmetatable({}, { __call = function(s, k)
    if k == 0 then return "end" end
    return t(k - 1)
end })
print(pcall(t, 600000))
"#,
            InContract,
            ClosedCapable,
        ),
        inline_probe(
            "probe/tail_call_600k_tostring",
            "tail_call_600k_tostring.lua",
            r#"
local k = 600000
local t
t = setmetatable({}, { __tostring = function()
    if k == 0 then return "end" end
    k = k - 1
    return tostring(t)
end })
print(pcall(tostring, t))
"#,
            InContract,
            ClosedCapable,
        ),
        inline_probe(
            "probe/tail_call_600k_event_table",
            "tail_call_600k_event_table.lua",
            r#"
local H = {}
function H.a(s, n)
    if n == 0 then return s end
    return H["b"](s + 1, n - 1)
end
function H.b(s, n)
    if n == 0 then return s end
    return H["a"](s + 1, n - 1)
end
print(pcall(H.a, 0, 600000))
"#,
            InContract,
            ClosedCapable,
        ),
        inline_probe(
            "probe/cumulative_call_depth_coro",
            "cumulative_call_depth_coro.lua",
            r#"
local function down(n, f)
    if n == 0 then return f() end
    return 1 + down(n - 1, f)
end
local ok1, v1 = pcall(down, 5000, function()
    return coroutine.wrap(function() return down(4000, function() return 0 end) end)()
end)
local ok2, v2 = pcall(down, 5000, function()
    return coroutine.wrap(function() return down(6000, function() return 0 end) end)()
end)
print(ok1, v1)
print(ok2, v2)
"#,
            InContract,
            ClosedCapable,
        ),
        inline_probe(
            "probe/c_depth_parity_closed",
            "c_depth_parity_closed.lua",
            r#"
package.preload.zz_local = function()
    package.loaded.zz_local = nil
    local x = require("zz_local")
    return x
end
local ok_req_local, e_req_local = pcall(require, "zz_local")
print(ok_req_local, e_req_local)

package.preload.zz_paren = function()
    package.loaded.zz_paren = nil
    return (require("zz_paren"))
end
local ok_req_paren, e_req_paren = pcall(require, "zz_paren")
print(ok_req_paren, e_req_paren)

local xp_n = 0
local function xp_h()
    xp_n = xp_n + 1
    return xpcall(error, xp_h)
end
print(xpcall(error, xp_h))
print(xp_n)

local function coro_nest(k, f)
    if k == 0 then return pcall(f) end
    return coroutine.wrap(function() return coro_nest(k - 1, f) end)()
end
print(coro_nest(199, function() return type(1) end))
print(coro_nest(199, function() return math.abs(-1) end))

local function alt_pw(n)
    if n % 2 == 0 then
        local ok, v = pcall(alt_pw, n + 1)
        if not ok then error(v, 0) end
        return v
    else
        return coroutine.wrap(alt_pw)(n + 1)
    end
end
print(pcall(alt_pw, 0))
"#,
            InContract,
            ClosedCapable,
        ),
        inline_probe(
            "probe/yield_resume_depth_sync",
            "yield_resume_depth_sync.lua",
            r#"
local function down(n)
    if n == 0 then return 0 end
    return 1 + down(n - 1)
end
local function enter(n, f)
    if n == 0 then return f() end
    return 1 + enter(n - 1, f)
end
local Y = setmetatable({}, {
    __index = function() coroutine.yield(1) return 1 end,
    __newindex = function() coroutine.yield(1) end,
    __eq = function() coroutine.yield(1) return true end,
    __lt = function() coroutine.yield(1) return true end,
    __add = function() coroutine.yield(1) return 1 end,
    __concat = function() coroutine.yield(1) return "a" end,
    __unm = function() coroutine.yield(1) return 1 end,
})
local Y2 = setmetatable({}, getmetatable(Y))
local sites = {
    function(n) local ok, v = pcall(function() coroutine.yield(1) return 1 end) return (ok and v or 0) + down(n) end,
    function(n) local ok, v = xpcall(function() coroutine.yield(1) return 1 end, function(e) return e end) return (ok and v or 0) + down(n) end,
    function(n) local v = Y.x return v + down(n) end,
    function(n) Y.x = 1 return down(n) end,
    function(n) local b = (Y == Y2) return (b and 1 or 0) + down(n) end,
    function(n) local b = (Y < Y2) return (b and 1 or 0) + down(n) end,
    function(n) local v = Y + 1 return v + down(n) end,
    function(n) local s = Y .. "b" return #s + down(n) end,
    function(n) local v = -Y return v + down(n) end,
}
for i = 1, #sites do
    local co1 = coroutine.wrap(sites[i])
    co1(3000)
    local ok1, v1 = pcall(enter, 6000, co1)
    local co2 = coroutine.wrap(sites[i])
    co2(4500)
    local ok2, v2 = pcall(enter, 6000, co2)
    print(i, ok1, v1, ok2, v2)
end
"#,
            InContract,
            ClosedCapable,
        ),
        inline_probe(
            "probe/wrap_native_callback_depth",
            "wrap_native_callback_depth.lua",
            r#"
local n1 = 0
local function r1() n1 = n1 + 1 return (("x"):gsub("x", coroutine.wrap(r1))) end
local ok1, e1 = pcall(r1)

local n2 = 0
local function r2() n2 = n2 + 1 table.sort({ 1, 2 }, coroutine.wrap(r2)) return false end
local ok2, e2 = pcall(r2)

local n3 = 0
local function r3() n3 = n3 + 1 return table.foreach({ 1 }, coroutine.wrap(r3)) end
local ok3, e3 = pcall(r3)

local n4 = 0
local function r4()
    n4 = n4 + 1
    local t = setmetatable({}, { __index = coroutine.wrap(r4) })
    return t.x
end
local ok4, e4 = pcall(r4)

print(ok1, n1, e1)
print(ok2, n2, e2)
print(ok3, n3, e3)
print(ok4, n4, e4)
"#,
            InContract,
            ClosedCapable,
        ),
        inline_probe(
            "probe/xpcall_handler_error_depth",
            "xpcall_handler_error_depth.lua",
            r#"
local function down(k)
    if k == 0 then error("boom") end
    return 1 + down(k - 1)
end
local max_n = 0
local function probe()
    max_n = max_n + 1
    return 1 + probe()
end
local ok1, r1 = xpcall(function() return down(30) end, function() pcall(probe) return max_n end)
print(ok1, r1)

local function hrec(k)
    if k == 0 then return 123 end
    return 1 + hrec(k - 1)
end
local ok2, r2 = xpcall(function() return down(6000) end, function() return hrec(4500) end)
local ok3, r3 = xpcall(function() return down(6000) end, function() return hrec(3000) end)
print(ok2, r2, ok3, r3)

local function work(flag, k)
    if flag then return 42 end
    coroutine.yield(1)
    return down(k)
end
local co1 = coroutine.wrap(work)
print(xpcall(function() return co1(true, 10) end, function(e) return e end))
local co2 = coroutine.wrap(work)
co2(false, 200)
local function enter(k, f)
    if k == 0 then return f() end
    return 1 + enter(k - 1, f)
end
max_n = 0
print(xpcall(function() return enter(500, co2) end, function() pcall(probe) return max_n end))
"#,
            InContract,
            ClosedCapable,
        ),
        inline_probe(
            "probe/non_recursive_helper_depth",
            "non_recursive_helper_depth.lua",
            r#"
local n, m = 0, 0
local function helper()
    m = m + 1
    local t = {}
    return t
end
local function r()
    n = n + 1
    local t = helper()
    return 1 + r()
end
print((pcall(r)))
print(n, m)
"#,
            InContract,
            ClosedCapable,
        ),
        inline_probe(
            "probe/cyclic_encoder_tail_depth",
            "cyclic_encoder_tail_depth.lua",
            r#"
local encode, value
local levels = 0
function value(v)
    if type(v) == "table" then
        return encode(v)
    end
    return tostring(v)
end
function encode(t)
    levels = levels + 1
    local parts = {}
    for i = 1, #t do
        parts[i] = value(t[i])
    end
    return "[" .. table.concat(parts, ",") .. "]"
end
local c = {}
c[1] = c
local ok, err = pcall(encode, c)
print(ok, levels, err)
"#,
            InContract,
            ClosedCapable,
        ),
        inline_probe(
            "probe/foreach_tostring_depth",
            "foreach_tostring_depth.lua",
            r#"
local levels = 0
local t = {}
t[t] = 1
setmetatable(t, {
    __tostring = function(x)
        levels = levels + 1
        return table.foreach(x, tostring)
    end,
})
local ok, err = pcall(tostring, t)
print(ok, levels, err)
"#,
            InContract,
            ClosedCapable,
        ),
        inline_probe(
            "probe/pcall_self_call_meta",
            "pcall_self_call_meta.lua",
            r##"
local t = setmetatable({}, { __call = pcall })
print(select("#", pcall(t)))
"##,
            InContract,
            ClosedCapable,
        ),
        inline_probe(
            "probe/tree_walk_interp_depth",
            "tree_walk_interp_depth.lua",
            r#"
local E, S = {}, {}
local function eval(node, env)
    env.steps = env.steps + 1
    if env.steps > 1e9 then error("step limit") end
    local h = E[node.k]
    if h == nil then error("line " .. tostring(node.line) .. ": bad expression " .. tostring(node.k)) end
    return h(node, env)
end
local function exec(node, env)
    env.steps = env.steps + 1
    local h = S[node.k]
    if h == nil then error("line " .. tostring(node.line) .. ": bad statement " .. tostring(node.k)) end
    return h(node, env)
end
local function lookup(env, name)
    local e = env
    while e do
        local v = e.vars[name]
        if v ~= nil then return v end
        e = e.parent
    end
    return nil
end
E.num = function(node) return node.v end
E.var = function(node, env)
    local v = lookup(env, node.name)
    if v == nil then error("undefined variable " .. node.name) end
    return v
end
E.bin = function(node, env)
    local op = node.op
    local a = eval(node.a, env)
    if op == "and" then
        if not a then return a end
        return eval(node.b, env)
    elseif op == "or" then
        if a then return a end
        return eval(node.b, env)
    end
    local b = eval(node.b, env)
    if op == "==" then return a == b elseif op == "~=" then return a ~= b end
    if type(a) ~= "number" then error("line " .. tostring(node.line) .. ": number expected, got " .. type(a)) end
    if type(b) ~= "number" then error("line " .. tostring(node.line) .. ": number expected, got " .. type(b)) end
    if op == "+" then return a + b
    elseif op == "-" then return a - b
    elseif op == "*" then return a * b
    elseif op == "/" then return a / b
    elseif op == "%" then return a % b
    elseif op == "<" then return a < b
    elseif op == "<=" then return a <= b
    elseif op == ">" then return a > b
    elseif op == ">=" then return a >= b
    end
    error("unknown operator " .. tostring(op))
end
E.call = function(node, env)
    local fn = eval(node.fn, env)
    if type(fn) ~= "table" or fn.params == nil then
        error("line " .. tostring(node.line) .. ": attempt to call a " .. type(fn) .. " value")
    end
    local args = node.args
    local params = fn.params
    local count = #params
    if #args < count then
        error("line " .. tostring(node.line) .. ": not enough arguments, expected " .. count .. ", got " .. #args)
    end
    local vars = {}
    for i = 1, #args do
        local v = eval(args[i], env)
        local name = params[i]
        if name ~= nil then vars[name] = v end
    end
    local scope = { vars = vars, parent = fn.env, steps = env.steps, calls = (env.calls or 0) + 1, fn = fn }
    if scope.calls > scope.steps then scope.calls = scope.steps end
    if fn.self_name ~= nil and vars[fn.self_name] == nil then vars[fn.self_name] = fn end
    if env.trace then
        local trace = env.trace
        trace[#trace + 1] = { name = fn.name, line = node.line, depth = scope.calls }
        scope.trace = trace
    end
    if env.profile then
        local p = env.profile
        local r = p[fn]
        if r == nil then r = { count = 0, name = fn.name } p[fn] = r end
        r.count = r.count + 1
        scope.profile = p
    end
    return exec(fn.body, scope)
end
S.block = function(node, env)
    local list = node.list
    local n = #list
    for i = 1, n - 1 do
        local r = exec(list[i], env)
        if r ~= nil then return r end
    end
    if n == 0 then return nil end
    return exec(list[n], env)
end
S["return"] = function(node, env) return eval(node.v, env) end
S["if"] = function(node, env)
    if eval(node.c, env) then return exec(node.t, env) elseif node.e then return exec(node.e, env) end
end
S.set = function(node, env) env.vars[node.name] = eval(node.v, env) end
local function num(v) return { k = "num", v = v } end
local function var(n) return { k = "var", name = n } end
local function bin(op, a, b) return { k = "bin", op = op, a = a, b = b } end
local body = {
    k = "block",
    list = {
        { k = "set", name = "t", v = bin("*", var("n"), num(2)) },
        {
            k = "if",
            c = bin("<", var("n"), num(1)),
            t = { k = "return", v = num(0) },
            e = { k = "return", v = bin("+", num(1), { k = "call", fn = var("f"), args = { bin("-", var("n"), num(1)) } }) },
        },
    },
}
local f = { params = { "n" }, body = body, self_name = "f", name = "f" }
local function guest(n)
    return eval({ k = "call", fn = var("f"), args = { num(n) } }, { vars = { f = f }, steps = 0 })
end
print(pcall(guest, 150))
print(pcall(guest, 600))
"#,
            InContract,
            ClosedCapable,
        ),
        inline_probe(
            "probe/step_40_tail_depth",
            "step_40_tail_depth.lua",
            r#"
local T = {}
local n = 0
function T.visit(t)
    n = n + 1
    local s = T.step(t)
    return s
end
function T.step(t)
    local a0 = (t.v or 0) * 1 + #t if a0 > 1e9 then t.v = a0 end
    local a1 = (t.v or 1) * 2 + #t if a1 > 1e9 then t.v = a1 end
    local a2 = (t.v or 2) * 3 + #t if a2 > 1e9 then t.v = a2 end
    local a3 = (t.v or 3) * 4 + #t if a3 > 1e9 then t.v = a3 end
    local a4 = (t.v or 4) * 5 + #t if a4 > 1e9 then t.v = a4 end
    local a5 = (t.v or 5) * 6 + #t if a5 > 1e9 then t.v = a5 end
    local a6 = (t.v or 6) * 7 + #t if a6 > 1e9 then t.v = a6 end
    local a7 = (t.v or 7) * 8 + #t if a7 > 1e9 then t.v = a7 end
    local a8 = (t.v or 8) * 9 + #t if a8 > 1e9 then t.v = a8 end
    local a9 = (t.v or 9) * 10 + #t if a9 > 1e9 then t.v = a9 end
    local a10 = (t.v or 10) * 11 + #t if a10 > 1e9 then t.v = a10 end
    local a11 = (t.v or 11) * 12 + #t if a11 > 1e9 then t.v = a11 end
    local a12 = (t.v or 12) * 13 + #t if a12 > 1e9 then t.v = a12 end
    local a13 = (t.v or 13) * 14 + #t if a13 > 1e9 then t.v = a13 end
    local a14 = (t.v or 14) * 15 + #t if a14 > 1e9 then t.v = a14 end
    local a15 = (t.v or 15) * 16 + #t if a15 > 1e9 then t.v = a15 end
    local a16 = (t.v or 16) * 17 + #t if a16 > 1e9 then t.v = a16 end
    local a17 = (t.v or 17) * 18 + #t if a17 > 1e9 then t.v = a17 end
    local a18 = (t.v or 18) * 19 + #t if a18 > 1e9 then t.v = a18 end
    local a19 = (t.v or 19) * 20 + #t if a19 > 1e9 then t.v = a19 end
    local a20 = (t.v or 20) * 21 + #t if a20 > 1e9 then t.v = a20 end
    local a21 = (t.v or 21) * 22 + #t if a21 > 1e9 then t.v = a21 end
    local a22 = (t.v or 22) * 23 + #t if a22 > 1e9 then t.v = a22 end
    local a23 = (t.v or 23) * 24 + #t if a23 > 1e9 then t.v = a23 end
    local a24 = (t.v or 24) * 25 + #t if a24 > 1e9 then t.v = a24 end
    local a25 = (t.v or 25) * 26 + #t if a25 > 1e9 then t.v = a25 end
    local a26 = (t.v or 26) * 27 + #t if a26 > 1e9 then t.v = a26 end
    local a27 = (t.v or 27) * 28 + #t if a27 > 1e9 then t.v = a27 end
    local a28 = (t.v or 28) * 29 + #t if a28 > 1e9 then t.v = a28 end
    local a29 = (t.v or 29) * 30 + #t if a29 > 1e9 then t.v = a29 end
    local a30 = (t.v or 30) * 31 + #t if a30 > 1e9 then t.v = a30 end
    local a31 = (t.v or 31) * 32 + #t if a31 > 1e9 then t.v = a31 end
    local a32 = (t.v or 32) * 33 + #t if a32 > 1e9 then t.v = a32 end
    local a33 = (t.v or 33) * 34 + #t if a33 > 1e9 then t.v = a33 end
    local a34 = (t.v or 34) * 35 + #t if a34 > 1e9 then t.v = a34 end
    local a35 = (t.v or 35) * 36 + #t if a35 > 1e9 then t.v = a35 end
    local a36 = (t.v or 36) * 37 + #t if a36 > 1e9 then t.v = a36 end
    local a37 = (t.v or 37) * 38 + #t if a37 > 1e9 then t.v = a37 end
    local a38 = (t.v or 38) * 39 + #t if a38 > 1e9 then t.v = a38 end
    local a39 = (t.v or 39) * 40 + #t if a39 > 1e9 then t.v = a39 end
    return T.visit(t)
end
print((pcall(T.visit, {})))
print(n)
"#,
            InContract,
            ClosedCapable,
        ),
        inline_probe(
            "probe/c_depth_load_reader",
            "c_depth_load_reader.lua",
            r#"
local n = 0
local function rd()
    n = n + 1
    local f, e = load(rd)
    if not f then return nil end
    return ""
end
local f, e = load(rd)
print(type(f), e, n)
"#,
            InContract,
            OpenOnly,
        ),
        inline_probe(
            "probe/weak_mode_string_fuel",
            "weak_mode_string_fuel.lua",
            r#"
local parts = {}
for i = 1, 4 do parts[i] = "kkkkkkkkkkkk" end
local mode = table.concat(parts)
local dead_tbl = {}
for i = 1, 200 do
    dead_tbl.__mode = mode
end
local live_tbl = { __mode = mode, a = 1 }
local dyn_key = string.sub("xx__modexx", 3, 8)
local total = #live_tbl.__mode
for i = 1, 100 do
    live_tbl.__mode = mode
    live_tbl[dyn_key] = mode
    rawset(live_tbl, "__mode", mode)
    __mode = mode
    local _ = { __mode = mode }
    local built = {
        __mode = mode,
        f1 = 1, f2 = 2, f3 = 3, f4 = 4, f5 = 5, f6 = 6,
        f7 = 7, f8 = 8, f9 = 9, f10 = 10, f11 = 11, f12 = 12,
    }
    total = total + #built.__mode
end
local clone_lib = require("table.clone")
local cloned = clone_lib(live_tbl)
live_tbl.__mode = "k"
live_tbl.__mode = 123
live_tbl.__mode = nil
__mode = nil
print(total, #cloned.__mode, cloned.a)
"#,
            InContract,
            ClosedCapable,
        )
        .with_plain_mode_key(),
        inline_probe(
            "probe/gc_finalizers_weak",
            "gc_finalizers_weak.lua",
            r#"
local finalized = 0
local weak_k = setmetatable({}, { __mode = "k" })
local weak_v = setmetatable({}, { __mode = "v" })
local function batch(n)
    local proto = newproxy(true)
    getmetatable(proto).__gc = function()
        finalized = finalized + 1
    end
    for i = 1, n do
        local p = newproxy(proto)
        local k = { i }
        weak_k[k] = { val = i }
        weak_v[i] = { val = i }
        if i == 1 then weak_k[p] = "proxy" end
    end
end
batch(60)
collectgarbage("collect")
collectgarbage("collect")
local remain_k, remain_v = 0, 0
for _ in pairs(weak_k) do remain_k = remain_k + 1 end
for _ in pairs(weak_v) do remain_v = remain_v + 1 end
print(finalized, remain_k, remain_v)
"#,
            ObservesGc,
            ClosedCapable,
        ),
        inline_probe(
            "probe/gc_collect_explicit",
            "gc_collect_explicit.lua",
            r#"
local keep = {}
for i = 1, 400 do
    keep[i] = { i, "item_" .. i }
end
for round = 1, 6 do
    local trash = {}
    for i = 1, 200 do
        trash[i] = { round, i }
    end
    trash = nil
    collectgarbage("collect")
end
print(#keep, keep[400][1])
"#,
            ObservesGc,
            ClosedCapable,
        ),
        inline_probe(
            "probe/gc_auto_churn",
            "gc_auto_churn.lua",
            r#"
local weak = setmetatable({}, { __mode = "v" })
local checksum = 0
for i = 1, 4000 do
    local t = { i, i + 1, "payload_" .. i }
    weak[i % 128 + 1] = t
    checksum = (checksum + t[1] + #t[3]) % 1000003
end
collectgarbage("collect")
local alive = 0
for _ in pairs(weak) do alive = alive + 1 end
print(checksum, alive)
"#,
            ObservesGc,
            ClosedCapable,
        ),
    ]
}
