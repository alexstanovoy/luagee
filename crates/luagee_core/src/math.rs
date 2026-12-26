//! Shared pure `math` library kernels, range checks, and error messages.

use crate::MathMode;
use crate::number::{self, by_mode, det, math};

pub const ERR_WRONG_ARGS: &str = "wrong number of arguments";
pub const ERR_EMPTY_INTERVAL: &str = "interval is empty";

/// `math.log(x [, base])` under the configured [`MathMode`].
#[inline]
#[must_use]
pub fn log_with_base(mode: MathMode, x: f64, base: Option<f64>) -> f64 {
    let ln_x = by_mode::ln(mode, x);
    match base {
        None => ln_x,
        Some(base) => number::div(ln_x, by_mode::ln(mode, base)),
    }
}

/// `math.ldexp(m, e)` with exponent clamped into the safe `i32` range.
#[inline]
#[must_use]
pub fn ldexp_clamped(m: f64, e: i64) -> f64 {
    let clamped = i32::try_from(e.clamp(-100_000, 100_000)).expect("clamped into i32");
    math::ldexp(m, clamped)
}

/// Canonical seed bits for `math.randomseed(seed)`.
#[inline]
#[must_use]
pub fn random_seed_bits(seed: f64) -> u64 {
    if seed.is_nan() {
        det::CANON_NAN.to_bits()
    } else {
        seed.to_bits()
    }
}

/// Maps a `[0, 1)` draw onto the already-floored non-empty integer range `[low, high]`.
#[inline]
#[must_use]
pub fn random_in_floored(unit: f64, low: f64, high: f64) -> f64 {
    let span = number::add(number::sub(high, low), 1.0);
    number::add(math::floor(number::mul(unit, span)), low)
}

/// Floors `low` and `high`, validates `low <= high`, and maps a `[0, 1)` draw into `[low, high]`.
#[inline]
pub fn random_in_range(unit: f64, low: f64, high: f64) -> Result<f64, &'static str> {
    let (low, high) = (math::floor(low), math::floor(high));
    if low > high {
        return Err(ERR_EMPTY_INTERVAL);
    }
    Ok(random_in_floored(unit, low, high))
}

/// `math.min` pairwise step matching Lua/C NaN preservation (`if x < best { x } else { best }`).
#[inline(always)]
#[must_use]
pub fn min(best: f64, x: f64) -> f64 {
    if x < best { x } else { best }
}

/// `math.max` pairwise step matching Lua/C NaN preservation (`if x > best { x } else { best }`).
#[inline(always)]
#[must_use]
pub fn max(best: f64, x: f64) -> f64 {
    if x > best { x } else { best }
}
