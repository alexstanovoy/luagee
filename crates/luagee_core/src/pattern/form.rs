//! Shared analyzed Lua 5.1 pattern intermediate form.
//!
//! Both runtime pattern matching (interpreter and AOT runtime) and AOT constant-pattern code generation consume the
//! exact same [`AnalyzedPattern`], ensuring identical settled-repetition analysis, step accounting, and recursion
//! depth enforcement. The intermediate form is strictly fixed-size inline (zero heap allocations). Patterns that are
//! malformed or exceed the inline capacity return `None` from parsing so all engines identically fall back to
//! [`Matcher`], preserving Lua 5.1's lazy match-time error reporting and keeping memory and parse work strictly
//! bounded.

use crate::Limit;
use crate::work::{NoWork, Work, WorkSink};

use super::{
    ByteSet, CaptureBuf, ERR_PATTERN_TOO_COMPLEX, MAX_CAPTURES, Matcher, POSITION, PatternError,
    balance_bounded, class_end, find_byte, run_find,
};

/// Maximum analyzed operations stored inline in [`AnalyzedPattern`].
const MAX_OPS: usize = 32;

/// Maximum distinct byte sets stored inline in [`AnalyzedPattern`].
const MAX_SETS: usize = 16;

/// Maximum coalesced literal bytes stored inline in [`AnalyzedPattern`].
const MAX_LITERALS: usize = 32;

/// Straight-line op units paid per fuel step (4 straight-line ops or 16 literal bytes per fuel).
pub const STRAIGHT_STEP_UNITS: usize = 4;

const WORK_BYTES_PER_UNIT: usize = 16 / STRAIGHT_STEP_UNITS;

const _: () = assert!(MAX_OPS <= u8::MAX as usize);
const _: () = assert!(MAX_SETS <= u8::MAX as usize);
const _: () = assert!(MAX_LITERALS <= u8::MAX as usize);
const _: () = assert!(16 % STRAIGHT_STEP_UNITS == 0);

/// Fixed-capacity inline buffer for `Copy` elements (never heap-allocates).
#[derive(Clone, Debug)]
struct InlineList<T: Copy, const N: usize> {
    buf: [T; N],
    len: u8,
}

impl<T: Copy, const N: usize> InlineList<T, N> {
    #[inline(always)]
    fn new(fill: T) -> Self {
        Self {
            buf: [fill; N],
            len: 0,
        }
    }

    #[inline(always)]
    fn len(&self) -> usize {
        usize::from(self.len)
    }

    #[inline(always)]
    fn truncate(&mut self, new_len: usize) {
        self.len = self.len.min(new_len as u8);
    }

    #[inline(always)]
    fn as_slice(&self) -> &[T] {
        &self.buf[..usize::from(self.len)]
    }

    #[inline(always)]
    fn as_mut_slice(&mut self) -> &mut [T] {
        &mut self.buf[..usize::from(self.len)]
    }

    #[inline(always)]
    fn try_push(&mut self, value: T) -> bool {
        let len = usize::from(self.len);
        if len < N {
            self.buf[len] = value;
            self.len += 1;
            true
        } else {
            false
        }
    }
}

/// Interns `set` into `sets`, reusing an existing slot when identical; returns `None` if full.
#[inline]
fn intern_set(sets: &mut InlineList<ByteSet, MAX_SETS>, set: ByteSet) -> Option<u8> {
    if let Some(pos) = sets.as_slice().iter().position(|&existing| existing == set) {
        return Some(pos as u8);
    }
    let id = sets.len() as u8;
    sets.try_push(set).then_some(id)
}

impl<T: Copy + PartialEq, const N: usize> PartialEq for InlineList<T, N> {
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl<T: Copy + Eq, const N: usize> Eq for InlineList<T, N> {}

/// Repetition quantifier on a single byte-matching pattern item.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Repeat {
    Once,
    /// `*` (`false`) and `+` (`true`): as many as match, at least zero or one.
    Most(bool),
    /// `-`: as few as will let the rest match.
    Least,
    /// `?`: zero or one.
    Maybe,
}

/// Raw parsed item prior to follow-set analysis.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PatternItem {
    /// Unrepeated single literal byte (coalesced into [`AnalyzedOp::Literal`] during analysis).
    Literal(u8),
    /// Byte set stored at `sets[set]` (including repeated single-byte literals).
    Set(u8, Repeat),
    Open(u8),
    Close(u8),
    /// `()`: a position capture.
    Position(u8),
    /// `%bxy`.
    Balance(u8, u8),
    /// `%f[set]` where `set` indexes `sets`.
    Frontier(u8),
    /// `%1`..`%9`: backreference to an already-closed substring capture.
    Backref(u8),
    /// Trailing `$`.
    End,
}

/// What a match of a pattern (or suffix) can begin with.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct FirstSet {
    pub bytes: ByteSet,
    /// It may take nothing anywhere.
    pub empty: bool,
    /// It may take nothing at the end of the subject.
    pub at_end: bool,
}

