//! Lua 5.1's patterns, as `lstrlib.c` matches them, with every step paid in fuel and the recursion bounded.

mod form;

#[cfg(test)]
use form::search_once;
pub use form::{
    AnalyzedOp, AnalyzedPattern, FirstSet, STRAIGHT_STEP_UNITS, op_units,
    search_analyzed_or_fallback, search_analyzed_or_fallback_with_stack_guard,
};

/// Optional native stack guard `(floor, check)` where `check(floor)` returns `true` once the
/// current native stack pointer has crossed `floor`.
pub type StackGuard = Option<(usize, fn(usize) -> bool)>;

use crate::Limit;
use crate::work::{NoWork, Work, WorkSink};

/// The most captures a pattern may have (Lua's `LUA_MAXCAPTURES`).
pub(crate) const MAX_CAPTURES: usize = 32;

/// Sentinel span end denoting a position capture `()`.
pub const POSITION: usize = usize::MAX;

/// Error raised when pattern backtracking exceeds `Limits::pattern_depth`.
pub const ERR_PATTERN_TOO_COMPLEX: &str = "pattern too complex";

#[derive(Clone, Copy, Debug)]
pub enum Capture {
    /// A substring: start and length.
    Span(usize, usize),
    /// `()`: a position.
    Position(usize),
    Unfinished(usize),
}

/// A pattern error: a message for the caller to raise, or a limit.
#[derive(Debug)]
pub enum PatternError {
    Message(&'static str),
    Limit(Limit),
}

const SMALL_CAPTURES: usize = 8;
const UNFINISHED: usize = usize::MAX - 1;

enum CaptureStorage {
    Empty,
    Small([(usize, usize); SMALL_CAPTURES]),
    Large(Box<[(usize, usize); MAX_CAPTURES]>),
}

/// Fixed storage for Lua's bounded number of captures without zeroing all 32 slots on small patterns.
pub struct CaptureBuf {
    storage: CaptureStorage,
    len: usize,
}

impl Default for CaptureBuf {
    #[inline(always)]
    fn default() -> Self {
        Self::new()
    }
}

impl CaptureBuf {
    #[inline(always)]
    pub fn new() -> Self {
        Self {
            storage: CaptureStorage::Empty,
            len: 0,
        }
    }

    #[inline(always)]
    pub fn len(&self) -> usize {
        self.len
    }

    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline(always)]
    pub(crate) fn clear(&mut self) {
        self.len = 0;
    }

    #[inline(always)]
    fn encode(cap: Capture) -> (usize, usize) {
        match cap {
            Capture::Span(start, len) => (start, len),
            Capture::Position(pos) => (pos, POSITION),
            Capture::Unfinished(start) => (start, UNFINISHED),
        }
    }

    #[inline(always)]
    fn decode((a, b): (usize, usize)) -> Capture {
        if b == POSITION {
            Capture::Position(a)
        } else if b == UNFINISHED {
            Capture::Unfinished(a)
        } else {
            Capture::Span(a, b)
        }
    }

    #[inline(always)]
    pub fn get(&self, index: usize) -> Option<Capture> {
        if index >= self.len {
            return None;
        }
        let raw = match &self.storage {
            CaptureStorage::Empty => return None,
            CaptureStorage::Small(buf) => buf[index],
            CaptureStorage::Large(buf) => buf[index],
        };
        Some(Self::decode(raw))
    }

    #[inline]
    fn push(&mut self, cap: Capture) {
        let raw = Self::encode(cap);
        match &mut self.storage {
            CaptureStorage::Empty => {
                let mut buf = [(0, 0); SMALL_CAPTURES];
                buf[0] = raw;
                self.storage = CaptureStorage::Small(buf);
                self.len = 1;
            }
            CaptureStorage::Small(buf) if self.len < SMALL_CAPTURES => {
                buf[self.len] = raw;
                self.len += 1;
            }
            CaptureStorage::Small(buf) => {
                let mut large = Box::new([(0, 0); MAX_CAPTURES]);
                large[..SMALL_CAPTURES].copy_from_slice(buf);
                large[self.len] = raw;
                self.storage = CaptureStorage::Large(large);
                self.len += 1;
            }
            CaptureStorage::Large(buf) => {
                buf[self.len] = raw;
                self.len += 1;
            }
        }
    }

    #[inline(always)]
    fn pop(&mut self) {
        self.len -= 1;
    }

    #[inline(always)]
    fn set(&mut self, index: usize, cap: Capture) {
        let raw = Self::encode(cap);
        match &mut self.storage {
            CaptureStorage::Empty => unreachable!("set on empty CaptureBuf"),
            CaptureStorage::Small(buf) => buf[index] = raw,
            CaptureStorage::Large(buf) => buf[index] = raw,
        }
    }

