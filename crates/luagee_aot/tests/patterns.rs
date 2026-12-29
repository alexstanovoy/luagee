//! Constant patterns are compiled to code of their own. Hundreds of random ones, some malformed, must find what the
//! interpreter's matcher finds, and fail as it does.

#[allow(dead_code, reason = "each test uses a part of it")]
mod support;

use luagee_aot::compile::emit::Options;
use support::{Batch, Dice, PLAIN, Program};

/// How many programs, and patterns in each.
const PROGRAMS: u64 = 8;
const PATTERNS: usize = 100;

const SUBJECTS: &str = r#"{ "", "a", "ab", "aab=b1", "foo_12 = bar", "(a(b)c)", "xaXbb 11", "abcabc", "a\nb\tc", "key=val; k2=v2", "]a-b", "aaaaab" }"#;
const SINGLES: [&str; 23] = [
    "a", "b", "c", ".", "%a", "%d", "%s", "%w", "%A", "[ab]", "[^a]", "[a-c]", "[%d_]", "=", "%.",
    "[^%s]", "1", "%S", "%u", "[]]", "[^]a]", "-", "x",
];
const REPEATS: [&str; 7] = ["", "", "", "*", "+", "-", "?"];
const REPLACEMENTS: [&str; 5] = [
    "'<%0>'",
    "'[%1]'",
    "''",
    "function(x, y) return y end",
    "{ a = 1, b = false }",
];

/// Writes random patterns.
struct Writer(Dice);

impl Writer {
    fn roll(&mut self, sides: usize) -> usize {
        self.0.roll(sides)
    }