/// Analyzed pattern operation with follow-set / settled-repetition decisions baked in.
///
/// Byte sets are referenced by index into [`AnalyzedPattern::byte_set`] to keep each op compact and cache-friendly.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AnalyzedOp {
    /// Exact literal byte slice `literals[start..start + len]` (`len >= 1`).
    Literal { start: u8, len: u8 },
    /// Single byte belonging to `sets[set]`.
    Byte(u8),
    /// Settled repetition (`*`/`+` or settled `-`): scan max without backtracking.
    Possessive { set: u8, at_least_one: bool },
    /// Backtracking greedy repetition (`*`/`+`): scan max, backtrack down to min.
    Greedy { set: u8, at_least_one: bool },
    /// Backtracking lazy repetition (`-`): try rest, then advance one matching byte.
    Lazy(u8),
    /// Settled optional (`?`): consume one matching byte if present, without backtracking.
    OptionalSettled(u8),
    /// Backtracking optional (`?`): try taking a matching byte first, then fall through without it.
    Optional(u8),
    /// Open substring capture `k`.
    Open(u8),
    /// Close substring capture `k`.
    Close(u8),
    /// Position capture `k` (`()`).
    Position(u8),
    /// Balanced delimiters `%bxy`.
    Balance(u8, u8),
    /// Frontier `%f[set]`.
    Frontier(u8),
    /// Backreference `%k` (0-based closed substring capture index).
    Backref(u8),
    /// End anchor `$`.
    End,
}

/// Straight-line fuel weight of an [`AnalyzedOp`] in units of `1 / STRAIGHT_STEP_UNITS` fuel.
///
/// Multi-byte literals weigh `len.div_ceil(4)` units (16 bytes per fuel), backreferences charge their own
/// `1 + (len >> 4)` steps directly, and every other op weighs 1 unit (4 straight-line ops per fuel).
#[inline(always)]
#[must_use]
pub const fn op_units(op: AnalyzedOp) -> usize {
    match op {
        AnalyzedOp::Literal { len, .. } => (len as usize).div_ceil(4),
        AnalyzedOp::Backref(_) => 0,
        _ => 1,
    }
}

/// Shared strictly inline-bounded analyzed form of a well-formed Lua 5.1 pattern.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct AnalyzedPattern {
    /// Whether a leading `^` anchors the pattern at the starting offset.
    pub anchored: bool,
    /// Whether any op in the pattern can recurse (`Greedy`, `Lazy`, or `Optional`).
    pub can_recurse: bool,
    /// What a match of the entire pattern can begin with (used for unanchored skipping).
    pub first: FirstSet,
    /// Exact upfront fuel charged by metered runtime parsing.
    pub parse_fuel: u64,
    ops: InlineList<AnalyzedOp, MAX_OPS>,
    sets: InlineList<ByteSet, MAX_SETS>,
    literals: InlineList<u8, MAX_LITERALS>,
    captures: [bool; MAX_CAPTURES],
    capture_len: u8,
}

const _: () = assert!(std::mem::size_of::<AnalyzedPattern>() <= 1024);

/// Runtime pattern state: analyzed form when valid and within inline bounds, or lazy [`Matcher`] fallback otherwise.
#[derive(Clone, Debug)]
pub struct CompiledPattern {
    analyzed: Option<AnalyzedPattern>,
}

impl CompiledPattern {
    /// Parses `pattern` with fuel and work accounting; malformed or oversized patterns fall back to [`Matcher`].
    #[inline]
    pub fn parse_metered(
        pattern: &[u8],
        anchors: bool,
        fuel: &mut u64,
        fuel_limit: Limit,
        work: &mut impl WorkSink,
    ) -> Result<Self, PatternError> {
        let analyzed = AnalyzedPattern::parse_metered(pattern, anchors, fuel, fuel_limit, work)?;
        Ok(Self { analyzed })
    }

    /// Consumes this wrapper and returns its bounded analyzed form, if any.
    #[cfg(test)]
    #[inline]
    #[must_use]
    pub(crate) fn into_analyzed(self) -> Option<AnalyzedPattern> {
        self.analyzed
    }

    /// Searches `source` from `from`, using the analyzed form when available and [`Matcher`] otherwise.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub fn search<W: WorkSink>(
        &self,
        source: &[u8],
        raw_pattern: &[u8],
        from: usize,
        anchors: bool,
        check_captures: bool,
        max_depth: u32,
        fuel: &mut u64,
        fuel_limit: Limit,
        work: &mut W,
    ) -> Result<Option<(usize, usize, CaptureBuf)>, PatternError> {
        search_analyzed_or_fallback(
            self.analyzed.as_ref(),
            source,
            raw_pattern,
            from,
            anchors,
            check_captures,
            max_depth,
            fuel,
            fuel_limit,
            work,
        )
    }
}

