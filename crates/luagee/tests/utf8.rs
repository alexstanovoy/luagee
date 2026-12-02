//! Comprehensive tests for the conflict-free `utf8` standard library (`char`, `charpattern`, `codes`,
//! `codepoint`, `len`, `offset`), including malformed UTF-8 rejection, bounds/fuel safety, selective opener,
//! and determinism across hash keys and GC stress.

use std::sync::{Arc, Mutex};

use luagee::{Error, GcStress, Keys, Limit, Limits, Lua, Value};

const KEYS: Keys = Keys {
    hash: [0x2468_ace0_1357_9bdf, 0xfdb9_7531_0eca_8642],
    random: 13,
};

#[test]
fn utf8_full_api_edge_cases_and_malformed_sequences() {
    let mut lua = Lua::new(Limits::DEFAULT, KEYS).expect("lua");
    let out = lua
        .exec(
            "utf8_all",
            r##"
            assert(type(utf8) == "table" and require("utf8") == utf8 and package.loaded.utf8 == utf8)
            assert(utf8.charpattern == "[\0-\x7F\xC2-\xF4][\x80-\xBF]*")

            -- utf8.char across all 1/2/3/4-byte boundaries (including NUL, surrogates per Lua 5.3, MAXUNICODE):
            assert(utf8.char() == "")
            assert(utf8.char(0) == "\0")
            assert(utf8.char(0x7F) == "\x7F")
            assert(utf8.char(0x80) == "\xC2\x80")
            assert(utf8.char(0x7FF) == "\xDF\xBF")
            assert(utf8.char(0x800) == "\xE0\xA0\x80")
            assert(utf8.char(0xD800) == "\xED\xA0\x80")
            assert(utf8.char(0xDFFF) == "\xED\xBF\xBF")
            assert(utf8.char(0xFFFF) == "\xEF\xBF\xBF")
            assert(utf8.char(0x10000) == "\xF0\x90\x80\x80")
            assert(utf8.char(0x10FFFF) == "\xF4\x8F\xBF\xBF")
            local sample = utf8.char(0x41, 0xE9, 0x20AC, 0x1F600, 0x42) -- "Aé€😀B"
            assert(#sample == 1 + 2 + 3 + 4 + 1)

            -- utf8.char error cases:
            for _, bad in ipairs({ -1, 0x110000, 1e30, 0 / 0, math.huge, -math.huge }) do
                local ok, err = pcall(utf8.char, bad)
                assert(not ok and err:find("value out of range", 1, true), tostring(bad) .. ": " .. tostring(err))
            end
            assert(not pcall(utf8.char, "nope"))

            -- utf8.charpattern with string.gmatch:
            local matched = {}
            for ch in string.gmatch(sample, utf8.charpattern) do
                matched[#matched + 1] = ch
            end
            assert(#matched == 5 and table.concat(matched) == sample)

            -- utf8.len:
            assert(utf8.len("") == 0)
            assert(utf8.len(sample) == 5)
            assert(utf8.len(sample, 1, 1) == 1)
            assert(utf8.len(sample, 2, 2) == 1) -- multi-byte char starting at 2 extends past j=2
            assert(utf8.len(sample, 4, 6) == 1) -- € (bytes 4..6)
            assert(utf8.len(sample, 4, 3) == 0) -- empty slice
            assert(utf8.len(sample, -1, -1) == 1) -- 'B'
            assert(utf8.len("abc", 4, 3) == 0)
            assert(utf8.len("abc", 1, 0) == 0)
            assert(utf8.len("abc", 1, -100) == 0)
            -- Invalid UTF-8 returns (nil, first_bad_byte_pos):
            local bad_cases = {
                { "\x80", 1 },                -- stray continuation
                { "a\xBF", 2 },               -- stray continuation at byte 2
                { "\xC0\x80", 1 },            -- overlong NUL
                { "\xC1\xBF", 1 },            -- overlong 0x7F
                { "\xE0\x9F\xBF", 1 },        -- overlong 0x7FF
                { "\xF0\x8F\xBF\xBF", 1 },    -- overlong 0xFFFF
                { "\xF4\x90\x80\x80", 1 },    -- > 0x10FFFF (0x110000)
                { "\xF5\x80\x80\x80", 1 },    -- invalid 4-byte lead
                { "\xF8\x88\x80\x80\x80", 1 },-- 5-byte lead
                { "\xFF", 1 },                -- 0xFF
                { "ab\xC2", 3 },              -- truncated 2-byte
                { "ab\xE2\x82", 3 },          -- truncated 3-byte
                { "ab\xF0\x9F\x98", 3 },      -- truncated 4-byte
                { "a\xE2\x82x", 2 },          -- bad continuation byte
            }
            for _, c in ipairs(bad_cases) do
                local n, pos = utf8.len(c[1])
                assert(n == nil and pos == c[2], "expected nil," .. c[2] .. " got " .. tostring(n) .. "," .. tostring(pos))
            end
            -- Bounds errors on utf8.len:
            assert(not pcall(utf8.len, "abc", 0))
            assert(not pcall(utf8.len, "abc", 5))
            assert(not pcall(utf8.len, "abc", 1, 4))

            -- utf8.codepoint:
            local c1, c2, c3, c4, c5 = utf8.codepoint(sample, 1, -1)
            assert(c1 == 0x41 and c2 == 0xE9 and c3 == 0x20AC and c4 == 0x1F600 and c5 == 0x42)
            assert(utf8.codepoint(sample) == 0x41)
            assert(utf8.codepoint(sample, 4) == 0x20AC)
            assert(utf8.codepoint(sample, 4, 4) == 0x20AC)
            assert(utf8.codepoint(sample, -1) == 0x42)
            assert(select("#", utf8.codepoint(sample, 4, 3)) == 0)
            assert(select("#", utf8.codepoint("", 1, 0)) == 0)
            assert(not pcall(utf8.codepoint, ""))
            assert(not pcall(utf8.codepoint, "abc", 0))
            assert(not pcall(utf8.codepoint, "abc", 1, 4))
            local ok_inv, err_inv = pcall(utf8.codepoint, "a\x80", 1, 2)
            assert(not ok_inv and err_inv:find("invalid UTF-8 code", 1, true), tostring(err_inv))

            -- utf8.codes:
            local ps, cs = {}, {}
            for p, c in utf8.codes(sample) do
                ps[#ps + 1] = p
                cs[#cs + 1] = c
            end
            assert(table.concat(ps, ",") == "1,2,4,7,11")
            assert(cs[1] == 0x41 and cs[2] == 0xE9 and cs[3] == 0x20AC and cs[4] == 0x1F600 and cs[5] == 0x42)
            -- Stateless iterator function reused across calls and Lua 5.3 nil initial state:
            local f1, s1, init1 = utf8.codes(sample)
            local f2 = utf8.codes("b")
            assert(f1 == f2 and s1 == sample and init1 == nil, "utf8.codes must return (iter, s, nil)")
            local p1, cp1 = f1(s1, init1)
            assert(p1 == 1 and cp1 == 0x41)
            local p1_noarg, cp1_noarg = f1(s1)
            assert(p1_noarg == 1 and cp1_noarg == 0x41)
            local p1_zero, cp1_zero = f1(s1, 0)
            assert(p1_zero == 1 and cp1_zero == 0x41)
            local p1_neg, cp1_neg = f1(s1, -5)
            assert(p1_neg == 1 and cp1_neg == 0x41)
            local p2, cp2 = f1(s1, p1)
            assert(p2 == 2 and cp2 == 0xE9)
            -- Stray continuation byte after valid ASCII MUST raise "invalid UTF-8 code":
            local ok_cont, err_cont = pcall(function()
                for _ in utf8.codes("a\x80b") do end
            end)
            assert(not ok_cont and err_cont:find("invalid UTF-8 code", 1, true), tostring(err_cont))

            -- utf8.offset:
            assert(utf8.offset(sample, 1) == 1)
            assert(utf8.offset(sample, 2) == 2)
            assert(utf8.offset(sample, 3) == 4)
            assert(utf8.offset(sample, 4) == 7)
            assert(utf8.offset(sample, 5) == 11)
            assert(utf8.offset(sample, 6) == 12) -- #sample + 1
            assert(utf8.offset(sample, 7) == nil)
            assert(utf8.offset(sample, -1) == 11)
            assert(utf8.offset(sample, -2) == 7)
            assert(utf8.offset(sample, -5) == 1)
            assert(utf8.offset(sample, -6) == nil)
            -- n == 0 finds start of enclosing character (including at #s + 1):
            assert(utf8.offset(sample, 0, 1) == 1)
            assert(utf8.offset(sample, 0, 3) == 2)  -- inside é
            assert(utf8.offset(sample, 0, 5) == 4)  -- inside €
            assert(utf8.offset(sample, 0, 6) == 4)  -- inside €
            assert(utf8.offset(sample, 0, 10) == 7) -- inside 😀
            assert(utf8.offset(sample, 0, 12) == 12)
            -- Empty string edge cases:
            assert(utf8.offset("", 1) == 1)
            assert(utf8.offset("", 2) == nil)
            assert(utf8.offset("", -1) == nil)
            assert(utf8.offset("", 0, 1) == 1)
            -- Continuation byte with n ~= 0 errors:
            local ok_off, err_off = pcall(utf8.offset, sample, 1, 3)
            assert(not ok_off and err_off:find("initial position is a continuation byte", 1, true), tostring(err_off))
            assert(not pcall(utf8.offset, sample, 1, 0))
            assert(not pcall(utf8.offset, sample, 1, 13))
            -- Non-finite / huge integer boundary positions never panic or overflow:
            assert(utf8.offset(sample, math.huge) == nil)
            assert(utf8.offset(sample, -math.huge) == nil)
            assert(utf8.offset(sample, 0 / 0) == 1)
            assert(not pcall(utf8.offset, sample, 1, math.huge))
            assert(not pcall(utf8.offset, sample, 1, -math.huge))
            assert(not pcall(utf8.offset, sample, 1, 0 / 0))
            assert(utf8.len(sample, 1, -math.huge) == 0)
            assert(not pcall(utf8.len, sample, -math.huge, 1))
            assert(not pcall(utf8.len, sample, 1, math.huge))
            assert(select("#", utf8.codepoint(sample, 1, -math.huge)) == 0)
            assert(not pcall(utf8.codepoint, sample, -math.huge, 1))
            assert(not pcall(utf8.codepoint, sample, 1, math.huge))
            assert(select("#", f1(s1, math.huge)) == 0)
            local pn, cn = f1(s1, -math.huge)
            assert(pn == 1 and cn == 0x41)
            return true
            "##
            .as_bytes(),
        )
        .expect("runs");
    assert_eq!(out, vec![Value::Boolean(true)]);
}

#[test]
fn utf8_selective_opener_on_empty_lua() {
    let mut lua = Lua::new_empty(Limits::DEFAULT, KEYS).expect("empty lua");
    lua.vm().open_utf8().expect("open utf8");
    let out = lua
        .exec("sel", b"return utf8.len(utf8.char(0x20AC, 0x1F600))")
        .expect("runs");
    assert_eq!(out, vec![Value::Number(2.0)]);
}

#[test]
fn utf8_decodes_scalar_boundaries_and_rejects_a_bad_iterator_start() {
    let mut lua = Lua::new(Limits::DEFAULT, KEYS).expect("lua");
    lua.exec(
        "utf8_boundaries",
        br##"
        local edges = "\x7F\xC2\x80\xDF\xBF\xE0\xA0\x80\xF0\x90\x80\x80\xF4\x8F\xBF\xBF"
        local a, b, c, d, e, f = utf8.codepoint(edges, -#edges, #edges)
        assert(a == 0x7f and b == 0x80 and c == 0x7ff and d == 0x800 and e == 0x10000 and f == 0x10ffff)

        local iter, state = utf8.codes("\xC2")
        local ok, err = pcall(iter, state, nil)
        assert(not ok and err:find("invalid UTF-8 code", 1, true))
        assert(select("#", iter("", nil)) == 0)
        "##,
    )
    .expect("valid codepoints and iterator errors");
}

#[test]
fn utf8_len_charges_once_per_sixteen_bytes_even_across_character_boundaries() {
    let mut lua = Lua::new(Limits::DEFAULT, KEYS).expect("lua");
    let inputs = lua
        .exec(
            "utf8_fuel_inputs",
            br#"
            local prefix = string.rep("x", 15)
            local wide = utf8.char(0x1f600)
            return utf8.len, prefix, prefix .. "x", prefix .. wide,
                prefix .. wide .. string.rep("x", 12), prefix .. wide .. string.rep("x", 13)
            "#,
        )
        .expect("utf8.len and inputs");
    let mut fuel = |arg, points| {
        let (result, spent) =
            lua.call_with_budget(inputs[0], &[arg], 10_000, Limit::FuelPerCall, false);
        assert_eq!(result, Ok(vec![Value::Number(points)]));
        spent
    };
    let base = fuel(inputs[1], 15.0);
    assert_eq!(fuel(inputs[2], 16.0), base + 1);
    assert_eq!(fuel(inputs[3], 16.0), base + 1);
    assert_eq!(fuel(inputs[4], 28.0), base + 1);
    assert_eq!(fuel(inputs[5], 29.0), base + 2);
}

#[test]
fn utf8_iterator_charges_by_blocks_of_skipped_continuations() {
    let mut lua = Lua::new(Limits::DEFAULT, KEYS).expect("lua");
    let inputs = lua
        .exec(
            "utf8_iterator_fuel",
            br#"
            local iter = utf8.codes("")
            local function state(n) return "a" .. string.rep("\x80", n) .. "b" end
            return iter, state(0), state(15), state(16), state(31), state(32)
            "#,
        )
        .expect("iterator and states");
    let mut fuel = |arg, position| {
        let (result, spent) = lua.call_with_budget(
            inputs[0],
            &[arg, Value::Number(1.0)],
            10_000,
            Limit::FuelPerCall,
            false,
        );
        assert_eq!(
            result,
            Ok(vec![Value::Number(position), Value::Number(98.0)])
        );
        spent
    };
    let base = fuel(inputs[1], 2.0);
    assert_eq!(fuel(inputs[2], 17.0), base);
    assert_eq!(fuel(inputs[3], 18.0), base + 1);
    assert_eq!(fuel(inputs[4], 33.0), base + 1);
    assert_eq!(fuel(inputs[5], 34.0), base + 2);
}

#[test]
fn utf8_offset_zero_stops_at_the_first_byte_even_on_malformed_input() {
    let mut lua = Lua::new(Limits::DEFAULT, KEYS).expect("lua");
    let out = lua
        .exec("utf8_offset_start", br#"return utf8.offset("\x80", 0, 1)"#)
        .expect("offset stops at the first byte");
    assert_eq!(out, [Value::Number(1.0)]);
}

#[test]
fn utf8_offset_charges_by_blocks_of_scanned_bytes() {
    let mut lua = Lua::new(Limits::DEFAULT, KEYS).expect("lua");
    let inputs = lua
        .exec(
            "utf8_offset_fuel",
            br#"
            return utf8.offset, string.rep("a", 33), "a" .. string.rep("\x80", 32)
            "#,
        )
        .expect("offset and inputs");
    let [offset, ascii, continuation] = inputs.as_slice() else {
        panic!("expected offset and two strings");
    };
    let mut fuel = |input, n: i32, start: i32, position: i32| {
        let (result, spent) = lua.call_with_budget(
            *offset,
            &[
                input,
                Value::Number(f64::from(n)),
                Value::Number(f64::from(start)),
            ],
            10_000,
            Limit::FuelPerCall,
            false,
        );
        assert_eq!(result, Ok(vec![Value::Number(f64::from(position))]));
        spent
    };
    let base_zero = fuel(*continuation, 0, 1, 1);
    let base_backward = fuel(*ascii, -1, 34, 33);
    let base_forward = fuel(*ascii, 1, 1, 1);
    for (scanned, expected_fuel) in [(15, 0), (16, 1), (31, 1), (32, 2)] {
        assert_eq!(
            fuel(*continuation, 0, scanned + 1, 1),
            base_zero + expected_fuel
        );
        assert_eq!(
            fuel(*ascii, -scanned, 34, 34 - scanned),
            base_backward + expected_fuel
        );
        assert_eq!(
            fuel(*ascii, scanned + 1, 1, scanned + 1),
            base_forward + expected_fuel
        );
    }
}

#[test]
fn utf8_codepoint_checks_the_exact_result_limit() {
    let mut lua = Lua::new(Limits::DEFAULT, KEYS).expect("lua");
    let inputs = lua
        .exec(
            "utf8_result_limit",
            br#"return utf8.codepoint, string.rep("x", 8001)"#,
        )
        .expect("codepoint and input");
    let result = lua
        .call(
            inputs[0],
            &[inputs[1], Value::Number(1.0), Value::Number(8000.0)],
        )
        .expect("8000 results fit");
    assert_eq!(result.len(), 8000);
    assert!(result.iter().all(|value| *value == Value::Number(120.0)));
    let error = lua
        .call(
            inputs[0],
            &[inputs[1], Value::Number(1.0), Value::Number(8001.0)],
        )
        .expect_err("8001 results exceed the limit");
    assert!(error.to_string().contains("string slice too long"));
}

#[test]
fn utf8_hostile_fuel_memory_and_max_results_bounds() {
    // 1. MAX_RESULTS on utf8.codepoint:
    let mut lua = Lua::new(Limits::DEFAULT, KEYS).expect("lua");
    let out = lua
        .exec(
            "too_many",
            br#"
            local ok, err = pcall(utf8.codepoint, string.rep("a", 9000), 1, 9000)
            assert(not ok and err:find("string slice too long", 1, true), tostring(err))
            return true
            "#,
        )
        .expect("runs");
    assert_eq!(out, vec![Value::Boolean(true)]);

    // 2. Fuel bound on utf8.len / utf8.offset / utf8.codes continuation flood:
    for (name, script) in [
        ("len", "return utf8.len(big)"),
        ("offset_fwd", "return utf8.offset(big, 100000)"),
        ("offset_bwd", "return utf8.offset(big, -100000)"),
        ("offset_zero", "return utf8.offset(cont, 0, #cont)"),
        (
            "codes_cont",
            "local f = utf8.codes(cont); return f(cont, 1)",
        ),
    ] {
        let mut flua = Lua::new(
            Limits::DEFAULT
                .with_fuel_per_call(2_000_000)
                .with_fuel_per_tick(4_000_000),
            KEYS,
        )
        .expect("lua");
        flua.exec(
            "setup",
            b"big = string.rep('a', 100000); cont = 'a' .. string.rep('\\128', 100000)",
        )
        .expect("setup");
        flua.set_limits(
            Limits::DEFAULT
                .with_fuel_per_call(1_000)
                .with_fuel_per_tick(1_000),
        )
        .expect("tighten");
        flua.begin_tick();
        let err = flua.exec(name, script.as_bytes());
        assert_eq!(
            err,
            Err(Error::Limit(Limit::FuelPerCall)),
            "utf8.{name} must charge fuel on huge inputs"
        );
    }

    // 3. string_length overflow on utf8.char:
    let mut slua = Lua::new(Limits::DEFAULT.with_string_length(32), KEYS).expect("lua");
    let out = slua
        .exec(
            "char_ovf",
            br#"
            local args = {}
            for i = 1, 10 do args[i] = 0x1F600 end -- 40 bytes > 32
            local ok, err = pcall(utf8.char, unpack(args))
            assert(not ok and err:find("string length overflow", 1, true), tostring(err))
            return true
            "#,
        )
        .expect("runs");
    assert_eq!(out, vec![Value::Boolean(true)]);
}

#[test]
fn utf8_deterministic_across_hash_keys_and_gc_stress() {
    let prog = br#"
        local s = utf8.char(0x41, 0xDF, 0x4E2D, 0x1F680)
        local out = {}
        for p, c in utf8.codes(s) do out[#out + 1] = p .. ":" .. c end
        print(utf8.len(s), utf8.offset(s, -2), table.concat(out, ","))
    "#;
    let run = |hash: [u64; 2], stress: GcStress| {
        let printed = Arc::new(Mutex::new(Vec::new()));
        let sink = printed.clone();
        let mut lua = Lua::new(Limits::DEFAULT, Keys { hash, random: 5 }).expect("lua");
        lua.set_gc_stress(stress);
        lua.set_print(Box::new(move |b| sink.lock().unwrap().extend_from_slice(b)));
        lua.exec("det", prog).expect("runs");
        (
            std::mem::take(&mut *printed.lock().unwrap()),
            Limits::DEFAULT.fuel_per_tick - lua.tick_fuel_left(),
            lua.memory(),
        )
    };
    let (ref_out, ref_fuel, ref_mem) = run([1, 2], GcStress::Off);
    assert_eq!(
        run(
            [0xffff_0000_aaaa_5555, 0x1234_5678_9abc_def0],
            GcStress::Off
        ),
        (ref_out.clone(), ref_fuel, ref_mem)
    );
    for stress in [GcStress::Incremental, GcStress::Full] {
        assert_eq!(run([1, 2], stress).0, ref_out);
    }
}
