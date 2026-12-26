//! The string library: the interpreter's pattern engine and number rendering over this runtime's strings.

use luagee_core::format::{Spec, parse_spec, quoted_byte, render_number};
use luagee_core::pattern::{
    Capture, CaptureBuf, FirstItem, Matcher, PatternError, is_plain, knuth_morris_pratt, run_find,
};
use luagee_core::{Limit, shown};

use super::super::call::{Args, Entry};
use super::super::error::{R, Thrown};
use super::super::fuel::{BYTES, VALUES};
use super::super::string::INTERNED;
use super::super::value::{NIL, SHORT_MAX, Value};
use super::super::{Text, Vm, num};
use super::base::{MAX_RESULTS, identity};

pub const FUNCTIONS: &[(&str, Entry)] = &[
    ("char", char),
    ("find", find),
    ("format", format),
    ("gmatch", gmatch),
    ("lower", |vm, _, a| map_case(vm, a, u8::to_ascii_lowercase)),
    ("match", match_),
    ("rep", rep),
    ("reverse", reverse),
    ("sub", sub),
    ("upper", |vm, _, a| map_case(vm, a, u8::to_ascii_uppercase)),
    ("byte", byte),
    ("len", len),
    ("gsub", gsub),
];

/// Lua 5.1's relative string positions: negative counts from the end.
#[inline(always)]
fn position(i: i64, length: usize) -> i64 {
    if i < 0 {
        (length as i64 + i + 1).max(0)
    } else {
        i
    }
}

impl Vm {
    /// The interpreter's matcher, with the fuel there is.
    fn matcher<'a>(&self, source: &'a [u8], pattern: &'a [u8]) -> Matcher<'a> {
        let left = u64::try_from(self.fuel.left()).unwrap_or(0);
        Matcher::new(
            source,
            pattern,
            self.x.limits.pattern_depth,
            left,
            Limit::FuelPerCall,
        )
    }

    /// Takes back what a matcher left.
    #[inline]
    fn matched(&self, m: &Matcher<'_>) {
        self.fuel.fill(m.fuel as i64);
    }

    /// A string of some length may be made of another. It is paid for as it is allocated.
    #[inline]
    fn check_copy(&mut self, length: usize) -> R<()> {
        self.check_length(length)?;
        self.afford(length / BYTES)
    }

    /// The bytes `start..end` of a string, as a string.
    #[inline]
    pub fn slice(&mut self, s: Value, start: usize, end: usize) -> R<Value> {
        let len = end - start;
        if s.is_short() {
            return Ok(s.short_slice(start, end));
        }
        let bytes = self.strs[s.at()].bytes();
        if len <= SHORT_MAX {
            return Ok(Value::short(&bytes[start..end]));
        }
        if len == bytes.len() {
            return Ok(s);
        }
        if len <= INTERNED {
            let mut copy = [0; INTERNED];
            copy[..len].copy_from_slice(&bytes[start..end]);
            return Ok(self.str(&copy[..len]));
        }
        self.check_copy(len)?;
        let copy = self.strs[s.at()].bytes()[start..end].into();
        Ok(self.string(copy))
    }

    /// `string.sub`.
    #[inline]
    pub fn str_sub(&mut self, s: Value, i: i64, j: i64) -> R<Value> {
        let len = self.str_len(s);
        let start = position(i, len).max(1);
        let end = position(j, len).min(len as i64);
        if start > end {
            return Ok(Value::short(b""));
        }
        self.slice(s, start as usize - 1, end as usize)
    }

    /// `string.sub(s, i, i)`.
    #[inline(always)]
    pub fn str_char_at(&self, s: Value, i: i64) -> Value {
        self.byte_at(s, i)
            .map_or(Value::short(b""), |byte| Value::short(&[byte]))
    }

    /// `string.byte(s, i)`: nil outside the string.
    #[inline(always)]
    pub fn str_byte(&self, s: Value, i: i64) -> Value {
        match self.byte_at(s, i) {
            Some(b) => Value::int(i64::from(b)),
            None => NIL,
        }
    }