/// Searches `source` using `analyzed` when present, otherwise falling back to [`Matcher`].
#[inline]
#[allow(clippy::too_many_arguments)]
pub fn search_analyzed_or_fallback<W: WorkSink>(
    analyzed: Option<&AnalyzedPattern>,
    source: &[u8],
    raw_pattern: &[u8],
    from: usize,
    anchors: bool,
    check_captures: bool,
    max_depth: u32,
    fuel: &mut u64,
    fuel_limit: Limit,
    work: &mut W,
) -> Result<Option<(usize, usize, CaptureBuf)>, PatternError> {
    match analyzed {
        Some(analyzed) => analyzed.search(source, from, max_depth, fuel, fuel_limit, work),
        None => {
            let anchored = anchors && raw_pattern.first() == Some(&b'^');
            let mut m = Matcher::with_work(source, raw_pattern, max_depth, *fuel, fuel_limit, work);
            let outcome = run_find(&mut m, from, anchored, check_captures);
            *fuel = m.fuel;
            let Some((start, end)) = outcome? else {
                return Ok(None);
            };
            Ok(Some((start, end, m.take_captures())))
        }
    }
}

/// Parses and searches `source` once from `from` (used by `string.find`, `string.match`, and `string.gmatch`).
#[inline]
#[allow(clippy::too_many_arguments)]
pub fn search_once<W: WorkSink>(
    source: &[u8],
    pattern: &[u8],
    from: usize,
    anchors: bool,
    check_captures: bool,
    max_depth: u32,
    fuel: &mut u64,
    fuel_limit: Limit,
    work: &mut W,
) -> Result<Option<(usize, usize, CaptureBuf)>, PatternError> {
    let compiled = CompiledPattern::parse_metered(pattern, anchors, fuel, fuel_limit, work)?;
    compiled.search(
        source,
        pattern,
        from,
        anchors,
        check_captures,
        max_depth,
        fuel,
        fuel_limit,
        work,
    )
}

struct ParseMeter<'a, W: WorkSink> {
    fuel: &'a mut u64,
    fuel_limit: Limit,
    work: &'a mut W,
    bytes_since_pay: usize,
    parse_fuel: u64,
}

impl<W: WorkSink> ParseMeter<'_, W> {
    #[inline(always)]
    fn spend_many(&mut self, amount: u64) -> Result<(), PatternError> {
        if *self.fuel < amount {
            *self.fuel = 0;
            return Err(PatternError::Limit(self.fuel_limit));
        }
        *self.fuel -= amount;
        self.parse_fuel = self.parse_fuel.saturating_add(amount);
        Ok(())
    }

    #[inline(always)]
    fn affordable_bytes(&self) -> usize {
        let slack = 15 - self.bytes_since_pay;
        usize::try_from(*self.fuel).map_or(usize::MAX, |fuel| {
            fuel.saturating_mul(16).saturating_add(slack)
        })
    }

    /// Charges `bytes` already visited in `work`, carrying remainders across sets so short sets never drop fuel.
    #[inline(always)]
    fn charge_scanned(&mut self, bytes: usize) -> Result<(), PatternError> {
        self.bytes_since_pay += bytes;
        if self.bytes_since_pay >= 16 {
            let cost = (self.bytes_since_pay / 16) as u64;
            self.bytes_since_pay %= 16;
            self.spend_many(cost)?;
        }
        Ok(())
    }

    /// Charges non-set pattern bytes incrementally at 16 bytes per fuel.
    #[inline(always)]
    fn consume_non_set(&mut self, bytes: usize) -> Result<(), PatternError> {
        self.work.visit(Work::Bytes, bytes);
        self.charge_scanned(bytes)
    }

    /// Parses a `[...]` set starting at `p`, paying for both `class_end` and `ByteSet::compile` before scanning.
    ///
    /// Returns `Ok(Some((set, end)))` for a valid set, `Ok(None)` for a malformed unclosed set, or `Err(Limit)`.
    fn parse_set(
        &mut self,
        pattern: &[u8],
        p: usize,
    ) -> Result<Option<(ByteSet, usize)>, PatternError> {
        let window = p.saturating_add(self.affordable_bytes()).min(pattern.len());
        let end = match class_end(&pattern[..window], p, &mut *self.work) {
            Ok(end) => {
                self.charge_scanned(end - p)?;
                end
            }
            Err(PatternError::Message(_)) if window < pattern.len() => {
                *self.fuel = 0;
                return Err(PatternError::Limit(self.fuel_limit));
            }
            Err(_) => {
                self.charge_scanned(window - p)?;
                return Ok(None);
            }
        };
        self.charge_scanned(end - p)?;
        let set = ByteSet::compile(pattern, p, end, &mut *self.work);
        Ok(Some((set, end)))
    }
}

