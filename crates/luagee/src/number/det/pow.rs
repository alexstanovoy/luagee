//! Portable `pow(x, y)` using FDLIBM extended-precision `log2`/`exp2` and IEEE-754 special cases.

use super::{
    CANON_NAN, fast_two_sum, from_words, hi_word, lo_word, scalbn, with_hi_word, with_lo_word,
};

const BP: [f64; 2] = [1.0, 1.5];
const DP_H: [f64; 2] = [0.0, f64::from_bits(0x3fe2_b803_4000_0000)];
const DP_L: [f64; 2] = [0.0, f64::from_bits(0x3e4c_fdeb_43cf_d006)];

const L1: f64 = f64::from_bits(0x3fe3_3333_3333_3303);
const L2: f64 = f64::from_bits(0x3fdb_6db6_db6f_abff);
const L3: f64 = f64::from_bits(0x3fd5_5555_518f_264d);
const L4: f64 = f64::from_bits(0x3fd1_7460_a91d_4101);
const L5: f64 = f64::from_bits(0x3fcd_864a_93c9_db65);
const L6: f64 = f64::from_bits(0x3fca_7e28_4a45_4eef);

const P1: f64 = f64::from_bits(0x3fc5_5555_5555_553e);
const P2: f64 = f64::from_bits(0xbf66_c16c_16be_bd93);
const P3: f64 = f64::from_bits(0x3f11_566a_af25_de2c);
const P4: f64 = f64::from_bits(0xbebb_bd41_c5d2_6bf1);
const P5: f64 = f64::from_bits(0x3e66_3769_72be_a4d0);

const LG2: f64 = f64::from_bits(0x3fe6_2e42_fefa_39ef);
const LG2_H: f64 = f64::from_bits(0x3fe6_2e43_0000_0000);
const LG2_L: f64 = f64::from_bits(0xbe20_5c61_0ca8_6c39);
const OV_T: f64 = f64::from_bits(0x3c97_1547_652b_82fe);
const CP: f64 = f64::from_bits(0x3fee_c709_dc3a_03fd); // 2/(3*ln2)
const CP_H: f64 = f64::from_bits(0x3fee_c709_0000_0000);
const CP_L: f64 = f64::from_bits(0x3e9b_8740_7fae_93f8); // cp - cp_h
const IVLN2: f64 = f64::from_bits(0x3ff7_1547_652b_82fe);
const IVLN2_H: f64 = f64::from_bits(0x3ff7_1547_6000_0000);
const IVLN2_L: f64 = f64::from_bits(0x3e54_ae0b_f85d_df44);
const TWO53: f64 = f64::from_bits(0x4340_0000_0000_0000);

/// Classifies `y` when finite: `0` not integer, `1` odd integer, `2` even integer.
fn classify_int(y: f64) -> u8 {
    let iy = hi_word(y) & 0x7fff_ffff;
    let ly = lo_word(y);
    if iy >= 0x4340_0000 {
        return 2; // |y| >= 2^53: always an even integer.
    }
    if iy < 0x3ff0_0000 {
        return 0; // |y| < 1
    }
    let k = ((iy >> 20) as i32) - 1023;
    if k > 20 {
        let j = ly >> (52 - k);
        if (j << (52 - k)) == ly {
            return if (j & 1) != 0 { 1 } else { 2 };
        }
        0
    } else if ly == 0 {
        let j = iy >> (20 - k);
        if (j << (20 - k)) == iy {
            return if (j & 1) != 0 { 1 } else { 2 };
        }
        0
    } else {
        0
    }
}

/// Handles IEEE-754 special cases (`y == 0`, NaNs, infinities, `x == 0`, `|x| == 1`, negative `x`).
fn pow_special(x: f64, y: f64) -> Option<f64> {
    if y == 0.0 {
        return Some(1.0);
    }
    if x == 1.0 {
        return Some(1.0);
    }
    if x.is_nan() || y.is_nan() {
        return Some(CANON_NAN);
    }
    let y_int = if y.is_infinite() { 0 } else { classify_int(y) };
    if y.is_infinite() {
        let ax = x.abs();
        if ax == 1.0 {
            return Some(1.0);
        }
        let gt_one = ax > 1.0;
        let y_pos = y.is_sign_positive();
        return Some(if gt_one == y_pos { f64::INFINITY } else { 0.0 });
    }
    if x == 0.0 || x.is_infinite() {
        let neg_odd = x.is_sign_negative() && y_int == 1;
        let result = if (x == 0.0) == (y < 0.0) {
            f64::INFINITY
        } else {
            0.0
        };
        return Some(if neg_odd { -result } else { result });
    }
    if y == 1.0 {
        return Some(x);
    }
    if y == -1.0 {
        return Some(1.0 / x);
    }
    if y == 2.0 {
        return Some(x * x);
    }
    if y == 0.5 && x >= 0.0 {
        return Some(x.sqrt());
    }
    if x < 0.0 && y_int == 0 {
        return Some(CANON_NAN);
    }
    None
}

