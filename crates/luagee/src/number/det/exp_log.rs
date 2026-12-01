//! Portable `exp`, `expm1`, `ln`, `log10`, `sinh`, `cosh`, and `tanh` (FDLIBM algorithms).

use super::{CANON_NAN, hi_word, scalbn, with_hi_word};

const LN2_HI: f64 = f64::from_bits(0x3fe6_2e42_fee0_0000);
const LN2_LO: f64 = f64::from_bits(0x3dea_39ef_3579_3c76);
const INV_LN2: f64 = f64::from_bits(0x3ff7_1547_652b_82fe);

const EXP_P1: f64 = f64::from_bits(0x3fc5_5555_5555_553e);
const EXP_P2: f64 = f64::from_bits(0xbf66_c16c_16be_bd93);
const EXP_P3: f64 = f64::from_bits(0x3f11_566a_af25_de2c);
const EXP_P4: f64 = f64::from_bits(0xbebb_bd41_c5d2_6bf1);
const EXP_P5: f64 = f64::from_bits(0x3e66_3769_72be_a4d0);

const Q1: f64 = f64::from_bits(0xbfa1_1111_1111_10f4);
const Q2: f64 = f64::from_bits(0x3f5a_01a0_19fe_5585);
const Q3: f64 = f64::from_bits(0xbf14_ce19_9eaa_dbb7);
const Q4: f64 = f64::from_bits(0x3ed0_cfca_86e6_5239);
const Q5: f64 = f64::from_bits(0xbe8a_fdb7_6e09_c32d);

const LG1: f64 = f64::from_bits(0x3fe5_5555_5555_5593);
const LG2: f64 = f64::from_bits(0x3fd9_9999_9997_fa04);
const LG3: f64 = f64::from_bits(0x3fd2_4924_9422_9359);
const LG4: f64 = f64::from_bits(0x3fcc_71c5_1d8e_78af);
const LG5: f64 = f64::from_bits(0x3fc7_4664_96cb_03de);
const LG6: f64 = f64::from_bits(0x3fc3_9a09_d078_c69f);
const LG7: f64 = f64::from_bits(0x3fc2_f112_df3e_5244);

const IVLN10_HI: f64 = f64::from_bits(0x3fdb_cb7b_1520_0000);
const IVLN10_LO: f64 = f64::from_bits(0x3dbb_9438_ca9a_add5);
const LOG10_2HI: f64 = f64::from_bits(0x3fd3_4413_509f_6000);
const LOG10_2LO: f64 = f64::from_bits(0x3d59_fef3_11f1_2b36);

const OVERFLOW_THRESHOLD: f64 = f64::from_bits(0x4086_2e42_fefa_39ef); // 709.782712893384
const UNDERFLOW_THRESHOLD: f64 = f64::from_bits(0xc087_4910_d52d_3051); // -745.1332191019411

/// Deterministic `exp(x)`.
#[must_use]
pub fn exp(x: f64) -> f64 {
    if x.is_nan() {
        return CANON_NAN;
    }
    if x > OVERFLOW_THRESHOLD {
        return f64::INFINITY;
    }
    if x < UNDERFLOW_THRESHOLD {
        return 0.0;
    }
    let ix = hi_word(x) & 0x7fff_ffff;
    if ix < 0x3e30_0000 {
        return 1.0 + x;
    }
    let (k, hi, lo) = reduce_ln2(x, ix);
    let r = hi - lo;
    let t = r * r;
    let c = r - t * (EXP_P1 + t * (EXP_P2 + t * (EXP_P3 + t * (EXP_P4 + t * EXP_P5))));
    let y = if k == 0 {
        1.0 - ((r * c) / (c - 2.0) - r)
    } else {
        1.0 - ((lo - (r * c) / (2.0 - c)) - hi)
    };
    if k == 0 { y } else { scalbn(y, k) }
}