impl AnalyzedPattern {
    /// Parses and analyzes a pattern without a fuel limit (used by AOT constant-pattern codegen).
    ///
    /// Returns `None` if the pattern is malformed, exceeds [`MAX_CAPTURES`], or exceeds inline bounds.
    #[must_use]
    pub fn parse(pattern: &[u8], anchors: bool) -> Option<AnalyzedPattern> {
        let mut fuel = u64::MAX;
        Self::parse_metered(pattern, anchors, &mut fuel, Limit::FuelPerCall, &mut NoWork)
            .ok()
            .flatten()
    }

    /// Parses and analyzes a pattern, charging fuel and reporting work proportionally to pattern bytes and `[...]` sets.
    ///
    /// Returns `Ok(None)` when the pattern is malformed or exceeds inline capacity so callers fall back to lazy
    /// [`Matcher`] execution.
    pub fn parse_metered(
        pattern: &[u8],
        anchors: bool,
        fuel: &mut u64,
        fuel_limit: Limit,
        work: &mut impl WorkSink,
    ) -> Result<Option<AnalyzedPattern>, PatternError> {
        let anchored = anchors && pattern.first() == Some(&b'^');
        let mut meter = ParseMeter {
            fuel,
            fuel_limit,
            work,
            bytes_since_pay: 0,
            parse_fuel: 0,
        };
        let mut p = usize::from(anchored);
        if anchored {
            meter.consume_non_set(1)?;
        }
        let mut raw_items: InlineList<PatternItem, MAX_OPS> = InlineList::new(PatternItem::End);
        let mut sets: InlineList<ByteSet, MAX_SETS> = InlineList::new(ByteSet::NONE);
        let mut captures = [false; MAX_CAPTURES];
        let mut capture_len = 0usize;
        let mut open = [0u8; MAX_CAPTURES];
        let mut open_len = 0usize;
        let len = pattern.len();

        while p < len {
            if raw_items.len() >= MAX_OPS {
                return Ok(None);
            }
            let byte = pattern[p];
            let item = match byte {
                b'(' if pattern.get(p + 1) == Some(&b')') => {
                    meter.consume_non_set(2)?;
                    p += 2;
                    if capture_len >= MAX_CAPTURES {
                        return Ok(None);
                    }
                    let idx = capture_len as u8;
                    captures[capture_len] = true;
                    capture_len += 1;
                    PatternItem::Position(idx)
                }
                b'(' => {
                    meter.consume_non_set(1)?;
                    p += 1;
                    if capture_len >= MAX_CAPTURES {
                        return Ok(None);
                    }
                    let idx = capture_len as u8;
                    open[open_len] = idx;
                    open_len += 1;
                    captures[capture_len] = false;
                    capture_len += 1;
                    PatternItem::Open(idx)
                }
                b')' => {
                    meter.consume_non_set(1)?;
                    p += 1;
                    if open_len == 0 {
                        return Ok(None);
                    }
                    open_len -= 1;
                    PatternItem::Close(open[open_len])
                }
                b'$' if p + 1 == len => {
                    meter.consume_non_set(1)?;
                    p += 1;
                    PatternItem::End
                }
                b'%' if pattern.get(p + 1) == Some(&b'b') => {
                    if p + 3 >= len {
                        meter.consume_non_set(len - p)?;
                        return Ok(None);
                    }
                    meter.consume_non_set(4)?;
                    let (x, y) = (pattern[p + 2], pattern[p + 3]);
                    p += 4;
                    PatternItem::Balance(x, y)
                }
                b'%' if pattern.get(p + 1) == Some(&b'f') => {
                    meter.consume_non_set(2)?;
                    p += 2;
                    if pattern.get(p) != Some(&b'[') {
                        return Ok(None);
                    }
                    let Some((set, end)) = meter.parse_set(pattern, p)? else {
                        return Ok(None);
                    };
                    p = end;
                    let Some(id) = intern_set(&mut sets, set) else {
                        return Ok(None);
                    };
                    PatternItem::Frontier(id)
                }
                b'%' if pattern.get(p + 1).is_some_and(u8::is_ascii_digit) => {
                    meter.consume_non_set(2)?;
                    let digit = pattern[p + 1];
                    p += 2;
                    let Some(cap) = usize::from(digit - b'0').checked_sub(1) else {
                        return Ok(None);
                    };
                    let closed = cap < capture_len
                        && !captures[cap]
                        && !open[..open_len].contains(&(cap as u8));
                    if !closed {
                        return Ok(None);
                    }
                    PatternItem::Backref(cap as u8)
                }
                _ => {
                    let single_or_set = match byte {
                        b'.' => {
                            meter.consume_non_set(1)?;
                            p += 1;
                            Err(ByteSet::ALL)
                        }
                        b'%' => {
                            if p + 1 >= len {
                                meter.consume_non_set(1)?;
                                return Ok(None);
                            }
                            meter.consume_non_set(2)?;
                            let class = pattern[p + 1];
                            p += 2;
                            let set = ByteSet::class(class);
                            match set.single() {
                                Some(b) => Ok(b),
                                None => Err(set),
                            }
                        }
                        b'[' => {
                            let Some((set, end)) = meter.parse_set(pattern, p)? else {
                                return Ok(None);
                            };
                            p = end;
                            match set.single() {
                                Some(b) => Ok(b),
                                None => Err(set),
                            }
                        }
                        other => {
                            meter.consume_non_set(1)?;
                            p += 1;
                            Ok(other)
                        }
                    };
                    let repeat = match pattern.get(p) {
                        Some(b'*') => {
                            meter.consume_non_set(1)?;
                            p += 1;
                            Repeat::Most(false)
                        }
                        Some(b'+') => {
                            meter.consume_non_set(1)?;
                            p += 1;
                            Repeat::Most(true)
                        }
                        Some(b'-') => {
                            meter.consume_non_set(1)?;
                            p += 1;
                            Repeat::Least
                        }
                        Some(b'?') => {
                            meter.consume_non_set(1)?;
                            p += 1;
                            Repeat::Maybe
                        }
                        _ => Repeat::Once,
                    };
                    match single_or_set {
                        Ok(b) if repeat == Repeat::Once => PatternItem::Literal(b),
                        Ok(b) => {
                            let Some(id) = intern_set(&mut sets, ByteSet::byte(b)) else {
                                return Ok(None);
                            };
                            PatternItem::Set(id, repeat)
                        }
                        Err(set) => {
                            let Some(id) = intern_set(&mut sets, set) else {
                                return Ok(None);
                            };
                            PatternItem::Set(id, repeat)
                        }
                    }
                }
            };
            if !raw_items.try_push(item) {
                return Ok(None);
            }
        }

        if open_len != 0 {
            return Ok(None);
        }

        let parse_fuel = meter.parse_fuel;
        Ok(Some(Self::analyze(
            anchored,
            &raw_items,
            sets,
            captures,
            capture_len as u8,
            parse_fuel,
        )))
    }

