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
    // Difference: 10 immutable locals captured by value (0 NewCell ops) - 1 inner constant (16)
    // + 10 captures (10 * 2) + 10 upvalue names of 16 bytes each (10 * (16 + 16)) = 324 bytes.
    assert_eq!(captured_delta - base_delta, 324);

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

    // Constant index 0 (`t.a`) allocates an inline field cache slot (+4 bytes over `t[1]`).
    let index_num = measure(b"local t = {}; return t[1]", Some(b"a"));
    let index_field0 = measure(b"local t = {}; return t.a", Some(b"a"));
    assert_eq!(index_field0 - index_num, 4);

    // Repeated nil and boolean constants in RK position are deduplicated in the constant pool.
    let once = measure(
        b"local x; if x == nil and x == true and x == false then end",
        None,
    );
    let twice = measure(
        b"local x; if x == nil and x == nil and x == true and x == true and x == false and x == false then end",
        None,
    );
    // Three extra `Eq + Jump` pairs (3 * 2 * 12 = 72 bytes) and zero extra constants.
    assert_eq!(twice - once, 72);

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
