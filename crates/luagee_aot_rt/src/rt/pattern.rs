//! What compiled patterns run on. The compiler lowers the shared analyzed pattern form in `luagee_core::pattern`
//! into a Rust type implementing [`Pattern`], so each constant pattern runs specialized code with the exact same step
//! accounting and recursion limit as runtime patterns.

#[cfg(feature = "fuel")]
use luagee_core::Limit;
pub use luagee_core::pattern::{
    ByteSet, ERR_PATTERN_TOO_COMPLEX, POSITION, PatternError, balance, balance_bounded, find_byte,
};

use super::call::Args;
use super::error::R;
use super::value::Value;
use super::{Site, Text, Vm};

/// Where a capture begins and ends.
pub type Span = (usize, usize);

/// An attempt to match: its captures so far, recursion depth, and the fuel it has.
pub struct Trial<const N: usize> {
    pub captures: [Span; N],
    depth: u32,
    max_depth: u32,
    stack_floor: usize,
    #[cfg(feature = "fuel")]
    left: i64,
}

impl<const N: usize> Trial<N> {
    #[inline(always)]
    fn new(vm: &Vm) -> Trial<N> {
        Self::with_max_depth(vm, vm.x.limits.pattern_depth)
    }

    #[inline(always)]
    fn with_max_depth(vm: &Vm, max_depth: u32) -> Trial<N> {
        Trial {
            captures: [(0, 0); N],
            depth: 0,
            max_depth,
            stack_floor: vm.x.stack_floor,
            #[cfg(feature = "fuel")]
            left: vm.fuel.left(),
        }
    }

    /// Remaining fuel steps available before failing.
    #[inline(always)]
    pub fn remaining(&self) -> usize {
        #[cfg(feature = "fuel")]
        {
            usize::try_from(self.left.max(0) as u64).unwrap_or(usize::MAX)
        }
        #[cfg(not(feature = "fuel"))]
        {
            usize::MAX
        }
    }

    /// Maximum bytes to scan in a single loop without overshooting remaining fuel.
    #[inline(always)]
    pub fn scan_limit(&self, avail: usize) -> usize {
        #[cfg(feature = "fuel")]
        {
            avail.min(self.remaining().saturating_add(1))
        }
        #[cfg(not(feature = "fuel"))]
        {
            avail
        }
    }

    /// Counts steps. Fails with `Limit::FuelPerCall` once there is no fuel left.
    #[inline(always)]
    pub fn steps(&mut self, _steps: usize) -> Result<(), PatternError> {
        #[cfg(feature = "fuel")]
        {
            self.left = self.left.saturating_sub_unsigned(_steps as u64);
            if self.left < 0 {
                return Err(PatternError::Limit(Limit::FuelPerCall));
            }
        }
        Ok(())
    }

    /// Enters one pattern recursion level, enforcing `Limits::pattern_depth` and the native stack floor.
    #[inline(always)]
    pub fn enter(&mut self) -> Result<(), PatternError> {
        if self.depth >= self.max_depth {
            return Err(PatternError::Message(ERR_PATTERN_TOO_COMPLEX));
        }
        if self.stack_floor != 0 && super::sp_below_floor(self.stack_floor) {
            return Err(PatternError::Message("stack overflow"));
        }
        self.depth += 1;
        Ok(())
    }

    /// Leaves one pattern recursion level.
    #[inline(always)]
    pub fn leave(&mut self) {
        self.depth -= 1;
    }

    #[inline(always)]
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
    /// Whether `run` can call backtracking helpers that increment recursion depth.
    const CAN_RECURSE: bool;
    /// Upfront parse fuel matching runtime pattern analysis (`0` for short patterns without long sets).
    const PARSE_FUEL: usize;
    /// The first place from `at` on in `s` where a match can begin; `at_end` is true iff `s` reaches the subject end.
    fn next(s: &[u8], at: usize, at_end: bool) -> Option<usize>;
    /// The end of the match that begins at `at`.
    fn run(s: &[u8], at: usize, trial: &mut Trial<N>) -> Result<Option<usize>, PatternError>;
}