    /// Linear-time right-to-left follow-set and settled-repetition analysis, plus in-place literal coalescing.
    fn analyze(
        anchored: bool,
        raw_items: &InlineList<PatternItem, MAX_OPS>,
        sets: InlineList<ByteSet, MAX_SETS>,
        captures: [bool; MAX_CAPTURES],
        capture_len: u8,
        parse_fuel: u64,
    ) -> AnalyzedPattern {
        let mut suffix_first = FirstSet {
            bytes: ByteSet::NONE,
            empty: true,
            at_end: true,
        };
        let mut suffix_always = true;
        let mut can_recurse = false;

        let mut ops: InlineList<AnalyzedOp, MAX_OPS> = InlineList::new(AnalyzedOp::End);

        for &item in raw_items.as_slice().iter().rev() {
            let after = suffix_first;
            let rest_always = suffix_always;

            match item {
                PatternItem::Literal(byte) => {
                    let pushed = ops.try_push(AnalyzedOp::Literal {
                        start: byte,
                        len: 1,
                    });
                    debug_assert!(pushed);
                    suffix_always = false;
                    suffix_first = FirstSet {
                        bytes: ByteSet::byte(byte),
                        empty: false,
                        at_end: false,
                    };
                }
                PatternItem::Set(set_id, Repeat::Once) => {
                    let set = sets.as_slice()[usize::from(set_id)];
                    let pushed = ops.try_push(AnalyzedOp::Byte(set_id));
                    debug_assert!(pushed);
                    suffix_always = false;
                    suffix_first = FirstSet {
                        bytes: set,
                        empty: false,
                        at_end: false,
                    };
                }
                PatternItem::Set(set_id, repeat) => {
                    let set = sets.as_slice()[usize::from(set_id)];
                    let settled = rest_always || (!after.empty && !after.bytes.meets(set));
                    let op = match repeat {
                        Repeat::Least if rest_always => None,
                        Repeat::Least if settled => Some(AnalyzedOp::Possessive {
                            set: set_id,
                            at_least_one: false,
                        }),
                        Repeat::Least => {
                            can_recurse = true;
                            Some(AnalyzedOp::Lazy(set_id))
                        }
                        Repeat::Maybe if settled => Some(AnalyzedOp::OptionalSettled(set_id)),
                        Repeat::Maybe => {
                            can_recurse = true;
                            Some(AnalyzedOp::Optional(set_id))
                        }
                        Repeat::Most(at_least_one) if settled => Some(AnalyzedOp::Possessive {
                            set: set_id,
                            at_least_one,
                        }),
                        Repeat::Most(at_least_one) => {
                            can_recurse = true;
                            Some(AnalyzedOp::Greedy {
                                set: set_id,
                                at_least_one,
                            })
                        }
                        Repeat::Once => unreachable!(),
                    };
                    if let Some(op) = op {
                        let pushed = ops.try_push(op);
                        debug_assert!(pushed);
                    }
                    if repeat == Repeat::Most(true) {
                        suffix_always = false;
                        suffix_first = FirstSet {
                            bytes: set,
                            empty: false,
                            at_end: false,
                        };
                    } else {
                        suffix_first = FirstSet {
                            bytes: set.or(after.bytes),
                            empty: after.empty,
                            at_end: after.at_end,
                        };
                    }
                }
                PatternItem::Open(k) => {
                    let pushed = ops.try_push(AnalyzedOp::Open(k));
                    debug_assert!(pushed);
                }
                PatternItem::Close(k) => {
                    let pushed = ops.try_push(AnalyzedOp::Close(k));
                    debug_assert!(pushed);
                }
                PatternItem::Position(k) => {
                    let pushed = ops.try_push(AnalyzedOp::Position(k));
                    debug_assert!(pushed);
                }
                PatternItem::Balance(open, close) => {
                    let pushed = ops.try_push(AnalyzedOp::Balance(open, close));
                    debug_assert!(pushed);
                    suffix_always = false;
                    suffix_first = FirstSet {
                        bytes: ByteSet::byte(open),
                        empty: false,
                        at_end: false,
                    };
                }
                PatternItem::Frontier(set_id) => {
                    let pushed = ops.try_push(AnalyzedOp::Frontier(set_id));
                    debug_assert!(pushed);
                    suffix_always = false;
                    suffix_first = FirstSet {
                        bytes: ByteSet::ALL,
                        empty: true,
                        at_end: true,
                    };
                }
                PatternItem::Backref(k) => {
                    let pushed = ops.try_push(AnalyzedOp::Backref(k));
                    debug_assert!(pushed);
                    suffix_always = false;
                    suffix_first = FirstSet {
                        bytes: ByteSet::ALL,
                        empty: true,
                        at_end: true,
                    };
                }
                PatternItem::End => {
                    let pushed = ops.try_push(AnalyzedOp::End);
                    debug_assert!(pushed);
                    suffix_always = false;
                    suffix_first = FirstSet {
                        bytes: ByteSet::NONE,
                        empty: false,
                        at_end: true,
                    };
                }
            }
        }

        // Reverse in place and coalesce consecutive single-byte literals in place.
        let mut literals: InlineList<u8, MAX_LITERALS> = InlineList::new(0);
        let slice = ops.as_mut_slice();
        slice.reverse();
        let mut write = 0usize;
        for read in 0..slice.len() {
            let op = slice[read];
            if let AnalyzedOp::Literal { start: byte, .. } = op {
                if write > 0 {
                    if let AnalyzedOp::Literal { len, .. } = &mut slice[write - 1] {
                        let pushed = literals.try_push(byte);
                        debug_assert!(pushed);
                        *len += 1;
                        continue;
                    }
                }
                let start = literals.len() as u8;
                let pushed = literals.try_push(byte);
                debug_assert!(pushed);
                slice[write] = AnalyzedOp::Literal { start, len: 1 };
                write += 1;
            } else {
                slice[write] = op;
                write += 1;
            }
        }
        ops.truncate(write);

        AnalyzedPattern {
            anchored,
            can_recurse,
            first: suffix_first,
            parse_fuel,
            ops,
            sets,
            literals,
            captures,
            capture_len,
        }
    }