    #[inline(always)]
    pub fn byte_at(&self, s: Value, i: i64) -> Option<u8> {
        if s.is_short() {
            let (bytes, len) = s.short_bytes();
            let at = num::place(position(i, len));
            return (at < len).then(|| bytes[at & 7]);
        }
        let bytes = self.strs[s.at()].bytes();
        bytes.get(num::place(position(i, bytes.len()))).copied()
    }

    fn pattern_error(&mut self, e: PatternError) -> Thrown {
        match e {
            PatternError::Message(message) => self.error(message),
            PatternError::Limit(limit) => self.end(limit),
        }
    }

    /// What a matcher failed with: what it spent until then is spent.
    fn failed(&mut self, m: &Matcher<'_>, e: PatternError) -> Thrown {
        self.matched(m);
        self.pattern_error(e)
    }

    /// The first match of a pattern from a byte offset: where, and its captures.
    fn find_from(
        &mut self,
        s: Value,
        p: Value,
        from: usize,
        anchored: bool,
        check: bool,
    ) -> R<Option<(usize, usize, CaptureBuf)>> {
        let (mut a, mut b) = ([0; 8], [0; 8]);
        let mut m = self.matcher(self.bytes(s, &mut a), self.bytes(p, &mut b));
        let found = run_find(&mut m, from, anchored, check);
        self.matched(&m);
        let captures = m.take_captures();
        match found {
            Ok(found) => Ok(found.map(|(start, end)| (start, end, captures))),
            Err(e) => Err(self.pattern_error(e)),
        }
    }

    /// Capture `i`, or the whole match when the pattern has none.
    fn capture(
        &mut self,
        s: Value,
        captures: &CaptureBuf,
        i: usize,
        start: usize,
        end: usize,
    ) -> R<Value> {
        match captures.get(i) {
            None if i == 0 => self.slice(s, start, end),
            None => Err(self.error("invalid capture index")),
            Some(Capture::Span(at, len)) => self.slice(s, at, at + len),
            Some(Capture::Position(p)) => Ok(Value::int(p as i64 + 1)),
            Some(Capture::Unfinished(_)) => Err(self.error("unfinished capture")),
        }
    }

    /// Puts a match's captures at `stack[base..]`: the whole match when there are none and `whole` is set.
    fn put_captures(
        &mut self,
        s: Value,
        captures: &CaptureBuf,
        span: (usize, usize),
        whole: bool,
        base: usize,
    ) -> R<usize> {
        let count = if captures.is_empty() && whole {
            1
        } else {
            captures.len()
        };
        for i in 0..count {
            self.stack[base + i] = self.capture(s, captures, i, span.0, span.1)?;
        }
        Ok(count)
    }

    /// One step of `string.gmatch`: the captures at `stack[top..]` and their count, or 0 at the end.
    pub fn gmatch_next(&mut self, s: Value, p: Value, at: &mut usize) -> R<usize> {
        let Some((start, end, captures)) = self.find_from(s, p, *at, false, false)? else {
            *at = self.str_len(s) + 1;
            return Ok(0);
        };
        *at = if end == start { end + 1 } else { end };
        self.put_captures(s, &captures, (start, end), true, self.top)
    }

    /// `string.gsub` with each match's replacement appended by `replace`, which gets copies of the string and of `by`,
    /// and where the match is. What it calls may let go of the strings themselves.
    fn substitute(
        &mut self,
        [s, pattern, by]: [Value; 3],
        max: i64,
        mut replace: impl FnMut(&mut Vm, &mut Text, [&[u8]; 2], &CaptureBuf, [usize; 2]) -> R<()>,
    ) -> R<(Value, i64)> {
        self.check_length(self.str_len(s))?;
        if max <= 0 {
            return Ok((s, 0));
        }
        // They become no string together, so only the memory limits what they come to.
        let lengths = [s, pattern, by].map(|text| self.str_len(text));
        let total = lengths.into_iter().fold(0, usize::saturating_add);
        self.with_text_up_to(total, |vm, copy| {
            for text in [s, pattern, by] {
                vm.add_value(copy, text)?;
            }
            let (source, rest) = copy.split_at(vm.str_len(s));
            let (pattern, by) = rest.split_at(vm.str_len(pattern));
            vm.with_text(|vm, out| {
                let replace = |vm: &mut Vm, out: &mut Text, captures: &CaptureBuf, span| {
                    replace(vm, out, [source, by], captures, span)
                };
                let count = vm.substitute_into(out, source, pattern, max, replace)?;
                let result = if count == 0 { s } else { vm.finished(out)? };
                Ok((result, count))
            })
        })
    }

