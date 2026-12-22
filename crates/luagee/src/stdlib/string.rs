//! The string library, with LuaJIT's extensions (`rep`'s separator, 64-bit `%d` and `%x`), every copy paid in fuel
//! and bounded by the longest string a script may build. No `string.dump`.

use super::base::MAX_RESULTS;
use super::pattern::{Capture, CaptureBuf, FirstItem, Matcher, is_plain};
use crate::heap::{FastBuiltin, Function, ResumableBuiltin};
use crate::number;
use crate::value::{LocalHandle, SlotVal};
use crate::vm::{Args, LuaError, Vm, VmBuf};

pub(super) fn open(vm: &mut Vm) -> Result<LocalHandle, LuaError> {
    let string = vm.library_with_fast(
        "string",
        &[
            ("char", char),
            ("find", find),
            ("format", format),
            ("gmatch", gmatch),
            ("lower", lower),
            ("match", match_),
            ("rep", rep),
            ("reverse", reverse),
            ("sub", sub),
            ("upper", upper),
        ],
        &[
            ("byte", FastBuiltin::StringByte, byte),
            ("len", FastBuiltin::StringLen, len),
        ],
        &[("gsub", ResumableBuiltin::StringGsub)],
    )?;
    let meta = vm.allocate_table(0, 1)?;
    vm.raw_set_checked(
        meta,
        SlotVal::String(vm.names.index),
        SlotVal::Table(string),
    )?;
    vm.string_meta = Some(meta);
    super::buffer::register_preload(vm)?;
    Ok(string)
}

/// Lua 5.1's relative string positions: negative counts from the end.
fn position(i: i64, length: usize) -> i64 {
    if i < 0 {
        (length as i64 + i + 1).max(0)
    } else {
        i
    }
}

/// LuaJIT's 32-bit signed string index argument (`lj_lib_checkint`), using `i32::MIN` for out-of-range/non-finite
/// values deterministically across all platforms.
fn check_index(vm: &mut Vm, args: Args, i: usize) -> Result<i64, LuaError> {
    Ok(i64::from(number::to_int32_indefinite(
        vm.check_number(args, i)?,
    )))
}

fn opt_index(vm: &mut Vm, args: Args, i: usize, default: i64) -> Result<i64, LuaError> {
    match vm.arg_slot(args, i) {
        SlotVal::Nil => Ok(default),
        _ => check_index(vm, args, i),
    }
}

/// Charges the fuel for copying `length` bytes and checks the result's length.
fn charge_copy(vm: &mut Vm, length: usize) -> Result<(), LuaError> {
    if length > vm.limits.string_length {
        return Err(vm.string_overflow());
    }
    vm.charge_fuel(length as u64 / 16)
}

fn len(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    // LuaJIT's fast path sees a missing argument as nil.
    if args.count == 0 {
        return Err(vm.arg_error(args, 0, "string expected, got nil"));
    }
    let s = vm.check_string_local(args, 0)?;
    let length = vm.heap.string(s).len();
    vm.results_slots(&[SlotVal::Number(length as f64)])
}

fn sub(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let s_id = vm.check_string_local(args, 0)?;
    let len = vm.heap.string(s_id).len();
    let start = position(check_index(vm, args, 1)?, len).max(1);
    let end = position(opt_index(vm, args, 2, -1)?, len).min(len as i64);
    if start > end {
        return vm.push_string(b"");
    }
    let slice_len = (end - start + 1) as usize;
    charge_copy(vm, slice_len)?;
    if start == 1 && end as usize == len {
        let value = checked_string_identity(vm, s_id)?;
        return vm.results_slots(&[value]);
    }
    let s = vm.heap.string_arc(s_id);
    vm.push_string(&s[start as usize - 1..end as usize])
}

fn checked_string_identity(vm: &mut Vm, string: LocalHandle) -> Result<SlotVal, LuaError> {
    if vm.heap.string(string).len() > vm.limits.string_length {
        return Err(vm.string_overflow());
    }
    Ok(SlotVal::String(string))
}

fn map_case(
    vm: &mut Vm,
    args: Args,
    needs_change: fn(&u8) -> bool,
    map_byte: fn(&u8) -> u8,
) -> Result<usize, LuaError> {
    let s = vm.check_string_local(args, 0)?;
    let len = vm.heap.string(s).len();
    charge_copy(vm, len)?;
    if !vm.heap.string(s).iter().any(needs_change) {
        let value = checked_string_identity(vm, s)?;
        return vm.results_slots(&[value]);
    }
    if len <= 128 {
        let mut buf = [0u8; 128];
        for (dst, src) in buf[..len].iter_mut().zip(vm.heap.string(s)) {
            *dst = map_byte(src);
        }
        return vm.push_string(&buf[..len]);
    }
    vm.with_transient(len, |vm| {
        let out: Vec<u8> = vm.heap.string(s).iter().map(map_byte).collect();
        vm.push_string(&out)
    })
}

