//! Argument reduction modulo `pi/2` (FDLIBM Cody-Waite + exact `u128` Payne-Hanek for large angles).

use super::{fast_two_sum, hi_word, lo_word, scalbn};

const INV_PIO2: f64 = f64::from_bits(0x3fe4_5f30_6dc9_c883); // 2/pi
const PIO2_1: f64 = f64::from_bits(0x3ff9_21fb_5440_0000);
const PIO2_1T: f64 = f64::from_bits(0x3dd0_b461_1a62_6331);
const PIO2_2: f64 = f64::from_bits(0x3dd0_b461_1a60_0000);
const PIO2_2T: f64 = f64::from_bits(0x3ba3_198a_2e03_7073);
const PIO2_3: f64 = f64::from_bits(0x3ba3_198a_2e00_0000);
const PIO2_3T: f64 = f64::from_bits(0x397b_839a_2520_49c1);
const PIO2_HI: f64 = f64::from_bits(0x3ff9_21fb_5444_2d18);
const PIO2_LO: f64 = f64::from_bits(0x3c91_a626_3314_5c07);

/// 1280 fractional bits of `2/pi` in big-endian `u64` words (bit 0 = MSB of word 0 = `2^-1`).
const TWO_OVER_PI: [u64; 20] = [
    0xa2f9_836e_4e44_1529,
    0xfc27_57d1_f534_ddc0,
    0xdb62_9599_3c43_9041,
    0xfe51_63ab_debb_c561,
    0xb724_6e3a_424d_d2e0,
    0x0649_2eea_09d1_921c,
    0xfe1d_eb1c_b129_a73e,
    0xe882_35f5_2ebb_4484,
    0xe99c_7026_b45f_7e41,
    0x3991_d639_8353_39f4,
    0x9c84_5f8b_bdf9_283b,
    0x1ff8_97ff_de05_980f,
    0xef2f_118b_5a0a_6d1f,
    0x6d36_7ecf_27cb_09b7,
    0x4f46_3f66_9e5f_ea2d,
    0x7527_bac7_ebe5_f17b,
    0x3d07_39f7_8a52_92ea,
    0x6bfb_5fb1_1f8d_5d08,
    0x5603_3046_fc7b_6bab,
    0xf0cf_bc20_9af4_361d,
];

/// Reduces finite `x` modulo `pi/2`: returns `(quadrant, y0, y1)` with `x ≈ quadrant * (pi/2) + y0 + y1`.
pub(super) fn rem_pio2(x: f64) -> (i32, f64, f64) {
    let ix = hi_word(x) & 0x7fff_ffff;
    if ix <= 0x3fe9_21fb {
        return (0, x, 0.0);
    }
    if ix <= 0x400f_6a7a {
        return rem_pio2_small(x, ix);
    }
    if ix <= 0x4139_21fb {
        return rem_pio2_medium(x);
    }
    rem_pio2_large(x)
}

fn rem_pio2_small(x: f64, ix: u32) -> (i32, f64, f64) {
    let neg = x.is_sign_negative();
    let ax = x.abs();
    if ix == 0x3ff9_21fb && lo_word(x) == 0x5444_2d18 {
        let (y0, y1) = reduce_one_pio2(ax);
        return if neg { (-1, -y0, -y1) } else { (1, y0, y1) };
    }
    if ix <= 0x4002_d97c {
        let (y0, y1) = reduce_one_pio2(ax);
        if neg { (-1, -y0, -y1) } else { (1, y0, y1) }
    } else {
        let (y0, y1) = reduce_n_pio2(ax, 2.0);
        if neg { (-2, -y0, -y1) } else { (2, y0, y1) }
    }
}

fn reduce_one_pio2(ax: f64) -> (f64, f64) {
    let r = ax - PIO2_1;
    let mut y0 = r - PIO2_1T;
    let mut y1 = (r - y0) - PIO2_1T;
    if hi_word(ax).saturating_sub(hi_word(y0) & 0x7fff_ffff) > (16 << 20) {
        let t = r;
        let w = PIO2_2;
        let r2 = t - w;
        let w2 = PIO2_2T - ((t - r2) - w);
        y0 = r2 - w2;
        y1 = (r2 - y0) - w2;
    }
    (y0, y1)
}

fn reduce_n_pio2(ax: f64, fn_val: f64) -> (f64, f64) {
    let mut r = ax - fn_val * PIO2_1;
    let mut w = fn_val * PIO2_1T;
    let mut y0 = r - w;
    let hx = hi_word(ax);
    let mut i = (hx & 0x7fff_ffff).saturating_sub(hi_word(y0) & 0x7fff_ffff);
    if i > (16 << 20) {
        let t = r;
        w = fn_val * PIO2_2;
        r = t - w;
        w = fn_val * PIO2_2T - ((t - r) - w);
        y0 = r - w;
        i = (hx & 0x7fff_ffff).saturating_sub(hi_word(y0) & 0x7fff_ffff);
        if i > (49 << 20) {
            let t = r;
            w = fn_val * PIO2_3;
            r = t - w;
            w = fn_val * PIO2_3T - ((t - r) - w);
            y0 = r - w;
        }
    }
    let y1 = (r - y0) - w;
    (y0, y1)
}