/// Extended-precision `log2(|x|)` returning `(p_h, p_l)` with `p_h + p_l ≈ log2(|x|)` to ~64 bits.
fn log2_hilo(ax: f64) -> (f64, f64) {
    let mut hx = hi_word(ax) as i32;
    let lx = lo_word(ax);
    let mut n = 0i32;
    let mut ax = ax;
    if hx < 0x0010_0000 {
        ax *= TWO53;
        n -= 53;
        hx = hi_word(ax) as i32;
    }
    n += (hx >> 20) - 1023;
    let j = hx & 0x000f_ffff;
    let mut ix = j | 0x3ff0_0000;
    let k = if j <= 0x3988e {
        0
    } else if j < 0xbb67a {
        1
    } else {
        n += 1;
        ix -= 0x0010_0000;
        0
    };
    ax = from_words(ix as u32, lx);

    let u = ax - BP[k];
    let v = 1.0 / (ax + BP[k]);
    let ss = u * v;
    let s2 = ss * ss;
    let s_h = with_lo_word(ss, 0);
    let t_h = from_words(
        (((ix >> 1) | 0x2000_0000) + 0x0008_0000 + ((k as i32) << 18)) as u32,
        0,
    );
    let t_l = ax - (t_h - BP[k]);
    let s_l = v * ((u - s_h * t_h) - s_h * t_l);

    let r =
        s2 * s2 * (L1 + s2 * (L2 + s2 * (L3 + s2 * (L4 + s2 * (L5 + s2 * L6))))) + s_l * (s_h + ss);
    let s2 = s_h * s_h;
    let t_h = with_lo_word(3.0 + s2 + r, 0);
    let t_l = r - ((t_h - 3.0) - s2);
    let u_h = s_h * t_h;
    let u_l = s_l * t_h + t_l * ss;
    let p_h = with_lo_word(u_h + u_l, 0);
    let p_l = u_l - (p_h - u_h);

    let z_h = CP_H * p_h;
    let z_l = CP_L * p_h + p_l * CP + DP_L[k];
    let t = f64::from(n);
    let t1 = with_lo_word(((z_h + z_l) + DP_H[k]) + t, 0);
    let t2 = z_l - (((t1 - t) - DP_H[k]) - z_h);
    (t1, t2)
}

/// Computes `2^(p_h + p_l)` with exact overflow/underflow handling.
fn exp2_hilo(p_h: f64, p_l: f64) -> f64 {
    let mut z = p_h + p_l;
    let j = hi_word(z) as i32;
    let i = lo_word(z);
    if j >= 0x4090_0000 {
        if ((j - 0x4090_0000) | (i as i32)) != 0 {
            return f64::INFINITY;
        }
        if p_h + OV_T > z - p_l {
            return f64::INFINITY;
        }
    } else if (j & 0x7fff_ffff) >= 0x4090_cc00
        && ((j & 0x7fff_ffff) > 0x4090_cc00 || i != 0 || p_l <= z - p_h)
    {
        return 0.0;
    }
    let ix = j & 0x7fff_ffff;
    let n = if ix > 0x3fe0_0000 {
        let mut n = j + (0x0010_0000 >> ((ix >> 20) - 1022).min(20));
        let k = ((n & 0x7fff_ffff) >> 20) - 1023;
        let t = from_words((n & !(0x000f_ffff >> k)) as u32, 0);
        let n_int = ((n & 0x000f_ffff) | 0x0010_0000) >> (20 - k);
        n = if j < 0 { -n_int } else { n_int };
        let (s, e) = fast_two_sum(p_h - t, p_l);
        z = s;
        let t_rem = e;
        let t_ln = z * LG2_H + (z * LG2_L + t_rem * LG2);
        let r = t_ln * t_ln;
        let c = t_ln - r * (P1 + r * (P2 + r * (P3 + r * (P4 + r * P5))));
        let y = 1.0 - ((t_ln * c) / (c - 2.0) - t_ln);
        return scalbn(y, n);
    } else {
        0
    };
    let t = p_l * LG2 + p_h * LG2_L;
    let z = p_h * LG2_H + t;
    let r = z * z;
    let c = z - r * (P1 + r * (P2 + r * (P3 + r * (P4 + r * P5))));
    let y = 1.0 - ((z * c) / (c - 2.0) - z);
    let _ = (n, IVLN2, IVLN2_H, IVLN2_L, with_hi_word);
    y
}

pub(crate) fn pow(x: f64, y: f64) -> f64 {
    if let Some(special) = pow_special(x, y) {
        return special;
    }
    let neg_result = x < 0.0 && classify_int(y) == 1;
    let ax = x.abs();
    let (t1, t2) = log2_hilo(ax);
    let y1 = with_lo_word(y, 0);
    let p_l = (y - y1) * t1 + y * t2;
    let p_h = y1 * t1;
    let res = exp2_hilo(p_h, p_l);
    if neg_result { -res } else { res }
}
