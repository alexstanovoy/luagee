//! Portable `atan`, `atan2`, `asin`, and `acos` using FDLIBM rational and minimax approximations.

use super::{CANON_NAN, hi_word, lo_word, with_lo_word};

const PI: f64 = f64::from_bits(0x4009_21fb_5444_2d18);
const PI_LO: f64 = f64::from_bits(0x3ca1_a626_3314_5c07);
const PIO2_HI: f64 = f64::from_bits(0x3ff9_21fb_5444_2d18);
const PIO2_LO: f64 = f64::from_bits(0x3c91_a626_3314_5c07);
const PIO4_HI: f64 = f64::from_bits(0x3fe9_21fb_5444_2d18);

const ATAN_HI: [f64; 4] = [
    f64::from_bits(0x3fdd_ac67_0561_bb4f), // atan(0.5)
    f64::from_bits(0x3fe9_21fb_5444_2d18), // atan(1.0)
    f64::from_bits(0x3fef_730b_d281_f69b), // atan(1.5)
    f64::from_bits(0x3ff9_21fb_5444_2d18), // atan(inf)
];

const ATAN_LO: [f64; 4] = [
    f64::from_bits(0x3c7a_2b7f_222f_65e2),
    f64::from_bits(0x3c81_a626_3314_5c07),
    f64::from_bits(0x3c70_0788_7af0_cbbd),
    f64::from_bits(0x3c91_a626_3314_5c07),
];

const AT: [f64; 11] = [
    f64::from_bits(0x3fd5_5555_5555_550d),
    f64::from_bits(0xbfc9_9999_9998_ebc4),
    f64::from_bits(0x3fc2_4924_9200_83ff),
    f64::from_bits(0xbfbc_71c6_fe23_1671),
    f64::from_bits(0x3fb7_45cd_c54c_206e),
    f64::from_bits(0xbfb3_b0f2_af74_9a6d),
    f64::from_bits(0x3fb1_0d66_a0d0_3d51),
    f64::from_bits(0xbfad_de2d_52de_fd9a),
    f64::from_bits(0x3fa9_7b4b_2476_0deb),
    f64::from_bits(0xbfa2_b444_2c6a_6c2f),
    f64::from_bits(0x3f90_ad3a_e322_da11),
];

const PS0: f64 = f64::from_bits(0x3fc5_5555_5555_5555);
const PS1: f64 = f64::from_bits(0xbfd4_d612_03eb_6f7d);
const PS2: f64 = f64::from_bits(0x3fc9_c155_0e88_4455);
const PS3: f64 = f64::from_bits(0xbfa4_8228_b568_8f3b);
const PS4: f64 = f64::from_bits(0x3f49_efe0_7501_b288);
const PS5: f64 = f64::from_bits(0x3f02_3de1_0dfd_7706);

const QS1: f64 = f64::from_bits(0xc003_3a27_1c8a_2d4b);
const QS2: f64 = f64::from_bits(0x4000_2ae5_9c59_8ac8);
const QS3: f64 = f64::from_bits(0xbfe6_066c_1b8d_0159);
const QS4: f64 = f64::from_bits(0x3fb3_b8c5_b12e_9282);

#[inline]
fn asin_poly(z: f64) -> f64 {
    let p = z * (PS0 + z * (PS1 + z * (PS2 + z * (PS3 + z * (PS4 + z * PS5)))));
    let q = 1.0 + z * (QS1 + z * (QS2 + z * (QS3 + z * QS4)));
    p / q
}

/// Deterministic `atan(x)`.
#[must_use]
pub fn atan(x: f64) -> f64 {
    if x.is_nan() {
        return CANON_NAN;
    }
    let hx = hi_word(x);
    let ix = hx & 0x7fff_ffff;
    if ix >= 0x4410_0000 {
        // |x| >= 2^66 or inf
        let r = ATAN_HI[3] + ATAN_LO[3];
        return if (hx >> 31) != 0 { -r } else { r };
    }
    let mut x = x.abs();
    let id: i32;
    if ix < 0x3fdc_0000 {
        if ix < 0x3e40_0000 {
            return if (hx >> 31) != 0 { -x } else { x };
        }
        id = -1;
    } else if ix < 0x3ff3_0000 {
        if ix < 0x3fe6_0000 {
            id = 0;
            x = (2.0 * x - 1.0) / (2.0 + x);
        } else {
            id = 1;
            x = (x - 1.0) / (x + 1.0);
        }
    } else if ix < 0x4003_8000 {
        id = 2;
        x = (x - 1.5) / (1.0 + 1.5 * x);
    } else {
        id = 3;
        x = -1.0 / x;
    }
    let z = x * x;
    let w = z * z;
    let s1 = z * (AT[0] + w * (AT[2] + w * (AT[4] + w * (AT[6] + w * (AT[8] + w * AT[10])))));
    let s2 = w * (AT[1] + w * (AT[3] + w * (AT[5] + w * (AT[7] + w * AT[9]))));
    let out = if id < 0 {
        x - x * (s1 + s2)
    } else {
        let i = id as usize;
        ATAN_HI[i] - ((x * (s1 + s2) - ATAN_LO[i]) - x)
    };
    if (hx >> 31) != 0 { -out } else { out }
}

