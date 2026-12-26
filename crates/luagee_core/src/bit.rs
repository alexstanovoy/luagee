//! Shared LuaJIT 2.1 `bit` library 32-bit bitwise kernels and `bit.tohex` formatting.

/// Maximum number of hex digits `bit.tohex` produces (LuaJIT caps at 254, zero-extending past 8).
pub const MAX_HEX_DIGITS: usize = 254;

#[inline(always)]
#[must_use]
pub const fn tobit(x: i32) -> i32 {
    x
}

#[inline(always)]
#[must_use]
pub const fn bnot(x: i32) -> i32 {
    !x
}

#[inline(always)]
#[must_use]
pub const fn bswap(x: i32) -> i32 {
    x.swap_bytes()
}

#[inline(always)]
#[must_use]
pub const fn band(a: i32, b: i32) -> i32 {
    a & b
}

#[inline(always)]
#[must_use]
pub const fn bor(a: i32, b: i32) -> i32 {
    a | b
}

#[inline(always)]
#[must_use]
pub const fn bxor(a: i32, b: i32) -> i32 {
    a ^ b
}

#[inline(always)]
#[must_use]
pub const fn lshift(x: i32, n: i32) -> i32 {
    ((x as u32) << ((n & 31) as u32)) as i32
}

#[inline(always)]
#[must_use]
pub const fn rshift(x: i32, n: i32) -> i32 {
    ((x as u32) >> ((n & 31) as u32)) as i32
}

#[inline(always)]
#[must_use]
pub const fn arshift(x: i32, n: i32) -> i32 {
    x >> ((n & 31) as u32)
}

#[inline(always)]
#[must_use]
pub const fn rol(x: i32, n: i32) -> i32 {
    x.rotate_left((n & 31) as u32)
}

#[inline(always)]
#[must_use]
pub const fn ror(x: i32, n: i32) -> i32 {
    x.rotate_right((n & 31) as u32)
}

/// Decodes `bit.tohex`'s optional width argument into `(digits, uppercase)`.
#[inline]
#[must_use]
pub const fn tohex_spec(n: i32) -> (usize, bool) {
    let digits = n.unsigned_abs();
    let clamped = if digits > MAX_HEX_DIGITS as u32 {
        MAX_HEX_DIGITS
    } else {
        digits as usize
    };
    (clamped, n < 0)
}

/// Formats `x` into `buf` with `digits` hex digits (`0..=MAX_HEX_DIGITS`), zero-extending past 8.
#[inline]
#[must_use]
pub fn format_tohex(x: u32, digits: usize, upper: bool, buf: &mut [u8; MAX_HEX_DIGITS]) -> &[u8] {
    const LOWER: &[u8; 16] = b"0123456789abcdef";
    const UPPER: &[u8; 16] = b"0123456789ABCDEF";
    let table = if upper { UPPER } else { LOWER };
    let digits = digits.min(MAX_HEX_DIGITS);
    for (i, slot) in buf[..digits].iter_mut().enumerate() {
        let from_right = digits - 1 - i;
        *slot = if from_right >= 8 {
            b'0'
        } else {
            table[((x >> (from_right * 4)) & 0xf) as usize]
        };
    }
    &buf[..digits]
}

#[cfg(test)]
mod tests {
    use super::{MAX_HEX_DIGITS, format_tohex, tohex_spec};

    #[test]
    fn tohex_handles_zero_truncation_upper_and_extension() {
        let mut buf = [0u8; MAX_HEX_DIGITS];
        assert_eq!(tohex_spec(0), (0, false));
        assert_eq!(tohex_spec(i32::MIN), (MAX_HEX_DIGITS, true));
        assert_eq!(format_tohex(0x1234_5678, 0, false, &mut buf), b"");
        assert_eq!(format_tohex(0x1234_5678, 4, false, &mut buf), b"5678");
        assert_eq!(format_tohex(0xdead_beef, 8, true, &mut buf), b"DEADBEEF");
        assert_eq!(format_tohex(0xdead_beef, 10, true, &mut buf), b"00DEADBEEF");
    }
}
