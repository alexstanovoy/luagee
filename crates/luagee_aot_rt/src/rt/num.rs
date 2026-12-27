//! Number kernels, and the one runtime module where floating-point arithmetic is written. Every operation is a single
//! IEEE-754 binary64 one, or a kernel of the interpreter's `number` module.
#![allow(
    clippy::float_arithmetic,
    reason = "Lua's numbers are doubles; the runtime's arithmetic is kept here"
)]

pub use luagee_core::number::{
    self, add, by_mode, for_in_range, mul, neg, parse, square_root, sub, to_array_index,
    to_int32_indefinite, truncate,
};

/// The one NaN whose bits a program can see (seeds and serialized numbers).
pub const NAN: f64 = f64::from_bits(0x7ff8_0000_0000_0000);

/// Replaces any NaN payload with [`NAN`], which sits strictly below every value tag.
#[inline(always)]
pub const fn canonical(n: f64) -> f64 {
    if n.is_nan() { NAN } else { n }
}

/// 3 * 2^51: a double this large has its last bit worth one, so adding an integer of at most 2^51 to it leaves that
/// integer in the low bits.
const UNITS: f64 = 6_755_399_441_055_744.0;

/// The integer a double holds, when that is at most 2^51 in magnitude; anything for other doubles. Quicker than a cast,
/// which first makes sure of the range.
#[inline(always)]
pub const fn int(n: f64) -> i64 {
    (n + UNITS).to_bits().wrapping_sub(UNITS.to_bits()) as i64
}

/// The sum of two integers that are doubles, as doubles give it: past 2^53 it is the closest one. Both are far from the
/// ends of `i64`.
#[inline(always)]
pub fn count(a: i64, b: i64) -> i64 {
    let sum = a.wrapping_add(b);
    if sum.unsigned_abs() > 1 << 53 {
        rounded(a, b)
    } else {
        sum
    }
}

#[cold]
#[inline(never)]
fn rounded(a: i64, b: i64) -> i64 {
    (a as f64 + b as f64) as i64
}

/// The integer a double is, if it is one of at most 2^51 in magnitude.
#[inline(always)]
pub fn exact(n: f64) -> Option<i64> {
    let i = int(n);
    (i as f64 == n).then_some(i)
}

/// [`to_int32_indefinite`] of an integer.
#[inline(always)]
pub fn int32(n: i64) -> i64 {
    i64::from(i32::try_from(n).unwrap_or(i32::MIN))
}

/// Where an array has the item of an integer key: past every end for keys no array has.
#[inline(always)]
pub fn place(key: i64) -> usize {
    let at = key.wrapping_sub(1);
    if cfg!(target_pointer_width = "64") {
        at as usize
    } else {
        usize::try_from(at).unwrap_or(usize::MAX)
    }
}

/// A number a program gives as an amount: nothing below zero, and where pointers are small the most there can be above
/// that.
pub fn amount(n: i64) -> usize {
    usize::try_from(n.max(0)).unwrap_or(usize::MAX)
}

/// `a / b`. LLVM 23.1.0 to 23.1.5, which Rust 1.100 has, takes `0.0 / x` for zero where it can tell that `x` is not NaN,
/// though it may be zero: a division by zero is kept out of its sight.
#[inline(always)]
pub fn div(a: f64, b: f64) -> f64 {
    if b == 0.0 { by_zero(a, b) } else { a / b }
}

#[cold]
#[inline(never)]
fn by_zero(a: f64, b: f64) -> f64 {
    if a == 0.0 || a.is_nan() {
        return NAN;
    }
    f64::INFINITY.copysign(a) * 1.0_f64.copysign(b)
}

/// `a % b`: what is left of `a` after the multiple of `b` below it.
#[inline(always)]
pub fn modulo(a: f64, b: f64) -> f64 {
    if b == 0.0 {
        return NAN;
    }
    // The interpreter's form finds the floor of most quotients without a call; here it is one instruction.
    if cfg!(any(target_feature = "sse4.1", target_arch = "aarch64")) {
        a - (a / b).floor() * b
    } else {
        number::modulo(a, b)
    }
}

/// The integer remainder with the divisor's sign (`b` is not zero).
#[inline(always)]
pub fn imod(a: i64, b: i64) -> i64 {
    let r = a.wrapping_rem(b);
    if r != 0 && (r ^ b) < 0 { r + b } else { r }
}

/// `floor(a / b)` of integers (`b` is not zero).
#[inline(always)]
pub fn idiv(a: i64, b: i64) -> i64 {
    let q = a.wrapping_div(b);
    if a.wrapping_rem(b) != 0 && (a ^ b) < 0 {
        q - 1
    } else {
        q
    }
}

/// The bit operations' argument: the number modulo 2^32, as `bit.tobit` rounds it.
#[inline(always)]
pub fn bits(n: f64) -> i32 {
    let i = int(n);
    if i as f64 == n {
        i as i32
    } else {
        number::to_bit(n)
    }
}

/// 2^49: where a `for` over integers ends whose limit is farther away. Its counter is one of the integers that
/// [`int`] finds in doubles.
pub const COUNTED: i64 = 1 << 49;

/// The last integer an integer `for` can reach before a limit that is any number: at most [`COUNTED`].
#[inline(always)]
pub fn bound(limit: f64, up: bool) -> i64 {
    const FAR: f64 = COUNTED as f64;
    let limit = match (limit.is_nan(), up) {
        // No round begins.
        (true, true) => -FAR,
        (true, false) => FAR,
        (false, true) => limit.floor(),
        (false, false) => limit.ceil(),
    };
    limit.clamp(-FAR, FAR) as i64
}

