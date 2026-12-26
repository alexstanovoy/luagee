//! Shared analyzed Lua 5.1 pattern intermediate form.
//!
//! Both runtime pattern matching (interpreter and AOT runtime) and AOT constant-pattern code generation consume the
//! exact same [`AnalyzedPattern`], ensuring identical settled-repetition analysis, step accounting, and recursion
//! depth enforcement. Normal-sized patterns stay completely stack-resident (zero heap allocations during parse and
//! search), while arbitrarily large patterns spill seamlessly to `Vec`. Malformed patterns return `None` from parsing
//! so callers fall back to [`Matcher`] and preserve Lua 5.1's lazy match-time error reporting.

use crate::Limit;
use crate::work::{NoWork, Work, WorkSink};

use super::{
    ByteSet, CaptureBuf, ERR_PATTERN_TOO_COMPLEX, MAX_CAPTURES, Matcher, POSITION, PatternError,
    balance_bounded, class_end, find_byte, run_find,
};

/// Inline-first buffer for `Copy` elements: avoids heap allocation for normal patterns and spills to `Vec` for huge ones.
#[derive(Clone, Debug)]
enum SmallList<T: Copy, const N: usize> {
    Inline { buf: [T; N], len: usize },
    Heap(Vec<T>),
}

impl<T: Copy, const N: usize> SmallList<T, N> {
    #[inline(always)]
    fn new(fill: T) -> Self {
        Self::Inline {
            buf: [fill; N],
            len: 0,
        }
    }

    #[inline(always)]
    fn len(&self) -> usize {
        match self {
            Self::Inline { len, .. } => *len,
            Self::Heap(v) => v.len(),
        }
    }

    #[inline(always)]
    fn truncate(&mut self, new_len: usize) {
        match self {
            Self::Inline { len, .. } => *len = (*len).min(new_len),
            Self::Heap(v) => v.truncate(new_len),
        }
    }

    #[inline(always)]
    fn as_slice(&self) -> &[T] {
        match self {
            Self::Inline { buf, len } => &buf[..*len],
            Self::Heap(v) => v.as_slice(),
        }
    }

    #[inline(always)]
    fn as_mut_slice(&mut self) -> &mut [T] {
        match self {
            Self::Inline { buf, len } => &mut buf[..*len],
            Self::Heap(v) => v.as_mut_slice(),
        }
    }

    #[inline(always)]
    fn push(&mut self, value: T) {
        match self {
            Self::Inline { buf, len } if *len < N => {
                buf[*len] = value;
                *len += 1;
            }
            Self::Inline { buf, len } => {
                let mut v = Vec::with_capacity(N * 2);
                v.extend_from_slice(&buf[..*len]);
                v.push(value);
                *self = Self::Heap(v);
            }
            Self::Heap(v) => v.push(value),
        }
    }
}