/// Deterministic `atan2(y, x)`.
#[must_use]
pub fn atan2(y: f64, x: f64) -> f64 {
    if x.is_nan() || y.is_nan() {
        return CANON_NAN;
    }
    let hx = hi_word(x);
    let lx = lo_word(x);
    let hy = hi_word(y);
    let ly = lo_word(y);
    let ix = hx & 0x7fff_ffff;
    let iy = hy & 0x7fff_ffff;
    if ((ix.wrapping_sub(0x3ff0_0000)) | lx) == 0 && (hx >> 31) == 0 {
        return atan(y); // x == 1.0
    }
    let m = (((hy >> 31) & 1) | (((hx >> 31) & 1) << 1)) as u8;
    if (iy | ly) == 0 {
        return match m {
            0 | 1 => y,
            2 => PI,
            _ => -PI,
        };
    }
    if (ix | lx) == 0 {
        return if (hy >> 31) != 0 { -PIO2_HI } else { PIO2_HI };
    }
    if ix == 0x7ff0_0000 {
        return if iy == 0x7ff0_0000 {
            match m {
                0 => PIO4_HI,
                1 => -PIO4_HI,
                2 => 3.0 * PIO4_HI,
                _ => -3.0 * PIO4_HI,
            }
        } else {
            match m {
                0 => 0.0,
                1 => -0.0,
                2 => PI,
                _ => -PI,
            }
        };
    }
    if iy == 0x7ff0_0000 {
        return if (hy >> 31) != 0 { -PIO2_HI } else { PIO2_HI };
    }
    let k = ((iy as i32) - (ix as i32)) >> 20;
    let z = if k > 60 {
        PIO2_HI + 0.5 * PI_LO
    } else if (hx >> 31) != 0 && k < -60 {
        0.0
    } else {
        atan((y / x).abs())
    };
    match m {
        0 => z,
        1 => -z,
        2 => PI - (z - PI_LO),
        _ => (z - PI_LO) - PI,
    }
}

/// Deterministic `asin(x)`.
#[must_use]
pub fn asin(x: f64) -> f64 {
    if x.is_nan() {
        return CANON_NAN;
    }
    let hx = hi_word(x);
    let ix = hx & 0x7fff_ffff;
    if ix >= 0x3ff0_0000 {
        if ((ix - 0x3ff0_0000) | lo_word(x)) == 0 {
            return x * PIO2_HI + x * PIO2_LO;
        }
        return CANON_NAN;
    }
    if ix < 0x3fe0_0000 {
        if ix < 0x3e40_0000 {
            return x;
        }
        return x + x * asin_poly(x * x);
    }
    let w = 1.0 - x.abs();
    let t = w * 0.5;
    let s = t.sqrt();
    let out = if ix >= 0x3fef_3333 {
        PIO2_HI - (2.0 * (s + s * asin_poly(t)) - PIO2_LO)
    } else {
        let w_hi = with_lo_word(s, 0);
        let c = (t - w_hi * w_hi) / (s + w_hi);
        let p = 2.0 * s * asin_poly(t) - (PIO2_LO - 2.0 * c);
        let q = PIO4_HI - 2.0 * w_hi;
        PIO4_HI - (p - q)
    };
    if (hx >> 31) != 0 { -out } else { out }
}

/// Deterministic `acos(x)`.
#[must_use]
pub fn acos(x: f64) -> f64 {
    if x.is_nan() {
        return CANON_NAN;
    }
    let hx = hi_word(x);
    let ix = hx & 0x7fff_ffff;
    if ix >= 0x3ff0_0000 {
        if ((ix - 0x3ff0_0000) | lo_word(x)) == 0 {
            return if (hx >> 31) != 0 { PI + PI_LO } else { 0.0 };
        }
        return CANON_NAN;
    }
    if ix < 0x3fe0_0000 {
        if ix <= 0x3c60_0000 {
            return PIO2_HI + PIO2_LO;
        }
        return PIO2_HI - (x - (PIO2_LO - x * asin_poly(x * x)));
    }
    if (hx >> 31) != 0 {
        let z = (1.0 + x) * 0.5;
        let s = z.sqrt();
        let w = asin_poly(z) * s - PIO2_LO;
        return PI - 2.0 * (s + w);
    }
    let z = (1.0 - x) * 0.5;
    let s = z.sqrt();
    let df = with_lo_word(s, 0);
    let c = (z - df * df) / (s + df);
    let w = asin_poly(z) * s + c;
    2.0 * (df + w)
}
