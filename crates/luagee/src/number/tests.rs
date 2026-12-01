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

struct MathSamples(u64);

impl MathSamples {
    fn bits(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn unit(&mut self) -> f64 {
        (self.bits() >> 11) as f64 * (1.0 / (1_u64 << 53) as f64)
    }

    fn signed(&mut self) -> f64 {
        2.0 * self.unit() - 1.0
    }
}

#[test]
fn deterministic_trigonometry_stays_within_ulp_bounds_across_magnitudes() {
    use super::det;
    let mut samples = MathSamples(0x1a2b_3c4d_5e6f_7788);
    let half_pi = std::f64::consts::FRAC_PI_2.to_bits();
    for _ in 0..2048 {
        let pole = f64::from_bits(half_pi + samples.bits() % 32769 - 16384);
        let large = f64::from_bits(samples.bits() % f64::MAX.to_bits());
        for x in [
            samples.signed() * 4.0,
            samples.signed() * 1e-8,
            pole,
            -pole,
            large,
            -large,
        ] {
            let input = format!("{x:e}");
            assert_close("sin", &input, det::sin(x), x.sin(), 1);
            assert_close("cos", &input, det::cos(x), x.cos(), 1);
            assert_close("tan", &input, det::tan(x), x.tan(), 1);
            assert_close("atan", &input, det::atan(x), x.atan(), 2);
        }
        let x = samples.signed();
        let input = format!("{x:e}");
        assert_close("asin", &input, det::asin(x), x.asin(), 2);
        assert_close("acos", &input, det::acos(x), x.acos(), 2);
        let y = samples.signed();
        assert_close(
            "atan2",
            &format!("{y:e}, {x:e}"),
            det::atan2(y, x),
            y.atan2(x),
            2,
        );
    }
}

#[test]
fn deterministic_exponentials_and_logs_stay_within_ulp_bounds_across_magnitudes() {
    use super::det;
    let mut samples = MathSamples(0x519d_a932_b5a8_a947);
    for _ in 0..2048 {
        let subnormal = f64::from_bits(1 + samples.bits() % ((1_u64 << 52) - 1));
        let magnitude = f64::from_bits(1 + samples.bits() % f64::MAX.to_bits());
        for x in [subnormal, magnitude, 1.0 + samples.signed() * 1e-8] {
            let input = format!("{x:e}");
            assert_close("log", &input, det::ln(x), x.ln(), 1);
            assert_close("log10", &input, det::log10(x), x.log10(), 2);
        }
        for (base, exponent) in [
            (subnormal, samples.signed()),
            (magnitude, samples.signed()),
            (0.5 + 1.5 * samples.unit(), samples.signed() * 1000.0),
        ] {
            assert_close(
                "pow",
                &format!("{base:e}, {exponent:e}"),
                det::pow(base, exponent),
                base.powf(exponent),
                1,
            );
        }
        let x = samples.unit() * 1455.0 - 745.0;
        assert_close("exp", &format!("{x:e}"), det::exp(x), x.exp(), 1);
        for x in [
            samples.signed(),
            samples.signed() * 22.0,
            samples.signed() * 710.0,
        ] {
            let input = format!("{x:e}");
            assert_close("sinh", &input, det::sinh(x), x.sinh(), 2);
            assert_close("cosh", &input, det::cosh(x), x.cosh(), 2);
            assert_close("tanh", &input, det::tanh(x), x.tanh(), 2);
        }
    }
}

#[test]
fn deterministic_subnormal_powers_preserve_the_rescaled_significand() {
    for (base, expected) in [
        (1e-310, 0x465f_8def_8808_b04a),
        (5e-324, 0x46a5_1cb4_53b9_5385),
    ] {
        assert_close(
            "pow",
            &format!("{base:e}, -0.1"),
            super::det::pow(base, -0.1),
            f64::from_bits(expected),
            1,
        );
    }
}

#[test]
fn deterministic_tangent_and_hyperbolic_functions_match_trusted_values() {
    // Rounded high-precision references for the exact binary64 inputs.
    for (name, x, got, expected, max_ulp) in [
        (
            "tan",
            0.62747,
            super::det::tan(0.62747),
            0x3fe7_3538_f594_c60e,
            1,
        ),
        (
            "tan",
            1.19576580558639e156,
            super::det::tan(1.19576580558639e156),
            0xbffb_c991_bee0_10a5,
            1,
        ),
        (
            "sinh",
            0.346808,
            super::det::sinh(0.346808),
            0x3fd6_a4b1_4457_d569,
            2,
        ),
        (
            "tanh",
            0.184278,
            super::det::tanh(0.184278),
            0x3fc7_52fc_5600_dcfd,
            2,
        ),
    ] {
        assert_close(
            name,
            &format!("{x:e}"),
            got,
            f64::from_bits(expected),
            max_ulp,
        );
    }
}

const DETERMINISTIC_MATH_SCRIPT: &[u8] = b"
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
        1e-310 ^ -0.1,
        math.pow(5e-324, -0.1),
        math.tan(0.62747),
        math.tan(1.3),
        math.sinh(0.34873),
        math.tanh(0.4),
        math.tan(math.pi / 2),
        math.sin(1e300),
        math.cos(1e300),
        math.tan(1e300),
    math.tan(1.19576580558639e156),
    }
    return unpack(vals)