impl<T: Copy + PartialEq, const N: usize> PartialEq for SmallList<T, N> {
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl<T: Copy + Eq, const N: usize> Eq for SmallList<T, N> {}

/// Repetition quantifier on a single byte-matching pattern item.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Repeat {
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
pub enum PatternItem {
    /// Single literal byte (`Repeat::Once` or repeated).
    Literal(u8, Repeat),
    /// Non-single byte set stored at `sets[set]`.
    Set(u32, Repeat),
    Open(u8),
    Close(u8),
    /// `()`: a position capture.
    Position(u8),
    /// `%bxy`.
    Balance(u8, u8),
    /// `%f[set]` where `set` indexes `sets`.
    Frontier(u32),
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
    Literal { start: u32, len: u32 },
    /// Single byte belonging to `sets[set]`.
    Byte(u32),
    /// Settled repetition (`*`/`+` or settled `-`): scan max without backtracking.
    Possessive { set: u32, at_least_one: bool },
    /// Backtracking greedy repetition (`*`/`+`): scan max, backtrack down to min.
    Greedy { set: u32, at_least_one: bool },
    /// Backtracking lazy repetition (`-`): try rest, then advance one matching byte.
    Lazy(u32),
    /// Settled optional (`?`): consume one matching byte if present, without backtracking.
    OptionalSettled(u32),
    /// Backtracking optional (`?`): try taking a matching byte first, then fall through without it.
    Optional(u32),
    /// Open substring capture `k`.
    Open(u8),
    /// Close substring capture `k`.
    Close(u8),
    /// Position capture `k` (`()`).
    Position(u8),
    /// Balanced delimiters `%bxy`.
    Balance(u8, u8),
    /// Frontier `%f[set]`.
    Frontier(u32),
    /// Backreference `%k` (0-based closed substring capture index).
    Backref(u8),
    /// End anchor `$`.
    End,
}

/// Shared analyzed form of a well-formed Lua 5.1 pattern.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct AnalyzedPattern {
    /// Whether a leading `^` anchors the pattern at the starting offset.
    pub anchored: bool,
    /// Whether any op in the pattern can recurse (`Greedy`, `Lazy`, or `Optional`).
    pub can_recurse: bool,
    /// What a match of the entire pattern can begin with (used for unanchored skipping).
    pub first: FirstSet,
    /// Exact upfront fuel charged by metered runtime parsing (`0` for short patterns without long sets).
    pub parse_fuel: u64,
    ops: SmallList<AnalyzedOp, 32>,
    sets: SmallList<ByteSet, 8>,
    literals: SmallList<u8, 32>,
    captures: [bool; MAX_CAPTURES],
    capture_len: usize,
}

/// Runtime pattern state: analyzed form when valid, or lazy [`Matcher`] fallback when malformed.
#[derive(Clone, Debug)]
pub struct CompiledPattern {
    analyzed: Option<AnalyzedPattern>,
}

impl CompiledPattern {
    /// Parses `pattern` with fuel and work accounting; malformed patterns fall back to [`Matcher`].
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

    /// Whether the pattern parsed into the shared analyzed form (`false` for malformed patterns).
    #[inline]
    #[must_use]
    pub fn is_analyzed(&self) -> bool {
        self.analyzed.is_some()
    }

    /// Searches `source` from `from`, using the analyzed form when valid and [`Matcher`] otherwise.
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
        match &self.analyzed {
            Some(analyzed) => analyzed.search(source, from, max_depth, fuel, fuel_limit, work),
            None => {
                let anchored = anchors && raw_pattern.first() == Some(&b'^');
                let mut m =
                    Matcher::with_work(source, raw_pattern, max_depth, *fuel, fuel_limit, work);
                let outcome = run_find(&mut m, from, anchored, check_captures);
                *fuel = m.fuel;
                let Some((start, end)) = outcome? else {
                    return Ok(None);
                };
                Ok(Some((start, end, m.take_captures())))
            }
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
    non_set_since_pay: usize,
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
        usize::try_from(*self.fuel).map_or(usize::MAX, |fuel| {
            fuel.saturating_mul(16).saturating_add(15)
        })
    }

    /// Charges non-set pattern bytes incrementally at 16 bytes per fuel.
    #[inline(always)]
    fn consume_non_set(&mut self, bytes: usize) -> Result<(), PatternError> {
        self.work.visit(Work::Bytes, bytes);
        self.non_set_since_pay += bytes;
        if self.non_set_since_pay >= 16 {
            let cost = (self.non_set_since_pay / 16) as u64;
            self.non_set_since_pay %= 16;
            self.spend_many(cost)?;
        }
        Ok(())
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
                self.spend_many(((end - p) / 16) as u64)?;
                end
            }
            Err(PatternError::Message(_)) if window < pattern.len() => {
                *self.fuel = 0;
                return Err(PatternError::Limit(self.fuel_limit));
            }
            Err(_) => {
                self.spend_many(((window - p) / 16) as u64)?;
                return Ok(None);
            }
        };
        self.spend_many(((end - p) / 16) as u64)?;
        let set = ByteSet::compile(pattern, p, end, &mut *self.work);
        Ok(Some((set, end)))
    }
}