fn upper(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    map_case(vm, args, u8::is_ascii_lowercase, u8::to_ascii_uppercase)
}

fn lower(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    map_case(vm, args, u8::is_ascii_uppercase, u8::to_ascii_lowercase)
}

fn reverse(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let s = vm.check_string_local(args, 0)?;
    let len = vm.heap.string(s).len();
    charge_copy(vm, len)?;
    if len <= 1 {
        let value = checked_string_identity(vm, s)?;
        return vm.results_slots(&[value]);
    }
    if len <= 128 {
        let mut buf = [0u8; 128];
        for (dst, &src) in buf[..len].iter_mut().zip(vm.heap.string(s).iter().rev()) {
            *dst = src;
        }
        return vm.push_string(&buf[..len]);
    }
    vm.with_transient(len, |vm| {
        let mut reversed = vm.heap.string(s).to_vec();
        reversed.reverse();
        vm.push_string(&reversed)
    })
}

fn rep(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let s = vm.check_string_arc(args, 0)?;
    let count = vm.check_integer(args, 1)?;
    // Shared, not copied: a count below 2 never uses the separator.
    let separator = vm.opt_string_arc(args, 2)?;
    let separator = separator.as_deref().unwrap_or(b"");
    if count <= 0 || (s.is_empty() && separator.is_empty()) {
        return vm.push_string(b"");
    }
    let total =
        (s.len() as u128 + separator.len() as u128) * count as u128 - separator.len() as u128;
    if total > vm.limits.string_length as u128 {
        return Err(vm.string_overflow());
    }
    let total = usize::try_from(total)
        .ok()
        .filter(|&n| n <= isize::MAX as usize)
        .ok_or(LuaError::Limit(crate::Limit::Memory))?;
    vm.with_transient(total, |vm| {
        charge_copy(vm, total)?;
        crate::work::visit(crate::work::Work::Bytes, total);
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(&s);
        if count > 1 {
            out.extend_from_slice(separator);
        }
        // The prefix is a whole repetition until the last (possibly partial) copy.
        while out.len() < total {
            let length = out.len().min(total - out.len());
            out.extend_from_within(..length);
        }
        vm.push_string(&out)
    })
}

fn byte(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let s = vm.check_string_local(args, 0)?;
    let len = vm.heap.string(s).len();
    let first = position(opt_index(vm, args, 1, 1)?, len);
    let end = match vm.arg_slot(args, 2) {
        SlotVal::Nil => first,
        _ => position(check_index(vm, args, 2)?, len),
    }
    .min(len as i64);
    let start = first.max(1);
    if start > end {
        return Ok(0);
    }
    let count = (end - start + 1) as usize;
    if count >= MAX_RESULTS {
        return Err(vm.error("string slice too long"));
    }
    vm.charge_fuel(count as u64)?;
    let start_idx = start as usize - 1;
    let end_idx = end as usize;
    for i in start_idx..end_idx {
        let b = vm.heap.string(s)[i];
        vm.push(SlotVal::Number(f64::from(b)))?;
    }
    Ok(count)
}

fn char(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    vm.charge_fuel(args.count as u64 / 4)?;
    if args.count > vm.limits.string_length {
        return Err(vm.string_overflow());
    }
    vm.with_transient(args.count, |vm| {
        let mut out = Vec::with_capacity(args.count);
        for i in 0..args.count {
            let c = vm.check_integer(args, i)?;
            let Ok(c) = u8::try_from(c) else {
                return Err(vm.arg_error(args, i, "invalid value"));
            };
            out.push(c);
        }
        vm.charge_fuel(out.len() as u64 / 16)?;
        vm.push_string(&out)
    })
}

/// Where `needle` first occurs in `haystack`: Knuth-Morris-Pratt, linear in both, whatever the bytes,
/// charging its failure table (8 logical bytes per needle byte) against the VM memory ceiling first.
fn search(vm: &mut Vm, haystack: &[u8], needle: &[u8]) -> Result<Option<usize>, LuaError> {
    if needle.is_empty() {
        return Ok(Some(0));
    }
    if needle.len() > haystack.len() {
        return Ok(None);
    }
    if needle.len() == 1 {
        let b = needle[0];
        return Ok(haystack.iter().position(|&c| c == b));
    }
    let mut stack_failure = [0usize; 32];
    let mut heap_failure;
    let _guard;
    let failure: &mut [usize] = if needle.len() <= stack_failure.len() {
        &mut stack_failure[..needle.len()]
    } else {
        let scratch = needle
            .len()
            .checked_mul(8)
            .ok_or(LuaError::Limit(crate::Limit::Memory))?;
        _guard = vm.heap.reserve_transient(scratch)?;
        heap_failure = vec![0usize; needle.len()];
        &mut heap_failure
    };
    Ok(knuth_morris_pratt(haystack, needle, failure))
}