    /// Lowered operations in execution order.
    #[inline(always)]
    #[must_use]
    pub fn ops(&self) -> &[AnalyzedOp] {
        self.ops.as_slice()
    }

    /// Looks up the [`ByteSet`] referenced by an op's set index.
    #[inline(always)]
    #[must_use]
    pub fn byte_set(&self, id: u8) -> ByteSet {
        self.sets.as_slice()[usize::from(id)]
    }

    /// Returns the literal byte slice referenced by [`AnalyzedOp::Literal`].
    #[inline(always)]
    #[must_use]
    pub fn literal(&self, start: u8, len: u8) -> &[u8] {
        let s = usize::from(start);
        &self.literals.as_slice()[s..s + usize::from(len)]
    }

    /// Returns all backing literal bytes.
    #[inline(always)]
    #[must_use]
    pub fn literals(&self) -> &[u8] {
        self.literals.as_slice()
    }

    /// Per-capture position flags (`true` for `()`, `false` for `(...)`).
    #[inline(always)]
    #[must_use]
    pub fn captures(&self) -> &[bool] {
        &self.captures[..usize::from(self.capture_len)]
    }

    /// First candidate offset `>= at` in `s` where a match may begin; `at_end` is true iff `s` reaches the subject's end.
    #[inline]
    #[must_use]
    fn next_start(&self, s: &[u8], at: usize, at_end: bool) -> Option<usize> {
        if self.anchored || self.first.empty {
            return Some(at);
        }
        let rest = &s[at..];
        let found = if self.first.bytes == ByteSet::ALL {
            (!rest.is_empty()).then_some(0)
        } else if self.first.bytes == ByteSet::NONE {
            None
        } else if let Some(byte) = self.first.bytes.single() {
            find_byte(rest, byte)
        } else {
            rest.iter().position(|&b| self.first.bytes.has(b))
        };
        let offset = if self.first.at_end {
            found.or_else(|| at_end.then_some(rest.len()))
        } else {
            found
        };
        offset.map(|n| at + n)
    }

