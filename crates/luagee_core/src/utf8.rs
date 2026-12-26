//! Shared Lua 5.3 `utf8` encoding, decoding, scanning, bounds-check, and fuel-accounting kernels.

use crate::fuel::Fuel;
use crate::work::{Work, WorkSink};
use crate::{Limit, number};

/// Maximum Unicode codepoint accepted by Lua 5.3 `utf8` (`MAXUNICODE`).
pub const MAX_UNICODE: u32 = 0x10_FFFF;

/// Exact Lua pattern matching a single UTF-8 byte sequence (`UTF8PATT`).
pub const CHAR_PATTERN: &[u8] = b"[\x00-\x7F\xC2-\xF4][\x80-\xBF]*";

pub const ERR_VALUE_OUT_OF_RANGE: &str = "value out of range";
pub const ERR_OUT_OF_RANGE: &str = "out of range";
pub const ERR_INVALID_UTF8: &str = "invalid UTF-8 code";
pub const ERR_SLICE_TOO_LONG: &str = "string slice too long";
pub const ERR_INITIAL_POS_OUT: &str = "initial position out of string";
pub const ERR_FINAL_POS_OUT: &str = "final position out of string";
pub const ERR_POS_OUT_OF_RANGE: &str = "position out of range";
pub const ERR_INITIAL_CONT: &str = "initial position is a continuation byte";

/// Error produced by shared `utf8` kernels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Utf8Error {
    /// Argument error at zero-based argument index `arg`.
    Arg(usize, &'static str),
    /// Runtime Lua error message.
    Message(&'static str),
    /// Fuel limit exhausted during scanning.
    Limit(Limit),
}

#[inline]
#[must_use]
pub const fn is_cont(byte: u8) -> bool {
    (byte & 0xC0) == 0x80
}

/// Lua 5.3 `u_posrelat`: converts relative (negative) 1-based byte positions to 1-based positions (or `0` before start).
#[inline]
#[must_use]
pub const fn posrelat(pos: i64, len: usize) -> i64 {
    if pos >= 0 {
        pos
    } else if pos.unsigned_abs() > len as u64 {
        0
    } else {
        len as i64 + pos + 1
    }
}

/// Encodes one Lua 5.3 `utf8.char` numeric argument (`0..=0x10FFFF`, including surrogates for round-trip parity).
#[inline]
pub fn encode_codepoint(n: f64) -> Result<([u8; 4], usize), &'static str> {
    if !n.is_finite() || n < 0.0 || n > f64::from(MAX_UNICODE) {
        return Err(ERR_VALUE_OUT_OF_RANGE);
    }
    let cp = number::truncate(n) as u32;
    Ok(encode_u32(cp))
}

#[inline]
const fn encode_u32(cp: u32) -> ([u8; 4], usize) {
    if cp < 0x80 {
        ([cp as u8, 0, 0, 0], 1)
    } else if cp < 0x800 {
        ([0xC0 | (cp >> 6) as u8, 0x80 | (cp & 0x3F) as u8, 0, 0], 2)
    } else if cp < 0x1_0000 {
        (
            [
                0xE0 | (cp >> 12) as u8,
                0x80 | ((cp >> 6) & 0x3F) as u8,
                0x80 | (cp & 0x3F) as u8,
                0,
            ],
            3,
        )
    } else {
        (
            [
                0xF0 | (cp >> 18) as u8,
                0x80 | ((cp >> 12) & 0x3F) as u8,
                0x80 | ((cp >> 6) & 0x3F) as u8,
                0x80 | (cp & 0x3F) as u8,
            ],
            4,
        )
    }
}

/// Decodes one UTF-8 sequence starting at `bytes[0]`, returning `(codepoint, byte_width)`.
/// Matches PUC-Rio Lua 5.3 `utf8_decode`: rejects overlong sequences, truncated/invalid continuations,
/// stray continuation bytes, 5/6-byte sequences, and codepoints `> 0x10FFFF`.
#[inline]
#[must_use]
pub fn utf8_decode(bytes: &[u8]) -> Option<(u32, usize)> {
    const LIMITS: [u32; 4] = [0xFF, 0x7F, 0x7FF, 0xFFFF];
    let b0 = *bytes.first()?;
    if b0 < 0x80 {
        return Some((u32::from(b0), 1));
    }
    let mut c = b0;
    let mut res = 0u32;
    let mut count = 0usize;
    while (c & 0x40) != 0 {
        count += 1;
        if count > 3 {
            return None;
        }
        let cc = *bytes.get(count)?;
        if !is_cont(cc) {
            return None;
        }
        res = (res << 6) | u32::from(cc & 0x3F);
        c <<= 1;
    }
    res |= u32::from(c & 0x7F) << (count * 5);
    if count == 0 || res > MAX_UNICODE || res <= LIMITS[count] {
        return None;
    }
    Some((res, count + 1))
}

/// One iteration step of `utf8.codes`: returns `Ok(Some((one_based_pos, codepoint)))`, `Ok(None)` at end, or error.
#[inline]
pub fn codes_next(
    s: &[u8],
    raw_n: i64,
    fuel: &mut Fuel,
    work: &mut impl WorkSink,
) -> Result<Option<(usize, u32)>, Utf8Error> {
    let len = s.len();
    let idx = if raw_n <= 0 {
        0usize
    } else {
        let prev = (raw_n - 1) as u64;
        if prev >= len as u64 {
            return Ok(None);
        }
        let mut i = prev as usize + 1;
        let mut skipped = 0usize;
        while i < len && is_cont(s[i]) {
            i += 1;
            skipped += 1;
            if skipped & 15 == 0 {
                fuel.spend(1).map_err(Utf8Error::Limit)?;
                work.visit(Work::Bytes, 16);
            }
        }
        i
    };
    if idx >= len {
        return Ok(None);
    }
    fuel.spend(1).map_err(Utf8Error::Limit)?;
    let Some((cp, width)) = utf8_decode(&s[idx..]) else {
        return Err(Utf8Error::Message(ERR_INVALID_UTF8));
    };
    if s.get(idx + width).copied().is_some_and(is_cont) {
        return Err(Utf8Error::Message(ERR_INVALID_UTF8));
    }
    Ok(Some((idx + 1, cp)))
}