#[inline(always)]
fn search<P: Pattern<N>, const N: usize>(
    s: &[u8],
    mut at: usize,
    trial: &mut Trial<N>,
) -> Result<Option<Found<N>>, PatternError> {
    if at > s.len() {
        trial.steps(0)?;
        return Ok(None);
    }
    loop {
        if !P::ANCHORED {
            #[cfg(feature = "fuel")]
            let next = {
                let avail = s.len() - at;
                let limit = trial.scan_limit(avail);
                let end = at + limit;
                let next = P::next(&s[..end], at, end == s.len());
                let skipped = next.unwrap_or(end) - at;
                trial.steps(skipped)?;
                next
            };
            #[cfg(not(feature = "fuel"))]
            let next = P::next(s, at, true);
            let Some(next) = next else {
                return Ok(None);
            };
            at = next;
        }
        trial.steps(1)?;
        let found = if P::CAN_RECURSE {
            trial.enter()?;
            let found = P::run(s, at, trial);
            trial.leave();
            found
        } else {
            if trial.max_depth == 0 {
                return Err(PatternError::Message(ERR_PATTERN_TOO_COMPLEX));
            }
            P::run(s, at, trial)
        };
        if let Some(end) = found? {
            return Ok(Some(Found {
                start: at,
                end,
                captures: trial.captures,
            }));
        }
        if P::ANCHORED || at >= s.len() {
            return Ok(None);
        }
        at += 1;
    }
}

impl Vm {
    /// A search's first byte offset, from the position a program gives.
    #[inline(always)]
    pub fn offset(&self, s: Value, position: i64) -> usize {
        luagee_core::string::find_start(self.str_len(s), position)
    }

    #[inline(always)]
    fn search_in_with_depth<P: Pattern<N>, const N: usize>(
        &mut self,
        s: Value,
        from: usize,
        max_depth: u32,
    ) -> R<Option<Found<N>>> {
        let mut trial = Trial::with_max_depth(self, max_depth);
        let found = search::<P, N>(self.bytes(s, &mut [0; 8]), from, &mut trial);
        trial.end(self);
        found.map_err(|e| self.pattern_error(e))
    }

    #[inline(always)]
    fn search_in<P: Pattern<N>, const N: usize>(
        &mut self,
        s: Value,
        from: usize,
    ) -> R<Option<Found<N>>> {
        let mut trial = Trial::new(self);
        let found = search::<P, N>(self.bytes(s, &mut [0; 8]), from, &mut trial);
        trial.end(self);
        found.map_err(|e| self.pattern_error(e))
    }

    /// The first match in a string from a byte offset.
    #[inline]
    pub fn find_in<P: Pattern<N>, const N: usize>(
        &mut self,
        s: Value,
        from: usize,
    ) -> R<Option<Found<N>>> {
        if cfg!(feature = "fuel") && P::PARSE_FUEL > 0 {
            self.pay(P::PARSE_FUEL)?;
        }
        self.search_in::<P, N>(s, from)
    }