    /// Builds a capture buffer from analyzed `(start, end)` spans and per-capture position flags.
    #[inline]
    pub(crate) fn from_spans(spans: &[(usize, usize)], is_position: &[bool]) -> Self {
        let len = is_position.len();
        if len == 0 {
            return Self::new();
        }
        if len <= SMALL_CAPTURES {
            let mut buf = [(0, 0); SMALL_CAPTURES];
            for (i, &position) in is_position.iter().enumerate() {
                let (start, end) = spans[i];
                buf[i] = if position {
                    (start, POSITION)
                } else {
                    (start, end - start)
                };
            }
            Self {
                storage: CaptureStorage::Small(buf),
                len,
            }
        } else {
            let mut buf = Box::new([(0, 0); MAX_CAPTURES]);
            for (i, &position) in is_position.iter().enumerate() {
                let (start, end) = spans[i];
                buf[i] = if position {
                    (start, POSITION)
                } else {
                    (start, end - start)
                };
            }
            Self {
                storage: CaptureStorage::Large(buf),
                len,
            }
        }
    }
}

pub(crate) struct Matcher<'a, W: WorkSink = NoWork> {
    pub(crate) source: &'a [u8],
    pattern: &'a [u8],
    captures: CaptureBuf,
    depth: u32,
    max_depth: u32,
    stack_guard: StackGuard,
    pub(crate) fuel: u64,
    fuel_limit: Limit,
    set_bytes_since_pay: usize,
    work: W,
}

type Step = Result<Option<usize>, PatternError>;

const CLASS_NEG: u16 = 1 << 15;
const CLASS_LETTERS: [u8; 11] = *b"acdglpsuwxz";

const CLASS_BITS: [u16; 256] = {
    let mut table = [0u16; 256];
    let mut i = 0usize;
    while i < 256 {
        let c = i as u8;
        let flags = [
            c.is_ascii_alphabetic(),
            c.is_ascii_control(),
            c.is_ascii_digit(),
            c.is_ascii_graphic(),
            c.is_ascii_lowercase(),
            c.is_ascii_punctuation(),
            matches!(c, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c),
            c.is_ascii_uppercase(),
            c.is_ascii_alphanumeric(),
            c.is_ascii_hexdigit(),
            c == 0,
        ];
        let mut bits = 0u16;
        let mut k = 0usize;
        while k < flags.len() {
            if flags[k] {
                bits |= 1u16 << k;
            }
            k += 1;
        }
        table[i] = bits;
        i += 1;
    }
    table
};

const CLASS_SPEC: [u16; 256] = {
    let mut table = [0u16; 256];
    let mut k = 0usize;
    while k < CLASS_LETTERS.len() {
        let lower = CLASS_LETTERS[k];
        let bit = 1u16 << k;
        table[lower as usize] = bit;
        table[lower.to_ascii_uppercase() as usize] = bit | CLASS_NEG;
        k += 1;
    }
    table
};

const CLASS_SET: [[u64; 4]; 11] = {
    let mut sets = [[0u64; 4]; 11];
    let mut k = 0usize;
    while k < 11 {
        let mask = 1u16 << k;
        let mut c = 0usize;
        while c < 256 {
            if (CLASS_BITS[c] & mask) != 0 {
                sets[k][c >> 6] |= 1u64 << (c & 63);
            }
            c += 1;
        }
        k += 1;
    }
    sets
};

/// Compiled 256-bit byte set shared by `[...]` items, pattern analysis, and AOT pattern codegen.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ByteSet(pub [u64; 4]);

/// Alias preserved for matcher call sites and tests.
type CharSet = ByteSet;

impl ByteSet {
    pub const NONE: ByteSet = ByteSet([0; 4]);
    pub const ALL: ByteSet = ByteSet([!0; 4]);

    #[inline(always)]
    #[must_use]
    pub const fn byte(b: u8) -> ByteSet {
        let mut words = [0u64; 4];
        words[(b >> 6) as usize] = 1u64 << (b & 63);
        ByteSet(words)
    }

    #[must_use]
    pub fn of(holds: impl Fn(u8) -> bool) -> ByteSet {
        let mut bits = [0u64; 4];
        for byte in 0..=255u8 {
            if holds(byte) {
                bits[usize::from(byte >> 6)] |= 1u64 << (byte & 63);
            }
        }
        ByteSet(bits)
    }

    #[inline(always)]
    #[must_use]
    pub const fn has(self, c: u8) -> bool {
        (self.0[(c >> 6) as usize] & (1u64 << (c & 63))) != 0
    }

    #[inline(always)]
    pub(crate) fn contains(&self, c: u8) -> bool {
        self.has(c)
    }

    #[inline(always)]
    #[must_use]
    pub const fn or(self, other: ByteSet) -> ByteSet {
        ByteSet([
            self.0[0] | other.0[0],
            self.0[1] | other.0[1],
            self.0[2] | other.0[2],
            self.0[3] | other.0[3],
        ])
    }

    #[inline(always)]
    #[must_use]
    pub const fn not(self) -> ByteSet {
        ByteSet([!self.0[0], !self.0[1], !self.0[2], !self.0[3]])
    }