";

#[test]
fn lua_deterministic_math_mode_produces_exact_pinned_bits() {
    let limits = crate::Limits::DEFAULT.with_math_mode(crate::MathMode::Deterministic);
    let keys = crate::Keys {
        hash: [11, 22],
        random: 33,
    };
    // These same bits are checked under Wasmtime by tools/wasm.sh.
    const EXPECTED: [u64; 27] = [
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
        0x465f_8def_8808_b04a, // 1e-310 ^ -0.1
        0x46a5_1cb4_53b9_5384, // math.pow(5e-324, -0.1)
        0x3fe7_3538_f594_c60e, // tan(0.62747)
        0x400c_d11b_1696_e97e, // tan(1.3)
        0x3fd6_c61b_2492_9c86, // sinh(0.34873)
        0x3fd8_5115_73c2_42d6, // tanh(0.4)
        0x434d_0296_7c31_cdb5, // tan(pi / 2)
        0xbfea_2c16_b010_e385, // sin(1e300)
        0xbfe2_6990_22ad_c4c1, // cos(1e300)
        0x3ff6_be41_1f37_ac77, // tan(1e300)
        0xbffb_c991_bee0_10a5, // tan(1.19576580558639e156)
    ];
    for _ in 0..2 {
        let mut lua = crate::Lua::new(limits, keys).expect("lua");
        let out = lua
            .exec("det_math", DETERMINISTIC_MATH_SCRIPT)
            .expect("exec");
        let bits: Vec<u64> = out
            .iter()
            .map(|v| match *v {
                crate::Value::Number(n) => n.to_bits(),
                other => panic!("expected number, got {other:?}"),
            })
            .collect();
        assert_eq!(bits, EXPECTED);
    }
    // Verify exported `det::sin_cos` matches exact pinned bits (and `(det::sin, det::cos)`) under Wasmtime too.
    const SIN_COS_CASES: [(f64, u64, u64); 10] = [
        (0.0, 0x0000_0000_0000_0000, 0x3ff0_0000_0000_0000),
        (-0.0, 0x8000_0000_0000_0000, 0x3ff0_0000_0000_0000),
        (5e-324, 0x0000_0000_0000_0001, 0x3ff0_0000_0000_0000),
        (
            f64::from_bits(0x3e4c_0000_0000_0000),
            0x3e4c_0000_0000_0000,
            0x3fef_ffff_ffff_ffff,
        ),
        (1.23456789, 0x3fee_354b_7e84_3329, 0x3fd5_1d8e_d14b_6b82),
        (
            std::f64::consts::FRAC_PI_2,
            0x3ff0_0000_0000_0000,
            0x3c91_a626_3314_5c07,
        ),
        (1e20, 0xbfe4_a5e6_05fd_6450, 0x3fe8_7272_0fc6_0d3d),
        (1e300, 0xbfea_2c16_b010_e385, 0xbfe2_6990_22ad_c4c1),
        (f64::INFINITY, 0x7ff8_0000_0000_0000, 0x7ff8_0000_0000_0000),
        (
            f64::from_bits(0xfff8_1234_5678_9abc),
            0x7ff8_0000_0000_0000,
            0x7ff8_0000_0000_0000,
        ),
    ];
    for (x, expected_sin, expected_cos) in SIN_COS_CASES {
        let (s, c) = super::det::sin_cos(x);
        assert_eq!(s.to_bits(), super::det::sin(x).to_bits(), "sin({x:e})");
        assert_eq!(c.to_bits(), super::det::cos(x).to_bits(), "cos({x:e})");
        assert_eq!(s.to_bits(), expected_sin, "pinned sin({x:e})");
        assert_eq!(c.to_bits(), expected_cos, "pinned cos({x:e})");
    }
}