/// `math.max`/`math.min` of two numbers, as C's comparison picks them.
#[inline(always)]
pub fn max(a: f64, b: f64) -> f64 {
    if a < b { b } else { a }
}

#[inline(always)]
pub fn min(a: f64, b: f64) -> f64 {
    if a > b { b } else { a }
}

/// Exact trip count for an integer numeric `for` loop whose bounds are statically proven exact integers
/// (`|start|, |limit|, |step| <= EXACT < 2^53`) with `step != 0`.
#[inline(always)]
pub fn for_trips_exact(start: i64, limit: i64, step: i64) -> u64 {
    debug_assert!(step != 0);
    let (s, l, d) = (i128::from(start), i128::from(limit), i128::from(step));
    if d > 0 {
        if s > l {
            0
        } else {
            (((l - s) as u128) / (d as u128) + 1) as u64
        }
    } else if s < l {
        0
    } else {
        (((s - l) as u128) / ((-d) as u128) + 1) as u64
    }
}

/// Exact trip count for an integer numeric `for` loop when all bounds and the exit counter stay strictly below `2^53`
/// and `step != 0`; returns `None` otherwise so callers fall back to per-iteration metering.
#[inline(always)]
pub fn for_trips_int(start: i64, limit: i64, step: i64) -> Option<u64> {
    const MAX_EXACT: i128 = 1_i128 << 53;
    let (s, l, d) = (i128::from(start), i128::from(limit), i128::from(step));
    if d == 0 || s.abs() >= MAX_EXACT || l.abs() >= MAX_EXACT || d.abs() >= MAX_EXACT {
        return None;
    }
    if d > 0 {
        if s > l {
            return Some(0);
        }
        let trips = ((l - s) as u128) / (d as u128) + 1;
        let exit = s + (trips as i128) * d;
        if exit.abs() >= MAX_EXACT {
            return None;
        }
        u64::try_from(trips).ok()
    } else {
        if s < l {
            return Some(0);
        }
        let trips = ((s - l) as u128) / ((-d) as u128) + 1;
        let exit = s + (trips as i128) * d;
        if exit.abs() >= MAX_EXACT {
            return None;
        }
        u64::try_from(trips).ok()
    }
}

/// Exact trip count for a floating-point numeric `for` loop when all three bounds are exact integers strictly below
/// `2^53` and `step != 0`. Fractional steps (such as `0.1`), `0.0`/`-0.0`, NaNs, infinities, and bounds at or above
/// `2^53` return `None`.
#[inline(always)]
pub fn for_trips_float(start: f64, limit: f64, step: f64) -> Option<u64> {
    const MAX_EXACT: f64 = 9_007_199_254_740_992.0; // 2^53
    if !start.is_finite()
        || !limit.is_finite()
        || !step.is_finite()
        || step == 0.0
        || start.trunc() != start
        || limit.trunc() != limit
        || step.trunc() != step
        || start.abs() >= MAX_EXACT
        || limit.abs() >= MAX_EXACT
        || step.abs() >= MAX_EXACT
    {
        return None;
    }
    for_trips_int(start as i64, limit as i64, step as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn for_trips_handles_positive_negative_zero_trip_fractional_and_2p53_boundaries() {
        assert_eq!(for_trips_int(1, 10, 1), Some(10));
        assert_eq!(for_trips_int(1, 10, 3), Some(4));
        assert_eq!(for_trips_int(10, 1, -3), Some(4));
        assert_eq!(for_trips_int(10, 1, 1), Some(0));
        assert_eq!(for_trips_int(1, 10, -1), Some(0));
        assert_eq!(for_trips_int(5, 5, 1), Some(1));
        assert_eq!(for_trips_int(5, 5, -1), Some(1));
        assert_eq!(for_trips_int(1, 10, 0), None);
        assert_eq!(for_trips_int(10, 1, 0), None);

        let max_exact: i64 = 1_i64 << 53;
        // Reaching 2^53 on exit must return None (f64 rounds 2^53 + 1 to 2^53).
        assert_eq!(for_trips_int(max_exact - 2, max_exact - 1, 1), None);
        assert_eq!(for_trips_int(max_exact - 3, max_exact - 2, 1), Some(2));
        assert_eq!(for_trips_int(-max_exact + 2, -max_exact + 1, -1), None);
        assert_eq!(for_trips_int(-max_exact + 3, -max_exact + 2, -1), Some(2));
        assert_eq!(for_trips_int(i64::MIN, i64::MAX, 1), None);

        // Fractional steps and non-integers must be excluded.
        assert_eq!(for_trips_float(1.0, 2.0, 0.1), None);
        assert_eq!(for_trips_float(1.0, 10.5, 1.0), None);
        assert_eq!(for_trips_float(1.5, 10.0, 1.0), None);
        assert_eq!(for_trips_float(1.0, 10.0, 0.0), None);
        assert_eq!(for_trips_float(1.0, 10.0, -0.0), None);
        assert_eq!(for_trips_float(f64::NAN, 10.0, 1.0), None);
        assert_eq!(for_trips_float(1.0, f64::INFINITY, 1.0), None);
        assert_eq!(for_trips_float(1.0, 10.0, 1.0), Some(10));
        assert_eq!(for_trips_float(10.0, 1.0, -2.0), Some(5));
        assert_eq!(for_trips_float(10.0, 1.0, 1.0), Some(0));
    }
}