fn rem_pio2_medium(x: f64) -> (i32, f64, f64) {
    let neg = x.is_sign_negative();
    let ax = x.abs();
    let n = (ax * INV_PIO2 + 0.5) as i32;
    let (y0, y1) = reduce_n_pio2(ax, f64::from(n));
    if neg { (-n, -y0, -y1) } else { (n, y0, y1) }
}

/// Extracts 192 bits of `TWO_OVER_PI` starting at bit index `k0` (MSB first: `[c2, c1, c0]`).
fn two_over_pi_chunk(k0: usize) -> [u64; 3] {
    let word = k0 / 64;
    let shift = (k0 % 64) as u32;
    let at = |idx: usize| TWO_OVER_PI.get(idx).copied().unwrap_or(0);
    if shift == 0 {
        [at(word), at(word + 1), at(word + 2)]
    } else {
        let rshift = 64 - shift;
        [
            (at(word) << shift) | (at(word + 1) >> rshift),
            (at(word + 1) << shift) | (at(word + 2) >> rshift),
            (at(word + 2) << shift) | (at(word + 3) >> rshift),
        ]
    }
}

/// Extracts a `u128` starting at bit `lsb_pos` from a 256-bit value `[p3, p2, p1, p0]` (big-endian words).
fn extract_u128(p: &[u64; 4], lsb_pos: u32) -> u128 {
    let word_from_lsb = (lsb_pos / 64) as usize;
    let bit = lsb_pos % 64;
    let at_lsb = |idx: usize| -> u64 { if idx < 4 { p[3 - idx] } else { 0 } };
    let lo_w = at_lsb(word_from_lsb);
    let mid_w = at_lsb(word_from_lsb + 1);
    let hi_w = at_lsb(word_from_lsb + 2);
    if bit == 0 {
        (u128::from(mid_w) << 64) | u128::from(lo_w)
    } else {
        let lo = (lo_w >> bit) | (mid_w << (64 - bit));
        let hi = (mid_w >> bit) | (hi_w << (64 - bit));
        (u128::from(hi) << 64) | u128::from(lo)
    }
}

/// Exact Payne-Hanek reduction for `|x| >= 2^19 * pi/2` using `u128` arithmetic.
fn rem_pio2_large(x: f64) -> (i32, f64, f64) {
    let neg = x.is_sign_negative();
    let bits = x.abs().to_bits();
    let exp = (((bits >> 52) & 0x7ff) as i32) - 1023 - 52;
    let mant = (bits & ((1u64 << 52) - 1)) | (1u64 << 52);
    let k0 = (exp - 2).max(0) as usize;
    let chunk = two_over_pi_chunk(k0);

    // Exact 53-bit * 192-bit -> 256-bit product `[p3, p2, p1, p0]`.
    let m = u128::from(mant);
    let t0 = m * u128::from(chunk[2]);
    let t1 = m * u128::from(chunk[1]) + (t0 >> 64);
    let t2 = m * u128::from(chunk[0]) + (t1 >> 64);
    let prod = [(t2 >> 64) as u64, t2 as u64, t1 as u64, t0 as u64];

    let frac_bits = (k0 as i32 + 192 - exp) as u32;
    let mut q = (extract_u128(&prod, frac_bits) & 3) as i32;
    let mut frac = extract_u128(&prod, frac_bits - 128);
    let mut flip = false;
    if frac >= (1u128 << 127) {
        q = (q + 1) & 3;
        frac = frac.wrapping_neg();
        flip = true;
    }
    let (y0, y1) = frac_to_pio2(frac, flip);
    if neg { (-q, -y0, -y1) } else { (q, y0, y1) }
}

/// Converts a 128-bit binary fraction `frac * 2^-128` into double-double `(y0, y1) ≈ ±(frac * 2^-128) * (pi/2)`.
fn frac_to_pio2(frac: u128, negate: bool) -> (f64, f64) {
    if frac == 0 {
        return (0.0, 0.0);
    }
    let lz = frac.leading_zeros() as i32;
    let norm = frac << lz;
    let hi53 = (norm >> (128 - 53)) as u64;
    let lo53 = ((norm >> (128 - 106)) as u64) & ((1u64 << 53) - 1);
    let scale = -(53 + lz);
    let f_hi = scalbn(hi53 as f64, scale);
    let f_lo = scalbn(lo53 as f64, scale - 53);

    // Recover the leading product's rounding error using the 26- and 27-bit factors.
    const HIGH_MASK: u64 = !((1 << 27) - 1);
    const PIO2_HIGH: f64 = f64::from_bits(PIO2_HI.to_bits() & HIGH_MASK);
    const PIO2_LOW: f64 = PIO2_HI - PIO2_HIGH;
    let fraction_high = f64::from_bits(f_hi.to_bits() & HIGH_MASK);
    let fraction_low = f_hi - fraction_high;
    let product = f_hi * PIO2_HI;
    let error = ((fraction_high * PIO2_HIGH - product) + fraction_high * PIO2_LOW)
        + fraction_low * PIO2_HIGH
        + fraction_low * PIO2_LOW;
    let low = (f_hi * PIO2_LO + f_lo * PIO2_HI) + error;
    let (y0, y1) = fast_two_sum(product, low);
    if negate { (-y0, -y1) } else { (y0, y1) }
}