    /// Searches `source` from `from`, enforcing exact shared step accounting and `max_depth`.
    #[inline]
    pub fn search<W: WorkSink>(
        &self,
        source: &[u8],
        at: usize,
        max_depth: u32,
        fuel: &mut u64,
        fuel_limit: Limit,
        work: &mut W,
    ) -> Result<Option<(usize, usize, CaptureBuf)>, PatternError> {
        match usize::from(self.capture_len) {
            0 => self.search_n::<0, W>(source, at, max_depth, fuel, fuel_limit, work),
            1..=4 => self.search_n::<4, W>(source, at, max_depth, fuel, fuel_limit, work),
            5..=8 => self.search_n::<8, W>(source, at, max_depth, fuel, fuel_limit, work),
            _ => self.search_n::<MAX_CAPTURES, W>(source, at, max_depth, fuel, fuel_limit, work),
        }
    }

    fn search_n<const N: usize, W: WorkSink>(
        &self,
        source: &[u8],
        mut at: usize,
        max_depth: u32,
        fuel: &mut u64,
        fuel_limit: Limit,
        work: &mut W,
    ) -> Result<Option<(usize, usize, CaptureBuf)>, PatternError> {
        if at > source.len() {
            return Ok(None);
        }
        let mut trial = ExecTrial {
            captures: [(0, 0); N],
            depth: 0,
            max_depth,
            fuel,
            fuel_limit,
            work,
        };
        loop {
            if !self.anchored {
                let avail = source.len() - at;
                let limit = trial.scan_limit(avail);
                let end = at + limit;
                let next = self.next_start(&source[..end], at, end == source.len());
                let skipped = next.unwrap_or(end) - at;
                trial.steps_work(skipped)?;
                let Some(next) = next else {
                    return Ok(None);
                };
                at = next;
            }
            trial.steps_only(1)?;
            trial.enter()?;
            let found = self.exec_from(0, source, at, &mut trial);
            trial.leave();
            if let Some(end) = found? {
                let captures = CaptureBuf::from_spans(&trial.captures, self.captures());
                return Ok(Some((at, end, captures)));
            }
            if self.anchored || at >= source.len() {
                return Ok(None);
            }
            at += 1;
        }
    }