    #[inline(always)]
    #[must_use]
    pub const fn meets(self, other: ByteSet) -> bool {
        ((self.0[0] & other.0[0])
            | (self.0[1] & other.0[1])
            | (self.0[2] & other.0[2])
            | (self.0[3] & other.0[3]))
            != 0
    }

    /// The unique byte in this set, if it has cardinality 1.
    #[inline]
    #[must_use]
    pub const fn single(self) -> Option<u8> {
        let count = self.0[0].count_ones()
            + self.0[1].count_ones()
            + self.0[2].count_ones()
            + self.0[3].count_ones();
        if count != 1 {
            return None;
        }
        if self.0[0] != 0 {
            Some(self.0[0].trailing_zeros() as u8)
        } else if self.0[1] != 0 {
            Some(64 + self.0[1].trailing_zeros() as u8)
        } else if self.0[2] != 0 {
            Some(128 + self.0[2].trailing_zeros() as u8)
        } else {
            Some(192 + self.0[3].trailing_zeros() as u8)
        }
    }

    /// `%d` and its like; any other byte stands for itself.
    #[inline]
    #[must_use]
    pub const fn class(letter: u8) -> ByteSet {
        let spec = CLASS_SPEC[letter as usize];
        if spec == 0 {
            return ByteSet::byte(letter);
        }
        let words = CLASS_SET[(spec & !CLASS_NEG).trailing_zeros() as usize];
        let set = ByteSet(words);
        if (spec & CLASS_NEG) != 0 {
            set.not()
        } else {
            set
        }
    }

    /// Contiguous inclusive byte ranges covering all bytes in this set.
    #[must_use]
    pub fn ranges(self) -> Vec<(u8, u8)> {
        let mut ranges: Vec<(u8, u8)> = Vec::new();
        for byte in 0..=255u8 {
            if self.has(byte) {
                match ranges.last_mut() {
                    Some((_, high)) if *high + 1 == byte => *high = byte,
                    _ => ranges.push((byte, byte)),
                }
            }
        }
        ranges
    }

    #[inline]
    pub(crate) fn compile(pattern: &[u8], p: usize, end: usize, work: &mut impl WorkSink) -> Self {
        let mut i = p + 1;
        let mut negate = false;
        if pattern[i] == b'^' {
            negate = true;
            i += 1;
        }
        let last = end - 1;
        let mut bits = [0u64; 4];
        while i < last {
            work.visit(Work::Bytes, 1);
            if pattern[i] == b'%' {
                i += 1;
                let class = pattern[i];
                let spec = CLASS_SPEC[usize::from(class)];
                if spec == 0 {
                    bits[usize::from(class >> 6)] |= 1u64 << (class & 63);
                } else {
                    let words = CLASS_SET[(spec & !CLASS_NEG).trailing_zeros() as usize];
                    if (spec & CLASS_NEG) != 0 {
                        for w in 0..4 {
                            bits[w] |= !words[w];
                        }
                    } else {
                        for w in 0..4 {
                            bits[w] |= words[w];
                        }
                    }
                }
                i += 1;
            } else if pattern.get(i + 1) == Some(&b'-') && i + 2 < last {
                let lo = pattern[i];
                let hi = pattern[i + 2];
                if lo <= hi {
                    let lo_word = usize::from(lo >> 6);
                    let hi_word = usize::from(hi >> 6);
                    let lo_mask = !0u64 << (lo & 63);
                    let hi_mask = !0u64 >> (63 - (hi & 63));
                    if lo_word == hi_word {
                        bits[lo_word] |= lo_mask & hi_mask;
                    } else {
                        bits[lo_word] |= lo_mask;
                        bits[lo_word + 1..hi_word].fill(!0u64);
                        bits[hi_word] |= hi_mask;
                    }
                }
                i += 3;
            } else {
                let b = pattern[i];
                bits[usize::from(b >> 6)] |= 1u64 << (b & 63);
                i += 1;
            }
        }
        if negate {
            for w in &mut bits {
                *w = !*w;
            }
        }
        ByteSet(bits)
    }
}

/// First position of `byte` in `s`, scanning 32 bytes at a time.
#[inline(always)]
#[must_use]
pub fn find_byte(s: &[u8], byte: u8) -> Option<usize> {
    let mut before = 0;
    for block in s.chunks_exact(32) {
        let mut found = false;
        for &b in block {
            found |= b == byte;
        }
        if found {
            break;
        }
        before += 32;
    }
    s[before..]
        .iter()
        .position(|&b| b == byte)
        .map(|at| before + at)
}