#[test]
fn deterministic_sin_cos_matches_sin_and_cos_bit_for_bit() {
    use super::det;
    let pi = std::f64::consts::PI;
    let half_pi = std::f64::consts::FRAC_PI_2;
    let edge_cases = [
        0.0,
        -0.0,
        5e-324,
        -5e-324,
        f64::from_bits(0x000f_ffff_ffff_ffff),
        -f64::from_bits(0x000f_ffff_ffff_ffff),
        1e-308,
        -1e-308,
        1e-100,
        1e-16,
        f64::from_bits(0x3e46_a09d_ffff_ffff),
        -f64::from_bits(0x3e46_a09d_ffff_ffff),
        f64::from_bits(0x3e46_a09e_0000_0000),
        -f64::from_bits(0x3e46_a09e_0000_0000),
        f64::from_bits(0x3e4f_ffff_ffff_ffff),
        -f64::from_bits(0x3e4f_ffff_ffff_ffff),
        f64::from_bits(0x3e50_0000_0000_0000),
        -f64::from_bits(0x3e50_0000_0000_0000),
        1e-4,
        0.1,
        0.5,
        std::f64::consts::FRAC_PI_4,
        -std::f64::consts::FRAC_PI_4,
        f64::from_bits(0x3fe9_21fb_ffff_ffff),
        f64::from_bits(0x3fe9_21fc_0000_0000),
        1.0,
        -1.0,
        1.23456789,
        half_pi,
        -half_pi,
        f64::from_bits(half_pi.to_bits() - 1),
        f64::from_bits(half_pi.to_bits() + 1),
        pi,
        -pi,
        3.0 * half_pi,
        -3.0 * half_pi,
        2.0 * pi,
        -2.0 * pi,
        10.0,
        -10.0,
        100.0,
        -100.0,
        1e5,
        -1e5,
        1e10,
        -1e10,
        1e20,
        -1e20,
        1e100,
        -1e100,
        1e300,
        -1e300,
        f64::MAX,
        -f64::MAX,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NAN,
        f64::from_bits(0xfff8_0000_0000_0000),
        f64::from_bits(0x7ff0_0000_0000_0001),
        f64::from_bits(0xfff8_1234_5678_9abc),
    ];
    for x in edge_cases {
        let (s, c) = det::sin_cos(x);
        assert_eq!(
            s.to_bits(),
            det::sin(x).to_bits(),
            "sin_cos.0 != sin for {x:e} ({:#018x})",
            x.to_bits()
        );
        assert_eq!(
            c.to_bits(),
            det::cos(x).to_bits(),
            "sin_cos.1 != cos for {x:e} ({:#018x})",
            x.to_bits()
        );
    }
    let mut samples = MathSamples(0x9e37_79b9_7f4a_7c15);
    let half_pi_bits = half_pi.to_bits();
    for _ in 0..2048 {
        let pole = f64::from_bits(half_pi_bits + samples.bits() % 32769 - 16384);
        let large = f64::from_bits(samples.bits() % f64::MAX.to_bits());
        let subnormal = f64::from_bits(1 + samples.bits() % ((1_u64 << 52) - 1));
        for x in [
            samples.signed() * 8.0,
            samples.signed() * 1e-8,
            pole,
            -pole,
            large,
            -large,
            subnormal,
            -subnormal,
        ] {
            let (s, c) = det::sin_cos(x);
            assert_eq!(s.to_bits(), det::sin(x).to_bits(), "sin({x:e})");
            assert_eq!(c.to_bits(), det::cos(x).to_bits(), "cos({x:e})");
        }
    }
}