/// [`search`]'s scan: `failure` has the needle's length and starts zeroed.
pub fn knuth_morris_pratt(haystack: &[u8], needle: &[u8], failure: &mut [usize]) -> Option<usize> {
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

// --- patterns ------------------------------------------------------------------------------------------------

/// Interns a slice of an existing heap string without cloning its `Arc` when short.
fn slice_string_slot(
    vm: &mut Vm,
    source_id: LocalHandle,
    start: usize,
    len: usize,
) -> Result<SlotVal, LuaError> {
    if len == 0 {
        return vm.new_string_slot(b"");
    }
    if len <= 64 {
        let mut buf = [0u8; 64];
        buf[..len].copy_from_slice(&vm.heap.string(source_id)[start..start + len]);
        return vm.new_string_slot(&buf[..len]);
    }
    let arc = vm.heap.string_arc(source_id);
    vm.new_string_slot(&arc[start..start + len])
}

/// The value of capture `i` (or the whole match when the pattern has none).
pub(crate) fn capture_value(
    vm: &mut Vm,
    source: &[u8],
    captures: &CaptureBuf,
    i: usize,
    start: usize,
    end: usize,
) -> Result<SlotVal, LuaError> {
    match captures.get(i) {
        None if i == 0 => vm.new_string_slot(&source[start..end]),
        None => Err(vm.error("invalid capture index")),
        Some(Capture::Span(s, l)) => vm.new_string_slot(&source[s..s + l]),
        Some(Capture::Position(p)) => Ok(SlotVal::Number((p + 1) as f64)),
        Some(Capture::Unfinished(_)) => Err(vm.error("unfinished capture")),
    }
}

fn push_captures_from_id(
    vm: &mut Vm,
    source_id: LocalHandle,
    captures: &CaptureBuf,
    start: usize,
    end: usize,
    whole: bool,
) -> Result<usize, LuaError> {
    let count = if captures.is_empty() && whole {
        1
    } else {
        captures.len()
    };
    for i in 0..count {
        let value = match captures.get(i) {
            None if i == 0 => slice_string_slot(vm, source_id, start, end - start)?,
            None => return Err(vm.error("invalid capture index")),
            Some(Capture::Span(s, l)) => slice_string_slot(vm, source_id, s, l)?,
            Some(Capture::Position(p)) => SlotVal::Number((p + 1) as f64),
            Some(Capture::Unfinished(_)) => return Err(vm.error("unfinished capture")),
        };
        vm.push(value)?;
    }
    Ok(count)
}

pub(crate) fn matcher<'a>(vm: &Vm, source: &'a [u8], pattern: &'a [u8]) -> Matcher<'a> {
    Matcher::new(
        source,
        pattern,
        vm.limits.pattern_depth,
        vm.heap.fuel.left,
        vm.heap.fuel.limit,
    )
}

/// Where a pattern first matches from `init`: its start and end.
pub fn run_find(
    m: &mut Matcher<'_>,
    init: usize,
    anchored: bool,
    check_captures: bool,
) -> Result<Option<(usize, usize)>, super::pattern::PatternError> {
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
    let Some((start, end)) = outcome else {
        return Ok(None);
    };
    if check_captures {
        m.check_captures()?;
    }
    Ok(Some((start, end)))
}

fn find_with_ids(
    vm: &mut Vm,
    source_id: LocalHandle,
    pattern_id: LocalHandle,
    init: usize,
    anchored: bool,
    check_captures: bool,
) -> Result<Option<(usize, usize, CaptureBuf)>, LuaError> {
    let (outcome, fuel_left, captures) = {
        let mut m = matcher(vm, vm.heap.string(source_id), vm.heap.string(pattern_id));
        let outcome = run_find(&mut m, init, anchored, check_captures);
        let fuel_left = m.fuel;
        let captures = matches!(outcome, Ok(Some(_))).then(|| m.take_captures());
        (outcome, fuel_left, captures)
    };
    vm.heap.fuel.left = fuel_left;
    let Some((start, end)) = outcome.map_err(|e| e.into_lua(vm))? else {
        return Ok(None);
    };
    Ok(Some((start, end, captures.expect("captures on match"))))
}

fn find_aux(vm: &mut Vm, args: Args, find: bool) -> Result<usize, LuaError> {
    let source_id = vm.check_string_local(args, 0)?;
    let pattern_id = vm.check_string_local(args, 1)?;
    let source_len = vm.heap.string(source_id).len();
    // LuaJIT starts past the end at the end: `("ab"):find("", 10)` finds the empty string at 3.
    let init = (position(opt_index(vm, args, 2, 1)?, source_len).max(1) - 1).min(source_len as i64)
        as usize;
    let plain = vm.arg_slot(args, 3).is_truthy();
    let pat_len = vm.heap.string(pattern_id).len();
    if find && !plain {
        // Whether the pattern is plain is a scan of it: paid first.
        vm.charge_fuel(pat_len as u64 / 16)?;
    }
    if find && (plain || is_plain(vm.heap.string(pattern_id))) {
        vm.charge_fuel((source_len.saturating_sub(init) + pat_len) as u64 / 16)?;
        let found = if pat_len == 0 {
            Some(0)
        } else if pat_len > source_len.saturating_sub(init) {
            None
        } else if pat_len == 1 {
            let b = vm.heap.string(pattern_id)[0];
            vm.heap.string(source_id)[init..]
                .iter()
                .position(|&c| c == b)
        } else {
            let source = vm.heap.string_arc(source_id);
            let pattern = vm.heap.string_arc(pattern_id);
            search(vm, &source[init..], &pattern)?
        };
        return match found {
            Some(at) => vm.results_slots(&[
                SlotVal::Number((init + at + 1) as f64),
                SlotVal::Number((init + at + pat_len) as f64),
            ]),
            None => vm.results_slots(&[SlotVal::Nil]),
        };
    }
    let anchored = vm.heap.string(pattern_id).first() == Some(&b'^');
    let Some((start, end, captures)) =
        find_with_ids(vm, source_id, pattern_id, init, anchored, true)?
    else {
        return vm.results_slots(&[SlotVal::Nil]);
    };
    if find {
        vm.push(SlotVal::Number((start + 1) as f64))?;
        vm.push(SlotVal::Number(end as f64))?;
        Ok(2 + push_captures_from_id(vm, source_id, &captures, start, end, false)?)
    } else {
        push_captures_from_id(vm, source_id, &captures, start, end, true)
    }
}

fn find(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    find_aux(vm, args, true)
}

fn match_(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    find_aux(vm, args, false)
}

fn gmatch_step(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let SlotVal::String(source_id) = vm.native_upvalue(args, 0) else {
        unreachable!("gmatch keeps its string")
    };
    let SlotVal::String(pattern_id) = vm.native_upvalue(args, 1) else {
        unreachable!("gmatch keeps its pattern")
    };
    let SlotVal::Number(at) = vm.native_upvalue(args, 2) else {
        unreachable!("gmatch keeps its position")
    };
    let Some((start, end, captures)) =
        find_with_ids(vm, source_id, pattern_id, at as usize, false, false)?
    else {
        let end_pos = (vm.heap.string(source_id).len() + 1) as f64;
        set_upvalue(vm, args, 2, SlotVal::Number(end_pos));
        return Ok(0);
    };
    let next = if end == start { end + 1 } else { end };
    set_upvalue(vm, args, 2, SlotVal::Number(next as f64));
    push_captures_from_id(vm, source_id, &captures, start, end, true)
}

fn set_upvalue(vm: &mut Vm, args: Args, i: usize, value: SlotVal) {
    if let SlotVal::Function(f) = vm.stack[args.base - 1] {
        if let Function::Native { upvalues, .. } = vm.heap.functions.get_mut(f) {
            upvalues[i] = value;
            vm.heap.barrier(value);
        }
    }
}

fn gmatch(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let source = vm.check_string_local(args, 0)?;
    let pattern = vm.check_string_local(args, 1)?;
    let step = vm.native(
        "gmatch_aux",
        gmatch_step,
        vec![
            SlotVal::String(source),
            SlotVal::String(pattern),
            SlotVal::Number(0.0),
        ],
    )?;
    vm.results_slots(&[step])
}

/// Synchronous fast path for `string.gsub` when `replacement` is a string or a plain table (no metatable),
/// so no Lua callback or metamethod can ever execute.
pub(crate) fn gsub_sync(
    vm: &mut Vm,
    source_id: LocalHandle,
    source: &[u8],
    pattern: &[u8],
    replacement: SlotVal,
    max: i64,
    anchored: bool,
) -> Result<(SlotVal, i64), LuaError> {
    if max <= 0 {
        return Ok((checked_string_identity(vm, source_id)?, 0));
    }
    let p = usize::from(anchored);
    let repl_str = match replacement {
        SlotVal::String(r) => Some(vm.heap.string_arc(r)),
        _ => None,
    };
    let mut has_pct = None;
    let mut vm = vm.root_guard();
    vm.push_root(replacement)?;
    vm.with_buf(|vm, out| {
        let mut m = matcher(vm, source, pattern);
        let first = if anchored {
            FirstItem::None
        } else {
            let res = m.prepare_unanchored();
            vm.heap.fuel.left = m.fuel;
            res.map_err(|e| e.into_lua(vm))?
        };
        let mut s = 0usize;
        let mut last_copied = 0usize;
        let mut count = 0i64;
        while count < max {
            let end = match first {
                FirstItem::ExactSingle(pred) => {
                    m.clear_captures();
                    m.fuel = vm.heap.fuel.left;
                    let hit = m.skip_to(s, pred);
                    vm.heap.fuel.left = m.fuel;
                    let Some(hit) = hit.map_err(|e| e.into_lua(vm))? else {
                        break;
                    };
                    s = hit;
                    Some(hit + 1)
                }
                FirstItem::Prefix(pred) => {
                    m.fuel = vm.heap.fuel.left;
                    let hit = m.skip_to(s, pred);
                    vm.heap.fuel.left = m.fuel;
                    let Some(hit) = hit.map_err(|e| e.into_lua(vm))? else {
                        break;
                    };
                    s = hit;
                    m.fuel = vm.heap.fuel.left;
                    let outcome = m.run(s, 0);
                    vm.heap.fuel.left = m.fuel;
                    outcome.map_err(|e| e.into_lua(vm))?
                }
                FirstItem::None => {
                    m.fuel = vm.heap.fuel.left;
                    let outcome = m.run(s, p);
                    vm.heap.fuel.left = m.fuel;
                    outcome.map_err(|e| e.into_lua(vm))?
                }
            };
            if let Some(end) = end {
                if s > last_copied {
                    out.extend(vm, &source[last_copied..s])?;
                }
                count += 1;
                add_value_sync(
                    vm,
                    out,
                    source,
                    m.captures(),
                    s,
                    end,
                    replacement,
                    repl_str.as_deref().map(|bytes| (bytes, &mut has_pct)),
                )?;
                if end > s {
                    s = end;
                    last_copied = end;
                } else if s < source.len() {
                    out.push(vm, source[s])?;
                    s += 1;
                    last_copied = s;
                } else {
                    last_copied = source.len();
                    break;
                }
            } else if s < source.len() {
                s += 1;
            } else {
                break;
            }
            vm.charge_fuel(1)?;
            if anchored {
                break;
            }
        }
        if count == 0 {
            return Ok((checked_string_identity(vm, source_id)?, 0));
        }
        if last_copied < source.len() {
            out.extend(vm, &source[last_copied..])?;
        }
        let result = vm.new_string_slot(out.as_slice())?;
        Ok((result, count))
    })
}

fn push_capture_to_buf(
    vm: &mut Vm,
    out: &mut VmBuf,
    source: &[u8],
    captures: &CaptureBuf,
    index: usize,
    start: usize,
    end: usize,
) -> Result<(), LuaError> {
    if index == 0 {
        return out.extend(vm, &source[start..end]);
    }
    let i = index - 1;
    match captures.get(i) {
        None if i == 0 => out.extend(vm, &source[start..end]),
        None => Err(vm.error("invalid capture index")),
        Some(Capture::Span(s, l)) => out.extend(vm, &source[s..s + l]),
        Some(Capture::Position(p)) => out.extend_number(vm, (p + 1) as f64),
        Some(Capture::Unfinished(_)) => Err(vm.error("unfinished capture")),
    }
}

#[allow(clippy::too_many_arguments)]
fn add_value_sync(
    vm: &mut Vm,
    out: &mut VmBuf,
    source: &[u8],
    captures: &CaptureBuf,
    start: usize,
    end: usize,
    replacement: SlotVal,
    repl_str: Option<(&[u8], &mut Option<bool>)>,
) -> Result<(), LuaError> {
    if let Some((r, has_pct)) = repl_str {
        vm.charge_fuel(r.len() as u64 / 4)?;
        if !*has_pct.get_or_insert_with(|| r.contains(&b'%')) {
            return out.extend(vm, r);
        }
        let mut i = 0usize;
        while let Some(rel) = r[i..].iter().position(|&b| b == b'%') {
            if rel > 0 {
                out.extend(vm, &r[i..i + rel])?;
            }
            i += rel + 1;
            // A `%` that ends the replacement stands for the NUL that ends C's string, as in LuaJIT.
            let d = if i < r.len() {
                let b = r[i];
                i += 1;
                b
            } else {
                0
            };
            if d.is_ascii_digit() {
                push_capture_to_buf(vm, out, source, captures, usize::from(d - b'0'), start, end)?;
            } else {
                out.push(vm, d)?;
            }
        }
        if i < r.len() {
            out.extend(vm, &r[i..])?;
        }
        return Ok(());
    }
    let value = match replacement {
        SlotVal::Table(t) => {
            let key = capture_value(vm, source, captures, 0, start, end)?;
            vm.index(SlotVal::Table(t), key)?
        }
        _ => unreachable!("gsub_sync handles only string and metatable-free table replacements"),
    };
    match value {
        SlotVal::Nil | SlotVal::Boolean(false) => out.extend(vm, &source[start..end])?,
        SlotVal::String(_) | SlotVal::Number(_) => {
            out.extend_value(vm, value)?;
        }
        other => {
            return Err(vm.error(format!(
                "invalid replacement value (a {})",
                other.type_name()
            )));
        }
    }
    Ok(())
}

// --- format --------------------------------------------------------------------------------------------------

/// One `%` item's flags, width and precision.
#[derive(Default)]
pub struct Spec {
    pub left: bool,
    plus: bool,
    space: bool,
    alternate: bool,
    pub zero: bool,
    pub width: usize,
    pub precision: Option<usize>,
}

/// A number's text before padding: a sign or radix prefix (zeros go after it) and the digits.
pub struct Rendered {
    prefix: [u8; 3],
    prefix_len: usize,
    pub body: String,
    /// Whether the `0` flag pads with zeros.
    pub numeric: bool,
}

impl Rendered {
    fn new(prefix: &[u8], body: String, numeric: bool) -> Self {
        let mut stored = [0u8; 3];
        stored[..prefix.len()].copy_from_slice(prefix);
        Self {
            prefix: stored,
            prefix_len: prefix.len(),
            body,
            numeric,
        }
    }

    pub fn prefix(&self) -> &[u8] {
        &self.prefix[..self.prefix_len]
    }
}

fn format(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    vm.with_buf(|vm, out| {
        format_into(vm, args, 0, out)?;
        vm.push_string(out.as_slice())
    })
}

/// Formats `args[fmt_arg]` with subsequent arguments directly into `out` (shared by `string.format` and `buf:putf`).
pub(super) fn format_into(
    vm: &mut Vm,
    args: Args,
    fmt_arg: usize,
    out: &mut VmBuf,
) -> Result<(), LuaError> {
    let template = vm.check_string_arc(args, fmt_arg)?;
    vm.charge_fuel(template.len() as u64 / 16)?;
    let mut argument = fmt_arg + 1;
    let mut rest = &template[..];
    while let Some(at) = rest.iter().position(|&c| c == b'%') {
        let (literal, item) = rest.split_at(at);
        out.extend(vm, literal)?;
        if item.get(1) == Some(&b'%') {
            out.push(vm, b'%')?;
            rest = &item[2..];
            continue;
        }
        let (spec, tail) = parse_spec(&item[1..]);
        let Some((&conversion, after)) = tail.split_first() else {
            return Err(invalid_format(vm, item));
        };
        if !b"diuoxXceEfFgGaAqsp".contains(&conversion) {
            return Err(invalid_format(vm, &item[..item.len() - after.len()]));
        }
        if argument >= args.count {
            return Err(vm.arg_error(args, argument, "value expected"));
        }
        format_item(vm, args, out, argument, conversion, &spec)?;
        argument += 1;
        rest = after;
    }
    out.extend(vm, rest)
}

fn invalid_format(vm: &mut Vm, item: &[u8]) -> LuaError {
    let shown = crate::shown(item);
    vm.error(format!("invalid option '{shown}' to 'format'"))
}

pub fn parse_spec(mut text: &[u8]) -> (Spec, &[u8]) {
    let mut spec = Spec::default();
    while let Some((&flag, tail)) = text.split_first() {
        match flag {
            b'-' => spec.left = true,
            b'+' => spec.plus = true,
            b' ' => spec.space = true,
            b'#' => spec.alternate = true,
            b'0' => spec.zero = true,
            _ => break,
        }
        text = tail;
    }
    (spec.width, text) = format_digits(text);
    if let Some(tail) = text.strip_prefix(b".") {
        let (precision, tail) = format_digits(tail);
        spec.precision = Some(precision);
        text = tail;
    }
    (spec, text)
}

fn format_digits(mut text: &[u8]) -> (usize, &[u8]) {
    let mut number = 0;
    for _ in 0..2 {
        let Some((&digit @ b'0'..=b'9', tail)) = text.split_first() else {
            break;
        };
        number = 10 * number + usize::from(digit - b'0');
        text = tail;
    }
    (number, text)
}

fn format_item(
    vm: &mut Vm,
    args: Args,
    out: &mut VmBuf,
    argument: usize,
    conversion: u8,
    spec: &Spec,
) -> Result<(), LuaError> {
    let value = vm.arg_slot(args, argument);
    match conversion {
        b'q' => return quote(vm, value, out),
        b's' => return format_string(vm, out, value, spec),
        b'p' => {
            vm.charge_fuel(4)?;
            return out.extend(vm, value.pointer_identity().as_bytes());
        }
        _ => {}
    }
    let n = vm.check_number(args, argument)?;
    let decimals = spec.precision.unwrap_or(6);
    let rendering = spec.width.max(spec.precision.unwrap_or(0)) as u64 / 8;
    let conversion_fuel = match conversion.to_ascii_lowercase() {
        b'f' if n.is_finite() => 5 + number::fixed_format_fuel(n, decimals),
        b'e' if n.is_finite() => 8 + number::decimal_format_fuel(n, decimals),
        b'g' if n.is_finite() => 10 + number::decimal_format_fuel(n, decimals),
        b'a' => 7,
        _ => 4,
    };
    // The rendered text may be short even when correctly rounding the value is expensive.
    vm.charge_fuel(conversion_fuel + rendering)?;
    crate::work::visit(
        crate::work::Work::Steps,
        (conversion_fuel + rendering) as usize,
    );
    if conversion == b'c' {
        let byte = [number::to_int32_indefinite(n) as u8];
        return write_padded(vm, out, spec, b"", &byte, false);
    }
    let text = render_number(n, conversion, spec);
    write_padded(
        vm,
        out,
        spec,
        text.prefix(),
        text.body.as_bytes(),
        text.numeric,
    )
}

/// The text of a number under one of the conversions `diuoxXaAeEfFgG`.
pub fn render_number(n: f64, conversion: u8, spec: &Spec) -> Rendered {
    match conversion {
        b'd' | b'i' => format_integer(number::to_int64(n), spec),
        b'u' | b'o' | b'x' | b'X' => format_unsigned(number::to_uint64(n), conversion, spec),
        b'a' | b'A' => format_hex_float(n, conversion == b'A', spec),
        _ => format_float(n, conversion, spec),
    }
}

fn format_string(
    vm: &mut Vm,
    out: &mut VmBuf,
    value: SlotVal,
    spec: &Spec,
) -> Result<(), LuaError> {
    vm.charge_fuel(1)?;
    let SlotVal::String(s) = format_value(vm, value)? else {
        unreachable!("default rendering returns a string");
    };
    let piece = vm.heap.string_arc(s);
    let kept = spec.precision.map_or(piece.len(), |p| p.min(piece.len()));
    write_padded(vm, out, spec, b"", &piece[..kept], false)
}

/// LuaJIT formats strings directly; other values get one `__tostring` call then default rendering.
fn format_value(vm: &mut Vm, value: SlotVal) -> Result<SlotVal, LuaError> {
    let shown = vm.display_value(value)?;
    vm.display_raw_value(shown)
}

/// Writes `prefix` + `body` padded to `spec.width` into `out` with a single length/memory/fuel check.
fn write_padded(
    vm: &mut Vm,
    out: &mut VmBuf,
    spec: &Spec,
    prefix: &[u8],
    body: &[u8],
    numeric: bool,
) -> Result<(), LuaError> {
    let fill = spec.width.saturating_sub(prefix.len() + body.len());
    let spaces = [b' '; 99];
    let zeros = [b'0'; 99];
    let parts: [&[u8]; 3] = if spec.left {
        [prefix, body, &spaces[..fill]]
    } else if spec.zero && numeric {
        [prefix, &zeros[..fill], body]
    } else {
        [&spaces[..fill], prefix, body]
    };
    out.extend_parts(vm, &parts)
}

fn sign_of(negative: bool, spec: &Spec) -> &'static str {
    if negative {
        "-"
    } else if spec.plus {
        "+"
    } else if spec.space {
        " "
    } else {
        ""
    }
}