    fn substitute_into(
        &mut self,
        out: &mut Text,
        source: &[u8],
        pattern: &[u8],
        max: i64,
        mut replace: impl FnMut(&mut Vm, &mut Text, &CaptureBuf, [usize; 2]) -> R<()>,
    ) -> R<i64> {
        let anchored = pattern.first() == Some(&b'^');
        let mut m = self.matcher(source, pattern);
        let first = match anchored {
            true => FirstItem::None,
            false => {
                let prepared = m.prepare_unanchored();
                prepared.map_err(|e| self.failed(&m, e))?
            }
        };
        let (mut s, mut copied, mut count) = (0, 0, 0);
        while count < max {
            let end = match first {
                FirstItem::None => m.run(s, usize::from(anchored)),
                FirstItem::ExactSingle(pred) | FirstItem::Prefix(pred) => {
                    m.clear_captures();
                    let hit = m.skip_to(s, pred);
                    match hit.map_err(|e| self.failed(&m, e))? {
                        None => break,
                        Some(hit) => {
                            s = hit;
                            match first {
                                FirstItem::ExactSingle(_) => Ok(Some(hit + 1)),
                                _ => m.run(hit, 0),
                            }
                        }
                    }
                }
            };
            match end.map_err(|e| self.failed(&m, e))? {
                Some(end) => {
                    self.matched(&m);
                    self.spend(1_u64);
                    self.add(out, &source[copied..s])?;
                    count += 1;
                    replace(self, out, m.captures(), [s, end])?;
                    self.burn(0)?;
                    m.fuel = self.fuel.left() as u64;
                    copied = end;
                    if end > s {
                        s = end;
                    } else if s < source.len() {
                        self.add(out, &source[s..=s])?;
                        s += 1;
                        copied = s;
                    } else {
                        break;
                    }
                }
                None if s < source.len() => s += 1,
                None => break,
            }
            if anchored {
                break;
            }
        }
        self.matched(&m);
        if count > 0 {
            self.add(out, &source[copied..])?;
        }
        Ok(count)
    }

    /// `string.gsub`: the new string and the number of matches. `call` computes the replacement for a match from its
    /// captures (the whole match when there are none), at `stack[top..]`.
    pub fn gsub_with(
        &mut self,
        s: Value,
        p: Value,
        max: i64,
        mut call: impl FnMut(&mut Vm, Args) -> R<Value>,
    ) -> R<(Value, i64)> {
        let texts = [s, p, super::EMPTY];
        self.substitute(
            texts,
            max,
            |vm, out, [source, _], captures, [start, end]| {
                let base = vm.top;
                vm.reserve(captures.len())?;
                let n = vm.put_captures(s, captures, (start, end), true, base)?;
                let value = call(vm, Args { base, n })?;
                vm.replaced(out, value, &source[start..end])
            },
        )
    }

    /// Appends what a table or function gave for a match: false and nil keep it.
    fn replaced(&mut self, out: &mut Text, value: Value, matched: &[u8]) -> R<()> {
        if !value.truthy() {
            self.add(out, matched)?;
        } else if !self.add_value(out, value)? {
            let message = format!("invalid replacement value (a {})", value.type_name());
            return Err(self.error(message));
        }
        Ok(())
    }

