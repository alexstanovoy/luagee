//! What compiled patterns run on. The compiler makes a constant pattern a Rust function that matches it from one
//! place; the searches here are generic over that function, so each is compiled for its pattern alone.

use super::call::Args;
use super::error::R;
use super::fuel::BYTES;
use super::string::append_number;
use super::value::Value;
use super::{Site, Vm};

/// Where a capture begins and ends.
pub type Span = (usize, usize);

/// What a position capture ends with.
pub const POSITION: usize = usize::MAX;

/// A set of bytes.
#[derive(Clone, Copy, Debug)]
pub struct Bytes(pub [u64; 4]);

impl Bytes {
    #[inline(always)]
    pub const fn has(self, byte: u8) -> bool {
        self.0[(byte >> 6) as usize] >> (byte & 63) & 1 != 0
    }
}

/// An attempt to match: its captures so far, and the fuel it has.
pub struct Trial<const N: usize> {
    pub captures: [Span; N],
    #[cfg(feature = "fuel")]
    left: i64,
}

impl<const N: usize> Trial<N> {
    fn new(_vm: &Vm) -> Trial<N> {
        Trial {
            captures: [(0, 0); N],
            #[cfg(feature = "fuel")]
            left: _vm.fuel.left(),
        }
    }

    /// Counts steps. None once there is no fuel for more: the search ends there, and the program at its next
    /// [`Vm::burn`].
    #[inline(always)]
    pub fn steps(&mut self, _steps: usize) -> Option<()> {
        #[cfg(feature = "fuel")]
        {
            self.left = self.left.saturating_sub_unsigned(_steps as u64);
            if self.left < 0 {
                return None;
            }
        }
        Some(())
    }

    fn end(&self, _vm: &Vm) {
        #[cfg(feature = "fuel")]
        _vm.fuel.fill(self.left);
    }
}

/// A match and its captures.
#[derive(Clone, Copy, Debug)]
pub struct Found<const N: usize> {
    pub start: usize,
    pub end: usize,
    pub captures: [Span; N],
}

/// A compiled pattern with `N` captures.
pub trait Pattern<const N: usize> {
    /// It matches at one place only.
    const ANCHORED: bool;
    /// The first place from `at` on where a match can begin.
    fn next(s: &[u8], at: usize) -> Option<usize>;
    /// The end of the match that begins at `at`.
    fn run(s: &[u8], at: usize, trial: &mut Trial<N>) -> Option<usize>;
}

#[inline(always)]
fn search<P: Pattern<N>, const N: usize>(
    s: &[u8],
    mut at: usize,
    trial: &mut Trial<N>,
) -> Option<Found<N>> {
    loop {
        if !P::ANCHORED {
            let next = P::next(s, at);
            trial.steps(next.unwrap_or(s.len()) - at)?;
            at = next?;
        }
        trial.steps(1)?;
        if let Some(end) = P::run(s, at, trial) {
            return Some(Found {
                start: at,
                end,
                captures: trial.captures,
            });
        }
        if P::ANCHORED || at >= s.len() {
            return None;
        }
        at += 1;
    }
}

/// Where a byte first is.
#[inline(always)]
pub fn find_byte(s: &[u8], byte: u8) -> Option<usize> {
    let mut before = 0;
    for block in s.as_chunks::<32>().0 {
        // The whole block at once: most have none.
        if block.iter().fold(false, |found, b| found | (*b == byte)) {
            break;
        }
        before += 32;
    }
    s[before..]
        .iter()
        .position(|b| *b == byte)
        .map(|at| before + at)
}

/// `%bxy`: the end of what is balanced from `at`.
pub fn balance(s: &[u8], at: usize, open: u8, close: u8) -> Option<usize> {
    if s.get(at) != Some(&open) {
        return None;
    }
    let mut depth = 1;
    for (i, &byte) in s.iter().enumerate().skip(at + 1) {
        if byte == close {
            depth -= 1;
            if depth == 0 {
                return Some(i + 1);
            }
        } else if byte == open {
            depth += 1;
        }
    }
    None
}

impl Vm {
    /// A search's first byte offset, from the position a program gives.
    #[inline(always)]
    pub fn offset(&self, s: Value, position: i64) -> usize {
        let len = self.str_len(s) as i64;
        let from = if position < 0 {
            (len + position + 1).max(1)
        } else {
            position.max(1)
        };
        (from - 1).min(len) as usize
    }

    /// The first match in a string from a byte offset.
    #[inline]
    pub fn find_in<P: Pattern<N>, const N: usize>(
        &self,
        s: Value,
        from: usize,
    ) -> Option<Found<N>> {
        let mut trial = Trial::new(self);
        let found = search::<P, N>(self.bytes(s, &mut [0; 8]), from, &mut trial);
        trial.end(self);
        found
    }

    /// The next match of a `gmatch`, whose place moves behind it.
    #[inline]
    pub fn next_in<P: Pattern<N>, const N: usize>(
        &self,
        s: Value,
        at: &mut usize,
    ) -> Option<Found<N>> {
        if *at > self.str_len(s) {
            return None;
        }
        let found = self.find_in::<P, N>(s, *at)?;
        *at = found.end + usize::from(found.end == found.start);
        Some(found)
    }