fn apply_int_precision(digits: &mut String, zero: bool, spec: &Spec) {
    if let Some(precision) = spec.precision {
        if precision == 0 && zero {
            digits.clear();
        }
        let padding = precision.saturating_sub(digits.len());
        if padding != 0 {
            *digits = "0".repeat(padding) + digits;
        }
    }
}

fn format_integer(n: i64, spec: &Spec) -> Rendered {
    let mut digits = n.unsigned_abs().to_string();
    apply_int_precision(&mut digits, n == 0, spec);
    let sign = sign_of(n < 0, spec).as_bytes();
    Rendered::new(sign, digits, spec.precision.is_none())
}

fn format_unsigned(n: u64, conversion: u8, spec: &Spec) -> Rendered {
    let mut digits = match conversion {
        b'u' => n.to_string(),
        b'o' => format!("{n:o}"),
        b'x' => format!("{n:x}"),
        _ => format!("{n:X}"),
    };
    apply_int_precision(&mut digits, n == 0, spec);
    let prefix: &[u8] = match conversion {
        b'o' if spec.alternate && !digits.starts_with('0') => b"0",
        b'x' if spec.alternate && n != 0 => b"0x",
        b'X' if spec.alternate && n != 0 => b"0X",
        _ => b"",
    };
    Rendered::new(prefix, digits, spec.precision.is_none())
}