#[test]
fn deterministic_randomseed_canonicalizes_nan_bit_patterns() {
    let limits = crate::Limits::DEFAULT.with_math_mode(crate::MathMode::Deterministic);
    let keys = crate::Keys {
        hash: [11, 22],
        random: 33,
    };
    let mut lua = crate::Lua::new(limits, keys).expect("lua");
    let pos_nan = f64::from_bits(0x7ff8_0000_0000_0000);
    let neg_nan = f64::from_bits(0xfff8_0000_0000_0000);
    let payload_nan = f64::from_bits(0x7ff8_0000_1234_5678);
    lua.set_global("pos_nan", crate::Value::Number(pos_nan))
        .expect("set pos_nan");
    lua.set_global("neg_nan", crate::Value::Number(neg_nan))
        .expect("set neg_nan");
    lua.set_global("payload_nan", crate::Value::Number(payload_nan))
        .expect("set payload_nan");

    let run = |lua: &mut crate::Lua, expr: &str| {
        let script =
            format!("local z = 0.0; math.randomseed({expr}); return math.random(), math.random()");
        lua.exec("nan_seed", script.as_bytes()).expect("exec")
    };
    let a = run(&mut lua, "pos_nan");
    let b = run(&mut lua, "neg_nan");
    let c = run(&mut lua, "payload_nan");
    let d = run(&mut lua, "0.0 / z");
    let e = run(&mut lua, "math.log(-1.0)");
    assert_eq!(
        a, b,
        "positive and negative quiet NaNs must seed identically"
    );
    assert_eq!(a, c, "NaN payloads must seed identically");
    assert_eq!(a, d, "0.0/0.0 must seed identically to canonical NaN");
    assert_eq!(
        a, e,
        "math.log(-1.0) must seed identically to canonical NaN"
    );
}

#[test]
fn default_limits_use_deterministic_math_mode() {
    assert_eq!(
        crate::Limits::DEFAULT.math_mode,
        crate::MathMode::Deterministic
    );
    assert_eq!(crate::MathMode::default(), crate::MathMode::Deterministic);
}

#[test]
fn native_randomseed_also_canonicalizes_nan_bit_patterns() {
    let limits = crate::Limits::DEFAULT.with_math_mode(crate::MathMode::Native);
    let keys = crate::Keys {
        hash: [11, 22],
        random: 33,
    };
    let mut lua = crate::Lua::new(limits, keys).expect("lua");
    let pos_nan = f64::from_bits(0x7ff8_0000_0000_0000);
    let neg_nan = f64::from_bits(0xfff8_0000_0000_0000);
    let payload_nan = f64::from_bits(0x7ff8_0000_1234_5678);
    lua.set_global("pos_nan", crate::Value::Number(pos_nan))
        .expect("set pos_nan");
    lua.set_global("neg_nan", crate::Value::Number(neg_nan))
        .expect("set neg_nan");
    lua.set_global("payload_nan", crate::Value::Number(payload_nan))
        .expect("set payload_nan");

    let run = |lua: &mut crate::Lua, expr: &str| {
        let script = format!("math.randomseed({expr}); return math.random(), math.random()");
        lua.exec("native_nan_seed", script.as_bytes())
            .expect("exec")
    };
    let a = run(&mut lua, "pos_nan");
    let b = run(&mut lua, "neg_nan");
    let c = run(&mut lua, "payload_nan");
    assert_eq!(a, b, "MathMode::Native must canonicalize +/-NaN seeds");
    assert_eq!(a, c, "MathMode::Native must canonicalize NaN payload seeds");
}

#[test]
fn to_bit_returns_zero_for_non_finite_and_hides_nan_payloads() {
    assert_eq!(super::to_bit(f64::from_bits(0x7ff8_0000_0000_0042)), 0);
    assert_eq!(super::to_bit(f64::from_bits(0xfff8_0000_0000_0099)), 0);
    assert_eq!(super::to_bit(f64::from_bits(0x7ff8_0000_1234_5678)), 0);
    assert_eq!(super::to_bit(f64::INFINITY), 0);
    assert_eq!(super::to_bit(f64::NEG_INFINITY), 0);

    let mut lua = crate::Lua::new(
        crate::Limits::DEFAULT,
        crate::Keys {
            hash: [11, 22],
            random: 33,
        },
    )
    .expect("lua");
    lua.set_global(
        "nan_a",
        crate::Value::Number(f64::from_bits(0x7ff8_0000_0000_0042)),
    )
    .expect("set nan_a");
    lua.set_global(
        "nan_b",
        crate::Value::Number(f64::from_bits(0xfff8_0000_0000_0099)),
    )
    .expect("set nan_b");
    let out = lua
        .exec(
            "tobit_nan",
            b"return bit.tobit(nan_a), bit.tobit(nan_b), bit.tobit(math.huge), bit.tobit(-math.huge)",
        )
        .expect("exec");
    assert_eq!(
        out,
        vec![
            crate::Value::Number(0.0),
            crate::Value::Number(0.0),
            crate::Value::Number(0.0),
            crate::Value::Number(0.0),
        ]
    );
}
