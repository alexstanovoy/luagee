//! The string library: the interpreter's pattern engine and number rendering over this runtime's strings.

use luagee_core::format::{
    FormatStep, PadPlan, Spec, format_char_byte, next_format_step, quoted_byte, quoted_len,
    render_number,
};
use luagee_core::fuel;
use luagee_core::pattern::{
    CaptureBuf, CompiledPattern, PatternError, is_plain, knuth_morris_pratt, search_once,
};
use luagee_core::string::{
    self as core_str, PLAIN_STACK_LEN, RepError, ResolvedCapture, build_rep, byte_at, byte_range,
    find_plain_short, find_start, format_invalid_replacement, rep_total_len, resolve_capture,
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
    /// A string of some length may be made of another. It is paid for as it is allocated.
    #[inline]
    fn check_copy(&mut self, length: usize) -> R<()> {
        self.check_length(length)?;
        self.afford(fuel::copy_bytes(length))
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
    pub fn str_byte(&self, s: Value, i: i64) -> Value {
        match self.byte_at(s, i) {
            Some(b) => {
                self.spend(fuel::string_byte(1));
                Value::int(i64::from(b))
            }
            None => NIL,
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
            PatternError::Message(message) => self.error(message),
            PatternError::Limit(limit) => self.end(limit),
        }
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
        let (mut a, mut b) = ([0; 8], [0; 8]);
        let max_depth = self.x.limits.pattern_depth;
        let found = self.with_core_fuel(|fuel| {
            search_once(
                self.bytes(s, &mut a),
                self.bytes(p, &mut b),
                from,
                anchors,
                check,
                max_depth,
                &mut fuel.left,
                fuel.limit,
                &mut NoWork,
            )
        });
        found.map_err(|e| self.pattern_error(e))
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
        match resolve_capture(captures, i, start, end).map_err(|msg| self.error(msg))? {
            ResolvedCapture::Span(at, to) => self.slice(s, at, to),
            ResolvedCapture::Position(p) => Ok(Value::int(p as i64 + 1)),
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
        let compiled = self
            .with_core_fuel(|fuel| {
                CompiledPattern::parse_metered(
                    pattern,
                    true,
                    &mut fuel.left,
                    fuel.limit,
                    &mut NoWork,
                )
            })
            .map_err(|e| self.pattern_error(e))?;
        let max_depth = self.x.limits.pattern_depth;
        let (mut s, mut copied, mut count) = (0, 0, 0);
        while count < max {
            let found = self
                .with_core_fuel(|fuel| {
                    compiled.search(
                        source,
                        pattern,
                        s,
                        true,
                        false,
                        max_depth,
                        &mut fuel.left,
                        fuel.limit,
                        &mut NoWork,
                    )
                })
                .map_err(|e| self.pattern_error(e))?;
            let Some((start, end, captures)) = found else {
                break;
            };
            self.spend(1_u64);
            self.add(out, &source[copied..start])?;
            count += 1;
            replace(self, out, &captures, [start, end])?;
            self.burn(0)?;
            copied = end;
            if end > start {
                s = end;
            } else if start < source.len() {
                self.add(out, &source[start..=start])?;
                s = start + 1;
                copied = s;
            } else {
                break;
            }
            if anchored {
                break;
            }
        }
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
        let compiled = self
            .with_core_fuel(|fuel| {
                CompiledPattern::parse_metered(
                    self.bytes(p, &mut [0; 8]),
                    true,
                    &mut fuel.left,
                    fuel.limit,
                    &mut NoWork,
                )
            })
            .map_err(|e| self.pattern_error(e))?;
        let max_depth = self.x.limits.pattern_depth;
        let len = self.str_len(s);
        let by_len = self.str_len(by);
        self.with_text(|vm, out| {
            let (mut at, mut copied, mut count) = (0, 0, 0);
            while count < max {
                let found = vm
                    .with_core_fuel(|fuel| {
                        let (mut a, mut b) = ([0; 8], [0; 8]);
                        compiled.search(
                            vm.bytes(s, &mut a),
                            vm.bytes(p, &mut b),
                            at,
                            true,
                            false,
                            max_depth,
                            &mut fuel.left,
                            fuel.limit,
                            &mut NoWork,
                        )
                    })
                    .map_err(|e| vm.pattern_error(e))?;
                let Some((start, end, captures)) = found else {
                    break;
                };
                vm.spend(1_u64);
                vm.add_part(out, s, copied, start)?;
                count += 1;
                vm.expand_capture_buf(out, s, by, by_len, &captures, start, end)?;
                vm.burn(0)?;
                copied = end;
                if end > start {
                    at = end;
                } else if start < len {
                    vm.add_part(out, s, start, start + 1)?;
                    at = start + 1;
                    copied = at;
                } else {
                    break;
                }
                if anchored {
                    break;
                }
            }
            if count > 0 {
                vm.add_part(out, s, copied, len)?;
            }
            let result = if count == 0 { s } else { vm.finished(out)? };
            Ok((result, count))
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn expand_capture_buf(
        &mut self,
        out: &mut Text,
        s: Value,
        by: Value,
        by_len: usize,
        captures: &CaptureBuf,
        start: usize,
        end: usize,
    ) -> R<()> {
        self.pay(fuel::string_gsub_replacement(by_len))?;
        let mut at = 0;
        loop {
            let mut scratch = [0; 8];
            let rest = &self.bytes(by, &mut scratch)[at..];
            let Some(plain) = rest.iter().position(|&b| b == b'%') else {
                return self.add_unpaid(out, by, at, at + rest.len());
            };
            let next = rest.get(plain + 1).copied().unwrap_or(0);
            self.add_unpaid(out, by, at, at + plain)?;
            at = (at + plain + 2).min(by_len);
            let Some(digit) = next.checked_sub(b'0').filter(|d| *d <= 9) else {
                self.add(out, &[next])?;
                continue;
            };
            match resolve_gsub_capture(captures, digit, start, end)
                .map_err(|msg| self.error(msg))?
            {
                ResolvedCapture::Span(from, to) => self.add_part(out, s, from, to)?,
                ResolvedCapture::Position(pos) => self.add_number(out, (pos + 1) as f64)?,
            }
        }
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
        self.afford(fuel::copy_bytes(total))?;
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
            Err(_) => Err(self.arg_error(0, core_str::ERR_INVALID_VALUE)),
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

    /// Where a plain byte slice first occurs, from a byte offset.
    pub fn find_plain_bytes(&mut self, s: Value, needle: &[u8], from: usize) -> R<Option<usize>> {
        let length = needle.len();
        if length > PLAIN_STACK_LEN {
            self.admit(length.saturating_mul(size_of::<usize>()))?;
        }
        let len = self.str_len(s);
        let Some(rem) = len.checked_sub(from) else {
            return Ok(None);
        };
        self.pay(fuel::string_plain_find(rem, length))?;
        let mut scratch = [0; 8];
        let source = &self.bytes(s, &mut scratch)[from..];
        let at = if length == 0 {
            Some(0)
        } else if length == 1 {
            luagee_core::pattern::find_byte(source, needle[0])
        } else if length <= PLAIN_STACK_LEN {
            find_plain_short(source, needle)
        } else if length > source.len() {
            None
        } else {
            knuth_morris_pratt(source, needle, &mut vec![0; length])
        };
        Ok(at.map(|at| from + at))
    }

    /// Where a plain string first occurs, from a byte offset.
    pub fn find_plain(&mut self, s: Value, needle: Value, from: usize) -> R<Option<usize>> {
        let length = self.str_len(needle);
        if length > PLAIN_STACK_LEN {
            self.admit(length.saturating_mul(size_of::<usize>()))?;
        }
        let len = self.str_len(s);
        let Some(rem) = len.checked_sub(from) else {
            return Ok(None);
        };
        self.pay(fuel::string_plain_find(rem, length))?;
        let (mut a, mut b) = ([0; 8], [0; 8]);
        let (source, needle) = (&self.bytes(s, &mut a)[from..], self.bytes(needle, &mut b));
        let at = if length == 0 {
            Some(0)
        } else if length == 1 {
            luagee_core::pattern::find_byte(source, needle[0])
        } else if length <= PLAIN_STACK_LEN {
            find_plain_short(source, needle)
        } else if length > source.len() {
            None
        } else {
            knuth_morris_pratt(source, needle, &mut vec![0; length])
        };
        Ok(at.map(|at| from + at))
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

fn gsub(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let (s, p) = (vm.check_str(a, 0)?, vm.check_str(a, 1)?);
    let by = vm.arg(a, 2);
    if !(by.is_str() || by.is_num() || by.is_table() || by.is_func()) {
        return Err(vm.arg_error(2, core_str::ERR_GSUB_REPLACEMENT_TYPE));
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

fn format(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let text = vm.built(|vm, out| format_into(vm, a, 0, out))?;
    vm.ret(a, &[text])
}

/// Formats as `string.format` whose template is argument `at`.
pub(super) fn format_into(vm: &mut Vm, a: Args, at: usize, out: &mut Text) -> R<()> {
    // It stays among the arguments, whatever the objects shown do meanwhile.
    let template = vm.check_str(a, at)?;
    vm.pay(fuel::string_format_template(vm.str_len(template)))?;
    let (mut argument, mut from) = (at + 1, 0);
    loop {
        let mut scratch = [0; 8];
        let (consumed, step) = {
            let slice = &vm.bytes(template, &mut scratch)[from..];
            let mut rest = slice;
            match next_format_step(&mut rest) {
                Ok(None) => return Ok(()),
                Ok(Some(FormatStep::Literal(lit))) => {
                    let consumed = slice.len() - rest.len();
                    let took = out.takes(lit);
                    (consumed, if took { None } else { Some(None) })
                }
                Ok(Some(FormatStep::Percent)) => (
                    slice.len() - rest.len(),
                    Some(Some((Spec::default(), b'%'))),
                ),
                Ok(Some(FormatStep::Item { spec, conversion })) => {
                    (slice.len() - rest.len(), Some(Some((spec, conversion))))
                }
                Err(msg) => return Err(vm.error(msg)),
            }
        };
        match step {
            None => from += consumed,
            Some(None) => {
                vm.add_unpaid(out, template, from, from + consumed)?;
                from += consumed;
            }
            Some(Some((_, b'%'))) => {
                from += consumed;
                vm.add(out, b"%")?;
            }
            Some(Some((spec, conversion))) => {
                from += consumed;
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
            vm.spend(fuel::string_format_string());
            let shown = vm.tostring(value)?;
            let shown = vm.tostring_raw(shown);
            return pad_string(vm, out, spec, shown);
        }
        b'p' => {
            vm.spend(fuel::string_format_pointer());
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
    let mut scratch = [0; 8];
    let length = quoted_len(vm.bytes(s, &mut scratch));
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
fn pad_string(vm: &mut Vm, out: &mut Text, spec: &Spec, s: Value) -> R<()> {
    let length = vm.str_len(s);
    let length = spec.precision.map_or(length, |most| most.min(length));
    let plan = PadPlan::compute(spec, 0, length, false);
    let total = length.saturating_add(plan.fill());
    vm.spend(fuel::copy_bytes(total));
    vm.make_room(out, total)?;
    out.fill(plan.left_spaces, b' ');
    vm.add_unpaid(out, s, 0, length)?;
    out.fill(plan.right_spaces, b' ');
    Ok(())
}

fn pad(
    vm: &mut Vm,
    out: &mut Text,
    spec: &Spec,
    [prefix, body]: [&[u8]; 2],
    numeric: bool,
) -> R<()> {
    let plan = PadPlan::compute(spec, prefix.len(), body.len(), numeric);
    vm.make_room(out, prefix.len() + body.len() + plan.fill())?;
    out.fill(plan.left_spaces, b' ');
    out.extend_from_slice(prefix);
    out.fill(plan.zeros, b'0');
    out.extend_from_slice(body);
    out.fill(plan.right_spaces, b' ');
    Ok(())
}