/// `%bxy` with a fuel step cap: returns `(end, scanned_steps)`.
///
/// When `s[at] != open`, returns `(None, 0)`. Otherwise scans at most `limit` bytes after `at`; if `s` extends past
/// `at + 1 + limit` without closing, returns `(None, limit.saturating_add(1))` so charging `scanned_steps` fails fuel.
#[inline]
#[must_use]
pub fn balance_bounded(
    s: &[u8],
    at: usize,
    open: u8,
    close: u8,
    limit: usize,
) -> (Option<usize>, usize) {
    if s.get(at) != Some(&open) {
        return (None, 0);
    }
    let mut depth = 1usize;
    let start = at + 1;
    let max_end = start.saturating_add(limit).min(s.len());
    let mut i = start;
    while i < max_end {
        let byte = s[i];
        if byte == close {
            depth -= 1;
            if depth == 0 {
                return (Some(i + 1), i - at);
            }
        } else if byte == open {
            depth += 1;
        }
        i += 1;
    }
    if max_end < s.len() {
        (None, limit.saturating_add(1))
    } else {
        (None, s.len() - start)
    }
}

/// `%bxy`: the end of what is balanced from `at` (unbounded, used when fuel is disabled).
#[inline]
#[must_use]
pub fn balance(s: &[u8], at: usize, open: u8, close: u8) -> Option<usize> {
    balance_bounded(s, at, open, close, s.len()).0
}

/// Precompiled single-byte matcher for repeated items (`*`, `+`, `-`) and unanchored prefiltering.
#[derive(Clone, Copy)]
enum ItemPred {
    Any,
    Byte(u8),
    Class(u16),
    Set(CharSet),
}

impl ItemPred {
    #[inline(always)]
    fn matches(&self, c: u8) -> bool {
        match *self {
            ItemPred::Any => true,
            ItemPred::Byte(b) => c == b,
            ItemPred::Class(spec) => {
                ((CLASS_BITS[usize::from(c)] & (spec & !CLASS_NEG)) != 0)
                    ^ ((spec & CLASS_NEG) != 0)
            }
            ItemPred::Set(set) => set.contains(c),
        }
    }
}

/// Fast prefilter derived from the leading mandatory item of an unanchored pattern.
#[derive(Clone, Copy)]
enum FirstItem {
    None,
    Prefix(ItemPred),
    ExactSingle(ItemPred),
}

fn class_end(
    pattern: &[u8],
    mut p: usize,
    work: &mut impl WorkSink,
) -> Result<usize, PatternError> {
    let c = pattern[p];
    p += 1;
    if c == b'%' {
        if p >= pattern.len() {
            return Err(PatternError::Message("malformed pattern (ends with '%')"));
        }
        return Ok(p + 1);
    }
    if c == b'[' {
        if pattern.get(p) == Some(&b'^') {
            p += 1;
        }
        // Look for the closing ']'; the first character may be one.
        loop {
            work.visit(Work::Bytes, 1);
            if p >= pattern.len() {
                return Err(PatternError::Message("malformed pattern (missing ']')"));
            }
            let c = pattern[p];
            p += 1;
            if c == b'%' {
                if p >= pattern.len() {
                    return Err(PatternError::Message("malformed pattern (missing ']')"));
                }
                p += 1;
            }
            if pattern.get(p) == Some(&b']') {
                return Ok(p + 1);
            }
        }
    }
    Ok(p)
}

#[inline(always)]
fn single_class(c: u8, class: u8) -> bool {
    let spec = CLASS_SPEC[usize::from(class)];
    if spec == 0 {
        c == class
    } else {
        ((CLASS_BITS[usize::from(c)] & (spec & !CLASS_NEG)) != 0) ^ ((spec & CLASS_NEG) != 0)
    }
}

/// Whether `c` is in the set `pattern[p..end]` (from its '[' to its ']').
fn in_set(c: u8, pattern: &[u8], p: usize, end: usize, work: &mut impl WorkSink) -> bool {
    let mut p = p + 1;
    let mut negate = false;
    if pattern[p] == b'^' {
        negate = true;
        p += 1;
    }
    let last = end - 1;
    while p < last {
        work.visit(Work::Bytes, 1);
        if pattern[p] == b'%' {
            p += 1;
            if single_class(c, pattern[p]) {
                return !negate;
            }
            p += 1;
        } else if pattern.get(p + 1) == Some(&b'-') && p + 2 < last {
            if pattern[p] <= c && c <= pattern[p + 2] {
                return !negate;
            }
            p += 3;
        } else {
            if pattern[p] == c {
                return !negate;
            }
            p += 1;
        }
    }
    negate
}

fn single_match(
    c: Option<u8>,
    pattern: &[u8],
    p: usize,
    end: usize,
    work: &mut impl WorkSink,
) -> bool {
    let Some(c) = c else { return false };
    match pattern[p] {
        b'.' => true,
        b'%' => single_class(c, pattern[p + 1]),
        b'[' => in_set(c, pattern, p, end, work),
        other => other == c,
    }
}

impl<'a> Matcher<'a, NoWork> {
    #[cfg(test)]
    pub(crate) fn new(
        source: &'a [u8],
        pattern: &'a [u8],
        max_depth: u32,
        fuel: u64,
        fuel_limit: Limit,
    ) -> Matcher<'a, NoWork> {
        Matcher::with_work(source, pattern, max_depth, fuel, fuel_limit, NoWork)
    }
}