    /// `string.gsub` with a replacement string.
    pub fn gsub_str(&mut self, s: Value, p: Value, by: Value, max: i64) -> R<(Value, i64)> {
        self.substitute([s, p, by], max, |vm, out, [source, by], captures, span| {
            vm.spend(by.len() / BYTES);
            let mut rest = by;
            while let Some(plain) = rest.iter().position(|byte| *byte == b'%') {
                vm.add(out, &rest[..plain])?;
                let next = rest.get(plain + 1).copied().unwrap_or(0);
                rest = rest.get(plain + 2..).unwrap_or_default();
                let Some(d) = next.checked_sub(b'0').filter(|d| *d <= 9) else {
                    vm.add(out, &[next])?;
                    continue;
                };
                let [start, end] = span;
                let capture = match usize::from(d).checked_sub(1) {
                    None => None,
                    Some(i) => captures.get(i),
                };
                let (at, len) = match capture {
                    None if d <= 1 => (start, end - start),
                    None => return Err(vm.error("invalid capture index")),
                    Some(Capture::Span(at, len)) => (at, len),
                    Some(Capture::Position(p)) => {
                        vm.add_number(out, (p + 1) as f64)?;
                        continue;
                    }
                    Some(Capture::Unfinished(_)) => return Err(vm.error("unfinished capture")),
                };
                vm.spend(len / BYTES);
                vm.add(out, &source[at..at + len])?;
            }
            vm.add(out, rest)
        })
    }

    /// `string.rep`.
    pub fn str_rep(&mut self, s: Value, count: i64, separator: Value) -> R<Value> {
        let round = self.str_len(s) + self.str_len(separator);
        if count <= 0 || round == 0 {
            return Ok(Value::short(b""));
        }
        let total = round as u128 * count as u128 - self.str_len(separator) as u128;
        let total = usize::try_from(total).unwrap_or(usize::MAX);
        self.check_length(total)?;
        self.afford(total / BYTES)?;
        let (mut a, mut b) = ([0; 8], [0; 8]);
        let (unit, separator) = (self.bytes(s, &mut a), self.bytes(separator, &mut b));
        if total <= INTERNED {
            let mut text = [0; INTERNED];
            let round = unit.iter().chain(separator).cycle();
            text[..total]
                .iter_mut()
                .zip(round)
                .for_each(|(to, byte)| *to = *byte);
            return Ok(self.str(&text[..total]));
        }
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(unit);
        if count > 1 {
            out.extend_from_slice(separator);
        }
        while out.len() < total {
            let len = out.len().min(total - out.len());
            out.extend_from_within(..len);
        }
        Ok(self.string(out.into_boxed_slice()))
    }

    /// A string with each byte mapped to another.
    #[inline]
    pub fn str_map(&mut self, s: Value, map: impl Fn(&u8) -> u8) -> R<Value> {
        if s.is_short() {
            return Ok(s.short_map(map));
        }
        let text = &self.strs[s.at()];
        if let Some((mut bytes, len)) = text.inline_bytes() {
            bytes.iter_mut().for_each(|byte| *byte = map(byte));
            return Ok(self.str(&bytes[..len]));
        }
        self.check_copy(self.str_len(s))?;
        let mapped = self.strs[s.at()].bytes().iter().map(map).collect();
        Ok(self.string(mapped))
    }

    /// `string.char` of one byte.
    #[inline]
    pub fn str_char(&mut self, byte: i64) -> R<Value> {
        match u8::try_from(byte) {
            Ok(byte) => Ok(Value::short(&[byte])),
            Err(_) => Err(self.arg_error(0, "invalid value")),
        }
    }

    pub fn str_reverse(&mut self, s: Value) -> R<Value> {
        if s.len_at_most_inline() {
            let mut copy = [0; INTERNED];
            let mut scratch = [0; 8];
            let bytes = self.bytes(s, &mut scratch);
            copy.iter_mut()
                .zip(bytes.iter().rev())
                .for_each(|(to, from)| *to = *from);
            let len = bytes.len();
            return Ok(self.str(&copy[..len]));
        }
        self.check_copy(self.str_len(s))?;
        let reversed = self.bytes(s, &mut [0; 8]).iter().rev().copied().collect();
        Ok(self.string(reversed))
    }