/// Returns `x = k*ln(2) + hi - lo`, retaining the rounding correction in `lo`.
fn reduce_ln2(x: f64, ix: u32) -> (i32, f64, f64) {
    if ix <= 0x3fd6_2e42 {
        return (0, x, 0.0);
    }
    let negative = x.is_sign_negative();
    let k = if ix < 0x3ff0_a2b2 {
        if negative { -1 } else { 1 }
    } else {
        (INV_LN2 * x + if negative { -0.5 } else { 0.5 }) as i32
    };
    let scale = f64::from(k);
    (k, x - scale * LN2_HI, scale * LN2_LO)
}

// Adapted from FDLIBM s_expm1.c (https://netlib.org/fdlibm/s_expm1.c).
// Copyright (C) 2004 by Sun Microsystems, Inc. All rights reserved.
// Permission to use, copy, modify, and distribute this software is freely
// granted, provided that this notice is preserved.
pub(super) fn expm1(x: f64) -> f64 {
    if x.is_nan() {
        return CANON_NAN;
    }
    if x > OVERFLOW_THRESHOLD {
        return f64::INFINITY;
    }
    let ix = hi_word(x) & 0x7fff_ffff;
    if x.is_sign_negative() && ix >= 0x4043_687a {
        return -1.0;
    }
    if ix < 0x3c90_0000 {
        return x;
    }

    let (k, hi, lo) = reduce_ln2(x, ix);
    let r = hi - lo;
    let half = 0.5 * r;
    let square = r * half;
    let poly = 1.0 + square * (Q1 + square * (Q2 + square * (Q3 + square * (Q4 + square * Q5))));
    let t = 3.0 - poly * half;
    let error = square * ((poly - t) / (6.0 - r * t));
    if k == 0 {
        return r - (r * error - square);
    }

    let correction = (hi - r) - lo;
    let error = (r * (error - correction) - correction) - square;
    match k {
        -1 => 0.5 * (r - error) - 0.5,
        1 if r < -0.25 => 2.0 * ((r + 0.5) - error),
        1 => 1.0 + 2.0 * (r - error),
        ..=-2 | 57.. => scalbn(1.0 - (error - r), k) - 1.0,
        2..=19 => scalbn((1.0 - scalbn(1.0, -k)) - (error - r), k),
        _ => scalbn(1.0 + (r - (error + scalbn(1.0, -k))), k),
    }
}

/// Core `ln` decomposition for finite positive `x`, returning `(k, hfsq, f, r)`.
fn ln_decompose(mut x: f64) -> (i32, f64, f64, f64) {
    let mut hx = hi_word(x) as i32;
    let mut k = 0i32;
    if hx < 0x0010_0000 {
        k -= 54;
        x *= f64::from_bits(0x4350_0000_0000_0000); // 2^54
        hx = hi_word(x) as i32;
    }
    k += (hx >> 20) - 1023;
    hx &= 0x000f_ffff;
    let i = (hx + 0x95f64) & 0x10_0000;
    x = with_hi_word(x, (hx | (i ^ 0x3ff0_0000)) as u32);
    k += i >> 20;
    let f = x - 1.0;
    let hfsq = 0.5 * f * f;
    let s = f / (2.0 + f);
    let z = s * s;
    let w = z * z;
    let t1 = w * (LG2 + w * (LG4 + w * LG6));
    let t2 = z * (LG1 + w * (LG3 + w * (LG5 + w * LG7)));
    let r = t2 + t1;
    (k, hfsq, f, s * (hfsq + r))
}

/// Deterministic natural logarithm `ln(x)`.
#[must_use]
pub fn ln(x: f64) -> f64 {
    if x.is_nan() || x < 0.0 {
        return CANON_NAN;
    }
    if x == 0.0 {
        return f64::NEG_INFINITY;
    }
    if x.is_infinite() {
        return f64::INFINITY;
    }
    let (k, hfsq, f, s_term) = ln_decompose(x);
    let dk = f64::from(k);
    if k == 0 {
        f - (hfsq - s_term)
    } else {
        dk * LN2_HI - ((hfsq - (s_term + dk * LN2_LO)) - f)
    }
}

