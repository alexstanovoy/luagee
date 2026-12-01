//! Portable IEEE-754 binary64 transcendental math functions in pure safe Rust.
//!
//! Uses classic FDLIBM-grade range reduction and minimax polynomials built solely on
//! IEEE-754 binary64 basic arithmetic (`+`, `-`, `*`, `/`, `sqrt`) and bit operations,
//! with zero external dependencies and no hardware FMA or platform `libm` calls.

mod exp_log;
mod inv_trig;
mod pow;
mod rem_pio2;
mod trig;

pub use exp_log::{cosh, exp, ln, log10, sinh, tanh};
pub use inv_trig::{acos, asin, atan, atan2};
pub use pow::pow;
pub use trig::{cos, sin, sin_cos, tan};

/// Canonical quiet NaN returned by all deterministic operations on NaN or out-of-domain inputs.
pub(crate) const CANON_NAN: f64 = f64::from_bits(0x7ff8_0000_0000_0000);

pub(super) const TWO_53: f64 = f64::from_bits(0x4340_0000_0000_0000); // 2^53
pub(super) const PIO2_HI: f64 = f64::from_bits(0x3ff9_21fb_5444_2d18);
pub(super) const PIO2_LO: f64 = f64::from_bits(0x3c91_a626_3314_5c07);
pub(super) const PIO4_HI: f64 = f64::from_bits(0x3fe9_21fb_5444_2d18);
pub(super) const PIO4_LO: f64 = f64::from_bits(0x3c81_a626_3314_5c07);

/// FDLIBM degree-5 minimax polynomial for `exp` / `exp2` core: `t * (P1 + t * (P2 + ...))`.
#[inline(always)]
pub(super) fn exp_poly(t: f64) -> f64 {
    const P1: f64 = f64::from_bits(0x3fc5_5555_5555_553e);
    const P2: f64 = f64::from_bits(0xbf66_c16c_16be_bd93);
    const P3: f64 = f64::from_bits(0x3f11_566a_af25_de2c);
    const P4: f64 = f64::from_bits(0xbebb_bd41_c5d2_6bf1);
    const P5: f64 = f64::from_bits(0x3e66_3769_72be_a4d0);
    t * (P1 + t * (P2 + t * (P3 + t * (P4 + t * P5))))
}

#[inline]
pub(super) fn hi_word(x: f64) -> u32 {
    (x.to_bits() >> 32) as u32
}

#[inline]
pub(super) fn lo_word(x: f64) -> u32 {
    x.to_bits() as u32
}

#[inline]
pub(super) fn from_words(hi: u32, lo: u32) -> f64 {
    f64::from_bits((u64::from(hi) << 32) | u64::from(lo))
}

#[inline]
pub(super) fn with_hi_word(x: f64, hi: u32) -> f64 {
    f64::from_bits((u64::from(hi) << 32) | (x.to_bits() & 0xffff_ffff))
}

#[inline]
pub(super) fn with_lo_word(x: f64, lo: u32) -> f64 {
    f64::from_bits((x.to_bits() & 0xffff_ffff_0000_0000) | u64::from(lo))
}

/// Scales `x` by `2^n` using exact IEEE-754 binary64 power-of-two multiplications.
#[inline]
pub(crate) fn scalbn(mut x: f64, mut n: i32) -> f64 {
    const TWO_1023: f64 = f64::from_bits(0x7fe0_0000_0000_0000); // 2^1023
    const TWO_M1022: f64 = f64::from_bits(0x0010_0000_0000_0000); // 2^-1022

    if n > 1023 {
        x *= TWO_1023;
        n -= 1023;
        if n > 1023 {
            x *= TWO_1023;
            n -= 1023;
            if n > 1023 {
                n = 1023;
            }
        }
    } else if n < -1022 {
        x *= TWO_M1022 * TWO_53;
        n += 1022 - 53;
        if n < -1022 {
            x *= TWO_M1022 * TWO_53;
            n += 1022 - 53;
            if n < -1022 {
                n = -1022;
            }
        }
    }
    x * f64::from_bits(((n + 1023) as u64) << 52)
}

/// Exact non-fused `a + b` when `|a| >= |b|`, returning `(sum, error)`.
#[inline]
pub(super) fn fast_two_sum(a: f64, b: f64) -> (f64, f64) {
    let s = a + b;
    let e = b - (s - a);
    (s, e)
}
