use super::{format, modulo};

/// What LuaJIT 2.1 prints for each number (`tostring`), the dialect's reference.
const PRINTED: [(f64, &str); 31] = [
    (0.0, "0"),
    (-0.0, "-0"),
    (1.0, "1"),
    (-1.0, "-1"),
    (0.1, "0.1"),
    (1.0 / 3.0, "0.33333333333333"),
    (-2.0 / 3.0, "-0.66666666666667"),
    (100.0, "100"),
    (1e14, "1e+14"),
    (1e15, "1e+15"),
    (123_456_789_012_345.0, "1.2345678901234e+14"),
    (1_234_567_890_123_456.0, "1.2345678901235e+15"),
    (99_999_999_999_999.5, "1e+14"),
    (0.0001, "0.0001"),
    (0.00001, "1e-05"),
    (1.5e-7, "1.5e-07"),
    (9_007_199_254_740_992.0, "9.007199254741e+15"),
    (9_223_372_036_854_775_808.0, "9.2233720368548e+18"),
    (-9_223_372_036_854_775_808.0, "-9.2233720368548e+18"),
    (1e100, "1e+100"),
    (f64::INFINITY, "inf"),
    (f64::NEG_INFINITY, "-inf"),
    (5e-324, "4.9406564584125e-324"),
    (f64::MAX, "1.7976931348623e+308"),
    (7.123456789012345, "7.1234567890123"),
    (9.99999999999995, "10"),
    (0.30000000000000004, "0.3"),
    (1e21, "1e+21"),
    (0.99609375, "0.99609375"),
    (12.5, "12.5"),
    (9.999999999999949e-5, "9.9999999999999e-05"),
];

#[test]
fn numbers_print_as_luajit_prints_them() {
    for (number, text) in PRINTED {
        assert_eq!(format(number), text, "{number:e}");
    }
}

#[test]
fn every_nan_prints_the_same() {
    for bits in [
        0x7ff8_0000_0000_0000_u64,
        0xfff8_0000_0000_0000,
        0x7ff0_0000_0000_0001,
        0xffff_ffff_ffff_ffff,
    ] {
        assert_eq!(format(f64::from_bits(bits)), "nan", "{bits:#x}");
    }
}

#[test]
fn modulo_takes_the_divisors_sign_as_lua_5_1_defines_it() {
    for (dividend, divisor, remainder) in [
        (5.5, 2.0, "1.5"),
        (-5.0, 3.0, "1"),
        (5.0, -3.0, "-1"),
        (5.3, 1.0, "0.3"),
        (-0.5, 1.0, "0.5"),
        (1e308, 3.0, "0"),
    ] {
        assert_eq!(
            format(modulo(dividend, divisor)),
            remainder,
            "{dividend} % {divisor}"
        );
    }
}

#[test]
fn modulo_by_zero_or_infinity_is_nan() {
    for (dividend, divisor) in [
        (5.0, 0.0),
        (-5.0, 0.0),
        (f64::INFINITY, 2.0),
        (2.0, f64::INFINITY),
        (-2.0, f64::INFINITY),
        (f64::NAN, 1.0),
    ] {
        assert!(modulo(dividend, divisor).is_nan(), "{dividend} % {divisor}");
    }
}

fn ulp_distance(a: f64, b: f64) -> u64 {
    if a == b {
        return 0;
    }
    let to_ordered = |x: f64| -> i64 {
        let bits = x.to_bits() as i64;
        if bits < 0 { i64::MIN - bits } else { bits }
    };
    to_ordered(a).abs_diff(to_ordered(b))
}

fn assert_close(name: &str, input: &str, got: f64, expected: f64, max_ulp: u64) {
    if expected.is_nan() {
        assert_eq!(
            got.to_bits(),
            super::det::CANON_NAN.to_bits(),
            "{name}({input}): expected canonical NaN"
        );
        return;
    }
    if expected.is_infinite() {
        assert_eq!(
            got.to_bits(),
            expected.to_bits(),
            "{name}({input}): expected {expected}, got {got}"
        );
        return;
    }
    if expected == 0.0 {
        assert_eq!(
            got, 0.0,
            "{name}({input}): expected zero ({expected}), got {got}"
        );
        assert_eq!(
            got.is_sign_negative(),
            expected.is_sign_negative(),
            "{name}({input}): zero sign mismatch (expected {expected:?}, got {got:?})"
        );
        return;
    }
    let ulp = ulp_distance(got, expected);
    assert!(
        ulp <= max_ulp,
        "{name}({input}): got {got:.17e} ({:#018x}), expected {expected:.17e} ({:#018x}), ulp={ulp} > {max_ulp}",
        got.to_bits(),
        expected.to_bits()
    );
}