    fn exec_from<const N: usize, W: WorkSink>(
        &self,
        mut op_idx: usize,
        s: &[u8],
        mut i: usize,
        trial: &mut ExecTrial<'_, N, W>,
    ) -> Result<Option<usize>, PatternError> {
        let ops = self.ops.as_slice();
        let sets = self.sets.as_slice();
        let literals = self.literals.as_slice();
        let mut budget = STRAIGHT_STEP_UNITS;
        while let Some(&op) = ops.get(op_idx) {
            op_idx += 1;
            let cost = op_units(op);
            if cost > 0 {
                if cost > budget {
                    let extra = (cost - budget).div_ceil(STRAIGHT_STEP_UNITS);
                    trial.steps_only(extra)?;
                    budget += extra * STRAIGHT_STEP_UNITS;
                }
                budget -= cost;
                trial.work.visit(Work::Bytes, cost * WORK_BYTES_PER_UNIT);
            }
            match op {
                AnalyzedOp::Literal { start, len } => {
                    let start = usize::from(start);
                    let len = usize::from(len);
                    if len == 1 {
                        if i >= s.len() || s[i] != literals[start] {
                            return Ok(None);
                        }
                        i += 1;
                    } else {
                        if !s[i..].starts_with(&literals[start..start + len]) {
                            return Ok(None);
                        }
                        i += len;
                    }
                }
                AnalyzedOp::Byte(set_id) => {
                    if i >= s.len() || !sets[usize::from(set_id)].has(s[i]) {
                        return Ok(None);
                    }
                    i += 1;
                }
                AnalyzedOp::Possessive {
                    set: set_id,
                    at_least_one,
                } => {
                    let set = sets[usize::from(set_id)];
                    if at_least_one {
                        if i >= s.len() || !set.has(s[i]) {
                            return Ok(None);
                        }
                        i += 1;
                    }
                    let low = i;
                    let limit = trial.scan_limit(s.len() - i);
                    i = scan_set(s, i, limit, set);
                    trial.steps_work(i - low)?;
                }
                AnalyzedOp::Greedy {
                    set: set_id,
                    at_least_one,
                } => {
                    let set = sets[usize::from(set_id)];
                    if at_least_one {
                        if i >= s.len() || !set.has(s[i]) {
                            return Ok(None);
                        }
                        i += 1;
                    }
                    let low = i;
                    let limit = trial.scan_limit(s.len() - i);
                    i = scan_set(s, i, limit, set);
                    trial.steps_work(i - low)?;
                    loop {
                        trial.steps_only(1)?;
                        trial.enter()?;
                        let found = self.exec_from(op_idx, s, i, trial);
                        trial.leave();
                        if let Some(end) = found? {
                            return Ok(Some(end));
                        }
                        if i == low {
                            return Ok(None);
                        }
                        i -= 1;
                    }
                }
                AnalyzedOp::Lazy(set_id) => {
                    let set = sets[usize::from(set_id)];
                    loop {
                        trial.steps_only(1)?;
                        trial.enter()?;
                        let found = self.exec_from(op_idx, s, i, trial);
                        trial.leave();
                        if let Some(end) = found? {
                            return Ok(Some(end));
                        }
                        if i >= s.len() || !set.has(s[i]) {
                            return Ok(None);
                        }
                        i += 1;
                    }
                }
                AnalyzedOp::OptionalSettled(set_id) => {
                    if i < s.len() && sets[usize::from(set_id)].has(s[i]) {
                        i += 1;
                    }
                }
                AnalyzedOp::Optional(set_id) => {
                    if i < s.len() && sets[usize::from(set_id)].has(s[i]) {
                        trial.steps_only(1)?;
                        trial.enter()?;
                        let found = self.exec_from(op_idx, s, i + 1, trial);
                        trial.leave();
                        if let Some(end) = found? {
                            return Ok(Some(end));
                        }
                    }
                }
                AnalyzedOp::Open(k) => trial.captures[usize::from(k)].0 = i,
                AnalyzedOp::Close(k) => trial.captures[usize::from(k)].1 = i,
                AnalyzedOp::Position(k) => trial.captures[usize::from(k)] = (i, POSITION),
                AnalyzedOp::Balance(open, close) => {
                    let (end, scanned) = balance_bounded(s, i, open, close, trial.remaining());
                    trial.steps_work(scanned)?;
                    let Some(end) = end else {
                        return Ok(None);
                    };
                    i = end;
                }
                AnalyzedOp::Frontier(set_id) => {
                    let set = sets[usize::from(set_id)];
                    let before = if i == 0 { 0 } else { s[i - 1] };
                    let here = s.get(i).copied().unwrap_or(0);
                    if set.has(before) || !set.has(here) {
                        return Ok(None);
                    }
                }
                AnalyzedOp::Backref(k) => {
                    let (from, to) = trial.captures[usize::from(k)];
                    let len = to - from;
                    if i + len > s.len() {
                        return Ok(None);
                    }
                    trial.steps_only(1 + (len >> 4))?;
                    trial.work.visit(Work::Bytes, len.max(WORK_BYTES_PER_UNIT));
                    if s[i..i + len] != s[from..to] {
                        return Ok(None);
                    }
                    i += len;
                }
                AnalyzedOp::End => {
                    if i != s.len() {
                        return Ok(None);
                    }
                }
            }
        }
        Ok(Some(i))
    }
}

#[inline(always)]
fn scan_set(s: &[u8], mut i: usize, limit: usize, set: ByteSet) -> usize {
    if set == ByteSet::ALL {
        return i + limit;
    }
    if let Some(stop) = set.not().single() {
        return i + find_byte(&s[i..i + limit], stop).unwrap_or(limit);
    }
    for &b in &s[i..i + limit] {
        if !set.has(b) {
            break;
        }
        i += 1;
    }
    i
}

struct ExecTrial<'a, const N: usize, W: WorkSink> {
    captures: [(usize, usize); N],
    depth: u32,
    max_depth: u32,
    fuel: &'a mut u64,
    fuel_limit: Limit,
    work: &'a mut W,
}

impl<const N: usize, W: WorkSink> ExecTrial<'_, N, W> {
    #[inline(always)]
    fn remaining(&self) -> usize {
        usize::try_from(*self.fuel).unwrap_or(usize::MAX)
    }

    #[inline(always)]
    fn scan_limit(&self, avail: usize) -> usize {
        avail.min(self.remaining().saturating_add(1))
    }

    /// Spends `count` fuel steps without reporting `Work::Steps` (caller reports actual op/byte work directly).
    #[inline(always)]
    fn steps_only(&mut self, count: usize) -> Result<(), PatternError> {
        let amount = count as u64;
        if *self.fuel < amount {
            *self.fuel = 0;
            return Err(PatternError::Limit(self.fuel_limit));
        }
        *self.fuel -= amount;
        Ok(())
    }

    /// Spends `count` fuel steps and records `count` units of `Work::Steps` for scanned bytes.
    #[inline(always)]
    fn steps_work(&mut self, count: usize) -> Result<(), PatternError> {
        if count > 0 {
            self.work.visit(Work::Steps, count);
        }
        self.steps_only(count)
    }

    #[inline(always)]
    fn enter(&mut self) -> Result<(), PatternError> {
        if self.depth >= self.max_depth {
            return Err(PatternError::Message(ERR_PATTERN_TOO_COMPLEX));
        }
        self.depth += 1;
        Ok(())
    }

    #[inline(always)]
    fn leave(&mut self) {
        self.depth -= 1;
    }
}