/// C's `%e`, `%f` and `%g` on a double: Rust's correctly rounded digits, laid out as C does.
fn format_float(n: f64, conversion: u8, spec: &Spec) -> Rendered {
    let upper = conversion.is_ascii_uppercase();
    let sign = if n.is_nan() {
        if spec.space { " " } else { "" }
    } else {
        sign_of(n.is_sign_negative(), spec)
    };
    if !n.is_finite() {
        let text = match (n.is_nan(), upper) {
            (true, true) => "NAN",
            (true, false) => "nan",
            (false, true) => "INF",
            (false, false) => "inf",
        };
        return Rendered::new(sign.as_bytes(), text.to_owned(), false);
    }
    let precision = spec.precision.unwrap_or(6);
    let mut body = number::format_float_body(
        n.abs(),
        conversion.to_ascii_lowercase(),
        precision,
        spec.alternate,
    );
    if upper {
        body.make_ascii_uppercase();
    }
    Rendered::new(sign.as_bytes(), body, true)
}

/// `%a`, as LuaJIT writes it, from the bits alone: a subnormal normalized to a leading 1, the 13 hex digits of the
/// mantissa without trailing zeros (or rounded half up to the precision, a carry making the leading digit 2), and the
/// binary exponent in decimal.
fn format_hex_float(n: f64, upper: bool, spec: &Spec) -> Rendered {
    const FRACTION: u64 = (1 << 52) - 1;
    if !n.is_finite() {
        return format_float(n, if upper { b'E' } else { b'e' }, spec);
    }
    let bits = n.to_bits();
    let sign = sign_of(bits >> 63 == 1, spec);
    let biased = ((bits >> 52) & 0x7ff) as i32;
    let fraction = bits & FRACTION;
    let (mut lead, mantissa, exponent) = match (biased, fraction) {
        (0, 0) => (0, 0, 0),
        (0, _) => {
            let top = 63 - fraction.leading_zeros() as i32;
            (1, (fraction << (52 - top)) & FRACTION, top - 1074)
        }
        _ => (1, fraction, biased - 1023),
    };
    let digits = match spec.precision {
        None => format!("{mantissa:013x}").trim_end_matches('0').to_owned(),
        Some(precision) if precision >= 13 => {
            format!("{mantissa:013x}{}", "0".repeat(precision - 13))
        }
        Some(precision) => {
            let shift = 4 * (13 - precision as u32);
            let mut rounded = (mantissa + (1 << (shift - 1))) >> shift;
            if rounded >> (4 * precision) != 0 {
                lead += 1;
                rounded &= (1 << (4 * precision)) - 1;
            }
            match precision {
                0 => String::new(),
                _ => format!("{rounded:0precision$x}"),
            }
        }
    };
    let point = if digits.is_empty() && !spec.alternate {
        ""
    } else {
        "."
    };
    let exponent_sign = if exponent < 0 { '-' } else { '+' };
    let mut body = format!(
        "{lead}{point}{digits}p{exponent_sign}{}",
        exponent.unsigned_abs()
    );
    let mut prefix = [0u8; 3];
    let n_sign = sign.len();
    prefix[..n_sign].copy_from_slice(sign.as_bytes());
    prefix[n_sign..n_sign + 2].copy_from_slice(if upper { b"0X" } else { b"0x" });
    if upper {
        body.make_ascii_uppercase();
    }
    Rendered::new(&prefix[..n_sign + 2], body, true)
}

