//! What `Lua::new` does with limits: it refuses those that cannot hold an interpreter, with an error that names the
//! field, and accepts every other value (a script meets it as its own bound).

use luagee::{Error, GcStress, Keys, Limit, Limits, LimitsError, Lua};

const KEYS: Keys = Keys {
    hash: [1, 2],
    random: 3,
};

/// Message-building code that touches the library, strings and tables.
const SMALL_SCRIPT: &[u8] = b"local t = {} for i = 1, 10 do t[i] = tostring(i) end \
    local ok, message = pcall(function() local x = nil; return x.y end) \
    return #table.concat(t) + #message";

#[test]
fn a_memory_below_the_minimum_is_refused_naming_the_field() {
    let refused = Lua::new(Limits::DEFAULT.with_memory(0), KEYS).err();
    assert_eq!(
        refused,
        Some(Error::InvalidLimits(LimitsError::Memory {
            given: 0,
            minimum: Limits::MIN_MEMORY
        }))
    );
    assert_eq!(
        refused.expect("an error").to_string(),
        "invalid limits: memory is 0 bytes, but an interpreter needs at least 65536"
    );
}

#[test]
fn a_string_length_below_the_minimum_is_refused_naming_the_field() {
    let refused = Lua::new(Limits::DEFAULT.with_string_length(0), KEYS).err();
    assert_eq!(
        refused.expect("an error").to_string(),
        "invalid limits: string_length is 0 bytes, but an interpreter needs at least 16"
    );
}

#[test]
fn one_byte_less_than_each_minimum_is_refused_and_the_minimum_itself_runs_a_script() {
    let refused = Lua::new(Limits::DEFAULT.with_memory(Limits::MIN_MEMORY - 1), KEYS);
    assert!(matches!(
        refused,
        Err(Error::InvalidLimits(LimitsError::Memory { .. }))
    ));
    let refused = Lua::new(
        Limits::DEFAULT.with_string_length(Limits::MIN_STRING_LENGTH - 1),
        KEYS,
    );
    assert!(matches!(
        refused,
        Err(Error::InvalidLimits(LimitsError::StringLength { .. }))
    ));
    let smallest = Limits::DEFAULT
        .with_memory(Limits::MIN_MEMORY)
        .with_string_length(Limits::MIN_STRING_LENGTH);
    let mut lua = Lua::new(smallest, KEYS).expect("the smallest limits make an interpreter");
    // The least memory leaves a script little room, but the interpreter is whole.
    assert_eq!(
        lua.exec("tiny", b"return 1"),
        Ok(vec![luagee::Value::Number(1.0)])
    );
    // Its own error, whose message is longer than the string bound, is still raised.
    assert!(matches!(
        lua.exec("failing", b"local x x.y = 1"),
        Err(Error::Runtime { .. })
    ));
    assert!(lua.memory() > 0);
}

#[test]
fn validate_agrees_with_construction() {
    assert_eq!(Limits::DEFAULT.validate(), Ok(()));
    assert!(Limits::DEFAULT.with_memory(1).validate().is_err());
    assert!(Limits::DEFAULT.with_string_length(1).validate().is_err());
}

#[test]
fn every_other_zero_is_accepted_and_the_script_meets_its_own_bound() {
    let zeroed = [
        ("fuel_per_call", Limits::DEFAULT.with_fuel_per_call(0)),
        ("fuel_per_tick", Limits::DEFAULT.with_fuel_per_tick(0)),
        ("call_depth", Limits::DEFAULT.with_call_depth(0)),
        ("syntax_depth", Limits::DEFAULT.with_syntax_depth(0)),
        ("pattern_depth", Limits::DEFAULT.with_pattern_depth(0)),
        (
            "function_upvalues",
            Limits::DEFAULT.with_function_upvalues(0),
        ),
        ("module_size", Limits::DEFAULT.with_module_size(0)),
        ("scripts_size", Limits::DEFAULT.with_scripts_size(0)),
        ("module_count", Limits::DEFAULT.with_module_count(0)),
    ];
    for (field, limits) in zeroed {
        let mut lua = Lua::new(limits, KEYS)
            .unwrap_or_else(|error| panic!("{field} of 0 is a bound, not an error: {error}"));
        // Whatever the script does, the host gets an Error, not a panic.
        let _ = lua.exec("zero", SMALL_SCRIPT);
    }
    let mut lua = Lua::new(Limits::DEFAULT.with_fuel_per_call(0), KEYS).expect("an interpreter");
    assert_eq!(
        lua.exec("none", b"return 1"),
        Err(Error::Limit(Limit::FuelPerCall))
    );
}

#[test]
fn the_largest_values_are_accepted_and_run() {
    let largest = Limits::DEFAULT
        .with_fuel_per_call(u64::MAX)
        .with_fuel_per_tick(u64::MAX)
        .with_memory(usize::MAX)
        .with_string_length(usize::MAX)
        .with_call_depth(u32::MAX)
        .with_module_size(usize::MAX)
        .with_scripts_size(usize::MAX)
        .with_module_count(u32::MAX);
    let mut lua = Lua::new(largest, KEYS).expect("an interpreter");
    lua.exec("largest", SMALL_SCRIPT).expect("runs");
}

#[test]
fn plain_string_find_charges_scratch_against_vm_memory_cap() {
    let limits = Limits::DEFAULT.with_memory(262_144);
    let mut lua = Lua::new(limits, KEYS).expect("lua");
    let mut haystack = vec![b'x'];
    haystack.extend(std::iter::repeat_n(b'a', 70_000));
    let needle = vec![b'a'; 70_000];
    let h = lua.string(&haystack).expect("pin haystack");
    let n = lua.string(&needle).expect("pin needle");
    lua.set_global("h", h).expect("set h");
    lua.set_global("n", n).expect("set n");

    let err = lua
        .exec("big_find", b"return string.find(h, n, 1, true)")
        .expect_err("70 KB needle scratch must exceed 256 KiB VM memory ceiling");
    assert_eq!(err, Error::Limit(Limit::Memory));

    let ok = lua
        .exec(
            "small_find",
            b"return string.find('hello world', 'world', 1, true)",
        )
        .expect("subsequent small plain search must succeed");
    assert_eq!(
        ok,
        vec![luagee::Value::Number(7.0), luagee::Value::Number(11.0)]
    );
}

#[test]
fn pcall_and_xpcall_catch_stack_overflow_in_ordinary_and_tail_position() {
    let limits = Limits::DEFAULT.with_call_depth(1);
    let mut lua = Lua::new(limits, KEYS).expect("lua");
    let cases = [
        (
            "ordinary_pcall",
            &b"local ok, err = pcall(function() end); return ok, err"[..],
            "stack overflow",
        ),
        (
            "tail_pcall",
            &b"return pcall(function() end)"[..],
            "stack overflow",
        ),
        (
            "ordinary_xpcall_native",
            &b"local ok, err = xpcall(function() end, tostring); return ok, err"[..],
            "stack overflow",
        ),
        (
            "tail_xpcall_native",
            &b"return xpcall(function() end, tostring)"[..],
            "stack overflow",
        ),
        (
            "ordinary_xpcall_lua_handler",
            &b"local ok, err = xpcall(function() end, function(e) return e end); return ok, err"[..],
            "error in error handling",
        ),
    ];
    for (name, script, expected) in cases {
        let out = lua
            .exec(name, script)
            .unwrap_or_else(|e| panic!("{name}: expected protected failure, got {e:?}"));
        assert_eq!(out.len(), 2, "{name}: expected (false, message)");
        assert_eq!(out[0], luagee::Value::Boolean(false), "{name}");
        assert_eq!(
            lua.bytes(out[1]).expect("msg bytes"),
            expected.as_bytes(),
            "{name}"
        );
    }
    // Non-catchable fuel limit must still escape pcall uncaught.
    let mut fuel_lua = Lua::new(Limits::DEFAULT.with_fuel_per_call(20), KEYS).expect("lua");
    let err = fuel_lua
        .exec(
            "fuel_pcall",
            b"return pcall(function() while true do end end)",
        )
        .expect_err("fuel limit must escape pcall");
    assert_eq!(err, Error::Limit(Limit::FuelPerCall));
}

