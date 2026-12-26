//! Shared Lua 5.3 `utf8` decoding and position helpers.

/// Maximum Unicode codepoint accepted by Lua 5.3 `utf8` (`MAXUNICODE`).
pub const MAX_UNICODE: u32 = 0x10_FFFF;

/// Exact Lua pattern matching a single UTF-8 byte sequence (`UTF8PATT`).
pub const CHAR_PATTERN: &[u8] = b"[\x00-\x7F\xC2-\xF4][\x80-\xBF]*";

#[inline]
#[must_use]
pub fn is_cont(byte: u8) -> bool {
    (byte & 0xC0) == 0x80
}

/// Lua 5.3 `u_posrelat`: converts relative (negative) 1-based byte positions to 1-based positions (or `0` before start).
#[must_use]
pub fn posrelat(pos: i64, len: usize) -> i64 {
    if pos >= 0 {
        pos
    } else if pos.unsigned_abs() > len as u64 {
        0
    } else {
        len as i64 + pos + 1
    }
}

/// Decodes one UTF-8 sequence starting at `bytes[0]`, returning `(codepoint, byte_width)`.
/// Matches PUC-Rio Lua 5.3 `utf8_decode`: rejects overlong sequences, truncated/invalid continuations,
/// stray continuation bytes, 5/6-byte sequences, and codepoints `> 0x10FFFF`.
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
