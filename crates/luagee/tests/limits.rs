//! What `Lua::new` does with limits: it refuses those that cannot hold an interpreter, with an error that names the
//! field, and accepts every other value (a script meets it as its own bound).

use luagee::{Error, Keys, Limit, Limits, LimitsError, Lua};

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
        (
            "short_unicode_over",
            &b"return \"0123456789abcde\\u{10000}\""[..],
        ),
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
    // Difference: +10 outer NewCell ops (10 * 12) - 1 inner constant (16) + 10 captures (10 * 2)
    // + 10 upvalue names of 16 bytes each (10 * (16 + 16)) = 444 bytes.
    assert_eq!(captured_delta - base_delta, 444);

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
