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