#[test]
fn deterministic_unary_transcendentals_match_ieee754_within_two_ulps() {
    let sample = [
        0.0,
        -0.0,
        5e-324,
        -5e-324,
        1e-308,
        1e-100,
        1e-16,
        1e-8,
        1e-4,
        0.1,
        0.25,
        0.49,
        0.5,
        0.51,
        0.75,
        0.999999,
        1.0,
        -1.0,
        1.5,
        2.0,
        std::f64::consts::FRAC_PI_4,
        std::f64::consts::FRAC_PI_2,
        std::f64::consts::PI,
        10.0,
        -10.0,
        22.0,
        100.0,
        -100.0,
        709.0,
        -709.0,
        710.0,
        -745.0,
        1e5,
        -1e5,
        1e10,
        1e20,
        1e100,
        1e300,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NAN,
        f64::from_bits(0xfff8_1234_5678_9abc),
    ];
    type UnaryCase = (&'static str, fn(f64) -> f64, fn(f64) -> f64, u64);
    let fns: [UnaryCase; 12] = [
        ("sin", super::det::sin, f64::sin, 2),
        ("cos", super::det::cos, f64::cos, 2),
        ("tan", super::det::tan, f64::tan, 2),
        ("asin", super::det::asin, f64::asin, 2),
        ("acos", super::det::acos, f64::acos, 2),
        ("atan", super::det::atan, f64::atan, 2),
        ("sinh", super::det::sinh, f64::sinh, 2),
        ("cosh", super::det::cosh, f64::cosh, 2),
        ("tanh", super::det::tanh, f64::tanh, 2),
        ("exp", super::det::exp, f64::exp, 2),
        ("ln", super::det::ln, f64::ln, 2),
        ("log10", super::det::log10, f64::log10, 2),
    ];
    for (name, det_fn, std_fn, max_ulp) in fns {
        for &x in &sample {
            assert_close(name, &format!("{x:e}"), det_fn(x), std_fn(x), max_ulp);
        }
    }
}

#[test]
fn deterministic_pow_and_atan2_match_ieee754_across_edge_cases() {
    let xs = [
        0.0,
        -0.0,
        5e-324,
        0.25,
        0.5,
        0.999999999999,
        1.0,
        1.000000000001,
        1.5,
        2.0,
        3.0,
        10.0,
        -1.0,
        -2.0,
        -3.5,
        1e100,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NAN,
    ];
    let ys = [
        0.0,
        -0.0,
        0.5,
        -0.5,
        1.0,
        -1.0,
        2.0,
        3.0,
        -3.0,
        4.0,
        0.3333333333333333,
        10.0,
        -10.0,
        100.0,
        -100.0,
        1023.0,
        -1074.0,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NAN,
    ];
    for &x in &xs {
        for &y in &ys {
            let label = format!("{x:e}, {y:e}");
            assert_close("pow", &label, super::det::pow(x, y), x.powf(y), 2);
            assert_close("atan2", &label, super::det::atan2(y, x), y.atan2(x), 2);
        }
    }
}

#[test]
fn lua_deterministic_math_mode_produces_exact_pinned_bits() {
    let script = b"
        local vals = {
            math.sin(1.23456789),
            math.cos(1e20),
            math.tan(-0.75),
            math.asin(0.6),
            math.acos(-0.6),
            math.atan(2.5),
            math.atan2(-3.0, 4.0),
            math.sinh(1.5),
            math.cosh(-1.5),
            math.tanh(0.8),
            math.exp(2.3),
            math.log(12.34),
            math.log10(1000.0),
            2.5 ^ 3.7,
            math.pow(-2.0, 3.0),
            math.log(-1.0),
        }
        return unpack(vals)
    ";
    let limits = crate::Limits::DEFAULT.with_math_mode(crate::MathMode::Deterministic);
    let keys = crate::Keys {
        hash: [11, 22],
        random: 33,
    };
    let mut lua = crate::Lua::new(limits, keys).expect("lua");
    let out = lua.exec("det_math", script).expect("exec");
    assert_eq!(out.len(), 16);
    let bits: Vec<u64> = out
        .iter()
        .map(|v| match *v {
            crate::Value::Number(n) => n.to_bits(),
            other => panic!("expected number, got {other:?}"),
        })
        .collect();
    // Golden IEEE-754 bit patterns verified identical across x86_64 and wasm32-wasip1.
    const EXPECTED: [u64; 16] = [
        0x3fee_354b_7e84_3329, // sin(1.23456789)
        0x3fe8_7272_0fc6_0d3d, // cos(1e20)
        0xbfed_cfa3_6110_eeec, // tan(-0.75)
        0x3fe4_978f_a326_9ee1, // asin(0.6)
        0x4001_b6e1_92eb_be44, // acos(-0.6)
        0x3ff3_0b6d_796a_4da8, // atan(2.5)
        0xbfe4_978f_a326_9ee1, // atan2(-3.0, 4.0)
        0x4001_08c3_aabd_6a60, // sinh(1.5)
        0x4002_d1bc_21e2_2022, // cosh(-1.5)
        0x3fe5_3fca_0a74_8a42, // tanh(0.8)
        0x4023_f2c8_0aef_884d, // exp(2.3)
        0x4004_1a4f_0369_f2d2, // log(12.34)
        0x4008_0000_0000_0000, // log10(1000.0) == 3.0
        0x403d_ac93_f32d_18dd, // 2.5 ^ 3.7
        0xc020_0000_0000_0000, // math.pow(-2.0, 3.0) == -8.0
        0x7ff8_0000_0000_0000, // math.log(-1.0) == canonical NaN
    ];
    assert_eq!(bits, EXPECTED);
    // Re-running in a second interpreter produces bit-identical results.
    let mut lua2 = crate::Lua::new(limits, keys).expect("lua2");
    let out2 = lua2.exec("det_math", script).expect("exec2");
    let bits2: Vec<u64> = out2
        .iter()
        .map(|v| match *v {
            crate::Value::Number(n) => n.to_bits(),
            other => panic!("expected number, got {other:?}"),
        })
        .collect();
    assert_eq!(bits, bits2);
}