    /// The next match of a `gmatch`, whose place moves behind it.
    #[inline]
    pub fn next_in<P: Pattern<N>, const N: usize>(
        &mut self,
        s: Value,
        at: &mut usize,
    ) -> R<Option<Found<N>>> {
        let Some(found) = self.find_in::<P, N>(s, *at)? else {
            *at = self.str_len(s) + 1;
            return Ok(None);
        };
        *at = found.end + usize::from(found.end == found.start);
        Ok(Some(found))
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

    /// `string.gsub`: every match replaced by what `by` appends for it. The new string and how many there were.
    #[inline]
    pub fn replace_in<P: Pattern<N>, const N: usize>(
        &mut self,
        s: Value,
        most: i64,
        by: impl FnMut(&mut Vm, &mut Text, &Found<N>) -> R<()>,
    ) -> R<(Value, i64)> {
        self.with_text(|vm, out| {
            let count = vm.replace_into::<P, N>(out, s, most, by)?;
            let result = if count == 0 { s } else { vm.finished(out)? };
            Ok((result, count))
        })
    }

    #[inline(always)]
    fn replace_into<P: Pattern<N>, const N: usize>(
        &mut self,
        out: &mut Text,
        s: Value,
        most: i64,
        mut by: impl FnMut(&mut Vm, &mut Text, &Found<N>) -> R<()>,
    ) -> R<i64> {
        if most <= 0 {
            return Ok(0);
        }
        if cfg!(feature = "fuel") && P::PARSE_FUEL > 0 {
            self.pay(P::PARSE_FUEL)?;
        }
        let len = self.str_len(s);
        let max_depth = self.x.limits.pattern_depth;
        let (mut at, mut copied, mut count) = (0, 0, 0);
        while count < most {
            let found = self.search_in_with_depth::<P, N>(s, at, max_depth)?;
            self.make_room(out, 0)?;
            let Some(found) = found else {
                break;
            };
            self.add_part(out, s, copied, found.start)?;
            count += 1;
            self.pay(1_u64)?;
            by(self, out, &found)?;
            (at, copied) = (found.end, found.end);
            if found.end == found.start {
                // The byte an empty match is before is passed over.
                if at == len {
                    break;
                }
                self.add_part(out, s, at, at + 1)?;
                (at, copied) = (at + 1, at + 1);
            }
            if P::ANCHORED {
                break;
            }
        }
        if count > 0 {
            self.add_part(out, s, copied, len)?;
        }
        Ok(count)
    }

    /// Shared replacement template expander over [`luagee_core::string::next_replacement_step`].
    pub(super) fn expand_replacement(
        &mut self,
        out: &mut Text,
        by: Value,
        mut on_capture: impl FnMut(&mut Vm, &mut Text, u8) -> R<()>,
    ) -> R<()> {
        let len = self.str_len(by);
        self.pay(luagee_core::fuel::string_gsub_replacement(len))?;
        let mut at = 0;
        loop {
            let mut scratch = [0; 8];
            let step = {
                let rest = &self.bytes(by, &mut scratch)[at..];
                luagee_core::string::next_replacement_step(rest).map(|(piece, consumed)| {
                    let kind = match piece {
                        luagee_core::string::ReplacementPiece::Literal(lit) => Ok(lit.len()),
                        luagee_core::string::ReplacementPiece::Byte(byte) => Err(Ok(byte)),
                        luagee_core::string::ReplacementPiece::Capture(digit) => Err(Err(digit)),
                    };
                    (kind, consumed)
                })
            };
            let Some((kind, consumed)) = step else {
                return Ok(());
            };
            match kind {
                Ok(lit_len) => self.add_part(out, by, at, at + lit_len)?,
                Err(Ok(byte)) => self.add_byte(out, byte)?,
                Err(Err(digit)) => on_capture(self, out, digit)?,
            }
            at += consumed;
        }
    }

    /// A replacement string's text, where `%1` is a capture and `%0` the match.
    pub fn expand<const N: usize>(
        &mut self,
        out: &mut Text,
        s: Value,
        by: Value,
        found: &Found<N>,
    ) -> R<()> {
        self.expand_replacement(out, by, |vm, out, i| {
            let whole = i == 0 || (N == 0 && i == 1);
            let span = if whole {
                Some((found.start, found.end))
            } else {
                found.captures.get(usize::from(i) - 1).copied()
            };
            match span {
                None => Err(vm.error(luagee_core::string::ERR_INVALID_CAPTURE_INDEX)),
                Some(span) => vm.append_capture(out, s, span),
            }
        })
    }

    /// Appends a capture's text.
    #[inline]
    pub fn append_capture(&mut self, out: &mut Text, s: Value, (start, end): Span) -> R<()> {
        if end == POSITION {
            self.add_number(out, (start + 1) as f64)
        } else {
            self.add_part(out, s, start, end)
        }
    }

    /// Appends a capture's text with every byte mapped to another (lowering `string.gsub(..., string.upper/lower)`).
    ///
    /// Enforces `MAX_C_DEPTH` and charges `string.upper`/`string.lower`'s copy fuel; callers with fuel metering
    /// enabled pay per-capture slice fuel beforehand so multi-capture patterns match interpreter accounting exactly.
    #[inline]
    pub fn append_mapped(
        &mut self,
        out: &mut Text,
        s: Value,
        (start, end): Span,
        map: fn(&u8) -> u8,
    ) -> R<()> {
        let len = end - start;
        self.check_c_depth()?;
        self.pay_copy(len)?;
        self.charge_text(out, len)?;
        self.make_room(out, len)?;
        out.extend(self.bytes(s, &mut [0; 8])[start..end].iter().map(map));
        Ok(())
    }

    /// Appends what a table or function gives for a match.
    pub fn ask<const N: usize>(
        &mut self,
        out: &mut Text,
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
        out: &mut Text,
        s: Value,
        value: Value,
        (start, end): Span,
    ) -> R<()> {
        if !value.truthy() {
            self.add_part(out, s, start, end)?;
        } else if !self.add_value(out, value)? {
            return Err(self.error(luagee_core::string::format_invalid_replacement(
                value.type_name(),
            )));
        }
        Ok(())
    }
}
