//! Shared pure `string` library kernels: index clamping, repetition planning, plain search, and `gsub` replacement
//! template parsing.

use crate::pattern::{Capture, CaptureBuf, knuth_morris_pratt};

/// Maximum needle length handled by a stack-allocated KMP failure table.
pub const PLAIN_STACK_LEN: usize = 32;

pub const ERR_STRING_EXPECTED_NIL: &str = "string expected, got nil";
pub const ERR_SLICE_TOO_LONG: &str = "string slice too long";
pub const ERR_INVALID_VALUE: &str = "invalid value";
pub const ERR_GSUB_REPLACEMENT_TYPE: &str = "string/function/table expected";
pub const ERR_INVALID_CAPTURE_INDEX: &str = "invalid capture index";
pub const ERR_UNFINISHED_CAPTURE: &str = "unfinished capture";

/// Lua 5.1's relative string position: negative counts from the end (clamped at 0).
#[inline(always)]
#[must_use]
pub const fn relative_position(i: i64, len: usize) -> i64 {
    if i < 0 {
        let p = len as i64 + i + 1;
        if p < 0 { 0 } else { p }
    } else {
        i
    }
}

/// Clamped 0-based `(start, end)` byte range for `string.sub(s, i, j)`, or `None` when empty.
#[inline(always)]
#[must_use]
pub const fn sub_range(len: usize, i: i64, j: i64) -> Option<(usize, usize)> {
    let start = relative_position(i, len);
    let start = if start < 1 { 1 } else { start };
    let end = relative_position(j, len);
    let end = if end > len as i64 { len as i64 } else { end };
    if start > end {
        None
    } else {
        Some(((start - 1) as usize, end as usize))
    }
}

/// 0-based byte index for `string.byte(s, i)` / `s:sub(i, i)`, or `None` outside the string.
#[inline(always)]
#[must_use]
pub const fn byte_at(len: usize, i: i64) -> Option<usize> {
    let pos = relative_position(i, len);
    if pos >= 1 && pos <= len as i64 {
        Some((pos - 1) as usize)
    } else {
        None
    }
}

/// Clamped 0-based `(start, end)` range for `string.byte(s [, i [, j]])`, enforcing `max_results`.
#[inline]
pub const fn byte_range(
    len: usize,
    i: i64,
    j: Option<i64>,
    max_results: usize,
) -> Result<Option<(usize, usize)>, &'static str> {
    let first = relative_position(i, len);
    let raw_end = match j {
        Some(j) => relative_position(j, len),
        None => first,
    };
    let start = if first < 1 { 1 } else { first };
    let end = if raw_end > len as i64 {
        len as i64
    } else {
        raw_end
    };
    if start > end {
        return Ok(None);
    }
    let count = (end - start + 1) as usize;
    if count >= max_results {
        return Err(ERR_SLICE_TOO_LONG);
    }
    Ok(Some(((start - 1) as usize, end as usize)))
}

/// 0-based start offset for `string.find` / `string.match` (clamped into `0..=len`).
#[inline(always)]
#[must_use]
pub const fn find_start(len: usize, i: i64) -> usize {
    let pos = relative_position(i, len);
    let pos = if pos < 1 { 1 } else { pos };
    let idx = pos - 1;
    if idx > len as i64 { len } else { idx as usize }
}

/// Error from validating `string.rep`'s output size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RepError {
    StringOverflow,
    Memory,
}

/// Validates and returns the byte length of `string.rep(s, count, sep)` (`0` when empty).
#[inline]
pub fn rep_total_len(
    s_len: usize,
    sep_len: usize,
    count: i64,
    max_len: usize,
) -> Result<usize, RepError> {
    if count <= 0 || (s_len == 0 && sep_len == 0) {
        return Ok(0);
    }
    let total = (s_len as u128 + sep_len as u128) * count as u128 - sep_len as u128;
    if total > max_len as u128 {
        return Err(RepError::StringOverflow);
    }
    usize::try_from(total)
        .ok()
        .filter(|&n| n <= isize::MAX as usize)
        .ok_or(RepError::Memory)
}

