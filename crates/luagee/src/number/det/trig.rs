//! Portable `sin`, `cos`, and `tan` using FDLIBM minimax kernels and `rem_pio2`.

use super::rem_pio2::rem_pio2;
use super::{CANON_NAN, hi_word};

const S1: f64 = f64::from_bits(0xbfc5_5555_5555_5549); // -1/3!
const S2: f64 = f64::from_bits(0x3f81_1111_1110_f8a6); //  1/5!
const S3: f64 = f64::from_bits(0xbf2a_01a0_19c1_61d5); // -1/7!
const S4: f64 = f64::from_bits(0x3ec7_1de3_57b1_fe7d); //  1/9!
const S5: f64 = f64::from_bits(0xbe5a_e5e6_8a2b_9ceb); // -1/11!
const S6: f64 = f64::from_bits(0x3de5_d93a_5acf_dcd6); //  1/13!

const C1: f64 = f64::from_bits(0x3fa5_5555_5555_554c); //  1/4!
const C2: f64 = f64::from_bits(0xbf56_c16c_16c1_5177); // -1/6!
const C3: f64 = f64::from_bits(0x3efa_01a0_19cb_1590); //  1/8!
const C4: f64 = f64::from_bits(0xbe92_7e4f_809c_52ad); // -1/10!
const C5: f64 = f64::from_bits(0x3e21_ee9e_bdb4_b1c4); //  1/12!
const C6: f64 = f64::from_bits(0xbda8_fae9_be88_38d4); // -1/14!

const PIO4: f64 = f64::from_bits(0x3fe9_21fb_5444_2d18);
const PIO4LO: f64 = f64::from_bits(0x3c81_a626_3314_5c07);

const T: [f64; 13] = [
    f64::from_bits(0x3fd5_5555_5555_5563),
    f64::from_bits(0x3fc1_1111_1110_fe7a),
    f64::from_bits(0x3fab_a1ba_1bb3_41fe),
    f64::from_bits(0x3f96_64f4_8406_d637),
    f64::from_bits(0x3f82_26e3_e96e_8493),
    f64::from_bits(0x3f6d_6d22_c956_0328),
    f64::from_bits(0x3f57_dbc8_fee0_8315),
    f64::from_bits(0x3f43_44d8_f2f2_6501),
    f64::from_bits(0x3f30_26f7_1a8d_1068),
    f64::from_bits(0x3f14_7e88_a037_92a6),
    f64::from_bits(0x3f12_b80f_32f0_a7e9),
    f64::from_bits(0xbef3_75cb_db60_5373),
    f64::from_bits(0x3efb_2a70_74bf_7ad4),
];

/// FDLIBM `__kernel_sin(x, y)` for `|x| <= pi/4`.
fn kernel_sin(x: f64, y: f64) -> f64 {
    let z = x * x;
    let w = z * z;
    let r = S2 + z * (S3 + z * S4) + z * w * (S5 + z * S6);
    let v = z * x;
    if y == 0.0 {
        x + v * (S1 + z * r)
    } else {
        x - ((z * (0.5 * y - v * r) - y) - v * S1)
    }
}

/// FDLIBM `__kernel_cos(x, y)` for `|x| <= pi/4`.
fn kernel_cos(x: f64, y: f64) -> f64 {
    let z = x * x;
    let w = z * z;
    let r = z * (C1 + z * (C2 + z * C3)) + w * w * (C4 + z * (C5 + z * C6));
    let hz = 0.5 * z;
    let w = 1.0 - hz;
    w + (((1.0 - w) - hz) + (z * r - x * y))
}

