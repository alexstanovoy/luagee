//! The string library: the interpreter's pattern engine and number rendering over this runtime's strings.

use std::sync::Arc;

use luagee_core::format::{
    FormatDirective, PadPlan, Spec, format_char_byte, format_invalid_option, next_format_piece,
    quoted_byte, quoted_len, render_number,
};
use luagee_core::fuel;
use luagee_core::pattern::{
    AnalyzedPattern, CaptureBuf, PatternError, is_plain,
    search_analyzed_or_fallback_with_stack_guard,
};
use luagee_core::string::{
    self as core_str, GsubCursor, PLAIN_STACK_LEN, RepError, ResolvedCapture, build_rep, byte_at,
    byte_range, find_start, format_invalid_replacement, rep_total_len, resolve_capture,
    resolve_gsub_capture, sub_range,
};
use luagee_core::work::NoWork;

use super::super::call::{Args, Entry};
use super::super::error::{R, Thrown};
use super::super::string::INTERNED;
use super::super::value::{NIL, SHORT_MAX, Value};
use super::super::{Text, Vm};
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

impl Vm {
    /// A string of some length may be made of another.
    #[inline]
    fn check_copy(&mut self, length: usize) -> R<()> {
        self.check_length(length)?;
        self.pay_copy(length)
    }

    /// Charges byte-copy fuel for a matched capture span whose string value is not materialized.
    #[inline(always)]
    pub fn pay_copy(&mut self, length: usize) -> R<()> {
        let cost = fuel::copy_bytes(length);
        if cost > 0 {
            self.pay(cost)?;
        }
        Ok(())
    }

    /// The bytes `start..end` of a string, as a string.
    #[inline]
    pub fn slice(&mut self, s: Value, start: usize, end: usize) -> R<Value> {
        let len = end - start;
        if s.is_short() {
            return Ok(s.short_slice(start, end));
        }
        self.check_copy(len)?;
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
        let copy = self.strs[s.at()].bytes()[start..end].into();
        Ok(self.string(copy))
    }

    /// `string.sub`.
    #[inline]
    pub fn str_sub(&mut self, s: Value, i: i64, j: i64) -> R<Value> {
        let len = self.str_len(s);
        let Some((start, end)) = sub_range(len, i, j) else {
            return Ok(Value::short(b""));
        };
        self.slice(s, start, end)
    }

    /// `string.sub(s, i, i)`.
    #[inline(always)]
    pub fn str_char_at(&self, s: Value, i: i64) -> Value {
        self.byte_at(s, i)
            .map_or(Value::short(b""), |byte| Value::short(&[byte]))
    }

    /// `string.byte(s, i)`: nil outside the string.
    #[inline(always)]
    pub fn str_byte(&mut self, s: Value, i: i64) -> R<Value> {
        match self.byte_at(s, i) {
            Some(b) => {
                self.pay(fuel::string_byte(1))?;
                Ok(Value::int(i64::from(b)))
            }
            None => Ok(NIL),
        }
    }