/// `%q`: quote LuaJIT's string rendering, including non-strings, charging incrementally through `VmBuf`.
fn quote(vm: &mut Vm, value: SlotVal, out: &mut VmBuf) -> Result<(), LuaError> {
    let shown = format_value(vm, value)?;
    let SlotVal::String(id) = shown else {
        return Err(vm.error("string expected"));
    };
    let bytes = vm.heap.string_arc(id);
    vm.charge_fuel(3 + bytes.len() as u64 / 4)?;
    out.push(vm, b'"')?;
    for (i, &byte) in bytes.iter().enumerate() {
        let (escaped, length) = quoted_byte(byte, bytes.get(i + 1));
        out.extend(vm, &escaped[..length])?;
    }
    out.push(vm, b'"')
}

/// `%q`'s escape of one byte and its length, which depends on whether a digit follows.
pub fn quoted_byte(byte: u8, next: Option<&u8>) -> ([u8; 4], usize) {
    match byte {
        b'"' | b'\\' | b'\n' => ([b'\\', byte, 0, 0], 2),
        0 if !next.is_some_and(u8::is_ascii_digit) => ([b'\\', b'0', 0, 0], 2),
        mut c if c < 0x20 || c == 0x7f => {
            let digits = if next.is_some_and(u8::is_ascii_digit) || c >= 100 {
                3
            } else if c >= 10 {
                2
            } else {
                1
            };
            let mut escaped = [b'\\', 0, 0, 0];
            for index in (1..=digits).rev() {
                escaped[index] = b'0' + c % 10;
                c /= 10;
            }
            (escaped, digits + 1)
        }
        c => ([c, 0, 0, 0], 1),
    }
}