impl<'a, W: WorkSink> Matcher<'a, W> {
    pub(crate) fn with_work_and_stack_guard(
        source: &'a [u8],
        pattern: &'a [u8],
        max_depth: u32,
        fuel: u64,
        fuel_limit: Limit,
        work: W,
        stack_guard: StackGuard,
    ) -> Matcher<'a, W> {
        Matcher {
            source,
            pattern,
            captures: CaptureBuf::new(),
            depth: 0,
            max_depth,
            stack_guard,
            fuel,
            fuel_limit,
            set_bytes_since_pay: 0,
            work,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_work(
        source: &'a [u8],
        pattern: &'a [u8],
        max_depth: u32,
        fuel: u64,
        fuel_limit: Limit,
        work: W,
    ) -> Matcher<'a, W> {
        Self::with_work_and_stack_guard(source, pattern, max_depth, fuel, fuel_limit, work, None)
    }

    #[cfg(test)]
    #[inline(always)]
    pub(crate) fn captures(&self) -> &CaptureBuf {
        &self.captures
    }

    #[inline(always)]
    pub(crate) fn take_captures(&mut self) -> CaptureBuf {
        std::mem::take(&mut self.captures)
    }

    #[inline(always)]
    fn clear_captures(&mut self) {
        self.captures.clear();
    }

    fn spend_many(&mut self, amount: u64) -> Result<(), PatternError> {
        if self.fuel < amount {
            self.fuel = 0;
            return Err(PatternError::Limit(self.fuel_limit));
        }
        self.fuel -= amount;
        Ok(())
    }

    fn spend(&mut self) -> Result<(), PatternError> {
        if self.fuel == 0 {
            return Err(PatternError::Limit(self.fuel_limit));
        }
        self.fuel -= 1;
        self.work.visit(Work::Steps, 1);
        Ok(())
    }

    /// The bytes of a `[...]` set the fuel left pays for scanning, carrying any unpaid remainder from prior sets.
    fn affordable_bytes(&self) -> usize {
        let slack = 15 - self.set_bytes_since_pay;
        usize::try_from(self.fuel).map_or(usize::MAX, |fuel| {
            fuel.saturating_mul(16).saturating_add(slack)
        })
    }

    /// Charges scanned `[...]` bytes at 16 bytes per fuel without dropping remainders across short sets.
    #[inline(always)]
    fn charge_set_bytes(&mut self, bytes: usize) -> Result<(), PatternError> {
        self.set_bytes_since_pay += bytes;
        if self.set_bytes_since_pay >= 16 {
            let cost = (self.set_bytes_since_pay / 16) as u64;
            self.set_bytes_since_pay %= 16;
            self.spend_many(cost)?;
        }
        Ok(())
    }

    /// The end of the pattern item at `p`. Finding a set's `]` scans the set: it scans no further than the fuel pays
    /// for, and is paid, sixteen bytes a fuel, whether it finds the `]` or the pattern's end.
    fn item_end(&mut self, p: usize) -> Result<usize, PatternError> {
        if self.pattern[p] != b'[' {
            return class_end(self.pattern, p, &mut self.work);
        }
        let window = p
            .saturating_add(self.affordable_bytes())
            .min(self.pattern.len());
        if window == p {
            self.fuel = 0;
            return Err(PatternError::Limit(self.fuel_limit));
        }
        match class_end(&self.pattern[..window], p, &mut self.work) {
            Ok(end) => {
                self.charge_set_bytes(end - p)?;
                Ok(end)
            }
            // What looks malformed may only be cut short: the rest of the set is past what the fuel pays for.
            Err(PatternError::Message(_)) if window < self.pattern.len() => {
                self.fuel = 0;
                Err(PatternError::Limit(self.fuel_limit))
            }
            // Malformed: the scan to the pattern's end that found it is paid before the error is raised.
            Err(error) => {
                self.charge_set_bytes(window - p)?;
                Err(error)
            }
        }
    }

    /// Whether `c` matches the item `pattern[p..end]`; testing a set scans it, paid first at sixteen bytes a fuel.
    fn item_matches(&mut self, c: Option<u8>, p: usize, end: usize) -> Result<bool, PatternError> {
        if self.pattern[p] == b'[' {
            self.charge_set_bytes(end - p)?;
        }
        Ok(single_match(c, self.pattern, p, end, &mut self.work))
    }

    /// Compiles `pattern[p..end]` into an [`ItemPred`], paying the set scan fuel once for `[...]`.
    fn compile_item(&mut self, p: usize, end: usize) -> Result<ItemPred, PatternError> {
        match self.pattern[p] {
            b'.' => Ok(ItemPred::Any),
            b'%' => {
                let class = self.pattern[p + 1];
                let spec = CLASS_SPEC[usize::from(class)];
                if spec == 0 {
                    Ok(ItemPred::Byte(class))
                } else {
                    Ok(ItemPred::Class(spec))
                }
            }
            b'[' => {
                self.charge_set_bytes(end - p)?;
                Ok(ItemPred::Set(CharSet::compile(
                    self.pattern,
                    p,
                    end,
                    &mut self.work,
                )))
            }
            other => Ok(ItemPred::Byte(other)),
        }
    }