    /// Where a plain string first occurs, from a byte offset.
    pub fn find_plain(&mut self, s: Value, needle: Value, from: usize) -> R<Option<usize>> {
        /// The table a search in linear time needs is on the stack for a needle up to this length.
        const SHORT: usize = 32;
        let length = self.str_len(needle);
        if length > SHORT {
            self.admit(length.saturating_mul(size_of::<usize>()))?;
        }
        let (mut a, mut b) = ([0; 8], [0; 8]);
        let (source, needle) = (self.bytes(s, &mut a), self.bytes(needle, &mut b));
        let Some(source) = source.get(from..) else {
            return Ok(None);
        };
        self.spend((source.len() + length) / BYTES);
        let at = match needle {
            [] => Some(0),
            [byte] => source.iter().position(|c| c == byte),
            _ if length > source.len() => None,
            _ if length <= SHORT => knuth_morris_pratt(source, needle, &mut [0; SHORT][..length]),
            _ => knuth_morris_pratt(source, needle, &mut vec![0; length]),
        };
        Ok(at.map(|at| from + at))
    }
}

fn len(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    if a.n == 0 {
        return Err(vm.arg_error(0, "string expected, got nil"));
    }
    let s = vm.check_str(a, 0)?;
    let len = vm.str_len(s);
    vm.ret(a, &[Value::int(len as i64)])
}

fn sub(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let s = vm.check_str(a, 0)?;
    let (i, j) = (vm.check_int32(a, 1)?, vm.opt_int32(a, 2, -1)?);
    let part = vm.str_sub(s, i, j)?;
    vm.ret(a, &[part])
}

fn map_case(vm: &mut Vm, a: Args, map: fn(&u8) -> u8) -> R<usize> {
    let s = vm.check_str(a, 0)?;
    let mapped = vm.str_map(s, map)?;
    vm.ret(a, &[mapped])
}

fn reverse(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let s = vm.check_str(a, 0)?;
    let reversed = vm.str_reverse(s)?;
    vm.ret(a, &[reversed])
}

fn rep(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let s = vm.check_str(a, 0)?;
    let count = vm.check_int(a, 1)?;
    let separator = match vm.arg(a, 2) {
        NIL => super::EMPTY,
        _ => vm.check_str(a, 2)?,
    };
    let repeated = vm.str_rep(s, count, separator)?;
    vm.ret(a, &[repeated])
}

fn byte(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let s = vm.check_str(a, 0)?;
    let len = vm.str_len(s);
    let first = position(vm.opt_int32(a, 1, 1)?, len);
    let end = match vm.arg(a, 2) {
        NIL => first,
        _ => position(vm.check_int32(a, 2)?, len),
    };
    let (start, end) = (first.max(1), end.min(len as i64));
    if start > end {
        return Ok(0);
    }
    let count = (end - start + 1) as usize;
    if count >= MAX_RESULTS {
        return Err(vm.error("string slice too long"));
    }
    vm.reserve(count)?;
    vm.spend(count / VALUES);
    for i in 0..count {
        vm.stack[a.base + i] = vm.str_byte(s, start + i as i64);
    }
    Ok(count)
}

fn char(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    vm.spend(a.n / VALUES);
    vm.check_length(a.n)?;
    let mut out = Vec::with_capacity(a.n);
    for i in 0..a.n {
        let c = vm.check_int(a, i)?;
        let Ok(c) = u8::try_from(c) else {
            return Err(vm.arg_error(i, "invalid value"));
        };
        out.push(c);
    }
    vm.ret_str(a, &out)
}

fn find(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    find_or_match(vm, a, true)
}

fn match_(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    find_or_match(vm, a, false)
}