    #[inline(always)]
    pub fn byte_at(&self, s: Value, i: i64) -> Option<u8> {
        if s.is_short() {
            let (bytes, len) = s.short_bytes();
            return byte_at(len, i).map(|at| bytes[at & 7]);
        }
        let bytes = self.strs[s.at()].bytes();
        byte_at(bytes.len(), i).map(|at| bytes[at])
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn pattern_error(&mut self, e: PatternError) -> Thrown {
        match e {
            PatternError::Message("stack overflow") => self.stack_overflow(),
            PatternError::Message(message) => self.error(message),
            PatternError::Limit(limit) => self.end(limit),
        }
    }

    #[inline(always)]
    fn pattern_cache_slot(p: Value, anchors: bool) -> usize {
        ((p.0 as usize) ^ (usize::from(anchors) << 2)) & 7
    }

    pub(super) fn compile_cached(
        &mut self,
        p: Value,
        anchors: bool,
    ) -> R<Option<Arc<AnalyzedPattern>>> {
        let slot = Self::pattern_cache_slot(p, anchors);
        if let Some((cached_val, cached_anchors, ref cached)) = self.x.pattern_cache[slot]
            && cached_val == p
            && cached_anchors == anchors
        {
            let parse_fuel = cached.parse_fuel;
            let cloned = Arc::clone(cached);
            if parse_fuel > 0 {
                self.pay(parse_fuel)?;
            }
            return Ok(Some(cloned));
        }
        let pat_len = self.str_len(p);
        let parsed = self
            .with_core_fuel(|fuel| {
                let mut scratch = [0; 8];
                AnalyzedPattern::parse_metered(
                    self.bytes(p, &mut scratch),
                    anchors,
                    &mut fuel.left,
                    fuel.limit,
                    &mut NoWork,
                )
            })
            .map_err(|e| self.pattern_error(e))?;
        let Some(analyzed) = parsed else {
            return Ok(None);
        };
        let arc = Arc::new(analyzed);
        if pat_len <= 64 {
            self.x.pattern_cache[slot] = Some((p, anchors, Arc::clone(&arc)));
        }
        Ok(Some(arc))
    }

    /// Searches `source` for `pattern` (using `compiled` when available) with fuel metering and stack-floor checks.
    #[inline(always)]
    fn search_pattern_raw(
        &self,
        compiled: Option<&AnalyzedPattern>,
        source: &[u8],
        pattern: &[u8],
        from: usize,
        anchors: bool,
        check: bool,
    ) -> Result<Option<(usize, usize, CaptureBuf)>, PatternError> {
        let max_depth = self.x.limits.pattern_depth;
        let guard = self.stack_floor_guard();
        self.with_core_fuel(|fuel| {
            search_analyzed_or_fallback_with_stack_guard(
                compiled,
                source,
                pattern,
                from,
                anchors,
                check,
                max_depth,
                &mut fuel.left,
                fuel.limit,
                &mut NoWork,
                guard,
            )
        })
    }

    /// Searches `source` for `pattern`, converting pattern errors into runtime errors.
    #[inline(always)]
    pub(super) fn search_pattern_bytes(
        &mut self,
        compiled: Option<&AnalyzedPattern>,
        source: &[u8],
        pattern: &[u8],
        from: usize,
        anchors: bool,
        check: bool,
    ) -> R<Option<(usize, usize, CaptureBuf)>> {
        self.search_pattern_raw(compiled, source, pattern, from, anchors, check)
            .map_err(|e| self.pattern_error(e))
    }

    /// Searches two `Value` strings for a pattern with fuel metering and stack-floor checks.
    #[inline(always)]
    fn search_values(
        &mut self,
        compiled: Option<&AnalyzedPattern>,
        s: Value,
        p: Value,
        from: usize,
        anchors: bool,
        check: bool,
    ) -> R<Option<(usize, usize, CaptureBuf)>> {
        let (mut a, mut b) = ([0; 8], [0; 8]);
        self.search_pattern_raw(
            compiled,
            self.bytes(s, &mut a),
            self.bytes(p, &mut b),
            from,
            anchors,
            check,
        )
        .map_err(|e| self.pattern_error(e))
    }

    /// The first match of a pattern from a byte offset: where, and its captures.
    fn find_from(
        &mut self,
        s: Value,
        p: Value,
        from: usize,
        anchors: bool,
        check: bool,
    ) -> R<Option<(usize, usize, CaptureBuf)>> {
        let compiled = self.compile_cached(p, anchors)?;
        self.search_values(compiled.as_deref(), s, p, from, anchors, check)
    }

    /// Capture `i`, or the whole match when the pattern has none.
    pub(super) fn capture(
        &mut self,
        s: Value,
        captures: &CaptureBuf,
        i: usize,
        start: usize,
        end: usize,
    ) -> R<Value> {
        match resolve_capture(captures, i, start, end).map_err(|msg| self.error(msg))? {
            ResolvedCapture::Span(at, to) => self.slice(s, at, to),
            ResolvedCapture::Position(p) => Ok(Value::int(p as i64 + 1)),
        }
    }

    /// Puts a match's captures at `stack[base..]`: the whole match when there are none and `whole` is set.
    pub(super) fn put_captures(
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

    /// `string.gsub` with each match's replacement computed by `replace` over owned copies of `s` and `p`
    /// (so Lua callbacks / `__index` metamethods may allocate or trigger GC freely).
    fn substitute(
        &mut self,
        s: Value,
        p: Value,
        max: i64,
        mut replace: impl FnMut(&mut Vm, &mut Text, &[u8], &CaptureBuf, [usize; 2]) -> R<()>,
    ) -> R<(Value, i64)> {
        self.check_length(self.str_len(s))?;
        if max <= 0 {
            return Ok((s, 0));
        }
        let compiled = self.compile_cached(p, true)?;
        let source = self.str_bytes(s);
        let pattern = self.str_bytes(p);
        let anchored = pattern.first() == Some(&b'^');
        self.with_text(|vm, out| {
            let mut cursor = GsubCursor::new(max, anchored);
            while let Some(at) = cursor.search_from() {
                let Some((start, end, captures)) = vm.search_pattern_bytes(
                    compiled.as_deref(),
                    &source,
                    &pattern,
                    at,
                    true,
                    false,
                )?
                else {
                    break;
                };
                if start > at {
                    vm.add(out, &source[at..start])?;
                }
                vm.pay(1_u64)?;
                replace(vm, out, &source, &captures, [start, end])?;
                vm.burn(0)?;
                if let Some(byte) = cursor.replaced(start, end, source.len()) {
                    vm.add(out, &source[byte..=byte])?;
                }
            }
            let (rest, count) = cursor.finish();
            if count > 0 {
                vm.add(out, &source[rest..])?;
            }
            let result = if count == 0 { s } else { vm.finished(out)? };
            Ok((result, count))
        })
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
        self.substitute(s, p, max, |vm, out, source, captures, [start, end]| {
            let base = vm.top;
            vm.reserve(captures.len().max(1))?;
            let n = vm.put_captures(s, captures, (start, end), true, base)?;
            let value = call(vm, Args { base, n })?;
            vm.replaced(out, value, &source[start..end])
        })
    }

    /// `string.gsub` with a table replacement: looks up only the first capture (or whole match).
    fn gsub_table(&mut self, s: Value, p: Value, by: Value, max: i64) -> R<(Value, i64)> {
        self.substitute(s, p, max, |vm, out, source, captures, [start, end]| {
            let base = vm.top;
            vm.reserve(1)?;
            let key = vm.capture(s, captures, 0, start, end)?;
            vm.stack[base] = key;
            vm.top = base + 1;
            let value = vm.index(by, key, super::super::Site::NONE);
            vm.top = base;
            vm.replaced(out, value?, &source[start..end])
        })
    }

    /// Appends what a table or function gave for a match: false and nil keep it.
    #[inline(always)]
    pub(super) fn replaced(&mut self, out: &mut Text, value: Value, matched: &[u8]) -> R<()> {
        if !value.truthy() {
            self.add(out, matched)?;
        } else if !self.add_value(out, value)? {
            return Err(self.error(format_invalid_replacement(value.type_name())));
        }
        Ok(())
    }

    /// `string.gsub` with a replacement string (borrows `s`, `p`, and `by` directly without copying).
    pub fn gsub_str(&mut self, s: Value, p: Value, by: Value, max: i64) -> R<(Value, i64)> {
        self.check_length(self.str_len(s))?;
        if max <= 0 {
            return Ok((s, 0));
        }
        let anchored = self.bytes(p, &mut [0; 8]).first() == Some(&b'^');
        let compiled = self.compile_cached(p, true)?;
        let len = self.str_len(s);
        self.with_text(|vm, out| {
            let mut cursor = GsubCursor::new(max, anchored);
            while let Some(at) = cursor.search_from() {
                let Some((start, end, captures)) =
                    vm.search_values(compiled.as_deref(), s, p, at, true, false)?
                else {
                    break;
                };
                if start > at {
                    vm.add_part(out, s, at, start)?;
                }
                vm.pay(1_u64)?;
                vm.expand_capture_buf(out, s, by, &captures, start, end)?;
                vm.burn(0)?;
                if let Some(byte) = cursor.replaced(start, end, len) {
                    vm.add_part(out, s, byte, byte + 1)?;
                }
            }
            let (rest, count) = cursor.finish();
            if count > 0 {
                vm.add_part(out, s, rest, len)?;
            }
            let result = if count == 0 { s } else { vm.finished(out)? };
            Ok((result, count))
        })
    }

    #[inline(always)]
    fn expand_capture_buf(
        &mut self,
        out: &mut Text,
        s: Value,
        by: Value,
        captures: &CaptureBuf,
        start: usize,
        end: usize,
    ) -> R<()> {
        self.expand_replacement(out, by, |vm, out, digit| {
            match resolve_gsub_capture(captures, digit, start, end).map_err(|msg| vm.error(msg))? {
                ResolvedCapture::Span(from, to) => vm.add_part(out, s, from, to),
                ResolvedCapture::Position(pos) => vm.add_number(out, (pos + 1) as f64),
            }
        })
    }

    /// `string.rep`.
    pub fn str_rep(&mut self, s: Value, count: i64, separator: Value) -> R<Value> {
        let total = match rep_total_len(
            self.str_len(s),
            self.str_len(separator),
            count,
            self.x.limits.string_length,
        ) {
            Ok(0) => return Ok(Value::short(b"")),
            Ok(total) => total,
            Err(RepError::StringOverflow) => return Err(self.error("string length overflow")),
            Err(RepError::Memory) => return Err(self.out_of_memory()),
        };
        self.check_copy(total)?;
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
        let out = build_rep(unit, separator, count, total);
        Ok(self.string(out.into_boxed_slice()))
    }

    /// A string with each byte mapped to another.
    #[inline]
    pub fn str_map(&mut self, s: Value, map: impl Fn(&u8) -> u8) -> R<Value> {
        if s.is_short() {
            return Ok(s.short_map(map));
        }
        self.check_copy(self.str_len(s))?;
        let text = &self.strs[s.at()];
        if let Some((mut bytes, len)) = text.inline_bytes() {
            bytes.iter_mut().for_each(|byte| *byte = map(byte));
            return Ok(self.str(&bytes[..len]));
        }
        let mapped = self.strs[s.at()].bytes().iter().map(map).collect();
        Ok(self.string(mapped))
    }

    /// `string.char` of one byte.
    #[inline]
    pub fn str_char(&mut self, byte: i64) -> R<Value> {
        match u8::try_from(byte) {
            Ok(byte) => Ok(Value::short(&[byte])),
            Err(_) => Err(self.arg_error(0, core_str::ERR_INVALID_VALUE)),
        }
    }

    pub fn str_reverse(&mut self, s: Value) -> R<Value> {
        if s.is_short() {
            let (bytes, len) = s.short_bytes();
            let mut copy = [0; SHORT_MAX];
            for (to, &from) in copy[..len].iter_mut().zip(bytes[..len].iter().rev()) {
                *to = from;
            }
            return Ok(Value::short(&copy[..len]));
        }
        self.check_copy(self.str_len(s))?;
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
        let reversed = self.bytes(s, &mut [0; 8]).iter().rev().copied().collect();
        Ok(self.string(reversed))
    }

    #[inline]
    fn prepare_find_plain(&mut self, s: Value, needle_len: usize, from: usize) -> R<bool> {
        let Some(rem) = self.str_len(s).checked_sub(from) else {
            return Ok(false);
        };
        if needle_len > PLAIN_STACK_LEN && needle_len <= rem {
            let scratch = needle_len
                .checked_mul(8)
                .ok_or_else(|| self.out_of_memory())?;
            self.admit(scratch)?;
        }
        self.pay(fuel::string_plain_find(rem, needle_len))?;
        Ok(true)
    }

    /// Where a plain byte slice first occurs, from a byte offset.
    pub fn find_plain_bytes(&mut self, s: Value, needle: &[u8], from: usize) -> R<Option<usize>> {
        if !self.prepare_find_plain(s, needle.len(), from)? {
            return Ok(None);
        }
        let mut scratch = [0; 8];
        let source = &self.bytes(s, &mut scratch)[from..];
        Ok(core_str::find_plain(source, needle).map(|at| from + at))
    }

    /// Where a plain string first occurs, from a byte offset.
    pub fn find_plain(&mut self, s: Value, needle: Value, from: usize) -> R<Option<usize>> {
        if !self.prepare_find_plain(s, self.str_len(needle), from)? {
            return Ok(None);
        }
        let (mut a, mut b) = ([0; 8], [0; 8]);
        let (source, needle) = (&self.bytes(s, &mut a)[from..], self.bytes(needle, &mut b));
        Ok(core_str::find_plain(source, needle).map(|at| from + at))
    }
}

fn len(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    if a.n == 0 {
        return Err(vm.arg_error(0, core_str::ERR_STRING_EXPECTED_NIL));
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
    let i = vm.opt_int32(a, 1, 1)?;
    let j = match vm.arg(a, 2) {
        NIL => None,
        _ => Some(vm.check_int32(a, 2)?),
    };
    let Some((start, end)) = byte_range(len, i, j, MAX_RESULTS).map_err(|msg| vm.error(msg))?
    else {
        return Ok(0);
    };
    let count = end - start;
    vm.pay(fuel::string_byte(count))?;
    vm.reserve(count)?;
    let scratch;
    let bytes: &[u8] = if s.is_short() {
        let (b, l) = s.short_bytes();
        scratch = b;
        &scratch[..l]
    } else {
        vm.strs[s.at()].bytes()
    };
    for (offset, &b) in bytes[start..end].iter().enumerate() {
        vm.stack[a.base + offset] = Value::int(i64::from(b));
    }
    Ok(count)
}

fn char(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    vm.pay(fuel::arg_loop(a.n))?;
    vm.check_length(a.n)?;
    let mut out = Vec::with_capacity(a.n);
    for i in 0..a.n {
        let c = vm.check_int(a, i)?;
        let Ok(c) = u8::try_from(c) else {
            return Err(vm.arg_error(i, core_str::ERR_INVALID_VALUE));
        };
        out.push(c);
    }
    let copy_fuel = fuel::copy_bytes(out.len());
    if copy_fuel > 0 {
        vm.pay(copy_fuel)?;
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
    let from = find_start(len, vm.opt_int32(a, 2, 1)?);
    let plain = vm.arg(a, 3).truthy();
    if find && !plain {
        vm.pay(fuel::string_plain_scan(vm.str_len(p)))?;
    }
    if find && (plain || is_plain(vm.bytes(p, &mut [0; 8]))) {
        return match vm.find_plain(s, p, from)? {
            Some(at) => {
                let end = at + vm.str_len(p);
                vm.ret(a, &[Value::int(at as i64 + 1), Value::int(end as i64)])
            }
            None => vm.ret(a, &[NIL]),
        };
    }
    let Some((start, end, captures)) = vm.find_from(s, p, from, true, true)? else {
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

pub(super) fn parse_gsub_args(vm: &mut Vm, a: Args) -> R<(Value, Value, Value, i64)> {
    let (s, p) = (vm.check_str(a, 0)?, vm.check_str(a, 1)?);
    let by = match vm.arg(a, 2) {
        by if by.is_num() => vm.check_str(a, 2)?,
        by if by.is_str() || by.is_table() || by.is_func() => by,
        _ => return Err(vm.arg_error(2, core_str::ERR_GSUB_REPLACEMENT_TYPE)),
    };
    let max = match vm.arg(a, 3) {
        NIL => i64::MAX,
        _ => vm.check_int(a, 3)?,
    };
    Ok((s, p, by, max))
}

pub(super) fn gsub(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let (s, p, by, max) = parse_gsub_args(vm, a)?;
    let (text, count) = if by.is_table() {
        vm.gsub_table(s, p, by, max)?
    } else if by.is_func() {
        vm.gsub_with(s, p, max, |vm, captures| {
            let n = vm.nested(by, captures).map_err(|e| vm.nowhere(e))?;
            Ok(vm.result(captures, n))
        })?
    } else {
        vm.gsub_str(s, p, by, max)?
    };
    vm.ret(a, &[text, Value::int(count)])
}

// --- format --------------------------------------------------------------------------------------------------

fn format(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let text = vm.built(|vm, out| format_into(vm, a, 0, out))?;
    vm.ret(a, &[text])
}

/// Formats as `string.format` whose template is argument `at`.
pub(super) fn format_into(vm: &mut Vm, a: Args, at: usize, out: &mut Text) -> R<()> {
    // It stays among the arguments, whatever the objects shown do meanwhile.
    let template = vm.check_str(a, at)?;
    let template_fuel = fuel::string_format_template(vm.str_len(template));
    if template_fuel > 0 {
        vm.pay(template_fuel)?;
    }
    let (mut argument, mut from) = (at + 1, 0);
    loop {
        let mut scratch = [0; 8];
        let (lit_len, consumed, directive) = {
            let slice = &vm.bytes(template, &mut scratch)[from..];
            let mut rest = slice;
            let (lit, directive) = match next_format_piece(&mut rest) {
                Ok(pair) => pair,
                Err(bad) => {
                    let message = format_invalid_option(bad);
                    return Err(vm.error(message));
                }
            };
            (lit.len(), slice.len() - rest.len(), directive)
        };
        if lit_len > 0 {
            vm.add_part(out, template, from, from + lit_len)?;
        }
        from += consumed;
        match directive {
            None => return Ok(()),
            Some(FormatDirective::Percent) => vm.add_byte(out, b'%')?,
            Some(FormatDirective::Item { spec, conversion }) => {
                if argument >= a.n {
                    return Err(vm.arg_error(argument, "value expected"));
                }
                format_item(vm, a, out, argument, conversion, &spec)?;
                argument += 1;
            }
        }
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
    let value = vm.arg(a, i);
    match conversion {
        b'q' => {
            let shown = vm.tostring(value)?;
            let shown = vm.tostring_raw(shown);
            vm.pay(fuel::string_format_quote(vm.str_len(shown)))?;
            return quote(vm, out, shown);
        }
        b's' => {
            vm.pay(fuel::string_format_string())?;
            let shown = vm.tostring(value)?;
            let shown = vm.tostring_raw(shown);
            return pad_string(vm, out, spec, shown);
        }
        b'p' => {
            vm.pay(fuel::string_format_pointer())?;
            return vm.add(out, identity(value).as_bytes());
        }
        _ => {}
    }
    let n = vm.check_num(a, i)?;
    vm.pay(fuel::string_format_number(n, conversion, spec))?;
    if conversion == b'c' {
        let byte = format_char_byte(n);
        return pad(vm, out, spec, [b"", &[byte]], false);
    }
    let text = render_number(n, conversion, spec);
    pad(vm, out, spec, [text.prefix(), text.body()], text.numeric)
}

/// `%q`: how long the text gets is known before it is there.
fn quote(vm: &mut Vm, out: &mut Text, s: Value) -> R<()> {
    let mut scratch = [0; 8];
    let length = quoted_len(vm.bytes(s, &mut scratch));
    vm.charge_text(out, length)?;
    vm.make_room(out, length)?;
    let text = vm.bytes(s, &mut scratch);
    out.push(b'"');
    for (i, &byte) in text.iter().enumerate() {
        let (bytes, len) = quoted_byte(byte, text.get(i + 1));
        out.extend_from_slice(&bytes[..len]);
    }
    out.push(b'"');
    Ok(())
}

/// `%s`, of a string that may be long.
#[inline]
fn pad_string(vm: &mut Vm, out: &mut Text, spec: &Spec, s: Value) -> R<()> {
    let length = vm.str_len(s);
    let length = spec.precision.map_or(length, |most| most.min(length));
    let plan = PadPlan::compute(spec, 0, length, false);
    let total = length.saturating_add(plan.fill());
    vm.charge_text(out, total)?;
    vm.make_room(out, total)?;
    if plan.left_spaces > 0 {
        out.fill(plan.left_spaces, b' ');
    }
    vm.add_unpaid(out, s, 0, length)?;
    if plan.right_spaces > 0 {
        out.fill(plan.right_spaces, b' ');
    }
    Ok(())
}

#[inline]
fn pad(
    vm: &mut Vm,
    out: &mut Text,
    spec: &Spec,
    [prefix, body]: [&[u8]; 2],
    numeric: bool,
) -> R<()> {
    let plan = PadPlan::compute(spec, prefix.len(), body.len(), numeric);
    let total = prefix.len() + body.len() + plan.fill();
    vm.charge_text(out, total)?;
    vm.make_room(out, total)?;
    if plan.left_spaces > 0 {
        out.fill(plan.left_spaces, b' ');
    }
    if !prefix.is_empty() {
        out.extend_from_slice(prefix);
    }
    if plan.zeros > 0 {
        out.fill(plan.zeros, b'0');
    }
    out.extend_from_slice(body);
    if plan.right_spaces > 0 {
        out.fill(plan.right_spaces, b' ');
    }
    Ok(())
}