    /// Precompiles the leading mandatory item of an unanchored pattern so search loops can skip non-matching bytes.
    fn prepare_unanchored(&mut self) -> Result<FirstItem, PatternError> {
        if self.pattern.is_empty() || self.max_depth == 0 {
            return Ok(FirstItem::None);
        }
        let mut p = 0usize;
        let mut peeled = 0u32;
        while self.pattern.get(p) == Some(&b'(')
            && self.pattern.get(p + 1) != Some(&b')')
            && peeled < 4
            && peeled + 2 <= self.max_depth
        {
            p += 1;
            peeled += 1;
        }
        if p >= self.pattern.len() {
            return Ok(FirstItem::None);
        }
        match self.pattern[p] {
            b'(' | b')' => return Ok(FirstItem::None),
            b'$' if p + 1 == self.pattern.len() => return Ok(FirstItem::None),
            b'%' => match self.pattern.get(p + 1) {
                None | Some(b'b' | b'f') => return Ok(FirstItem::None),
                Some(d) if d.is_ascii_digit() => return Ok(FirstItem::None),
                _ => {}
            },
            _ => {}
        }
        let end = self.item_end(p)?;
        if matches!(self.pattern.get(end), Some(b'*' | b'?' | b'-')) {
            return Ok(FirstItem::None);
        }
        let pred = self.compile_item(p, end)?;
        if peeled == 0 && end == self.pattern.len() {
            Ok(FirstItem::ExactSingle(pred))
        } else if matches!(pred, ItemPred::Any) {
            Ok(FirstItem::None)
        } else {
            Ok(FirstItem::Prefix(pred))
        }
    }

    /// Advances from `s` to the first source byte matching `pred`, paying 1 fuel per skipped byte.
    fn skip_to(&mut self, s: usize, pred: ItemPred) -> Result<Option<usize>, PatternError> {
        if s >= self.source.len() {
            return Ok(None);
        }
        let rest = &self.source[s..];
        let max_steps = usize::try_from(self.fuel).unwrap_or(usize::MAX);
        let scan_len = rest.len().min(max_steps);
        let pos = match pred {
            ItemPred::Any => (scan_len > 0).then_some(0),
            ItemPred::Byte(b) => rest[..scan_len].iter().position(|&c| c == b),
            ItemPred::Class(spec) => {
                let neg = (spec & CLASS_NEG) != 0;
                let mask = spec & !CLASS_NEG;
                rest[..scan_len]
                    .iter()
                    .position(|&c| ((CLASS_BITS[usize::from(c)] & mask) != 0) ^ neg)
            }
            ItemPred::Set(set) => rest[..scan_len].iter().position(|&c| set.contains(c)),
        };
        match pos {
            Some(offset) => {
                if offset > 0 {
                    self.fuel -= offset as u64;
                    self.work.visit(Work::Steps, offset);
                }
                Ok(Some(s + offset))
            }
            None => {
                if scan_len > 0 {
                    self.fuel -= scan_len as u64;
                    self.work.visit(Work::Steps, scan_len);
                }
                if scan_len < rest.len() {
                    Err(PatternError::Limit(self.fuel_limit))
                } else {
                    Ok(None)
                }
            }
        }
    }

    /// Consumes 1 fuel step (used by callers running an `ExactSingle` fast path).
    #[inline]
    fn spend_step(&mut self) -> Result<(), PatternError> {
        self.spend()
    }

    /// Tries to match the pattern from `p` against the source from `s`; the end of the match, if any.
    pub(crate) fn run(&mut self, s: usize, p: usize) -> Step {
        self.captures.clear();
        self.do_match(s, p)
    }

    fn do_match(&mut self, s: usize, p: usize) -> Step {
        self.depth += 1;
        if self.depth > self.max_depth {
            return Err(PatternError::Message("pattern too complex"));
        }
        if let Some((floor, below)) = self.stack_guard
            && below(floor)
        {
            return Err(PatternError::Message("stack overflow"));
        }
        let result = self.match_loop(s, p);
        self.depth -= 1;
        result
    }