    fn pick(&mut self, from: &[&'static str]) -> &'static str {
        self.0.pick(from)
    }

    /// Appends an item of a pattern that has so many captures already.
    fn item(&mut self, pattern: &mut String, depth: usize, captures: &mut usize) {
        match self.roll(100) {
            0..62 => {
                pattern.push_str(self.pick(&SINGLES));
                pattern.push_str(self.pick(&REPEATS));
            }
            62..80 if depth < 3 && *captures < 6 => {
                *captures += 1;
                pattern.push('(');
                for _ in 0..=self.roll(3) {
                    self.item(pattern, depth + 1, captures);
                }
                pattern.push(')');
            }
            80..86 if *captures < 6 => {
                *captures += 1;
                pattern.push_str("()");
            }
            86..90 => pattern.push_str(self.pick(&["%b()", "%bab", "%baa"])),
            90..94 => pattern.push_str(self.pick(&["%f[%a]", "%f[^%w]", "%f[ab]"])),
            94..96 if *captures > 0 => pattern.push_str(&format!("%{}", 1 + self.roll(*captures))),
            _ => pattern.push_str(self.pick(&["ab", "=", "_"])),
        }
    }

    fn pattern(&mut self) -> String {
        let mut pattern = String::new();
        if self.roll(7) == 0 {
            pattern.push('^');
        }
        let mut captures = 0;
        for _ in 0..=self.roll(5) {
            self.item(&mut pattern, 0, &mut captures);
        }
        if self.roll(7) == 0 {
            pattern.push('$');
        }
        pattern
    }

    /// A function that uses a pattern on its argument in one of the ways that are compiled.
    fn function(&mut self, pattern: &str) -> String {
        match self.roll(6) {
            0 => format!("return (string.find(s, '{pattern}'))"),
            1 => format!("local a, b, c = string.find(s, '{pattern}') return a, b, c"),
            2 => format!("local a, b, c = s:match('{pattern}') return a, b, c"),
            3 => format!(
                "return string.gsub(s, '{pattern}', {})",
                self.pick(&REPLACEMENTS)
            ),
            4 => format!(
                "local all = '' for x, y in string.gmatch(s, '{pattern}') do all = all .. '|' .. tostring(x) .. ',' .. tostring(y) end return all"
            ),
            _ => format!(
                "local a, b = string.find(s, '{pattern}', {}) return a, b",
                self.pick(&["1", "2", "-2", "3"])
            ),
        }
    }
}

fn programs() -> Vec<Program> {
    let program = |seed: u64| {
        let mut writer = Writer(Dice::new(seed));
        let mut text = format!(
            "local subjects = {SUBJECTS}\nlocal function try(f) for i = 1, #subjects do print(i, pcall(f, subjects[i])) end end\n"
        );
        for _ in 0..PATTERNS {
            let pattern = writer.pattern();
            let function = writer.function(&pattern);
            text.push_str(&format!(
                "print('{pattern}')\ntry(function(s) {function} end)\n"
            ));
        }
        Program {
            name: format!("patterns {seed}"),
            folder: env!("CARGO_MANIFEST_DIR").into(),
            chunk: "patterns.lua".to_owned(),
            text: text.into_bytes(),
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
fn compiled_patterns_find_what_the_interpreter_finds() {
    check("patterns", false);
}

#[test]
fn compiled_patterns_that_count_fuel_find_the_same() {
    check("patterns_fuel", true);
}

/// The same as sources that show only when a program runs.
#[test]
fn the_same_programs_end_the_same_when_they_are_loaded_at_run_time() {
    Batch::launcher(false).check(&programs(), Program::interpret, &[PLAIN]);
}

/// Dedicated parity check for representative pattern families (including malformed patterns): results, captures,
/// error messages, and pure per-step pattern fuel must agree across interpreter, AOT constant, and AOT runtime.
#[test]
fn constant_runtime_and_interpreter_patterns_agree_on_results_errors_and_steps() {
    let body = |runtime: bool| -> String {
        let prefix = if runtime {
            "local arg = { ... }\nlocal e = arg[1] or ''\nlocal function P(p) return e .. p end\n"
        } else {
            ""
        };
        let pat = |literal: &str| {
            if runtime {
                format!("P({literal})")
            } else {
                literal.to_owned()
            }
        };
        format!(
            r#"{prefix}
local hay = ("aaaaaaaaaa "):rep(12) .. "abc123 " .. ("bbbbbb "):rep(8) .. "k42=99 (x(y)z) foo-foo  trim_me  "
local function show(tag, ...)
    local t = {{ ... }}
    for i = 1, select('#', ...) do t[i] = tostring(t[i]) end
    print(tag, table.concat(t, '|'))
end
show('ad', string.find(hay, {ad}))
show('front', string.find(hay, {front}))
show('lit', string.find(hay, {lit}))
show('lit_plain', string.find(hay, {lit_plain}, 1, true))
show('trim', string.match("   hello world   ", {trim}))
show('caps', string.match(hay, {caps}))
show('pos', string.match("hello world", {pos}))
show('bal', string.find(hay, {bal}))
show('backref', string.find(hay, {backref}))
show('gsub', string.gsub(hay, {gsub_p}, "X"))
local g = {{}}
for a, b in string.gmatch("k1=10 k2=20 k3=30", {gmatch_p}) do
    g[#g + 1] = a .. ':' .. b
end
show('gmatch', table.concat(g, ','))
for _, bad in ipairs({{
    {{ 'lazy_miss', function() return string.find('x', {bad_lazy}) end }},
    {{ 'lazy_hit',  function() return string.find('a', {bad_lazy}) end }},
    {{ 'unfin',     function() return string.find('ab', {bad_unfin}) end }},
    {{ 'close',     function() return string.find('ab', {bad_close}) end }},
    {{ 'pct',       function() return string.find('ab', {bad_pct}) end }},
    {{ 'front_bad', function() return string.find('ab', {bad_front}) end }},
    {{ 'bal_bad',   function() return string.find('(x)', {bad_bal}) end }},
    {{ 'cap_bad',   function() return string.find('ab', {bad_cap}) end }},
}}) do
    local ok, err = pcall(bad[2])
    if not ok then
        err = tostring(err):gsub('^[^:]*:%d+: ', '')
    end
    show(bad[1], ok, err)
end
"#,
            ad = pat("'%a+%d'"),
            front = pat("'%f[%w]b'"),
            lit = pat("'abc'"),
            lit_plain = pat("'%a+'"),
            trim = pat("'^%s*(.-)%s*$'"),
            caps = pat("'k(%d+)=(%d+)'"),
            pos = pat("'()(%w+)()'"),
            bal = pat("'%b()'"),
            backref = pat("'(%a+)%-%1'"),
            gsub_p = pat("'%a+%d+'"),
            gmatch_p = pat("'k(%d+)=(%d+)'"),
            bad_lazy = pat("'a['"),
            bad_unfin = pat("'(ab'"),
            bad_close = pat("')'"),
            bad_pct = pat("'%'"),
            bad_front = pat("'%f'"),
            bad_bal = pat("'%b('"),
            bad_cap = pat("'%1'"),
        )
    };

    let const_prog = Program {
        name: "pattern_parity_const".to_owned(),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "pattern_parity_const.lua".to_owned(),
        text: body(false).into_bytes(),
    };
    let rt_prog = Program {
        name: "pattern_parity_rt".to_owned(),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "pattern_parity_rt.lua".to_owned(),
        text: body(true).into_bytes(),
    };
    let options = Options {
        fuel: true,
        ..Options::default()
    };
    let batch = Batch::build(
        "pattern_parity",
        &[const_prog.clone(), rt_prog.clone()],
        &options,
    );
    let interp_const = const_prog.interpret();
    let interp_rt = rt_prog.interpret();
    let (aot_const, _) = batch.run_counting(&const_prog, PLAIN);
    let (aot_rt, _) = batch.run_counting(&rt_prog, PLAIN);
    assert!(interp_const.error.is_none());
    assert_eq!(interp_const.printed, interp_rt.printed);
    assert_eq!(aot_const.printed, interp_const.printed);
    assert_eq!(aot_rt.printed, interp_const.printed);
    assert_eq!(aot_const.error, None);
    assert_eq!(aot_rt.error, None);

    // Pure per-step pattern fuel parity: each pair constructs identical strings up front, then runs the pattern
    // operation on the short subject vs the long subject. The difference cancels all Lua setup and call overhead,
    // isolating pure pattern engine fuel (which must be identical across interpreter, AOT constant, and AOT runtime).
    let step_cases: &[(&str, &str, &str, &str)] = &[
        (
            "ad",
            "local s_short = ('aaaaaaaaaa '):rep(5) .. 'abc123'\nlocal s_long = ('aaaaaaaaaa '):rep(25) .. 'abc123'",
            "string.find(s, '%a+%d')",
            "string.find(s, e .. '%a+%d')",
        ),
        (
            "trim_lazy",
            "local s_short = '   ' .. ('x'):rep(10) .. '   '\nlocal s_long = '   ' .. ('x'):rep(90) .. '   '",
            "string.find(s, '^%s*.-%s*$')",
            "string.find(s, e .. '^%s*.-%s*$')",
        ),
        (
            "trim_capture",
            "local s_short = (' '):rep(5) .. 'hello' .. (' '):rep(5)\nlocal s_long = (' '):rep(45) .. 'hello' .. (' '):rep(45)",
            "string.match(s, '^%s*(.-)%s*$')",
            "string.match(s, e .. '^%s*(.-)%s*$')",
        ),
        (
            "frontier",
            "local s_short = ('aaaa '):rep(5) .. 'bbb'\nlocal s_long = ('aaaa '):rep(25) .. 'bbb'",
            "string.find(s, '%f[%w]b')",
            "string.find(s, e .. '%f[%w]b')",
        ),
        (
            "plain_lit",
            "local s_short = ('zzzzzzzzzz'):rep(5) .. 'abc'\nlocal s_long = ('zzzzzzzzzz'):rep(25) .. 'abc'",
            "string.find(s, 'abc')",
            "string.find(s, e .. 'abc')",
        ),
        (
            "captures",
            "local s_short = ('xxxx '):rep(5) .. 'k12=34'\nlocal s_long = ('xxxx '):rep(25) .. 'k12=34'",
            "string.match(s, 'k(%d+)=(%d+)')",
            "string.match(s, e .. 'k(%d+)=(%d+)')",
        ),
        (
            "balance",
            "local s_short = '(' .. ('a'):rep(20) .. ')'\nlocal s_long = '(' .. ('a'):rep(100) .. ')'",
            "string.find(s, '%b()')",
            "string.find(s, e .. '%b()')",
        ),
        (
            "backref",
            "local s_short = ('b'):rep(10) .. 'aaaa-aaaa'\nlocal s_long = ('b'):rep(90) .. 'aaaa-aaaa'",
            "string.find(s, '(%a+)%-%1')",
            "string.find(s, e .. '(%a+)%-%1')",
        ),
        (
            "gsub_scan",
            "local s_short = ('aaaaaaaaaa '):rep(5)\nlocal s_long = ('aaaaaaaaaa '):rep(25)",
            "string.gsub(s, '%a+%d+', 'X')",
            "string.gsub(s, e .. '%a+%d+', 'X')",
        ),
        (
            "inline_31_classes",
            "local s_short = ('a'):rep(10)\nlocal s_long = ('a'):rep(90)",
            "string.match(s, '%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a1')",
            "string.match(s, e .. '%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a%a1')",
        ),
    ];

    // Also prove constant `string.find` charges `string_plain_scan(pattern.len())` on >= 16-byte non-plain patterns
    // (68-byte single-set pattern `[a...a]+` vs 4-byte `[a]+`: identical match steps, differing only in scan + parse fuel).
    let pat68 = format!("[{}]+", "a".repeat(65));
    let long_pat_const_short = Program {
        name: "long_find_const_short".to_owned(),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "long_find_const_short.lua".to_owned(),
        text: format!(
            "local arg = {{ ... }}\nlocal e = arg[1] or ''\nlocal s = 'zzzzzaaa'\nlocal p1, p2 = e .. '[a]+', e .. '{pat68}'\nlocal a, b = string.find(s, '[a]+')\nprint(#p1, #p2, a, b)\n"
        )
        .into_bytes(),
    };
    let long_pat_const_long = Program {
        name: "long_find_const_long".to_owned(),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "long_find_const_long.lua".to_owned(),
        text: format!(
            "local arg = {{ ... }}\nlocal e = arg[1] or ''\nlocal s = 'zzzzzaaa'\nlocal p1, p2 = e .. '[a]+', e .. '{pat68}'\nlocal a, b = string.find(s, '{pat68}')\nprint(#p1, #p2, a, b)\n"
        )
        .into_bytes(),
    };
    let long_pat_rt_short = Program {
        name: "long_find_rt_short".to_owned(),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "long_find_rt_short.lua".to_owned(),
        text: format!(
            "local arg = {{ ... }}\nlocal e = arg[1] or ''\nlocal s = 'zzzzzaaa'\nlocal p1, p2 = e .. '[a]+', e .. '{pat68}'\nlocal a, b = string.find(s, p1)\nprint(#p1, #p2, a, b)\n"
        )
        .into_bytes(),
    };
    let long_pat_rt_long = Program {
        name: "long_find_rt_long".to_owned(),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "long_find_rt_long.lua".to_owned(),
        text: format!(
            "local arg = {{ ... }}\nlocal e = arg[1] or ''\nlocal s = 'zzzzzaaa'\nlocal p1, p2 = e .. '[a]+', e .. '{pat68}'\nlocal a, b = string.find(s, p2)\nprint(#p1, #p2, a, b)\n"
        )
        .into_bytes(),
    };

    let mut step_progs = Vec::new();
    for &(label, setup, const_call, rt_call) in step_cases {
        for (variant, call) in [("const", const_call), ("rt", rt_call)] {
            for (size, var) in [("short", "s_short"), ("long", "s_long")] {
                let text = format!(
                    "local arg = {{ ... }}\nlocal e = arg[1] or ''\n{setup}\nlocal s = {var}\nlocal a, b = {call}\nprint(#s_short, #s_long, type(a) == 'string' and #a or tostring(a), tostring(b))\n"
                );
                step_progs.push(Program {
                    name: format!("step_{label}_{variant}_{size}"),
                    folder: env!("CARGO_MANIFEST_DIR").into(),
                    chunk: format!("step_{label}_{variant}_{size}.lua"),
                    text: text.into_bytes(),
                });
            }
        }
    }
    let long_find_base = step_progs.len();
    step_progs.extend([
        long_pat_const_short,
        long_pat_const_long,
        long_pat_rt_short,
        long_pat_rt_long,
    ]);

    let step_batch = Batch::build("pattern_step_parity", &step_progs, &options);
    for (idx, &(label, _, _, _)) in step_cases.iter().enumerate() {
        let base = idx * 4;
        let p_const_short = &step_progs[base];
        let p_const_long = &step_progs[base + 1];
        let p_rt_short = &step_progs[base + 2];
        let p_rt_long = &step_progs[base + 3];

        let (i_cs, f_i_cs) = p_const_short.interpret_counting();
        let (i_cl, f_i_cl) = p_const_long.interpret_counting();
        let (a_cs, f_a_cs) = step_batch.run_counting(p_const_short, PLAIN);
        let (a_cl, f_a_cl) = step_batch.run_counting(p_const_long, PLAIN);
        let (a_rs, f_a_rs) = step_batch.run_counting(p_rt_short, PLAIN);
        let (a_rl, f_a_rl) = step_batch.run_counting(p_rt_long, PLAIN);

        assert_eq!(a_cs.printed, i_cs.printed, "{label} short output");
        assert_eq!(a_cl.printed, i_cl.printed, "{label} long output");
        assert_eq!(a_rs.printed, i_cs.printed, "{label} rt short output");
        assert_eq!(a_rl.printed, i_cl.printed, "{label} rt long output");

        let d_interp = f_i_cl - f_i_cs;
        let d_aot_const = f_a_cl - f_a_cs;
        let d_aot_rt = f_a_rl - f_a_rs;
        assert!(d_interp > 0, "{label}: expected nonzero step delta");
        assert_eq!(
            d_aot_const, d_interp,
            "{label}: AOT constant step delta ({d_aot_const}) != interpreter ({d_interp})"
        );
        assert_eq!(
            d_aot_rt, d_interp,
            "{label}: AOT runtime step delta ({d_aot_rt}) != interpreter ({d_interp})"
        );
    }

    let p_lcs = &step_progs[long_find_base];
    let p_lcl = &step_progs[long_find_base + 1];
    let p_lrs = &step_progs[long_find_base + 2];
    let p_lrl = &step_progs[long_find_base + 3];
    let (i_lcs, f_i_lcs) = p_lcs.interpret_counting();
    let (i_lcl, f_i_lcl) = p_lcl.interpret_counting();
    let (a_lcs, f_a_lcs) = step_batch.run_counting(p_lcs, PLAIN);
    let (a_lcl, f_a_lcl) = step_batch.run_counting(p_lcl, PLAIN);
    let (a_lrs, f_a_lrs) = step_batch.run_counting(p_lrs, PLAIN);
    let (a_lrl, f_a_lrl) = step_batch.run_counting(p_lrl, PLAIN);
    assert_eq!(a_lcs.printed, i_lcs.printed);
    assert_eq!(a_lcl.printed, i_lcl.printed);
    assert_eq!(a_lrs.printed, i_lcs.printed);
    assert_eq!(a_lrl.printed, i_lcl.printed);
    // 68-byte `[a...a]+` pays plain_scan(68)=4 + parse_fuel(68)=8 = 12 more fuel than 4-byte `[a]+`.
    let d_long_interp = f_i_lcl - f_i_lcs;
    let d_long_const = f_a_lcl - f_a_lcs;
    let d_long_rt = f_a_lrl - f_a_lrs;
    assert_eq!(d_long_interp, 12);
    assert_eq!(
        d_long_const, d_long_interp,
        "constant string.find on 68-byte pattern delta ({d_long_const}) != interpreter ({d_long_interp})"
    );
    assert_eq!(
        d_long_rt, d_long_interp,
        "runtime string.find on 68-byte pattern delta ({d_long_rt}) != interpreter ({d_long_interp})"
    );
}

/// Constant patterns compiled by AOT must enforce the exact same `pattern_depth` recursion limit as the interpreter
/// across `find`, `match`, `gsub`, and `gmatch`, both with and without fuel counting.
#[test]
fn constant_patterns_enforce_the_same_recursion_limit_as_the_interpreter() {
    let deep_pattern = format!("{}b", "a?".repeat(250));
    let text = format!(
        r#"
local s = ('a'):rep(250)
local function check(tag, f)
    local ok, err = pcall(f)
    assert(not ok, tag .. ': expected error')
    err = tostring(err):gsub('^[^:]*:%d+: ', '')
    print(tag, err)
end
check('find',   function() return string.find(s, '{deep_pattern}') end)
check('match',  function() return string.match(s, '{deep_pattern}') end)
check('gsub',   function() return string.gsub(s, '{deep_pattern}', 'x') end)
check('gmatch', function() for _ in string.gmatch(s, '{deep_pattern}') do end end)
"#
    );
    let program = Program {
        name: "pattern_depth_const".to_owned(),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "pattern_depth_const.lua".to_owned(),
        text: text.into_bytes(),
    };
    let expected = program.interpret();
    assert_eq!(expected.error, None);
    let expected_str = String::from_utf8_lossy(&expected.printed);
    assert_eq!(
        expected_str,
        "find\tpattern too complex\nmatch\tpattern too complex\ngsub\tpattern too complex\ngmatch\tpattern too complex\n"
    );

    for (name, fuel) in [
        ("pattern_depth_nofuel", false),
        ("pattern_depth_fuel", true),
    ] {
        let options = Options {
            fuel,
            ..Options::default()
        };
        let batch = Batch::build(name, std::slice::from_ref(&program), &options);
        let ended = batch.run(&program, PLAIN);
        assert_eq!(ended.error, None, "{name}: unexpected fatal error");
        assert_eq!(
            String::from_utf8_lossy(&ended.printed),
            expected_str,
            "{name}: output mismatch"
        );
    }
}

fn check_all_modes(tag: &str, programs: &[Program]) {
    let modes = [
        (
            "plain",
            Options {
                closed: true,
                ..Options::default()
            },
            false,
        ),
        (
            "fuel",
            Options {
                fuel: true,
                closed: true,
                ..Options::default()
            },
            true,
        ),
        (
            "open",
            Options {
                open: true,
                ..Options::default()
            },
            false,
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
            } else {
                let got_end = batch.run(program, PLAIN);
                assert_eq!(
                    want_end.difference(&got_end),
                    None,
                    "{tag}/{mode}/{}: output mismatch",
                    program.name
                );
            }
        }
    }
}

/// Regression tests for balanced (`%b..`), frontier (`%f[...]`), and capture counting across `string.match`,
/// `string.find`, `string.gsub` (with function callbacks), and `string.gmatch` on both constant and runtime strings
/// in plain, fuel, and open modes.
#[test]
fn balanced_and_frontier_pattern_captures_match_all_modes() {
    let cases: &[(&str, &str)] = &[
        ("b_brackets", "%b[]"),
        ("b_parens", "%b()"),
        ("two_balanced", "(%b[])(%b())"),
        ("balanced_then_cap", "%b()(%a+)"),
        ("bracket_then_cap", "%b[](%w+)"),
        ("nested_balanced_caps", "((%b[])(%b()))"),
        ("balanced_with_pos", "(%b[])()(%b())()"),
        ("frontier_word", "%f[%a](%a+)"),
        ("frontier_bracket_pair", "%f[[]%b[](%b())"),
        ("frontier_close_bracket", "%f[]](%a+)"),
        ("reverse_brackets", "%b][(%a+)"),
        ("same_paren_open", "%b(((%a+)"),
        ("percent_balanced", "%b%%(%w+)"),
        ("caret_dollar_balanced", "%b^$(%w+)"),
    ];

    let mut text = String::from(
        r#"
local raw_subjects = {
    "see [docs](http://x/y) and [api](http://z)",
    "(head)tail [mid]body (a(b)c)end",
    "prefix ]inner[word ((dup(ok))) %tag%val ^top$bot",
    "alpha [one](two) beta [three](four) ]post",
}
local dyn_subjects = {}
for i = 1, #raw_subjects do dyn_subjects[i] = raw_subjects[i] end

local function fmt_caps(a, b, c, d)
    return table.concat({
        tostring(a), tostring(a == nil), type(a),
        tostring(b), tostring(b == nil), type(b),
        tostring(c), tostring(c == nil), type(c),
        tostring(d), tostring(d == nil), type(d),
    }, ",")
end

local function check_const_and_dyn(tag, f_const, f_dyn)
    print("C", tag, f_const())
    for i = 1, #dyn_subjects do
        print("D", tag, i, f_dyn(dyn_subjects[i]))
    end
end
"#,
    );

    for &(label, pat) in cases {
        let escaped = pat.replace('\\', "\\\\").replace('\'', "\\'");
        text.push_str(&format!(
            r##"
check_const_and_dyn(
    "{label}_match",
    function()
        local a, b, c, d = ("see [docs](http://x/y) (head)tail [mid]body ]inner[word %tag%val ^top$bot"):match('{escaped}')
        return fmt_caps(a, b, c, d)
    end,
    function(s)
        local a, b, c, d = s:match('{escaped}')
        return fmt_caps(a, b, c, d)
    end
)
check_const_and_dyn(
    "{label}_find",
    function()
        local s1, e1, a, b, c = string.find("see [docs](http://x/y) (head)tail [mid]body ]inner[word %tag%val ^top$bot", '{escaped}')
        return tostring(s1) .. ":" .. tostring(e1) .. ":" .. fmt_caps(a, b, c, nil)
    end,
    function(s)
        local s1, e1, a, b, c = string.find(s, '{escaped}')
        return tostring(s1) .. ":" .. tostring(e1) .. ":" .. fmt_caps(a, b, c, nil)
    end
)
check_const_and_dyn(
    "{label}_gsub",
    function()
        local out, n = string.gsub("see [docs](http://x/y) (head)tail [mid]body ]inner[word %tag%val ^top$bot", '{escaped}', function(a, b, c, d)
            return "<" .. fmt_caps(a, b, c, d) .. ">"
        end)
        return out .. "#" .. tostring(n)
    end,
    function(s)
        local out, n = string.gsub(s, '{escaped}', function(a, b, c, d)
            return "<" .. fmt_caps(a, b, c, d) .. ">"
        end)
        return out .. "#" .. tostring(n)
    end
)
check_const_and_dyn(
    "{label}_gmatch",
    function()
        local parts = {{}}
        for a, b, c, d in string.gmatch("see [docs](http://x/y) (head)tail [mid]body ]inner[word %tag%val ^top$bot", '{escaped}') do
            parts[#parts + 1] = fmt_caps(a, b, c, d)
        end
        return table.concat(parts, ";")
    end,
    function(s)
        local parts = {{}}
        for a, b, c, d in string.gmatch(s, '{escaped}') do
            parts[#parts + 1] = fmt_caps(a, b, c, d)
        end
        return table.concat(parts, ";")
    end
)
"##
        ));
    }

    // Dynamic plain-flag `string.find` must not discard captures when the 4th argument may be false at runtime.
    text.push_str(
        r#"
local flags = { false, true }
local pat_dyn = string.rep("(%a)", 1) .. "(%b[])(%b())"
for i = 1, #flags do
    local f = flags[i]
    local a, b, c, d, e = string.find("x[docs](url)", pat_dyn, 1, f)
    print("plain_flag", i, a, b, c, d, e, e == nil)
end
"#,
    );

    let program = Program {
        name: "balanced_frontier_captures".to_owned(),
        folder: env!("CARGO_MANIFEST_DIR").into(),
        chunk: "balanced_frontier_captures.lua".to_owned(),
        text: text.into_bytes(),
    };
    check_all_modes("balanced_frontier_captures", &[program]);
}

/// Deterministic differential pattern generator focused on `%b`, `%f`, sets with brackets/escapes, position captures,
/// and nested captures across `match`, `find`, `gsub` callbacks, and `gmatch` in plain, fuel, and open modes.
#[test]
fn generated_balanced_frontier_capture_patterns_match_interpreter_across_modes() {
    const DIFF_SUBJECTS: &str = r#"{
        "see [docs](http://x/y)",
        "(a(b)c)[d[e]f]{g}<h>",
        "]rev[word ((open)) %p%q ^c$d",
        "foo [1](2) bar (3)[4] baz",
        "[][()]()a1b2",
        ""
    }"#;
    const ATOMS: &[&str] = &[
        "%b[]", "%b()", "%b{}", "%b<>", "%b][", "%b((", "%b))", "%b%%", "%b^$", "%bab", "%f[%a]",
        "%f[^%w]", "%f[[]", "%f[]]", "%f[(]", "%a+", "%w+", "%d+", ".", "[ab]", "[]]", "[^]a]",
        "[()]",
    ];

    let mut programs = Vec::new();
    for seed in Dice::seeds(6) {
        let mut dice = Dice::new(seed);
        let mut text = format!(
            "local raw = {DIFF_SUBJECTS}\n\
             local subjects = {{}}\n\
             for i = 1, #raw do subjects[i] = raw[i] end\n\
             local function sig(a, b, c, d)\n\
               return tostring(a) .. '/' .. tostring(a == nil) .. '/' .. type(a) .. '|'\n\
                   .. tostring(b) .. '/' .. tostring(b == nil) .. '/' .. type(b) .. '|'\n\
                   .. tostring(c) .. '/' .. tostring(c == nil) .. '/' .. type(c) .. '|'\n\
                   .. tostring(d) .. '/' .. tostring(d == nil) .. '/' .. type(d)\n\
             end\n\
             local function run(tag, f)\n\
               for i = 1, #subjects do print(tag, i, pcall(f, subjects[i])) end\n\
             end\n"
        );

        for idx in 0..32 {
            let mut pat = String::new();
            let parts = 1 + dice.roll(4);
            let mut open_caps = 0usize;
            for _ in 0..parts {
                match dice.roll(10) {
                    0..=3 => {
                        pat.push('(');
                        pat.push_str(dice.pick(ATOMS));
                        if dice.roll(3) == 0 {
                            pat.push_str(dice.pick(ATOMS));
                        }
                        pat.push(')');
                        open_caps += 1;
                    }
                    4 => {
                        pat.push_str("()");
                        open_caps += 1;
                    }
                    5 if open_caps < 4 => {
                        pat.push('(');
                        pat.push_str(dice.pick(ATOMS));
                        pat.push('(');
                        pat.push_str(dice.pick(ATOMS));
                        pat.push_str("))");
                        open_caps += 2;
                    }
                    _ => pat.push_str(dice.pick(ATOMS)),
                }
            }
            let escaped = pat.replace('\\', "\\\\").replace('\'', "\\'");
            let body = match idx % 4 {
                0 => format!("local a, b, c, d = s:match('{escaped}') return sig(a, b, c, d)"),
                1 => format!(
                    "local i, j, a, b, c = string.find(s, '{escaped}') return tostring(i) .. ':' .. tostring(j) .. ':' .. sig(a, b, c, nil)"
                ),
                2 => format!(
                    "local out, n = string.gsub(s, '{escaped}', function(a, b, c, d) return '[' .. sig(a, b, c, d) .. ']' end) return out .. '#' .. tostring(n)"
                ),
                _ => format!(
                    "local acc = {{}} for a, b, c, d in string.gmatch(s, '{escaped}') do acc[#acc + 1] = sig(a, b, c, d) end return table.concat(acc, ';')"
                ),
            };
            text.push_str(&format!("run('p{idx}', function(s) {body} end)\n"));
        }

        programs.push(Program {
            name: format!("diff_bal_pat_{seed}"),
            folder: env!("CARGO_MANIFEST_DIR").into(),
            chunk: format!("diff_bal_pat_{seed}.lua"),
            text: text.into_bytes(),
        });
    }

    check_all_modes("diff_bal_patterns", &programs);
}