/// Validates and resolves `utf8.codepoint(s [, i [, j]])` byte bounds into an exclusive `(start, end)` range.
#[inline]
pub fn codepoint_bounds(
    len: usize,
    raw_i: i64,
    raw_j: Option<i64>,
) -> Result<Option<(usize, usize)>, Utf8Error> {
    let posi = posrelat(raw_i, len);
    let pose = posrelat(raw_j.unwrap_or(posi), len);
    if posi < 1 {
        return Err(Utf8Error::Arg(1, ERR_OUT_OF_RANGE));
    }
    if pose > len as i64 {
        return Err(Utf8Error::Arg(2, ERR_OUT_OF_RANGE));
    }
    if posi > pose {
        return Ok(None);
    }
    Ok(Some(((posi - 1) as usize, pose as usize)))
}

/// Decodes one codepoint for `utf8.codepoint`, charging 1 fuel per decoded character.
#[inline]
pub fn decode_codepoint_at(
    s: &[u8],
    idx: usize,
    fuel: &mut Fuel,
) -> Result<(u32, usize), Utf8Error> {
    fuel.spend(1).map_err(Utf8Error::Limit)?;
    utf8_decode(&s[idx..]).ok_or(Utf8Error::Message(ERR_INVALID_UTF8))
}

/// Computes `utf8.len(s [, i [, j]])`, returning `Ok(Ok(count))` or `Ok(Err(bad_1based_pos))`.
#[inline]
pub fn utf8_len(
    s: &[u8],
    raw_i: i64,
    raw_j: i64,
    fuel: &mut Fuel,
    work: &mut impl WorkSink,
) -> Result<Result<usize, usize>, Utf8Error> {
    let byte_len = s.len();
    let posi = posrelat(raw_i, byte_len);
    let posj = posrelat(raw_j, byte_len);
    if posi < 1 || posi > byte_len as i64 + 1 {
        return Err(Utf8Error::Arg(1, ERR_INITIAL_POS_OUT));
    }
    if posj > byte_len as i64 {
        return Err(Utf8Error::Arg(2, ERR_FINAL_POS_OUT));
    }
    let mut idx = (posi - 1) as usize;
    let end = posj;
    let mut count = 0usize;
    let mut uncharged = 0usize;
    while (idx as i64) < end {
        let Some((_, width)) = utf8_decode(&s[idx..]) else {
            return Ok(Err(idx + 1));
        };
        idx += width;
        count += 1;
        uncharged += width;
        if uncharged >= 16 {
            let cost = (uncharged / 16) as u64;
            fuel.spend(cost).map_err(Utf8Error::Limit)?;
            work.visit(Work::Bytes, uncharged - (uncharged % 16));
            uncharged %= 16;
        }
    }
    Ok(Ok(count))
}

/// Computes `utf8.offset(s, n [, i])`, returning `Ok(Some(1_based_pos))` or `Ok(None)`.
#[inline]
pub fn utf8_offset(
    s: &[u8],
    mut n: i64,
    raw_i: Option<i64>,
    fuel: &mut Fuel,
    work: &mut impl WorkSink,
) -> Result<Option<usize>, Utf8Error> {
    let byte_len = s.len();
    let default_i = if n >= 0 { 1 } else { byte_len as i64 + 1 };
    let posi = posrelat(raw_i.unwrap_or(default_i), byte_len);
    if posi < 1 || posi > byte_len as i64 + 1 {
        return Err(Utf8Error::Arg(2, ERR_POS_OUT_OF_RANGE));
    }
    let mut idx = (posi - 1) as usize;
    let mut scanned = 0usize;
    if n == 0 {
        while idx > 0 && s.get(idx).copied().is_some_and(is_cont) {
            idx -= 1;
            scanned += 1;
            if scanned & 15 == 0 {
                fuel.spend(1).map_err(Utf8Error::Limit)?;
                work.visit(Work::Bytes, 16);
            }
        }
        return Ok(Some(idx + 1));
    }
    if idx < byte_len && is_cont(s[idx]) {
        return Err(Utf8Error::Message(ERR_INITIAL_CONT));
    }
    if n < 0 {
        while n < 0 && idx > 0 {
            loop {
                idx -= 1;
                scanned += 1;
                if scanned & 15 == 0 {
                    fuel.spend(1).map_err(Utf8Error::Limit)?;
                    work.visit(Work::Bytes, 16);
                }
                if idx == 0 || !is_cont(s[idx]) {
                    break;
                }
            }
            n += 1;
        }
    } else {
        n -= 1;
        while n > 0 && idx < byte_len {
            loop {
                idx += 1;
                scanned += 1;
                if scanned & 15 == 0 {
                    fuel.spend(1).map_err(Utf8Error::Limit)?;
                    work.visit(Work::Bytes, 16);
                }
                if idx >= byte_len || !is_cont(s[idx]) {
                    break;
                }
            }
            n -= 1;
        }
    }
    Ok((n == 0).then_some(idx + 1))
}