#[test]
fn string_literal_length_limit_accepts_exact_bound_and_rejects_one_more() {
    let limits = Limits::DEFAULT.with_string_length(Limits::MIN_STRING_LENGTH);
    let mut lua = Lua::new(limits, KEYS).expect("lua");
    let exact = b"0123456789abcdef";
    assert_eq!(exact.len(), Limits::MIN_STRING_LENGTH);

    for (name, script) in [
        ("short_exact", &b"return \"0123456789abcdef\""[..]),
        ("long_exact", &b"return [[0123456789abcdef]]"[..]),
    ] {
        let out = lua.exec(name, script).expect(name);
        assert_eq!(out.len(), 1, "{name}");
        assert_eq!(lua.bytes(out[0]).expect(name), exact, "{name}");
    }

    for (name, script) in [
        ("short_over", &b"return \"0123456789abcdefg\""[..]),
        ("unicode_over", &b"return \"0123456789abcde\\u{10000}\""[..]),
        ("long_over", &b"return [[0123456789abcdefg]]"[..]),
    ] {
        let err = lua.exec(name, script).expect_err(name);
        assert!(
            matches!(err, Error::Syntax { ref message, .. } if message.contains("string too long")),
            "{name}: expected string too long, got {err:?}"
        );
    }
}

#[test]
fn identifier_length_limit_counts_bytes_before_interning() {
    let mut lua = Lua::new(Limits::DEFAULT.with_string_length(64), KEYS).expect("lua");
    let source = |name: &str| format!("local t = {{ {name} = 1 }}; local k = next(t); return #k");
    assert_eq!(
        lua.exec("identifier", source(&"é".repeat(32)).as_bytes()),
        Ok(vec![luagee::Value::Number(64.0)])
    );
    for name in [format!("{}a", "é".repeat(32)), "a".repeat(50_000)] {
        assert!(
            matches!(
                lua.exec("identifier", source(&name).as_bytes()),
                Err(Error::Syntax { line: 1, message, .. }) if message == "identifier:1: string too long"
            ),
            "{}-byte identifier must use the string literal diagnostic",
            name.len()
        );
    }
}

#[test]
fn flat_field_chain_reuses_registers() {
    let mut lua = Lua::new(Limits::DEFAULT, KEYS).expect("lua");
    let fields = ".a".repeat(255);
    let source = format!("local t = {{}}; t.a = t; t{fields}.n = 42; return t{fields}.n");
    assert_eq!(
        lua.exec("flat_fields", source.as_bytes()),
        Ok(vec![luagee::Value::Number(42.0)])
    );
}

#[test]
fn flat_call_chain_uses_only_the_last_calls_multiple_results() {
    let mut lua = Lua::new(Limits::DEFAULT, KEYS).expect("lua");
    let calls = "()".repeat(405);
    let source = format!("local function f() return f, 42 end; return f{calls}");
    assert!(matches!(
        lua.exec("flat_calls", source.as_bytes()).as_deref(),
        Ok([luagee::Value::Function(_), luagee::Value::Number(42.0)])
    ));
}

#[test]
fn shebang_ends_at_a_lua_newline_and_counts_one_line() {
    let mut lua = Lua::new(Limits::DEFAULT, KEYS).expect("lua");
    for newline in ["\r", "\n", "\r\n", "\n\r"] {
        let source = format!("#!/usr/bin/luajit{newline}return 42");
        assert_eq!(
            lua.exec("shebang", source.as_bytes()),
            Ok(vec![luagee::Value::Number(42.0)])
        );
        let source = format!("#!/usr/bin/luajit{newline}return )");
        assert!(matches!(
            lua.load("shebang", source.as_bytes()),
            Err(Error::Syntax { line: 2, .. })
        ));
    }
}

#[test]
fn leading_utf8_bom_is_skipped_before_code_or_shebang() {
    let mut lua = Lua::new(Limits::DEFAULT, KEYS).expect("lua");
    for source in [
        &b"\xef\xbb\xbfreturn 42"[..],
        &b"\xef\xbb\xbf#!/usr/bin/luajit\rreturn 42"[..],
    ] {
        assert_eq!(
            lua.exec("bom", source),
            Ok(vec![luagee::Value::Number(42.0)])
        );
    }
}