impl AnalyzedPattern {
    /// Parses and analyzes a pattern without a fuel limit (used by AOT constant-pattern codegen).
    ///
    /// Returns `None` if the pattern is malformed or exceeds [`MAX_CAPTURES`].
    #[must_use]
    pub fn parse(pattern: &[u8], anchors: bool) -> Option<AnalyzedPattern> {
        let mut fuel = u64::MAX;
        Self::parse_metered(pattern, anchors, &mut fuel, Limit::FuelPerCall, &mut NoWork)
            .ok()
            .flatten()
    }

    /// Parses and analyzes a pattern, charging fuel and reporting work proportionally to pattern bytes and `[...]` sets.
    ///
    /// Returns `Ok(None)` when the pattern is malformed so callers fall back to lazy [`Matcher`] execution.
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
            non_set_since_pay: 0,
            parse_fuel: 0,
        };
        let mut p = usize::from(anchored);
        if anchored {
            meter.consume_non_set(1)?;
        }
        let mut raw_items: SmallList<PatternItem, 32> = SmallList::new(PatternItem::End);
        let mut sets: SmallList<ByteSet, 8> = SmallList::new(ByteSet::NONE);
        let mut captures = [false; MAX_CAPTURES];
        let mut capture_len = 0usize;
        let mut open = [0u8; MAX_CAPTURES];
        let mut open_len = 0usize;
        let len = pattern.len();

        while p < len {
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
                    let id = sets.len() as u32;
                    sets.push(set);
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
                        Ok(b) => PatternItem::Literal(b, repeat),
                        Err(set) => {
                            let id = sets.len() as u32;
                            sets.push(set);
                            PatternItem::Set(id, repeat)
                        }
                    }
                }
            };
            raw_items.push(item);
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
            capture_len,
            parse_fuel,
        )))
    }

    /// Linear-time right-to-left follow-set and settled-repetition analysis, plus in-place literal coalescing.
    fn analyze(
        anchored: bool,
        raw_items: &SmallList<PatternItem, 32>,
        mut sets: SmallList<ByteSet, 8>,
        captures: [bool; MAX_CAPTURES],
        capture_len: usize,
        parse_fuel: u64,
    ) -> AnalyzedPattern {
        let mut suffix_first = FirstSet {
            bytes: ByteSet::NONE,
            empty: true,
            at_end: true,
        };
        let mut suffix_always = true;
        let mut can_recurse = false;

        let mut ops: SmallList<AnalyzedOp, 32> = SmallList::new(AnalyzedOp::End);

        for &item in raw_items.as_slice().iter().rev() {
            let after = suffix_first;
            let rest_always = suffix_always;

            match item {
                PatternItem::Literal(byte, Repeat::Once) => {
                    ops.push(AnalyzedOp::Literal {
                        start: u32::from(byte),
                        len: 1,
                    });
                    suffix_always = false;
                    suffix_first = FirstSet {
                        bytes: ByteSet::byte(byte),
                        empty: false,
                        at_end: false,
                    };
                }
                PatternItem::Set(set_id, Repeat::Once) => {
                    let set = sets.as_slice()[set_id as usize];
                    ops.push(AnalyzedOp::Byte(set_id));
                    suffix_always = false;
                    suffix_first = FirstSet {
                        bytes: set,
                        empty: false,
                        at_end: false,
                    };
                }
                PatternItem::Literal(byte, repeat) => {
                    let set = ByteSet::byte(byte);
                    let settled = rest_always || (!after.empty && !after.bytes.meets(set));
                    if !(repeat == Repeat::Least && rest_always) {
                        let set_id = sets.len() as u32;
                        sets.push(set);
                        match repeat {
                            Repeat::Least if settled => ops.push(AnalyzedOp::Possessive {
                                set: set_id,
                                at_least_one: false,
                            }),
                            Repeat::Least => {
                                can_recurse = true;
                                ops.push(AnalyzedOp::Lazy(set_id));
                            }
                            Repeat::Maybe if settled => {
                                ops.push(AnalyzedOp::OptionalSettled(set_id));
                            }
                            Repeat::Maybe => {
                                can_recurse = true;
                                ops.push(AnalyzedOp::Optional(set_id));
                            }
                            Repeat::Most(at_least_one) if settled => {
                                ops.push(AnalyzedOp::Possessive {
                                    set: set_id,
                                    at_least_one,
                                });
                            }
                            Repeat::Most(at_least_one) => {
                                can_recurse = true;
                                ops.push(AnalyzedOp::Greedy {
                                    set: set_id,
                                    at_least_one,
                                });
                            }
                            Repeat::Once => unreachable!(),
                        }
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
                PatternItem::Set(set_id, repeat) => {
                    let set = sets.as_slice()[set_id as usize];
                    let settled = rest_always || (!after.empty && !after.bytes.meets(set));
                    match repeat {
                        Repeat::Least if rest_always => {}
                        Repeat::Least if settled => ops.push(AnalyzedOp::Possessive {
                            set: set_id,
                            at_least_one: false,
                        }),
                        Repeat::Least => {
                            can_recurse = true;
                            ops.push(AnalyzedOp::Lazy(set_id));
                        }
                        Repeat::Maybe if settled => {
                            ops.push(AnalyzedOp::OptionalSettled(set_id));
                        }
                        Repeat::Maybe => {
                            can_recurse = true;
                            ops.push(AnalyzedOp::Optional(set_id));
                        }
                        Repeat::Most(at_least_one) if settled => {
                            ops.push(AnalyzedOp::Possessive {
                                set: set_id,
                                at_least_one,
                            });
                        }
                        Repeat::Most(at_least_one) => {
                            can_recurse = true;
                            ops.push(AnalyzedOp::Greedy {
                                set: set_id,
                                at_least_one,
                            });
                        }
                        Repeat::Once => unreachable!(),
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
                PatternItem::Open(k) => ops.push(AnalyzedOp::Open(k)),
                PatternItem::Close(k) => ops.push(AnalyzedOp::Close(k)),
                PatternItem::Position(k) => ops.push(AnalyzedOp::Position(k)),
                PatternItem::Balance(open, close) => {
                    ops.push(AnalyzedOp::Balance(open, close));
                    suffix_always = false;
                    suffix_first = FirstSet {
                        bytes: ByteSet::byte(open),
                        empty: false,
                        at_end: false,
                    };
                }
                PatternItem::Frontier(set_id) => {
                    ops.push(AnalyzedOp::Frontier(set_id));
                    suffix_always = false;
                    suffix_first = FirstSet {
                        bytes: ByteSet::ALL,
                        empty: true,
                        at_end: true,
                    };
                }
                PatternItem::Backref(k) => {
                    ops.push(AnalyzedOp::Backref(k));
                    suffix_always = false;
                    suffix_first = FirstSet {
                        bytes: ByteSet::ALL,
                        empty: true,
                        at_end: true,
                    };
                }
                PatternItem::End => {
                    ops.push(AnalyzedOp::End);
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
        let mut literals: SmallList<u8, 32> = SmallList::new(0);
        let slice = ops.as_mut_slice();
        slice.reverse();
        let mut write = 0usize;
        for read in 0..slice.len() {
            let op = slice[read];
            if let AnalyzedOp::Literal { start: byte, .. } = op {
                let byte = byte as u8;
                if write > 0 {
                    if let AnalyzedOp::Literal { len, .. } = &mut slice[write - 1] {
                        literals.push(byte);
                        *len += 1;
                        continue;
                    }
                }
                let start = literals.len() as u32;
                literals.push(byte);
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
    pub fn byte_set(&self, id: u32) -> ByteSet {
        self.sets.as_slice()[id as usize]
    }

    /// Returns the literal byte slice referenced by [`AnalyzedOp::Literal`].
    #[inline(always)]
    #[must_use]
    pub fn literal(&self, start: u32, len: u32) -> &[u8] {
        let s = start as usize;
        &self.literals.as_slice()[s..s + len as usize]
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
        &self.captures[..self.capture_len]
    }

    /// First candidate offset `>= at` in `s` where a match may begin; `at_end` is true iff `s` reaches the subject's end.
    #[inline]
    #[must_use]
    pub fn next_start(&self, s: &[u8], at: usize, at_end: bool) -> Option<usize> {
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
    pub fn search<W: WorkSink>(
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
            captures: [(0, 0); MAX_CAPTURES],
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
                trial.steps(skipped)?;
                let Some(next) = next else {
                    return Ok(None);
                };
                at = next;
            }
            trial.steps(1)?;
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

    fn exec_from<W: WorkSink>(
        &self,
        mut op_idx: usize,
        s: &[u8],
        mut i: usize,
        trial: &mut ExecTrial<'_, W>,
    ) -> Result<Option<usize>, PatternError> {
        let ops = self.ops.as_slice();
        let sets = self.sets.as_slice();
        let literals = self.literals.as_slice();
        while let Some(&op) = ops.get(op_idx) {
            op_idx += 1;
            match op {
                AnalyzedOp::Literal { start, len } => {
                    let start = start as usize;
                    let len = len as usize;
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
                    if i >= s.len() || !sets[set_id as usize].has(s[i]) {
                        return Ok(None);
                    }
                    i += 1;
                }
                AnalyzedOp::Possessive {
                    set: set_id,
                    at_least_one,
                } => {
                    let set = sets[set_id as usize];
                    if at_least_one {
                        if i >= s.len() || !set.has(s[i]) {
                            return Ok(None);
                        }
                        i += 1;
                    }
                    let low = i;
                    let limit = trial.scan_limit(s.len() - i);
                    i = scan_set(s, i, limit, set);
                    trial.steps(i - low)?;
                }
                AnalyzedOp::Greedy {
                    set: set_id,
                    at_least_one,
                } => {
                    let set = sets[set_id as usize];
                    if at_least_one {
                        if i >= s.len() || !set.has(s[i]) {
                            return Ok(None);
                        }
                        i += 1;
                    }
                    let low = i;
                    let limit = trial.scan_limit(s.len() - i);
                    i = scan_set(s, i, limit, set);
                    trial.steps(i - low)?;
                    loop {
                        trial.steps(1)?;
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
                    let set = sets[set_id as usize];
                    loop {
                        trial.steps(1)?;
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
                    if i < s.len() && sets[set_id as usize].has(s[i]) {
                        i += 1;
                    }
                }
                AnalyzedOp::Optional(set_id) => {
                    if i < s.len() && sets[set_id as usize].has(s[i]) {
                        trial.steps(1)?;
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
                    trial.steps(scanned)?;
                    let Some(end) = end else {
                        return Ok(None);
                    };
                    i = end;
                }
                AnalyzedOp::Frontier(set_id) => {
                    let set = sets[set_id as usize];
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
                    trial.steps(1 + (len >> 4))?;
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

struct ExecTrial<'a, W: WorkSink> {
    captures: [(usize, usize); MAX_CAPTURES],
    depth: u32,
    max_depth: u32,
    fuel: &'a mut u64,
    fuel_limit: Limit,
    work: &'a mut W,
}

impl<W: WorkSink> ExecTrial<'_, W> {
    #[inline(always)]
    fn remaining(&self) -> usize {
        usize::try_from(*self.fuel).unwrap_or(usize::MAX)
    }

    #[inline(always)]
    fn scan_limit(&self, avail: usize) -> usize {
        avail.min(self.remaining().saturating_add(1))
    }

    #[inline(always)]
    fn steps(&mut self, count: usize) -> Result<(), PatternError> {
        let amount = count as u64;
        if *self.fuel < amount {
            let paid = usize::try_from(*self.fuel).unwrap_or(usize::MAX);
            *self.fuel = 0;
            if paid > 0 {
                self.work.visit(Work::Steps, paid);
            }
            return Err(PatternError::Limit(self.fuel_limit));
        }
        *self.fuel -= amount;
        if count > 0 {
            self.work.visit(Work::Steps, count);
        }
        Ok(())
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