    fn match_loop(&mut self, mut s: usize, mut p: usize) -> Step {
        loop {
            self.spend()?;
            if p >= self.pattern.len() {
                return Ok(Some(s));
            }
            match self.pattern[p] {
                b'(' => {
                    return if self.pattern.get(p + 1) == Some(&b')') {
                        self.start_capture(s, p + 2, true)
                    } else {
                        self.start_capture(s, p + 1, false)
                    };
                }
                b')' => return self.end_capture(s, p + 1),
                b'$' if p + 1 == self.pattern.len() => {
                    return Ok((s == self.source.len()).then_some(s));
                }
                b'%' if self.pattern.get(p + 1) == Some(&b'b') => {
                    let Some(end) = self.balance(s, p + 2)? else {
                        return Ok(None);
                    };
                    s = end;
                    p += 4;
                    continue;
                }
                b'%' if self.pattern.get(p + 1) == Some(&b'f') => {
                    p += 2;
                    if self.pattern.get(p) != Some(&b'[') {
                        return Err(PatternError::Message("missing '[' after '%f' in pattern"));
                    }
                    let end = self.item_end(p)?;
                    let previous = if s == 0 { 0 } else { self.source[s - 1] };
                    let current = self.source.get(s).copied().unwrap_or(0);
                    if !self.item_matches(Some(previous), p, end)?
                        && self.item_matches(Some(current), p, end)?
                    {
                        p = end;
                        continue;
                    }
                    return Ok(None);
                }
                b'%' if self.pattern.get(p + 1).is_some_and(u8::is_ascii_digit) => {
                    let Some(end) = self.match_capture(s, self.pattern[p + 1])? else {
                        return Ok(None);
                    };
                    s = end;
                    p += 2;
                    continue;
                }
                _ => {}
            }
            let end = self.item_end(p)?;
            match self.pattern.get(end) {
                Some(b'*') => {
                    let pred = self.compile_item(p, end)?;
                    return self.max_expand(s, pred, end + 1);
                }
                Some(b'+') => {
                    let pred = self.compile_item(p, end)?;
                    return if self.source.get(s).is_some_and(|&c| pred.matches(c)) {
                        self.max_expand(s + 1, pred, end + 1)
                    } else {
                        Ok(None)
                    };
                }
                Some(b'-') => return self.min_expand(s, p, end),
                Some(b'?') => {
                    let current = self.source.get(s).copied();
                    if self.item_matches(current, p, end)? {
                        if let Some(result) = self.do_match(s + 1, end + 1)? {
                            return Ok(Some(result));
                        }
                    }
                    p = end + 1;
                }
                _ => {
                    let current = self.source.get(s).copied();
                    if !self.item_matches(current, p, end)? {
                        return Ok(None);
                    }
                    s += 1;
                    p = end;
                }
            }
        }
    }

    fn max_expand(&mut self, s: usize, pred: ItemPred, next_p: usize) -> Step {
        let rest = &self.source[s..];
        let max_steps = usize::try_from(self.fuel).unwrap_or(usize::MAX);
        let scan_len = rest.len().min(max_steps);
        let mut count = 0usize;
        match pred {
            ItemPred::Any => count = scan_len,
            ItemPred::Byte(b) => {
                while count < scan_len && rest[count] == b {
                    count += 1;
                }
            }
            ItemPred::Class(spec) => {
                let neg = (spec & CLASS_NEG) != 0;
                let mask = spec & !CLASS_NEG;
                while count < scan_len
                    && (((CLASS_BITS[usize::from(rest[count])] & mask) != 0) ^ neg)
                {
                    count += 1;
                }
            }
            ItemPred::Set(set) => {
                while count < scan_len && set.contains(rest[count]) {
                    count += 1;
                }
            }
        }
        if count > 0 {
            self.fuel -= count as u64;
            self.work.visit(Work::Steps, count);
        }
        if count == max_steps && count < rest.len() && pred.matches(rest[count]) {
            return Err(PatternError::Limit(self.fuel_limit));
        }
        loop {
            if let Some(result) = self.do_match(s + count, next_p)? {
                return Ok(Some(result));
            }
            if count == 0 {
                return Ok(None);
            }
            count -= 1;
        }
    }

    fn min_expand(&mut self, mut s: usize, p: usize, end: usize) -> Step {
        let next_p = end + 1;
        if let Some(result) = self.do_match(s, next_p)? {
            return Ok(Some(result));
        }
        let pred = self.compile_item(p, end)?;
        while self.source.get(s).is_some_and(|&c| pred.matches(c)) {
            s += 1;
            if let Some(result) = self.do_match(s, next_p)? {
                return Ok(Some(result));
            }
        }
        Ok(None)
    }

    fn start_capture(&mut self, s: usize, p: usize, position: bool) -> Step {
        if self.captures.len() >= MAX_CAPTURES {
            return Err(PatternError::Message("too many captures"));
        }
        self.captures.push(if position {
            Capture::Position(s)
        } else {
            Capture::Unfinished(s)
        });
        let result = self.do_match(s, p)?;
        if result.is_none() {
            self.captures.pop();
        }
        Ok(result)
    }

    fn end_capture(&mut self, s: usize, p: usize) -> Step {
        let mut open = None;
        for i in (0..self.captures.len()).rev() {
            if matches!(self.captures.get(i), Some(Capture::Unfinished(_))) {
                open = Some(i);
                break;
            }
        }
        let Some(open) = open else {
            return Err(PatternError::Message("invalid pattern capture"));
        };
        let Some(Capture::Unfinished(start)) = self.captures.get(open) else {
            unreachable!()
        };
        self.captures.set(open, Capture::Span(start, s - start));
        let result = self.do_match(s, p)?;
        if result.is_none() {
            self.captures.set(open, Capture::Unfinished(start));
        }
        Ok(result)
    }