/// Builds `string.rep(unit, count, separator)` of pre-validated length `total` via doubling copy.
#[must_use]
pub fn build_rep(unit: &[u8], separator: &[u8], count: i64, total: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(unit);
    if count > 1 {
        out.extend_from_slice(separator);
    }
    while out.len() < total {
        let copy = out.len().min(total - out.len());
        out.extend_from_within(..copy);
    }
    out
}

/// Linear-time plain substring search for needles up to [`PLAIN_STACK_LEN`] bytes (no heap allocation).
#[must_use]
pub fn find_plain_short(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    debug_assert!(needle.len() <= PLAIN_STACK_LEN);
    match needle {
        [] => Some(0),
        [byte] => haystack.iter().position(|c| c == byte),
        _ if needle.len() > haystack.len() => None,
        _ => {
            let mut failure = [0usize; PLAIN_STACK_LEN];
            knuth_morris_pratt(haystack, needle, &mut failure[..needle.len()])
        }
    }
}

/// One piece of a `string.gsub` replacement string template.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplacementPiece<'a> {
    Literal(&'a [u8]),
    Byte(u8),
    Capture(u8),
}

/// Zero-allocation parser for Lua `string.gsub` replacement templates (`%0..%9`, `%%`, trailing `%` -> NUL).
pub struct ReplacementIter<'a> {
    rest: &'a [u8],
    pending_escape: Option<u8>,
}

impl<'a> ReplacementIter<'a> {
    #[inline]
    #[must_use]
    pub const fn new(template: &'a [u8]) -> Self {
        Self {
            rest: template,
            pending_escape: None,
        }
    }
}

impl<'a> Iterator for ReplacementIter<'a> {
    type Item = ReplacementPiece<'a>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if let Some(escaped) = self.pending_escape.take() {
            return Some(if escaped.is_ascii_digit() {
                ReplacementPiece::Capture(escaped - b'0')
            } else {
                ReplacementPiece::Byte(escaped)
            });
        }
        if self.rest.is_empty() {
            return None;
        }
        match self.rest.iter().position(|&b| b == b'%') {
            None => {
                let tail = self.rest;
                self.rest = b"";
                Some(ReplacementPiece::Literal(tail))
            }
            Some(0) => {
                // A `%` ending the replacement stands for the NUL byte ending C's string, as in LuaJIT.
                let next = self.rest.get(1).copied().unwrap_or(0);
                self.rest = self.rest.get(2..).unwrap_or_default();
                Some(if next.is_ascii_digit() {
                    ReplacementPiece::Capture(next - b'0')
                } else {
                    ReplacementPiece::Byte(next)
                })
            }
            Some(pos) => {
                let literal = &self.rest[..pos];
                let next = self.rest.get(pos + 1).copied().unwrap_or(0);
                self.rest = self.rest.get(pos + 2..).unwrap_or_default();
                self.pending_escape = Some(next);
                Some(ReplacementPiece::Literal(literal))
            }
        }
    }
}

/// Resolved capture value for `string.find` / `match` / `gmatch` / `gsub`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResolvedCapture {
    Span(usize, usize),
    Position(usize),
}

/// Resolves 0-based capture `i` (falling back to the whole match when `i == 0` and no captures exist).
#[inline]
pub fn resolve_capture(
    captures: &CaptureBuf,
    i: usize,
    start: usize,
    end: usize,
) -> Result<ResolvedCapture, &'static str> {
    match captures.get(i) {
        None if i == 0 => Ok(ResolvedCapture::Span(start, end)),
        None => Err(ERR_INVALID_CAPTURE_INDEX),
        Some(Capture::Span(at, len)) => Ok(ResolvedCapture::Span(at, at + len)),
        Some(Capture::Position(pos)) => Ok(ResolvedCapture::Position(pos)),
        Some(Capture::Unfinished(_)) => Err(ERR_UNFINISHED_CAPTURE),
    }
}

/// Resolves a `%0..%9` replacement capture index in `string.gsub`.
#[inline]
pub fn resolve_gsub_capture(
    captures: &CaptureBuf,
    digit: u8,
    start: usize,
    end: usize,
) -> Result<ResolvedCapture, &'static str> {
    if digit == 0 {
        return Ok(ResolvedCapture::Span(start, end));
    }
    resolve_capture(captures, usize::from(digit - 1), start, end)
}

#[must_use]
pub fn format_invalid_replacement(type_name: &str) -> String {
    format!("invalid replacement value (a {type_name})")
}