/// Deterministic base-10 logarithm `log10(x)`.
#[must_use]
pub fn log10(x: f64) -> f64 {
    if x.is_nan() || x < 0.0 {
        return CANON_NAN;
    }
    if x == 0.0 {
        return f64::NEG_INFINITY;
    }
    if x.is_infinite() {
        return f64::INFINITY;
    }
    let (k, hfsq, f, s_term) = ln_decompose(x);
    let y = f64::from(k);
    let val_hi = f64::from_bits((f - hfsq).to_bits() & 0xffff_ffff_0000_0000);
    let val_lo = (f - val_hi) - hfsq + s_term;
    let hi = val_hi * IVLN10_HI;
    let lo = val_lo * (IVLN10_HI + IVLN10_LO) + val_hi * IVLN10_LO;
    y * LOG10_2LO + lo + hi + y * LOG10_2HI
}

/// Deterministic `sinh(x)`.
#[must_use]
pub fn sinh(x: f64) -> f64 {
    if x.is_nan() {
        return CANON_NAN;
    }
    let hx = hi_word(x);
    let ix = hx & 0x7fff_ffff;
    if ix >= 0x7ff0_0000 {
        return x;
    }
    let h = if (hx >> 31) != 0 { -0.5 } else { 0.5 };
    let ax = x.abs();
    if ix < 0x4036_0000 {
        // |x| < 22
        if ix < 0x3e30_0000 {
            return x;
        }
        let t = expm1(ax);
        if ix < 0x3ff0_0000 {
            return h * (2.0 * t - t * t / (t + 1.0));
        }
        return h * (t + t / (t + 1.0));
    }
    if ix < 0x4086_2e42 {
        return h * exp(ax);
    }
    if ax <= 710.475_860_073_943_9 {
        let w = exp(0.5 * ax);
        return (h * w) * w;
    }
    if (hx >> 31) != 0 {
        f64::NEG_INFINITY
    } else {
        f64::INFINITY
    }
}

/// Deterministic `cosh(x)`.
#[must_use]
pub fn cosh(x: f64) -> f64 {
    if x.is_nan() {
        return CANON_NAN;
    }
    let ix = hi_word(x) & 0x7fff_ffff;
    if ix >= 0x7ff0_0000 {
        return f64::INFINITY;
    }
    let ax = x.abs();
    if ix < 0x3fd6_2e42 {
        let t = expm1(ax);
        let w = 1.0 + t;
        if ix < 0x3c80_0000 {
            return 1.0;
        }
        return 1.0 + (t * t) / (w + w);
    }
    if ix < 0x4036_0000 {
        let t = exp(ax);
        return 0.5 * t + 0.5 / t;
    }
    if ix < 0x4086_2e42 {
        return 0.5 * exp(ax);
    }
    if ax <= 710.475_860_073_943_9 {
        let w = exp(0.5 * ax);
        return (0.5 * w) * w;
    }
    f64::INFINITY
}

/// Deterministic `tanh(x)`.
#[must_use]
pub fn tanh(x: f64) -> f64 {
    if x.is_nan() {
        return CANON_NAN;
    }
    let hx = hi_word(x);
    let ix = hx & 0x7fff_ffff;
    if ix >= 0x7ff0_0000 {
        return if (hx >> 31) != 0 { -1.0 } else { 1.0 };
    }
    let ax = x.abs();
    let z = if ix < 0x4036_0000 {
        if ix < 0x3c80_0000 {
            return x;
        }
        if ix >= 0x3ff0_0000 {
            let t = expm1(2.0 * ax);
            1.0 - 2.0 / (t + 2.0)
        } else {
            let t = expm1(-2.0 * ax);
            -t / (t + 2.0)
        }
    } else {
        1.0
    };
    if (hx >> 31) != 0 { -z } else { z }
}