/// FDLIBM `__kernel_tan(x, y, odd)` for `|x| <= pi/4`.
fn kernel_tan(mut x: f64, mut y: f64, odd: bool) -> f64 {
    let ix = hi_word(x) & 0x7fff_ffff;
    if ix < 0x3e30_0000 {
        // |x| < 2^-28
        if x == 0.0 && odd {
            return -1.0 / x;
        }
        return if odd { -1.0 / x } else { x };
    }
    let hx = hi_word(x);
    let mut flip = false;
    if ix >= 0x3fe5_9428 {
        // |x| >= 0.67434: reflect around pi/4.
        if (hx >> 31) != 0 {
            x = -x;
            y = -y;
        }
        let z = PIO4 - x;
        let w = PIO4LO - y;
        x = z + w;
        y = 0.0;
        flip = true;
    }
    let z = x * x;
    let w = z * z;
    let r = T[1] + w * (T[3] + w * (T[5] + w * (T[7] + w * (T[9] + w * T[11]))));
    let v = z * (T[2] + w * (T[4] + w * (T[6] + w * (T[8] + w * (T[10] + w * T[12])))));
    let s = z * x;
    let r = y + z * (s * (r + v) + y) + s * T[0];
    let w = x + r;
    if flip {
        let sign = if (hx >> 31) != 0 { -1.0 } else { 1.0 };
        let v_odd = if odd { -1.0 } else { 1.0 };
        let a = v_odd - 2.0 * (x - (w * w / (w + v_odd) - r));
        return sign * a;
    }
    if !odd {
        return w;
    }
    // Compute -1/(x + r) accurately using hi+lo split.
    let z = f64::from_bits(w.to_bits() & 0xffff_ffff_0000_0000);
    let v = r - (z - x);
    let a = -1.0 / w;
    let t = f64::from_bits(a.to_bits() & 0xffff_ffff_0000_0000);
    let s = 1.0 + t * z;
    t + a * (s + t * v)
}

/// Deterministic `sin(x)` using pure IEEE-754 binary64 FDLIBM kernels.
#[must_use]
pub fn sin(x: f64) -> f64 {
    let ix = hi_word(x) & 0x7fff_ffff;
    if ix >= 0x7ff0_0000 {
        return CANON_NAN;
    }
    if ix <= 0x3fe9_21fb {
        if ix < 0x3e50_0000 {
            return x;
        }
        return kernel_sin(x, 0.0);
    }
    let (n, y0, y1) = rem_pio2(x);
    match n & 3 {
        0 => kernel_sin(y0, y1),
        1 => kernel_cos(y0, y1),
        2 => -kernel_sin(y0, y1),
        _ => -kernel_cos(y0, y1),
    }
}

/// Deterministic `cos(x)` using pure IEEE-754 binary64 FDLIBM kernels.
#[must_use]
pub fn cos(x: f64) -> f64 {
    let ix = hi_word(x) & 0x7fff_ffff;
    if ix >= 0x7ff0_0000 {
        return CANON_NAN;
    }
    if ix <= 0x3fe9_21fb {
        if ix < 0x3e46_a09e {
            return 1.0;
        }
        return kernel_cos(x, 0.0);
    }
    let (n, y0, y1) = rem_pio2(x);
    match n & 3 {
        0 => kernel_cos(y0, y1),
        1 => -kernel_sin(y0, y1),
        2 => -kernel_cos(y0, y1),
        _ => kernel_sin(y0, y1),
    }
}

/// Deterministic `(sin(x), cos(x))`, bit-identical to `(sin(x), cos(x))` with a single `rem_pio2` reduction.
#[must_use]
pub fn sin_cos(x: f64) -> (f64, f64) {
    let ix = hi_word(x) & 0x7fff_ffff;
    if ix >= 0x7ff0_0000 {
        return (CANON_NAN, CANON_NAN);
    }
    if ix <= 0x3fe9_21fb {
        let s = if ix < 0x3e50_0000 {
            x
        } else {
            kernel_sin(x, 0.0)
        };
        let c = if ix < 0x3e46_a09e {
            1.0
        } else {
            kernel_cos(x, 0.0)
        };
        return (s, c);
    }
    let (n, y0, y1) = rem_pio2(x);
    let s = kernel_sin(y0, y1);
    let c = kernel_cos(y0, y1);
    match n & 3 {
        0 => (s, c),
        1 => (c, -s),
        2 => (-s, -c),
        _ => (-c, s),
    }
}

/// Deterministic `tan(x)` using pure IEEE-754 binary64 FDLIBM kernels.
#[must_use]
pub fn tan(x: f64) -> f64 {
    let ix = hi_word(x) & 0x7fff_ffff;
    if ix >= 0x7ff0_0000 {
        return CANON_NAN;
    }
    if ix <= 0x3fe9_21fb {
        return kernel_tan(x, 0.0, false);
    }
    let (n, y0, y1) = rem_pio2(x);
    kernel_tan(y0, y1, (n & 1) != 0)
}