#[test]
fn unicode_escape_rejects_codepoints_beyond_unicode() {
    let mut lua = Lua::new(Limits::DEFAULT, KEYS).expect("lua");
    let value = lua.exec("unicode", br#"return "\u{10ffff}""#).unwrap()[0];
    assert_eq!(lua.bytes(value), Some(&b"\xf4\x8f\xbf\xbf"[..]));
    assert!(matches!(
        lua.load("unicode", br#"return "\u{110000}""#),
        Err(Error::Syntax { line: 1, .. })
    ));
}

#[test]
fn hex_exponents_keep_the_luajit_scanner_bound() {
    let mut lua = Lua::new(Limits::DEFAULT, KEYS).expect("lua");
    let source = format!("return 0x0.{}1p1048572", "0".repeat(262_142));
    assert_eq!(
        lua.exec("hex_fraction", source.as_bytes()),
        Ok(vec![luagee::Value::Number(1.0)])
    );
    let source = format!("return 0x0.{}1p1200004", "0".repeat(300_000));
    assert!(matches!(
        lua.load("hex_fraction", source.as_bytes()),
        Err(Error::Syntax { line: 1, message, .. }) if message.contains("malformed number")
    ));
}

#[test]
fn parser_memory_budget_charges_each_ast_node_even_without_names() {
    let mut lua = Lua::new(Limits::DEFAULT.with_memory(96_000), KEYS).expect("lua");
    let mut source = String::from("return 1");
    for _ in 0..800 {
        source.push_str("+1");
    }
    let err = lua
        .load("many_nodes", source.as_bytes())
        .expect_err("800 binary nodes must exceed parser AST memory budget");
    assert_eq!(err, Error::Limit(Limit::Memory));
}

#[test]
fn parser_syntax_depth_accepts_exact_bound_and_reports_overflow_line() {
    let mut lua = Lua::new(Limits::DEFAULT.with_syntax_depth(3), KEYS).expect("lua");
    assert_eq!(
        lua.exec("exact_depth", b"\n\nreturn (1)"),
        Ok(vec![luagee::Value::Number(1.0)])
    );
    let err = lua
        .load("over_depth", b"\n\nreturn ((1))")
        .expect_err("depth 4 must exceed syntax_depth(3)");
    assert!(
        matches!(err, Error::Syntax { line: 3, ref message, .. } if message.contains("chunk has too many syntax levels")),
        "expected syntax depth error on line 3, got {err:?}"
    );

    let mut zero = Lua::new(Limits::DEFAULT.with_syntax_depth(0), KEYS).expect("lua");
    let err = zero
        .load("zero_depth", b"return 1")
        .expect_err("syntax_depth(0) must reject every chunk");
    assert!(
        matches!(err, Error::Syntax { line: 1, ref message, .. } if message.contains("chunk has too many syntax levels")),
        "expected syntax depth error on line 1, got {err:?}"
    );
}

#[test]
fn proto_memory_charges_upvalue_captures_and_names_and_rk_encodes_high_constants() {
    let mut decls = Vec::new();
    for i in 1..=10 {
        decls.push(format!("upvalue_name_{i:03}"));
    }
    let locals = decls.join(", ");
    let without_captures =
        format!("local {locals}; return function() return 1, 1, 1, 1, 1, 1, 1, 1, 1, 1 end");
    let with_captures = format!("local {locals}; return function() return {locals} end");

    let measure = |source: &str| {
        let mut lua = Lua::new(Limits::DEFAULT, KEYS).expect("lua");
        let before = lua.memory();
        lua.load("proto_mem", source.as_bytes()).expect("load");
        lua.memory() - before
    };
    let base_delta = measure(&without_captures);
    let captured_delta = measure(&with_captures);
    // Difference: +10 outer NewCell ops (10 * 8) - 1 inner constant (16)
    // + 10 captures (10 * 2) + 10 upvalue names of 16 bytes each (10 * (16 + 16)) = 404 bytes.
    assert_eq!(captured_delta - base_delta, 404);

    // Constant index 256 (257th constant) fits in Rk without allocating a scratch register at register 250.
    let mut source = String::from(
        "local function sink(...) return select(246, ...) end\nlocal x = 1\nlocal _ = 2",
    );
    for n in 3..=256 {
        source.push_str(&format!(" + {n}"));
    }
    source.push_str("\nreturn sink(");
    for _ in 0..245 {
        source.push_str("1, ");
    }
    source.push_str("x + 257)\n");
    let mut lua = Lua::new(Limits::DEFAULT, KEYS).expect("lua");
    assert_eq!(
        lua.exec("rk_high_constant", source.as_bytes()),
        Ok(vec![luagee::Value::Number(258.0)])
    );
}

#[test]
fn flat_suffixes_do_not_count_as_syntax_nesting() {
    let mut lua = Lua::new(Limits::DEFAULT.with_syntax_depth(3), KEYS).expect("lua");
    let source = format!("return a{}", ".b".repeat(255));
    lua.load("compiler_depth", source.as_bytes())
        .expect("flat field reads fit in shallow syntax");
}

#[test]
fn mixed_suffix_chain_preserves_receivers_and_argument_order() {
    let mut lua = Lua::new(Limits::DEFAULT, KEYS).expect("lua");
    let suffixes = ":step(3)[key()]".repeat(210);
    let source = format!(
        r#"
        local t, calls, keys = {{}}, 0, 0
        t.a = t
        function t:step(n)
            assert(self == t and calls == keys and n == 3)
            calls = calls + 1
            return self, "unused"
        end
        local function key()
            assert(calls == keys + 1)
            keys = keys + 1
            return "a"
        end
        return t{suffixes} == t, calls, keys
    "#
    );
    use luagee::Value;
    assert_eq!(
        lua.exec("mixed_suffixes", source.as_bytes()),
        Ok(vec![
            Value::Boolean(true),
            Value::Number(210.0),
            Value::Number(210.0)
        ])
    );
}

#[test]
fn compiler_register_and_expr_list_bounds_enforced_precisely() {
    let mut lua = Lua::new(Limits::DEFAULT, KEYS).expect("lua");

    // Exact 250-register call (1 function register + 249 arguments) succeeds; 250 arguments fails.
    let make_call = |args: usize| {
        let mut src = String::from("return (function(...) return select('#', ...) end)(");
        for i in 0..args {
            if i > 0 {
                src.push_str(", ");
            }
            src.push('1');
        }
        src.push(')');
        src
    };
    assert_eq!(
        lua.exec("regs_exact", make_call(249).as_bytes()),
        Ok(vec![luagee::Value::Number(249.0)])
    );
    let err = lua
        .load("regs_over", make_call(250).as_bytes())
        .expect_err("251 registers must fail");
    assert!(
        matches!(err, Error::Syntax { ref message, .. } if message.contains("function or expression too complex")),
        "expected complexity error, got {err:?}"
    );

    // Multi-value expr_list at exact register ceiling (200 locals + 50 globals = 250) succeeds.
    let locals_200 = (1..=200)
        .map(|i| format!("l{i}"))
        .collect::<Vec<_>>()
        .join(",");
    let globals_50 = (1..=50)
        .map(|i| format!("g{i}"))
        .collect::<Vec<_>>()
        .join(",");
    let exact_multi =
        format!("local {locals_200}; {globals_50} = (function() return 7 end)(); return g1, g50");
    assert_eq!(
        lua.exec("expr_list_exact_250", exact_multi.as_bytes()),
        Ok(vec![luagee::Value::Number(7.0), luagee::Value::Nil])
    );

    // Past 250 registers with wanted < 255 must report complexity before inspecting `...` outside vararg.
    let globals_51 = (1..=51)
        .map(|i| format!("g{i}"))
        .collect::<Vec<_>>()
        .join(",");
    let over_non_vararg = format!("local function f() local {locals_200}; {globals_51} = ... end");
    let err = lua
        .load("expr_list_over_before_vararg", over_non_vararg.as_bytes())
        .expect_err("251-register expr_list must fail complexity check first");
    assert!(
        matches!(err, Error::Syntax { ref message, .. } if message.contains("function or expression too complex")),
        "expected complexity error before vararg check, got {err:?}"
    );

    // Extra trailing `...` past `count` at register 250 must still allocate its discarded slot and fail.
    let locals_199 = (1..=199)
        .map(|i| format!("l{i}"))
        .collect::<Vec<_>>()
        .join(",");
    let targets_25 = (1..=25)
        .map(|i| format!("t[{i}]"))
        .collect::<Vec<_>>()
        .join(",");
    let values_25 = (1..=25)
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let extra_dots_at_250 =
        format!("local {locals_199}; local t = {{}}; {targets_25} = {values_25}, ...");
    let err = lua
        .load("expr_list_extra_dots", extra_dots_at_250.as_bytes())
        .expect_err("extra trailing vararg past 250 registers must fail");
    assert!(
        matches!(err, Error::Syntax { ref message, .. } if message.contains("function or expression too complex")),
        "expected complexity error for extra trailing vararg, got {err:?}"
    );
}

#[test]
fn compiler_constant_pool_and_inline_field_cache_memory_accounting() {
    let measure = |source: &[u8], intern: Option<&[u8]>| {
        let mut lua = Lua::new(Limits::DEFAULT, KEYS).expect("lua");
        if let Some(s) = intern {
            let _ = lua.string(s).expect("intern");
        }
        let before = lua.memory();
        lua.load("const_mem", source).expect("load");
        lua.memory() - before
    };

    // Constant index 0 (`t.a`) allocates a 16-byte FieldSite (key + 4-entry PIC) over `t[1]`.
    let index_num = measure(b"local t = {}; return t[1]", Some(b"a"));
    let index_field0 = measure(b"local t = {}; return t.a", Some(b"a"));
    assert_eq!(index_field0 - index_num, 16);

    // Repeated nil and boolean constants in RK position are deduplicated in the constant pool.
    let once = measure(
        b"local x; if x == nil and x == true and x == false then end",
        None,
    );
    let twice = measure(
        b"local x; if x == nil and x == nil and x == true and x == true and x == false and x == false then end",
        None,
    );
    // Three extra `Eq + Jump` pairs (3 * 2 * 8 = 48 bytes) and zero extra constants.
    assert_eq!(twice - once, 48);

    // `return nil, true, false` uses LoadNil/LoadBool with zero constant-pool slots (48 bytes less than 3 numbers).
    let lits = measure(b"return nil, true, false", None);
    let nums = measure(b"return 1, 2, 3", None);
    assert_eq!(nums - lits, 48);
}

#[test]
fn compiler_goto_propagation_and_control_flow_fuel_accounting() {
    // Propagating a 16-byte goto label across one block charges `1 + 16 / 8 = 3` compile fuel.
    let compile_fuel = |source: &[u8]| -> u64 {
        let mut lua = Lua::new(Limits::DEFAULT, KEYS).expect("lua");
        let runner = lua
            .load(
                "compile_runner",
                b"local s = ...; return assert(loadstring(s)) ~= nil",
            )
            .expect("load runner");
        let text = lua.string(source).expect("string");
        lua.begin_tick();
        let before = lua.tick_fuel_left();
        let out = lua.call(runner, &[text]).expect("run compile");
        assert_eq!(out, vec![luagee::Value::Boolean(true)]);
        before - lua.tick_fuel_left()
    };
    let same_block = b"do do goto aaaaaaaaaaaaaaaa ::aaaaaaaaaaaaaaaa:: end end";
    let cross_one = b"do do goto aaaaaaaaaaaaaaaa end ::aaaaaaaaaaaaaaaa:: end";
    assert_eq!(same_block.len(), cross_one.len());
    assert_eq!(compile_fuel(cross_one) - compile_fuel(same_block), 3);

    // Control-flow and condition compilation avoid redundant instructions at runtime.
    let run_fuel = |source: &[u8]| -> u64 {
        let mut lua = Lua::new(Limits::DEFAULT, KEYS).expect("lua");
        let func = lua.load("fuel_case", source).expect("load");
        lua.begin_tick();
        let before = lua.tick_fuel_left();
        lua.call(func, &[]).expect("call");
        before - lua.tick_fuel_left()
    };
    let empty = run_fuel(b"");
    assert_eq!(run_fuel(b"if true then end"), empty);
    assert_eq!(run_fuel(b"if false then return 1 end"), empty + 1);
    assert_eq!(
        run_fuel(b"local x = false; if not x then end"),
        run_fuel(b"local x = true; if x then end")
    );
    assert_eq!(
        run_fuel(b"local a, b = 1, 2; if (a < b) then end"),
        run_fuel(b"local a, b = 1, 2; if a < b then end")
    );
    assert_eq!(
        run_fuel(b"local a, b = true, true; if a and b then end"),
        run_fuel(b"local a, b = true, true; if a then if b then end end")
    );
    assert_eq!(
        run_fuel(b"for i = 2, 1 do end"),
        run_fuel(b"local a, b, c = 2, 1, 1") + 1
    );
}

#[test]
fn compiler_comparison_clears_both_temporary_operands_before_gc() {
    let limits = Limits::DEFAULT.with_memory(131_072);
    for (name, cond) in [
        ("lhs_temp", "w[1] ~= (1 + 2)"),
        ("rhs_temp", "(1 + 2) ~= w[1]"),
    ] {
        let mut lua = Lua::new(limits, KEYS).expect("lua");
        // Allocate inside a goto loop that never writes to the comparison's temporary registers
        // so GC can collect `w[1]` only if `Op::Eq` cleared its dead temporary operand.
        let script = format!(
            "local w = setmetatable({{ {{}} }}, {{ __mode = 'v' }})\n\
             local sink = 0\n\
             local n = 0\n\
             if {cond} then\n\
                 ::alloc::\n\
                 sink = {{}}\n\
                 n = n + 1\n\
                 if n < 2000 then\n\
                     goto alloc\n\
                 end\n\
             end\n\
             return w[1] == nil"
        );
        assert_eq!(
            lua.exec(name, script.as_bytes()),
            Ok(vec![luagee::Value::Boolean(true)]),
            "{name}: dead comparison temporary must not pin weak value"
        );
    }
}

#[test]
fn compiler_parallel_assignment_releases_the_saved_weak_key_after_the_stores() {
    let limits = Limits::DEFAULT.with_memory(131_072);
    for (name, setup, assign) in [
        (
            "single_key",
            "local key = {}",
            "weak[key], key = true, false",
        ),
        (
            "two_keys",
            "local k1, k2 = {}, {}",
            "weak[k1], weak[k2], k1, k2 = true, true, false, false",
        ),
    ] {
        for (stress, iterations) in [
            (GcStress::Off, 10_000),
            (GcStress::Incremental, 200),
            (GcStress::Full, 16),
        ] {
            let mut lua = Lua::new(limits, KEYS).expect("lua");
            lua.set_gc_stress(stress);
            // The allocation loop reuses the table temporary but leaves the saved key slots alone.
            let script = format!(
                "local weak = setmetatable({{}}, {{ __mode = 'k' }})\n\
                 {setup}\n\
                 local sink, n = false, 0\n\
                 {assign}\n\
                 ::allocate::\n\
                 sink = {{}}\n\
                 n = n + 1\n\
                 if n < {iterations} then goto allocate end\n\
                 return next(weak) == nil"
            );
            assert_eq!(
                lua.exec(name, script.as_bytes()),
                Ok(vec![luagee::Value::Boolean(true)]),
                "{name} under {stress:?}"
            );
        }
    }

    // Parallel assignment with a saved key at the exact 250-register ceiling succeeds; 251 fails.
    let mut lua = Lua::new(Limits::DEFAULT, KEYS).expect("lua");
    let locals_198 = (1..=198)
        .map(|i| format!("p{i}"))
        .collect::<Vec<_>>()
        .join(",");
    let places_24 = vec!["t[i]"; 24].join(",");
    let vals_24 = (1..=24)
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let lead = format!("local t, i = {{}}, 1; local {locals_198};");
    let assign = format!("{places_24}, i = {vals_24}, 1;");
    let exact_250 = format!("{lead} {} return t[1], i", assign.repeat(4));
    assert_eq!(
        lua.exec("assign_saved_key_exact_250", exact_250.as_bytes()),
        Ok(vec![luagee::Value::Number(1.0), luagee::Value::Number(1.0),])
    );
    let over_251 = format!("{lead} {places_24}, i, over_global = {vals_24}, 1, 1");
    let err = lua
        .load("assign_saved_key_over_251", over_251.as_bytes())
        .expect_err("251 registers with saved key must fail");
    assert!(
        matches!(err, Error::Syntax { ref message, .. } if message.contains("function or expression too complex")),
        "expected complexity error, got {err:?}"
    );
}

#[test]
fn transient_memory_accounted_in_load_reader_dofile_and_string_ops() {
    // 1. Nested `load(reader)` must account buffered reader bytes against `Limits::memory`.
    {
        let limits = Limits::DEFAULT
            .with_memory(256 << 10)
            .with_module_size(256 << 10)
            .with_scripts_size(64 << 20)
            .with_module_count(1_000)
            .with_fuel_per_call(50_000_000)
            .with_fuel_per_tick(50_000_000);
        let mut lua = Lua::new(limits, KEYS).expect("lua");
        let err = lua
            .exec(
                "nested_load_reader",
                b"
                local piece = '-- ' .. string.rep('x', 40000) .. '\\n'
                local function go(depth)
                    local count = 0
                    local f, e = load(function()
                        count = count + 1
                        if count <= 3 then return piece end
                        if count == 4 and depth < 12 then
                            go(depth + 1)
                        end
                        return nil
                    end)
                    return f, e
                end
                go(1)
                ",
            )
            .expect_err("nested load(reader) buffers must hit Limit::Memory");
        assert_eq!(err, Error::Limit(Limit::Memory));
    }

    // 2. `dofile` must charge its loaded source bytes during compilation and release them before execution.
    {
        struct CommentModuleLoader {
            source: Vec<u8>,
        }
        impl luagee::Loader for CommentModuleLoader {
            fn load(&mut self, name: &luagee::ModuleName) -> Option<Vec<u8>> {
                if name.file() == "big.lua" {
                    Some(self.source.clone())
                } else {
                    None
                }
            }
        }

        // 2a. Oversized comment-only source exceeds remaining room during compile -> Limit::Memory.
        let mut big_src = b"-- ".to_vec();
        big_src.resize(260 << 10, b'a');
        big_src.extend_from_slice(b"\nreturn 1\n");
        let limits = Limits::DEFAULT
            .with_memory(128 << 10)
            .with_module_size(512 << 10)
            .with_scripts_size(64 << 20)
            .with_fuel_per_call(50_000_000)
            .with_fuel_per_tick(50_000_000);
        let mut lua = Lua::new(limits, KEYS).expect("lua");
        lua.set_loader(CommentModuleLoader { source: big_src });
        let err = lua
            .exec("dofile_oom", b"return dofile('big')")
            .expect_err("dofile source must count against Limits::memory during compile");
        assert_eq!(err, Error::Limit(Limit::Memory));

        // 2b. Recursive `dofile` drops source before executing the chunk so memory does not stack across calls.
        let mut rec_src = b"depth = (depth or 0) + 1\nif depth < 8 then return dofile('big') end\nreturn depth\n-- ".to_vec();
        rec_src.resize(90 << 10, b'b');
        let limits = Limits::DEFAULT
            .with_memory(256 << 10)
            .with_module_size(256 << 10)
            .with_scripts_size(64 << 20)
            .with_fuel_per_call(50_000_000)
            .with_fuel_per_tick(50_000_000);
        let mut lua = Lua::new(limits, KEYS).expect("lua");
        lua.set_loader(CommentModuleLoader { source: rec_src });
        let out = lua
            .exec("dofile_recursive", b"return dofile('big')")
            .expect("recursive dofile must release source before calling chunk");
        assert_eq!(out, vec![luagee::Value::Number(8.0)]);
    }

    // 3. `string.{rep,upper,lower,reverse,char}` must reserve transient bytes against remaining room.
    for (name, script) in [
        (
            "rep",
            &b"local pad = string.rep('p', 120000); return string.rep('a', 90000)"[..],
        ),
        (
            "upper",
            &b"local s = string.rep('a', 110000); return string.upper(s)"[..],
        ),
        (
            "lower",
            &b"local s = string.rep('A', 110000); return string.lower(s)"[..],
        ),
        (
            "reverse",
            &b"local s = string.rep('ab', 55000); return string.reverse(s)"[..],
        ),
    ] {
        // Memory cap 256 KiB -> hard ceiling 320 KiB.
        // Baseline (~55 KiB) + input/pad (~110-120 KiB) = ~170 KiB used -> ~150 KiB remaining.
        // Allocating transient (90-110 KiB) + interning result (90-110 KiB) needs ~180-220 KiB > 150 KiB room.
        let limits = Limits::DEFAULT
            .with_memory(256 << 10)
            .with_fuel_per_call(50_000_000)
            .with_fuel_per_tick(50_000_000);
        let mut lua = Lua::new(limits, KEYS).expect("lua");
        let err = lua
            .exec(name, script)
            .expect_err(&format!("string.{name} must account transient buffer"));
        assert_eq!(err, Error::Limit(Limit::Memory), "string.{name}");
    }

    // 4. `string.char` must also reserve its transient buffer against remaining room.
    {
        let limits = Limits::DEFAULT
            .with_memory(64 << 10)
            .with_fuel_per_call(50_000_000)
            .with_fuel_per_tick(50_000_000);
        let mut lua = Lua::new(limits, KEYS).expect("lua");
        let err = lua
            .exec(
                "char_transient",
                b"
                local t = {}
                for i = 1, 7000 do t[i] = 65 end
                local pad = string.rep('z', 20000)
                return string.char(unpack(t))
                ",
            )
            .expect_err("string.char must account transient buffer");
        assert_eq!(err, Error::Limit(Limit::Memory));
    }
}

#[test]
fn chunk_names_enforce_string_length_limit() {
    let limits = Limits::DEFAULT.with_string_length(64);
    let mut lua = Lua::new(limits, KEYS).expect("lua");

    // Lua::load prepends '@', so 63 bytes fits (64 total) and 64+ bytes overflows string_length.
    let ok_name = "a".repeat(63);
    assert!(lua.load(&ok_name, b"return 1").is_ok());

    for bad_len in [64usize, 10_000] {
        let bad_name = "a".repeat(bad_len);
        let err = lua
            .load(&bad_name, b"return 1")
            .expect_err("oversized Lua::load chunk name must be rejected");
        assert!(
            matches!(&err, Error::Runtime { message, .. } if message.contains("string length overflow")),
            "len={bad_len}: got {err:?}"
        );
    }

    // Vm::load_chunk interns chunk_name directly, so 64 bytes fits and 65+ overflows.
    let ok_vm_name = "b".repeat(64);
    assert!(matches!(
        lua.vm().load_chunk(&ok_vm_name, b"return 1"),
        Ok(Ok(_))
    ));
    let bad_vm_name = "b".repeat(65);
    let vm_err = lua
        .vm()
        .load_chunk(&bad_vm_name, b"return 1")
        .expect_err("oversized Vm::load_chunk name must be rejected");
    assert!(
        matches!(vm_err, luagee::LuaError::Runtime(_)),
        "expected string length overflow, got {vm_err:?}"
    );
}

#[test]
fn memory_cap_is_monotonic_under_live_heap_and_churn() {
    let run_cap = |script: &[u8], cap: usize| -> Result<(), Error> {
        let limits = Limits::DEFAULT
            .with_memory(cap)
            .with_fuel_per_call(1_000_000_000)
            .with_fuel_per_tick(1_000_000_000);
        let mut lua = Lua::new(limits, KEYS).expect("valid limits");
        lua.exec("cap_monotonic", script).map(|_| ())
    };

    // Dense cap-sweep check across the tested table and string churn workloads.
    let sweep_workloads: &[(&str, &str, usize, usize)] = &[
        (
            "20k_live_tables_overwrite_first",
            "local live = {}\n\
             for i = 1, 20000 do live[i] = {} end\n\
             for i = 1, 100000 do live[1] = {} end\n\
             return #live",
            1 << 20,
            16 << 20,
        ),
        (
            "20k_live_tables_overwrite_rotating",
            "local live = {}\n\
             for i = 1, 20000 do live[i] = {} end\n\
             for i = 1, 100000 do live[(i % 8) + 1] = {} end\n\
             return #live",
            1 << 20,
            16 << 20,
        ),
        (
            "20k_live_strings_overwrite_first",
            "local live = {}\n\
             for i = 1, 20000 do live[i] = 'keep_' .. i end\n\
             for i = 1, 100000 do live[1] = 'drop_' .. i end\n\
             return #live",
            1 << 20,
            16 << 20,
        ),
    ];

    for &(name, script, low_bound, high_bound) in sweep_workloads {
        assert!(
            run_cap(script.as_bytes(), high_bound).is_ok(),
            "{name}: must pass at high bound {high_bound}"
        );
        // Sweep linearly from low_bound upward to find the FIRST passing cap (cannot miss an earlier passing window).
        let step = (high_bound - low_bound) / 64;
        let first_passing = (0..=64)
            .map(|i| low_bound + i * step)
            .find(|&cap| run_cap(script.as_bytes(), cap).is_ok())
            .expect("must find a passing cap within bounds");
        let (mut lo, mut hi) = (first_passing.saturating_sub(step), first_passing);
        while hi - lo > (16 << 10) {
            let mid = lo + (hi - lo) / 2;
            if run_cap(script.as_bytes(), mid).is_ok() {
                hi = mid;
            } else {
                lo = mid;
            }
        }
        let min_passing = hi;
        // Once a cap succeeds, every larger cap must also succeed.
        let multipliers = [
            100usize, 102, 105, 110, 115, 120, 125, 130, 140, 150, 175, 200,
        ];
        let mut failures = Vec::new();
        for pct in multipliers {
            let cap = min_passing * pct / 100;
            if let Err(err) = run_cap(script.as_bytes(), cap) {
                failures.push(format!(
                    "{pct}% ({cap} bytes, {:.2} MiB): {err:?}",
                    cap as f64 / (1024.0 * 1024.0)
                ));
            }
        }
        assert!(
            failures.is_empty(),
            "{name}: non-monotonic memory cap above min_passing={min_passing} ({:.2} MiB):\n{}",
            min_passing as f64 / (1024.0 * 1024.0),
            failures.join("\n")
        );
    }

    // Large-heap regression covering the exact 200k-table arena doubling band (32.4 MB..44 MB and beyond).
    let large_script = b"local live = {}\n\
        for i = 1, 200000 do live[i] = {} end\n\
        for i = 1, 300000 do live[1] = {} end\n\
        return #live";
    let mut passed_once = false;
    for cap in [
        28_000_000usize,
        30_000_000,
        32_400_000,
        34_000_000,
        36_800_000,
        38_000_000,
        40_000_000,
        44_000_000,
        50_000_000,
        64_000_000,
    ] {
        let outcome = run_cap(large_script, cap);
        if outcome.is_ok() {
            passed_once = true;
        } else if passed_once {
            panic!(
                "200k_live_tables_overwrite_first: non-monotonic failure at cap={cap}: {outcome:?}"
            );
        }
    }
    assert!(
        passed_once,
        "200k_live_tables_overwrite_first must pass within the tested cap range"
    );

    // Dense monotonicity and bounded-fuel sweep across all nine arena/churn shapes (tables, fragmented tables,
    // tail-pinned tables + strings, closures/cells, strings, mixed multi-arena, string-keyed hash table,
    // phase-shifting arenas, and suspended coroutines).
    let run_cap_fuel = |script: &[u8], cap: usize| -> (Result<(), Error>, u64) {
        let budget = 200_000_000u64;
        let limits = Limits::DEFAULT
            .with_memory(cap)
            .with_fuel_per_call(budget)
            .with_fuel_per_tick(budget);
        let mut lua = Lua::new(limits, KEYS).expect("valid limits");
        let before = lua.tick_fuel_left();
        let res = lua.exec("cap_dense", script).map(|_| ());
        (res, before - lua.tick_fuel_left())
    };

    let dense_workloads: &[(&str, &str)] = &[
        (
            "tables",
            "local l={} for i=1,20000 do l[i]={} end for i=1,40000 do l[1]={} end return #l",
        ),
        (
            "frag",
            "local l={} for i=1,30000 do l[i]={} end \
             for i=1,30000 do if i%8~=0 then l[i]=false end end \
             for r=1,3 do for i=1,30000 do if i%8==r then l[i]={i} end end end return #l",
        ),
        (
            "tail",
            "local l={} for i=1,30000 do l[i]={} end local keep=l[30000] l=nil \
             local m={} for i=1,8000 do m[i]='s'..i end for i=1,40000 do m[1]='t'..i end return #m",
        ),
        (
            "closures",
            "local l={} for i=1,12000 do local a,b,c=i,i,i l[i]=function() a=b+c return a end end \
             for i=1,30000 do local a=i l[1]=function() return a end end return #l",
        ),
        (
            "strings",
            "local l={} for i=1,20000 do l[i]='keep_'..i end for i=1,60000 do l[1]='drop_'..i end return #l",
        ),
        (
            "mixed",
            "local l={} for i=1,8000 do l[i]={x=i,s='k'..i,f=function() return i end} end \
             for i=1,20000 do local s='q'..i l[i%64+1]={x=i,s=s,f=function() return i end} end return #l",
        ),
        (
            "hash",
            "local h={} for i=1,16000 do h['k'..i]={i} end \
             for i=1,30000 do h['k'..(i%100+1)]={i} end return 1",
        ),
        (
            "shift",
            "local l={} for i=1,24000 do l[i]={} end for i=1,24000 do l[i]='s'..i end \
             for i=1,20000 do l[i%50+1]=function() return i end end return #l",
        ),
        (
            "coroutines",
            "local l={} for i=1,1500 do local c=coroutine.create(function() coroutine.yield() end) \
             coroutine.resume(c) l[i]=c end \
             for i=1,4000 do local c=coroutine.create(function() coroutine.yield() end) \
             coroutine.resume(c) l[i%8+1]=c end return #l",
        ),
        (
            "format",
            "local live={} for i=1,8000 do live[i]={} end local s=('x'):rep(60000) \
             for i=1,300 do local q=string.format('%s%d',s,i) end return #live",
        ),
        (
            "gsub",
            "local live={} for i=1,8000 do live[i]={} end local s=('x'):rep(60000) \
             for i=1,200 do local q=s:gsub('^x',tostring(i)) end return #live",
        ),
        (
            "phases",
            "local live={} for i=1,8000 do live[i]={} end for i=1,9000 do live[1]={} end \
             for i=1,20000 do local s='s'..i end for i=1,20000 do local f=function() return i end end \
             for i=1,9000 do live[1]={} end return #live",
        ),
        (
            "spike_late",
            "local live={} for i=1,8000 do live[i]={} end for i=1,30000 do live[1]={} end \
             local t={} for i=1,3000 do t[i]={} end t=nil for i=1,9000 do live[1]={} end return #live",
        ),
        (
            "holes_strings",
            "local live={} for i=1,20000 do live[i]={} end for i=1,6000 do live[1]={} end \
             for i=1,50000 do local _='str_payload_xxxxxxxxxxxxxxxx_'..i end return #live",
        ),
        (
            "tostr",
            "local live={} for i=1,8000 do live[i]={} end \
             for i=1,60000 do local s=tostring(i+0.5) end return #live",
        ),
        (
            "weakfin",
            "local l={} for i=1,6000 do l[i]={} end local w=setmetatable({},{__mode='k'}) local n=0 \
             for i=1,6000 do local p=newproxy(true) getmetatable(p).__gc=function() n=n+1 end \
             w[p]={p} w[{}]={i} end return #l",
        ),
        (
            "load",
            "local l={} for i=1,8000 do l[i]={} end \
             for i=1,400 do local f=loadstring('local a='..i..' return {a,function() return a end,\"'..('z'):rep(200)..'\"}') f() end return #l",
        ),
        (
            "weakval_int",
            "local l={} for i=1,6000 do l[i]={} end local w=setmetatable({},{__mode='v'}) \
             for i=1,6000 do w[i]={i} end return #l",
        ),
        (
            "weakval_str",
            "local l={} for i=1,6000 do l[i]={} end local w=setmetatable({},{__mode='v'}) \
             for i=1,6000 do w['k'..i]={i} end return #l",
        ),
        (
            "growspike",
            "local l={} for i=1,8000 do l[i]={} end \
             for r=1,12 do local h={} for i=1,r*400 do h['k'..i]=i end end return #l",
        ),
    ];

    for &(name, script) in dense_workloads {
        let bytes = script.as_bytes();
        let (mut lo, mut hi) = (1usize << 18, 1usize << 26);
        while hi - lo > hi / 128 {
            let mid = lo + (hi - lo) / 2;
            if run_cap_fuel(bytes, mid).0.is_ok() {
                hi = mid;
            } else {
                lo = mid;
            }
        }
        let (twice_res, fuel_2x) = run_cap_fuel(bytes, hi * 2);
        assert!(twice_res.is_ok(), "{name}: 2x cap ({}) must pass", hi * 2);

        let mut first_pass: Option<usize> = None;
        let mut failures = Vec::new();
        let mut fuel_spikes = Vec::new();
        let from = hi * 6 / 10;
        let end = hi * 21 / 10;
        let step = (hi / 40).max(1);
        let mut cap = from;
        while cap <= end {
            let (res, fuel) = run_cap_fuel(bytes, cap);
            match res {
                Ok(()) => {
                    first_pass.get_or_insert(cap);
                    // With guaranteed cap/4 GC headroom, fuel must stay bounded from the very first passing cap (1.00x).
                    if fuel > fuel_2x.saturating_mul(5) {
                        fuel_spikes.push(format!(
                            "cap={cap}: fuel={fuel} ({:.1}x of 2x-cap {fuel_2x})",
                            fuel as f64 / fuel_2x as f64
                        ));
                    }
                }
                Err(err) => {
                    if let Some(base) = first_pass {
                        failures.push(format!("cap={cap} (above first={base}): {err:?}"));
                    }
                }
            }
            cap += step;
        }
        assert!(
            first_pass.is_some(),
            "{name}: must pass within dense sweep range"
        );
        assert!(
            failures.is_empty(),
            "{name}: non-monotonic failures:\n{}",
            failures.join("\n")
        );
        assert!(
            fuel_spikes.is_empty(),
            "{name}: mid-range fuel thrash spikes:\n{}",
            fuel_spikes.join("\n")
        );
    }

    // Regression: fine-grained zoom across the mixed mid-range headroom cliff (5.64..5.68 MB) must stay flat
    // with no fuel spike, and fine-grained zoom across hash (3.50..3.70 MB) must transition monotonically.
    let mixed_bytes = dense_workloads[5].1.as_bytes();
    let (_, mixed_2x_fuel) = run_cap_fuel(mixed_bytes, 8_000_000);
    for cap in (5_640_000..=5_680_000).step_by(3_000) {
        let (res, fuel) = run_cap_fuel(mixed_bytes, cap);
        assert!(res.is_ok(), "mixed zoom cap={cap} failed: {res:?}");
        assert!(
            fuel <= mixed_2x_fuel.saturating_mul(3),
            "mixed zoom cap={cap}: fuel spike {fuel} vs 2x-cap {mixed_2x_fuel}"
        );
    }

    let hash_bytes = dense_workloads[6].1.as_bytes();
    let mut hash_passed = false;
    for cap in (3_500_000..=3_700_000).step_by(10_000) {
        let (res, _) = run_cap_fuel(hash_bytes, cap);
        if res.is_ok() {
            hash_passed = true;
        } else if hash_passed {
            panic!("hash zoom: non-monotonic failure at cap={cap}: {res:?}");
        }
    }
    assert!(hash_passed, "hash zoom must pass within 3.50..3.70 MB");
}

#[test]
fn midcycle_oom_reclaim_never_wedges_collector() {
    // Reproduces the exact public-API sequence that previously desynchronized Arena::unswept_slots:
    // 1. A script with fragmented pages runs out of memory.
    // 2. Host raises the memory limit via `set_limits`.
    // 3. Host steps the collector (`gc_step_without_finalizers`) leaving a cycle open mid-mark or mid-sweep.
    // 4. Script attempts an allocation that does not fit (triggering OOM retry / slack reclaim).
    // 5. Host calls `Lua::collect()` and metered `collectgarbage()`; neither may wedge or burn unbounded fuel.
    let setup = b"\
        live = {}\n\
        for i = 1, 2400 do live[i] = {} end\n\
        for i = 1, 2200 do live[i] = nil end\n\
        pin = {}\n\
        local junk = {}\n\
        for i = 1, 20000 do junk[i] = { i, 'x' .. i } end\n";

    let mut sequences = 0usize;
    let mut hit_oom_setup = 0usize;
    let mut hit_midcycle_oom = 0usize;
    let caps = [
        420_000usize,
        460_000,
        500_000,
        540_000,
        580_000,
        620_000,
        660_000,
        700_000,
        760_000,
        820_000,
    ];
    let raises = [4_096usize, 16_384, 32_768, 65_536];
    let step_budgets = [1usize, 8, 32, 128, 256, 512, 1_024, 2_048, 4_096, 8_192];

    for &cap in &caps {
        for &raise in &raises {
            for &steps in &step_budgets {
                sequences += 1;
                let base_limits = Limits::DEFAULT
                    .with_memory(cap)
                    .with_fuel_per_call(20_000_000)
                    .with_fuel_per_tick(20_000_000);
                let mut lua = Lua::new(base_limits, KEYS).expect("valid limits");
                if matches!(
                    lua.exec("fragment_oom", setup),
                    Err(Error::Limit(Limit::Memory))
                ) {
                    hit_oom_setup += 1;
                }
                let raised = base_limits.with_memory(cap + raise);
                lua.set_limits(raised).expect("raised limits");
                let _ = lua.vm().gc_step_without_finalizers(steps);

                // Attempt an allocation that does not fit under the raised cap while the GC cycle may be open.
                let over = cap + raise + 65_536;
                let probe = format!("local s = string.rep('a', {over}) return #s");
                if matches!(
                    lua.exec("midcycle_alloc", probe.as_bytes()),
                    Err(Error::Limit(Limit::Memory))
                ) {
                    hit_midcycle_oom += 1;
                }

                // Both unmetered `Lua::collect()` and metered `collectgarbage()` must finish promptly.
                lua.set_limits(
                    raised
                        .with_memory(cap + raise + 512_000)
                        .with_fuel_per_call(2_000_000)
                        .with_fuel_per_tick(2_000_000),
                )
                .expect("post-probe limits");
                lua.collect().unwrap_or_else(|err| {
                    panic!("midcycle Lua::collect failed (cap={cap}, raise={raise}, steps={steps}): {err:?}")
                });
                let before = lua.tick_fuel_left();
                lua.exec("metered_gc", b"collectgarbage('collect')")
                    .unwrap_or_else(|err| {
                        panic!("midcycle collectgarbage failed (cap={cap}, raise={raise}, steps={steps}): {err:?}")
                    });
                let spent = before - lua.tick_fuel_left();
                assert!(
                    spent < 500_000,
                    "midcycle collectgarbage burned excessive fuel ({spent}) at cap={cap}, raise={raise}, steps={steps}"
                );
            }
        }
    }
    assert_eq!(sequences, 400);
    assert!(hit_oom_setup > 0, "must exercise fragmented OOM setup");
    assert!(
        hit_midcycle_oom > 0,
        "must exercise failing allocation during open GC cycle"
    );
}

#[test]
fn tight_cap_module_debug_getinfo_and_sort_never_panic() {
    // 1. Exact `module()` loop repro (including cap=745_712) across 61 tight caps.
    let module_script = b"\
        local p, g = print, _G\n\
        local l = {} for i = 1, 6000 do l[i] = {} end\n\
        for i = 1, 500 do\n\
          local f = loadstring('module(...)') f('m' .. i .. '.a')\n\
          g['m' .. i] = nil  g.package.loaded['m' .. i .. '.a'] = nil\n\
        end\n\
        return #l";
    let mut mod_passes = 0usize;
    let mut mod_ooms = 0usize;
    let mut mod_caps = vec![745_712usize];
    mod_caps.extend((0..60).map(|i| 650_000 + i * 12_500));
    for cap in mod_caps {
        let limits = Limits::DEFAULT
            .with_memory(cap)
            .with_fuel_per_call(50_000_000)
            .with_fuel_per_tick(50_000_000);
        let mut lua = Lua::new(limits, KEYS).expect("valid limits");
        match lua.exec("module_tight", module_script) {
            Ok(_) => mod_passes += 1,
            Err(Error::Limit(Limit::Memory)) => mod_ooms += 1,
            Err(other) => panic!("module tight cap={cap}: unexpected error {other:?}"),
        }
    }
    assert!(
        mod_passes > 0 && mod_ooms > 0,
        "module sweep must cross OOM boundary"
    );

    // 2. `debug.getinfo` parked right near the ceiling across 60 tight caps.
    let getinfo_script = b"\
        local live = {}\n\
        for i = 1, 4000 do live[i] = {} end\n\
        local function target(a, b) return a + b end\n\
        for i = 1, 1500 do\n\
          local info = debug.getinfo(target, 'nSlufL')\n\
          assert(info.what == 'Lua')\n\
        end\n\
        return #live";
    let mut dbg_passes = 0usize;
    let mut dbg_ooms = 0usize;
    for i in 0..60 {
        let cap = 480_000 + i * 5_000;
        let limits = Limits::DEFAULT
            .with_memory(cap)
            .with_fuel_per_call(50_000_000)
            .with_fuel_per_tick(50_000_000);
        let mut lua = Lua::new(limits, KEYS).expect("valid limits");
        match lua.exec("getinfo_tight", getinfo_script) {
            Ok(_) => dbg_passes += 1,
            Err(Error::Limit(Limit::Memory)) => dbg_ooms += 1,
            Err(other) => panic!("debug.getinfo tight cap={cap}: unexpected error {other:?}"),
        }
    }
    assert!(
        dbg_passes > 0 && dbg_ooms > 0,
        "debug.getinfo sweep must cross OOM boundary"
    );

    // 3. `table.sort` tight-cap sweep across 60 caps.
    let sort_script = b"\
        local live = {}\n\
        for i = 1, 4000 do live[i] = {} end\n\
        for r = 1, 15 do\n\
          local t = {}\n\
          for i = 1, 160 do t[i] = { k = (i * 37 + r) % 160 } end\n\
          table.sort(t, function(a, b) return a.k < b.k end)\n\
        end\n\
        return #live";
    let mut sort_passes = 0usize;
    let mut sort_ooms = 0usize;
    for i in 0..60 {
        let cap = 480_000 + i * 5_000;
        let limits = Limits::DEFAULT
            .with_memory(cap)
            .with_fuel_per_call(50_000_000)
            .with_fuel_per_tick(50_000_000);
        let mut lua = Lua::new(limits, KEYS).expect("valid limits");
        match lua.exec("sort_tight", sort_script) {
            Ok(_) => sort_passes += 1,
            Err(Error::Limit(Limit::Memory)) => sort_ooms += 1,
            Err(other) => panic!("table.sort tight cap={cap}: unexpected error {other:?}"),
        }
    }
    assert!(
        sort_passes > 0 && sort_ooms > 0,
        "table.sort sweep must cross OOM boundary"
    );

    // 4. Surgical near-ceiling parking (matching `collectgarbage("count")` parking right under `ceiling = 1.25 * cap`):
    // 60 fine offsets for both `module()` and `debug.getinfo()`.
    let park_module = b"\
        local pad = {}\n\
        local cap = ...\n\
        local ceiling_kb = (cap * 5) / (4 * 1024)\n\
        local i = 0\n\
        while collectgarbage('count') < ceiling_kb - 2 do\n\
          i = i + 1\n\
          pad[i] = {}\n\
        end\n\
        local f = loadstring('module(...)')\n\
        f('park.sub.leaf')\n\
        return #pad";
    let park_getinfo = b"\
        local pad = {}\n\
        local cap = ...\n\
        local ceiling_kb = (cap * 5) / (4 * 1024)\n\
        local i = 0\n\
        while collectgarbage('count') < ceiling_kb - 2 do\n\
          i = i + 1\n\
          pad[i] = {}\n\
        end\n\
        local function target(x) return x + 1 end\n\
        local info = debug.getinfo(target, 'nSlufL')\n\
        assert(info.what == 'Lua')\n\
        return #pad";
    for (name, script) in [
        ("park_module", &park_module[..]),
        ("park_getinfo", &park_getinfo[..]),
    ] {
        for offset in 0..60usize {
            let cap = 262_144 + offset * 256;
            let limits = Limits::DEFAULT
                .with_memory(cap)
                .with_fuel_per_call(20_000_000)
                .with_fuel_per_tick(20_000_000);
            let mut lua = Lua::new(limits, KEYS).expect("valid limits");
            let chunk = lua.load(name, script);
            let res = match chunk {
                Ok(func) => lua
                    .call(func, &[luagee::Value::Number(cap as f64)])
                    .map(|_| ()),
                Err(err) => Err(err),
            };
            match res {
                Ok(()) | Err(Error::Limit(Limit::Memory)) => {}
                Err(other) => panic!("{name} cap={cap}: unexpected error {other:?}"),
            }
        }
    }
}