fn find_or_match(vm: &mut Vm, a: Args, find: bool) -> R<usize> {
    let (s, p) = (vm.check_str(a, 0)?, vm.check_str(a, 1)?);
    let len = vm.str_len(s);
    let from = (position(vm.opt_int32(a, 2, 1)?, len).max(1) - 1).min(len as i64) as usize;
    if find && (vm.arg(a, 3).truthy() || is_plain(vm.bytes(p, &mut [0; 8]))) {
        return match vm.find_plain(s, p, from)? {
            Some(at) => {
                let end = at + vm.str_len(p);
                vm.ret(a, &[Value::int(at as i64 + 1), Value::int(end as i64)])
            }
            None => vm.ret(a, &[NIL]),
        };
    }
    let anchored = vm.bytes(p, &mut [0; 8]).first() == Some(&b'^');
    let Some((start, end, captures)) = vm.find_from(s, p, from, anchored, true)? else {
        return vm.ret(a, &[NIL]);
    };
    if !find {
        return vm.put_captures(s, &captures, (start, end), true, a.base);
    }
    vm.ret(a, &[Value::int(start as i64 + 1), Value::int(end as i64)])?;
    Ok(2 + vm.put_captures(s, &captures, (start, end), false, a.base + 2)?)
}

fn gmatch(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let (s, p) = (vm.check_str(a, 0)?, vm.check_str(a, 1)?);
    let step = vm.native("", "gmatch_aux", [s, p, Value::int(0)]);
    vm.ret(a, &[step])
}

pub fn gmatch_step(vm: &mut Vm, me: Value, a: Args) -> R<usize> {
    let [s, p, at] = vm.funcs[me.at()].up;
    let mut at = at.i() as usize;
    vm.top = a.base;
    let n = vm.gmatch_next(s, p, &mut at)?;
    vm.funcs[me.at()].up[2] = Value::int(at as i64);
    Ok(n)
}

fn gsub(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let (s, p) = (vm.check_str(a, 0)?, vm.check_str(a, 1)?);
    let by = vm.arg(a, 2);
    if !(by.is_str() || by.is_num() || by.is_table() || by.is_func()) {
        return Err(vm.arg_error(2, "string/function/table expected"));
    }
    let max = match vm.arg(a, 3) {
        NIL => i64::MAX,
        _ => vm.check_int(a, 3)?,
    };
    let (text, count) = if by.is_table() {
        vm.gsub_with(s, p, max, |vm, captures| {
            let key = vm.stack[captures.base];
            vm.top += captures.n;
            let value = vm.index(by, key, super::super::Site::NONE);
            vm.top = captures.base;
            value
        })?
    } else if by.is_func() {
        vm.gsub_with(s, p, max, |vm, captures| {
            let n = vm.nested(by, captures).map_err(|e| vm.nowhere(e))?;
            Ok(vm.result(captures, n))
        })?
    } else {
        let by = vm.check_str(a, 2)?;
        vm.gsub_str(s, p, by, max)?
    };
    vm.ret(a, &[text, Value::int(count)])
}

// --- format --------------------------------------------------------------------------------------------------

/// What formatting a number costs, in fuel.
const CONVERSION: usize = 4;

fn format(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let text = vm.built(|vm, out| format_into(vm, a, 0, out))?;
    vm.ret(a, &[text])
}

/// Formats as `string.format` whose template is argument `at`.
pub(super) fn format_into(vm: &mut Vm, a: Args, at: usize, out: &mut Text) -> R<()> {
    // It stays among the arguments, whatever the objects shown do meanwhile.
    let template = vm.check_str(a, at)?;
    vm.spend(vm.str_len(template) / BYTES);
    let (mut argument, mut from) = (at + 1, 0);
    loop {
        let mut scratch = [0; 8];
        let rest = &vm.bytes(template, &mut scratch)[from..];
        let Some(literal) = rest.iter().position(|&c| c == b'%') else {
            let end = from + rest.len();
            return vm.add_unpaid(out, template, from, end);
        };
        let item = &rest[literal..];
        let doubled = item.get(1) == Some(&b'%');
        let (spec, tail) = parse_spec(&item[1..]);
        let conversion = tail.first().copied().unwrap_or(0);
        let length = if doubled {
            2
        } else {
            item.len() - tail.len().saturating_sub(1)
        };
        if !doubled && !b"diuoxXceEfFgGaAqsp".contains(&conversion) {
            let shown = shown(&item[..length]);
            let message = format!("invalid option '{shown}' to 'format'");
            return Err(vm.error(message));
        }
        if !out.takes(&rest[..literal]) {
            vm.add_unpaid(out, template, from, from + literal)?;
        }
        from += literal + length;
        if doubled {
            vm.add(out, b"%")?;
            continue;
        }
        if argument >= a.n {
            return Err(vm.arg_error(argument, "value expected"));
        }
        format_item(vm, a, out, argument, conversion, &spec)?;
        argument += 1;
    }
}