    /// A capture as a value.
    #[inline]
    pub fn captured(&mut self, s: Value, (start, end): Span) -> R<Value> {
        if end == POSITION {
            Ok(Value::int(start as i64 + 1))
        } else {
            self.slice(s, start, end)
        }
    }

    fn copy_text(&self, out: &mut Vec<u8>, s: Value, start: usize, end: usize) {
        self.spend((end - start) / BYTES);
        out.extend_from_slice(&self.bytes(s, &mut [0; 8])[start..end]);
    }

    /// `string.gsub`: every match replaced by what `by` appends for it. The new string and how many there were.
    #[inline]
    pub fn replace_in<P: Pattern<N>, const N: usize>(
        &mut self,
        s: Value,
        most: i64,
        mut by: impl FnMut(&mut Vm, &mut Vec<u8>, &Found<N>) -> R<()>,
    ) -> R<(Value, i64)> {
        let mut out = std::mem::take(&mut self.x.scratch);
        out.clear();
        let len = self.str_len(s);
        let (mut at, mut copied, mut count) = (0, 0, 0);
        while count < most {
            let found = self.find_in::<P, N>(s, at);
            self.check_text(out.len())?;
            let Some(found) = found else {
                break;
            };
            self.copy_text(&mut out, s, copied, found.start);
            count += 1;
            by(self, &mut out, &found)?;
            (at, copied) = (found.end, found.end);
            if found.end == found.start {
                // The byte an empty match is before is passed over.
                if at == len {
                    break;
                }
                self.copy_text(&mut out, s, at, at + 1);
                (at, copied) = (at + 1, at + 1);
            }
            if P::ANCHORED {
                break;
            }
        }
        if count == 0 {
            self.keep_scratch(out);
            return Ok((s, 0));
        }
        self.check_length(out.len() + len - copied)?;
        self.copy_text(&mut out, s, copied, len);
        let result = self.str(&out);
        self.keep_scratch(out);
        Ok((result, count))
    }

    /// A replacement string's text, where `%1` is a capture and `%0` the match.
    pub fn expand<const N: usize>(
        &mut self,
        out: &mut Vec<u8>,
        s: Value,
        by: Value,
        found: &Found<N>,
    ) -> R<()> {
        let mut scratch = [0; 8];
        let most = self.longest_text();
        self.spend(self.str_len(by) / BYTES);
        let mut rest = self.bytes(by, &mut scratch).iter();
        while let Some(&byte) = rest.next() {
            if byte != b'%' {
                out.push(byte);
                continue;
            }
            let next = rest.next().copied().unwrap_or(0);
            let Some(i) = next.checked_sub(b'0').filter(|i| *i <= 9) else {
                out.push(next);
                continue;
            };
            let whole = i == 0 || (N == 0 && i == 1);
            let span = if whole {
                Some((found.start, found.end))
            } else {
                found.captures.get(usize::from(i) - 1).copied()
            };
            match span {
                None => return Err(self.error("invalid capture index")),
                Some((start, POSITION)) => append_number(out, (start + 1) as f64),
                Some((start, end)) => self.copy_text(out, s, start, end),
            }
            // Only an error is worth giving up the text the captures are put into.
            if self.is_dry() || out.len() > most {
                return self.check_text(out.len());
            }
        }
        Ok(())
    }

    /// Appends a capture's text.
    #[inline]
    pub fn append_capture(&mut self, out: &mut Vec<u8>, s: Value, (start, end): Span) -> R<()> {
        if end == POSITION {
            append_number(out, (start + 1) as f64);
        } else {
            self.copy_text(out, s, start, end);
        }
        self.check_text(out.len())
    }

    /// Appends a capture's text with every byte mapped to another.
    #[inline]
    pub fn append_mapped(
        &mut self,
        out: &mut Vec<u8>,
        s: Value,
        (start, end): Span,
        map: fn(&u8) -> u8,
    ) {
        self.spend((end - start) / BYTES);
        out.extend(self.bytes(s, &mut [0; 8])[start..end].iter().map(map));
    }

    /// Appends what a table or function gives for a match.
    pub fn ask<const N: usize>(
        &mut self,
        out: &mut Vec<u8>,
        s: Value,
        by: Value,
        found: &Found<N>,
    ) -> R<()> {
        let whole = (found.start, found.end);
        let first = self.captured(s, found.captures.first().copied().unwrap_or(whole))?;
        let value = if by.is_table() {
            self.index(by, first, Site::NONE)?
        } else {
            let base = self.top;
            self.reserve(N.max(1))?;
            self.stack[base] = first;
            for (i, span) in found.captures.iter().enumerate().skip(1) {
                self.stack[base + i] = self.captured(s, *span)?;
            }
            let given = Args { base, n: N.max(1) };
            let n = self.nested(by, given).map_err(|e| self.nowhere(e))?;
            self.result(given, n)
        };
        self.replacement(out, s, value, whole)
    }

    /// Appends a replacement: false and nil keep the match.
    pub fn replacement(
        &mut self,
        out: &mut Vec<u8>,
        s: Value,
        value: Value,
        (start, end): Span,
    ) -> R<()> {
        if !value.truthy() {
            self.copy_text(out, s, start, end);
        } else if !self.append(out, value) {
            let message = format!("invalid replacement value (a {})", value.type_name());
            return Err(self.error(message));
        }
        Ok(())
    }
}