    fn balance(&mut self, s: usize, p: usize) -> Step {
        if p + 1 >= self.pattern.len() {
            return Err(PatternError::Message("unbalanced pattern"));
        }
        let (open, close) = (self.pattern[p], self.pattern[p + 1]);
        if self.source.get(s) != Some(&open) {
            return Ok(None);
        }
        let mut depth = 1;
        let mut at = s + 1;
        while at < self.source.len() {
            self.spend()?;
            let c = self.source[at];
            if c == close {
                depth -= 1;
                if depth == 0 {
                    return Ok(Some(at + 1));
                }
            } else if c == open {
                depth += 1;
            }
            at += 1;
        }
        Ok(None)
    }

    fn match_capture(&mut self, s: usize, digit: u8) -> Step {
        let index = usize::from(digit - b'0');
        let (start, length) = match index.checked_sub(1).and_then(|i| self.captures.get(i)) {
            Some(Capture::Span(start, length)) => (start, length),
            Some(Capture::Position(_)) => return Ok(None),
            _ => return Err(PatternError::Message("invalid capture index")),
        };
        let end = s + length;
        if end > self.source.len() {
            return Ok(None);
        }
        // The comparison is paid before it runs, whether it matches or not.
        self.spend_many(1 + length as u64 / 16)?;
        if self.source[start..start + length] == self.source[s..end] {
            Ok(Some(end))
        } else {
            Ok(None)
        }
    }

    /// Checks no capture is left open after a match.
    pub(crate) fn check_captures(&self) -> Result<(), PatternError> {
        for i in 0..self.captures.len() {
            if matches!(self.captures.get(i), Some(Capture::Unfinished(_))) {
                return Err(PatternError::Message("unfinished capture"));
            }
        }
        Ok(())
    }
}

/// Whether a pattern has no special characters (then `find` searches plainly).
#[inline]
#[must_use]
pub fn is_plain(pattern: &[u8]) -> bool {
    is_plain_with_work(pattern, &mut NoWork)
}

/// Whether a pattern has no special characters, reporting each inspected byte to `work`.
#[inline]
pub fn is_plain_with_work(pattern: &[u8], work: &mut impl WorkSink) -> bool {
    !pattern.iter().any(|c| {
        work.visit(Work::Bytes, 1);
        b"^$*+?.([%-".contains(c)
    })
}

/// Linear-time Knuth-Morris-Pratt substring search; `failure` has `needle.len()` and starts zeroed.
#[inline]
pub(crate) fn knuth_morris_pratt(
    haystack: &[u8],
    needle: &[u8],
    failure: &mut [usize],
) -> Option<usize> {
    let mut k = 0;
    for i in 1..needle.len() {
        while k > 0 && needle[i] != needle[k] {
            k = failure[k - 1];
        }
        if needle[i] == needle[k] {
            k += 1;
        }
        failure[i] = k;
    }
    let mut matched = 0;
    for (i, &c) in haystack.iter().enumerate() {
        while matched > 0 && c != needle[matched] {
            matched = failure[matched - 1];
        }
        if c == needle[matched] {
            matched += 1;
            if matched == needle.len() {
                return Some(i + 1 - needle.len());
            }
        }
    }
    None
}

/// Where a pattern first matches from `init`: its start and end.
pub(crate) fn run_find<W: WorkSink>(
    m: &mut Matcher<'_, W>,
    init: usize,
    anchored: bool,
    check_captures: bool,
) -> Result<Option<(usize, usize)>, PatternError> {
    if init > m.source.len() {
        return Ok(None);
    }
    if anchored {
        let Some(end) = m.run(init, 1)? else {
            return Ok(None);
        };
        if check_captures {
            m.check_captures()?;
        }
        return Ok(Some((init, end)));
    }
    let outcome = match m.prepare_unanchored()? {
        FirstItem::ExactSingle(pred) => {
            m.clear_captures();
            if let Some(hit) = m.skip_to(init, pred)? {
                m.spend_step()?;
                Some((hit, hit + 1))
            } else {
                None
            }
        }
        FirstItem::Prefix(pred) => {
            let mut s = init;
            loop {
                let Some(hit) = m.skip_to(s, pred)? else {
                    break None;
                };
                if let Some(end) = m.run(hit, 0)? {
                    break Some((hit, end));
                }
                s = hit + 1;
            }
        }
        FirstItem::None => {
            let mut s = init;
            loop {
                if s > m.source.len() {
                    break None;
                }
                if let Some(end) = m.run(s, 0)? {
                    break Some((s, end));
                }
                s += 1;
            }
        }
    };
    if let Some((start, end)) = outcome {
        if check_captures {
            m.check_captures()?;
        }
        return Ok(Some((start, end)));
    }
    Ok(None)
}

#[cfg(test)]
mod tests;