fn format_item(
    vm: &mut Vm,
    a: Args,
    out: &mut Text,
    i: usize,
    conversion: u8,
    spec: &Spec,
) -> R<()> {
    vm.spend(CONVERSION);
    let value = vm.arg(a, i);
    if matches!(conversion, b'q' | b's') {
        let shown = vm.tostring(value)?;
        // It may be anything that a `__tostring` gave.
        let shown = vm.tostring_raw(shown);
        vm.spend(vm.str_len(shown) / BYTES);
        return match conversion {
            b'q' => quote(vm, out, shown),
            _ => pad_string(vm, out, spec, shown),
        };
    }
    if conversion == b'p' {
        return vm.add(out, identity(value).as_bytes());
    }
    let n = vm.check_num(a, i)?;
    if conversion == b'c' {
        let byte = num::to_int32_indefinite(n) as u8;
        return pad(vm, out, spec, [b"", &[byte]], false);
    }
    let text = render_number(n, conversion, spec);
    pad(
        vm,
        out,
        spec,
        [text.prefix(), text.body.as_bytes()],
        text.numeric,
    )
}

/// `%q`: how long the text gets is known before it is there.
fn quote(vm: &mut Vm, out: &mut Text, s: Value) -> R<()> {
    let escaped = |text: &[u8], i: usize| quoted_byte(text[i], text.get(i + 1));
    let mut scratch = [0; 8];
    let text = vm.bytes(s, &mut scratch);
    let lengths = (0..text.len()).map(|i| escaped(text, i).1);
    let length = lengths.fold(0, usize::saturating_add);
    vm.make_room(out, length.saturating_add(2))?;
    let text = vm.bytes(s, &mut scratch);
    out.push(b'"');
    for i in 0..text.len() {
        let (bytes, length) = escaped(text, i);
        out.extend_from_slice(&bytes[..length]);
    }
    out.push(b'"');
    Ok(())
}

/// How many bytes a text of some length lacks to fill its field.
fn lacking(spec: &Spec, length: usize) -> usize {
    spec.width.saturating_sub(length)
}

/// `%s`, of a string that may be long.
fn pad_string(vm: &mut Vm, out: &mut Text, spec: &Spec, s: Value) -> R<()> {
    let length = vm.str_len(s);
    let length = spec.precision.map_or(length, |most| most.min(length));
    let fill = lacking(spec, length);
    vm.make_room(out, length.saturating_add(fill))?;
    let (before, after) = if spec.left { (0, fill) } else { (fill, 0) };
    out.fill(before, b' ');
    vm.add_unpaid(out, s, 0, length)?;
    out.fill(after, b' ');
    Ok(())
}

fn pad(
    vm: &mut Vm,
    out: &mut Text,
    spec: &Spec,
    [prefix, body]: [&[u8]; 2],
    numeric: bool,
) -> R<()> {
    let length = prefix.len() + body.len();
    let fill = lacking(spec, length);
    vm.make_room(out, length + fill)?;
    let zeros = spec.zero && numeric && !spec.left;
    if !spec.left && !zeros {
        out.fill(fill, b' ');
    }
    out.extend_from_slice(prefix);
    if zeros {
        out.fill(fill, b'0');
    }
    out.extend_from_slice(body);
    if spec.left {
        out.fill(fill, b' ');
    }
    Ok(())
}
