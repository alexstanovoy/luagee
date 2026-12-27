//! The string library, with LuaJIT's extensions (`rep`'s separator, 64-bit `%d` and `%x`), every copy paid in fuel
//! and bounded by the longest string a script may build. No `string.dump`.

use std::sync::Arc;

use super::base::MAX_RESULTS;
use crate::heap::{FastBuiltin, Function, ResumableBuiltin};
use crate::number;
use crate::value::{LocalHandle, SlotVal};
use crate::vm::{Args, LuaError, Vm, VmBuf};
use crate::work::WorkRecorder;
use luagee_core::format::{
    FormatDirective, PadPlan, Spec, format_char_byte, format_invalid_option, next_format_piece,
    quoted_byte, render_number,
};
use luagee_core::fuel;
use luagee_core::pattern::{
    AnalyzedPattern, CaptureBuf, PatternError, is_plain_with_work, search_analyzed_or_fallback,
};
use luagee_core::string::{
    self as core_str, PLAIN_STACK_LEN, RepError, ReplacementIter, ReplacementPiece,
    ResolvedCapture, build_rep, byte_range, find_start, format_invalid_replacement, rep_total_len,
    resolve_capture, resolve_gsub_capture, sub_range,
};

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
    vm.charge_fuel(fuel::copy_bytes(length))
}

fn len(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    // LuaJIT's fast path sees a missing argument as nil.
    if args.count == 0 {
        return Err(vm.arg_error(args, 0, core_str::ERR_STRING_EXPECTED_NIL));
    }
    let s = vm.check_string_local(args, 0)?;
    let length = vm.heap.string(s).len();
    vm.results_slots(&[SlotVal::Number(length as f64)])
}

fn sub(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let s_id = vm.check_string_local(args, 0)?;
    let len = vm.heap.string(s_id).len();
    let i = check_index(vm, args, 1)?;
    let j = opt_index(vm, args, 2, -1)?;
    let Some((start, end)) = sub_range(len, i, j) else {
        return vm.push_string(b"");
    };
    charge_copy(vm, end - start)?;
    if start == 0 && end == len {
        let value = checked_string_identity(vm, s_id)?;
        return vm.results_slots(&[value]);
    }
    let s = vm.heap.string_arc(s_id);
    vm.push_string(&s[start..end])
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
    let total = match rep_total_len(s.len(), separator.len(), count, vm.limits.string_length) {
        Ok(0) => return vm.push_string(b""),
        Ok(total) => total,
        Err(RepError::StringOverflow) => return Err(vm.string_overflow()),
        Err(RepError::Memory) => return Err(LuaError::Limit(crate::Limit::Memory)),
    };
    vm.with_transient(total, |vm| {
        charge_copy(vm, total)?;
        crate::work::visit(crate::work::Work::Bytes, total);
        let out = build_rep(&s, separator, count, total);
        vm.push_string(&out)
    })
}

fn byte(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let s = vm.check_string_local(args, 0)?;
    let len = vm.heap.string(s).len();
    let i = opt_index(vm, args, 1, 1)?;
    let j = match vm.arg_slot(args, 2) {
        SlotVal::Nil => None,
        _ => Some(check_index(vm, args, 2)?),
    };
    let Some((start_idx, end_idx)) =
        byte_range(len, i, j, MAX_RESULTS).map_err(|msg| vm.error(msg))?
    else {
        return Ok(0);
    };
    let count = end_idx - start_idx;
    vm.charge_fuel(fuel::string_byte(count))?;
    for i in start_idx..end_idx {
        let b = vm.heap.string(s)[i];
        vm.push(SlotVal::Number(f64::from(b)))?;
    }
    Ok(count)
}

fn char(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    vm.charge_fuel(fuel::arg_loop(args.count))?;
    if args.count > vm.limits.string_length {
        return Err(vm.string_overflow());
    }
    vm.with_transient(args.count, |vm| {
        let mut out = Vec::with_capacity(args.count);
        for i in 0..args.count {
            let c = vm.check_integer(args, i)?;
            let Ok(c) = u8::try_from(c) else {
                return Err(vm.arg_error(args, i, core_str::ERR_INVALID_VALUE));
            };
            out.push(c);
        }
        vm.charge_fuel(fuel::copy_bytes(out.len()))?;
        vm.push_string(&out)
    })
}

/// Where `needle` first occurs in `haystack`, charging any KMP failure table (8 logical bytes per needle byte)
/// against the VM memory ceiling before allocating.
fn search(vm: &mut Vm, haystack: &[u8], needle: &[u8]) -> Result<Option<usize>, LuaError> {
    if needle.len() > PLAIN_STACK_LEN && needle.len() <= haystack.len() {
        let scratch = needle
            .len()
            .checked_mul(8)
            .ok_or(LuaError::Limit(crate::Limit::Memory))?;
        return vm.with_transient(scratch, |_| Ok(core_str::find_plain(haystack, needle)));
    }
    Ok(core_str::find_plain(haystack, needle))
}

// --- patterns ------------------------------------------------------------------------------------------------

/// Interns a slice of an existing heap string without cloning its `Arc` when short, charging canonical byte-copy fuel.
fn slice_string_slot(
    vm: &mut Vm,
    source_id: LocalHandle,
    start: usize,
    len: usize,
) -> Result<SlotVal, LuaError> {
    if len == 0 {
        return vm.intern_string_value(b"");
    }
    charge_copy(vm, len)?;
    if len <= 64 {
        let mut buf = [0u8; 64];
        buf[..len].copy_from_slice(&vm.heap.string(source_id)[start..start + len]);
        return vm.intern_string_value(&buf[..len]);
    }
    let arc = vm.heap.string_arc(source_id);
    vm.intern_string_value(&arc[start..start + len])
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
    match resolve_capture(captures, i, start, end).map_err(|msg| vm.error(msg))? {
        ResolvedCapture::Span(s, e) => {
            charge_copy(vm, e - s)?;
            vm.intern_string_value(&source[s..e])
        }
        ResolvedCapture::Position(p) => Ok(SlotVal::Number((p + 1) as f64)),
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
        let value = match resolve_capture(captures, i, start, end).map_err(|msg| vm.error(msg))? {
            ResolvedCapture::Span(s, e) => slice_string_slot(vm, source_id, s, e - s)?,
            ResolvedCapture::Position(p) => SlotVal::Number((p + 1) as f64),
        };
        vm.push(value)?;
    }
    Ok(count)
}

pub(crate) fn pattern_error_to_lua(vm: &mut Vm, error: PatternError) -> LuaError {
    match error {
        PatternError::Message(m) => vm.error(m),
        PatternError::Limit(l) => LuaError::Limit(l),
    }
}

#[inline(always)]
fn pattern_cache_slot(pattern_id: LocalHandle, anchors: bool) -> usize {
    ((pattern_id.index() as usize) ^ (usize::from(anchors) << 3)) & 15
}

pub(crate) fn compile_pattern_cached(
    vm: &mut Vm,
    pattern_id: LocalHandle,
    anchors: bool,
) -> Result<Option<Arc<AnalyzedPattern>>, LuaError> {
    let slot = pattern_cache_slot(pattern_id, anchors);
    if let Some((id, cached_anchors, ref cached)) = vm.pattern_cache[slot] {
        if id == pattern_id && cached_anchors == anchors {
            let parse_fuel = cached.parse_fuel;
            let cloned = Arc::clone(cached);
            if parse_fuel > 0 {
                vm.charge_fuel(parse_fuel)?;
            }
            return Ok(Some(cloned));
        }
    }
    let mut fuel = vm.heap.fuel.left;
    let limit = vm.heap.fuel.limit;
    let pat = vm.heap.string(pattern_id);
    let pat_len = pat.len();
    let res = AnalyzedPattern::parse_metered(pat, anchors, &mut fuel, limit, &mut WorkRecorder);
    vm.heap.fuel.left = fuel;
    let Some(analyzed) = res.map_err(|e| pattern_error_to_lua(vm, e))? else {
        return Ok(None);
    };
    let arc = Arc::new(analyzed);
    if pat_len <= 64 {
        vm.pattern_cache[slot] = Some((pattern_id, anchors, Arc::clone(&arc)));
    }
    Ok(Some(arc))
}

pub(crate) fn search_compiled(
    vm: &mut Vm,
    compiled: Option<&AnalyzedPattern>,
    source: &[u8],
    pattern: &[u8],
    from: usize,
    anchors: bool,
    check_captures: bool,
) -> Result<Option<(usize, usize, CaptureBuf)>, LuaError> {
    let mut fuel = vm.heap.fuel.left;
    let limit = vm.heap.fuel.limit;
    let max_depth = vm.limits.pattern_depth;
    let res = search_analyzed_or_fallback(
        compiled,
        source,
        pattern,
        from,
        anchors,
        check_captures,
        max_depth,
        &mut fuel,
        limit,
        &mut WorkRecorder,
    );
    vm.heap.fuel.left = fuel;
    res.map_err(|e| pattern_error_to_lua(vm, e))
}

fn find_with_ids(
    vm: &mut Vm,
    source_id: LocalHandle,
    pattern_id: LocalHandle,
    init: usize,
    anchors: bool,
    check_captures: bool,
) -> Result<Option<(usize, usize, CaptureBuf)>, LuaError> {
    let slot = pattern_cache_slot(pattern_id, anchors);
    if let Some((id, cached_anchors, ref cached)) = vm.pattern_cache[slot] {
        if id == pattern_id && cached_anchors == anchors {
            let parse_fuel = cached.parse_fuel;
            if parse_fuel > 0 {
                vm.heap.fuel.spend(parse_fuel).map_err(LuaError::Limit)?;
            }
            let mut fuel = vm.heap.fuel.left;
            let limit = vm.heap.fuel.limit;
            let max_depth = vm.limits.pattern_depth;
            let outcome = cached.search(
                vm.heap.string(source_id),
                init,
                max_depth,
                &mut fuel,
                limit,
                &mut WorkRecorder,
            );
            vm.heap.fuel.left = fuel;
            return outcome.map_err(|e| pattern_error_to_lua(vm, e));
        }
    }
    let mut fuel = vm.heap.fuel.left;
    let limit = vm.heap.fuel.limit;
    let pat = vm.heap.string(pattern_id);
    let pat_len = pat.len();
    let parsed = AnalyzedPattern::parse_metered(pat, anchors, &mut fuel, limit, &mut WorkRecorder);
    vm.heap.fuel.left = fuel;
    let analyzed = parsed.map_err(|e| pattern_error_to_lua(vm, e))?;
    let max_depth = vm.limits.pattern_depth;
    let outcome = match analyzed {
        Some(analyzed) if pat_len <= 64 => {
            vm.pattern_cache[slot] = Some((pattern_id, anchors, Arc::new(analyzed)));
            let cached = &vm.pattern_cache[slot].as_ref().expect("just cached").2;
            cached.search(
                vm.heap.string(source_id),
                init,
                max_depth,
                &mut fuel,
                limit,
                &mut WorkRecorder,
            )
        }
        other => search_analyzed_or_fallback(
            other.as_ref(),
            vm.heap.string(source_id),
            vm.heap.string(pattern_id),
            init,
            anchors,
            check_captures,
            max_depth,
            &mut fuel,
            limit,
            &mut WorkRecorder,
        ),
    };
    vm.heap.fuel.left = fuel;
    outcome.map_err(|e| pattern_error_to_lua(vm, e))
}

fn find_aux(vm: &mut Vm, args: Args, find: bool) -> Result<usize, LuaError> {
    let source_id = vm.check_string_local(args, 0)?;
    let pattern_id = vm.check_string_local(args, 1)?;
    let source_len = vm.heap.string(source_id).len();
    let init = find_start(source_len, opt_index(vm, args, 2, 1)?);
    let plain = vm.arg_slot(args, 3).is_truthy();
    let pat_len = vm.heap.string(pattern_id).len();
    if find && !plain {
        // Whether the pattern is plain is a scan of it: paid first.
        vm.charge_fuel(fuel::string_plain_scan(pat_len))?;
    }
    if find && (plain || is_plain_with_work(vm.heap.string(pattern_id), &mut WorkRecorder)) {
        vm.charge_fuel(fuel::string_plain_find(
            source_len.saturating_sub(init),
            pat_len,
        ))?;
        let found = if pat_len <= PLAIN_STACK_LEN {
            core_str::find_plain(
                &vm.heap.string(source_id)[init..],
                vm.heap.string(pattern_id),
            )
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
    let Some((start, end, captures)) = find_with_ids(vm, source_id, pattern_id, init, true, true)?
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
#[allow(clippy::too_many_arguments)]
pub(crate) fn gsub_sync(
    vm: &mut Vm,
    source_id: LocalHandle,
    pattern_id: LocalHandle,
    source: &[u8],
    pattern: &[u8],
    replacement: SlotVal,
    max: i64,
    anchored: bool,
) -> Result<(SlotVal, i64), LuaError> {
    if max <= 0 {
        return Ok((checked_string_identity(vm, source_id)?, 0));
    }
    let compiled = compile_pattern_cached(vm, pattern_id, true)?;
    let repl_str = match replacement {
        SlotVal::String(r) => Some(vm.heap.string_arc(r)),
        _ => None,
    };
    let mut has_pct = None;
    let mut vm = vm.root_guard();
    vm.push_root(replacement)?;
    vm.with_buf(|vm, out| {
        let mut s = 0usize;
        let mut last_copied = 0usize;
        let mut count = 0i64;
        while count < max {
            let Some((start, end, captures)) =
                search_compiled(vm, compiled.as_deref(), source, pattern, s, true, false)?
            else {
                break;
            };
            if start > last_copied {
                out.extend(vm, &source[last_copied..start])?;
            }
            count += 1;
            vm.charge_fuel(1)?;
            add_value_sync(
                vm,
                out,
                source,
                &captures,
                start,
                end,
                replacement,
                repl_str.as_deref().map(|bytes| (bytes, &mut has_pct)),
            )?;
            if end > start {
                s = end;
                last_copied = end;
            } else if start < source.len() {
                out.push(vm, source[start])?;
                s = start + 1;
                last_copied = s;
            } else {
                last_copied = source.len();
                break;
            }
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
        let result = vm.intern_string_value(out.as_slice())?;
        Ok((result, count))
    })
}

fn push_capture_to_buf(
    vm: &mut Vm,
    out: &mut VmBuf,
    source: &[u8],
    captures: &CaptureBuf,
    digit: u8,
    start: usize,
    end: usize,
) -> Result<(), LuaError> {
    match resolve_gsub_capture(captures, digit, start, end).map_err(|msg| vm.error(msg))? {
        ResolvedCapture::Span(s, e) => out.extend(vm, &source[s..e]),
        ResolvedCapture::Position(p) => out.extend_number(vm, (p + 1) as f64),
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
        vm.charge_fuel(fuel::string_gsub_replacement(r.len()))?;
        if !*has_pct.get_or_insert_with(|| r.contains(&b'%')) {
            return out.extend(vm, r);
        }
        for piece in ReplacementIter::new(r) {
            match piece {
                ReplacementPiece::Literal(lit) => out.extend(vm, lit)?,
                ReplacementPiece::Byte(byte) => out.push(vm, byte)?,
                ReplacementPiece::Capture(digit) => {
                    push_capture_to_buf(vm, out, source, captures, digit, start, end)?;
                }
            }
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
        other => return Err(vm.error(format_invalid_replacement(other.type_name()))),
    }
    Ok(())
}

// --- format --------------------------------------------------------------------------------------------------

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
    vm.charge_fuel(fuel::string_format_template(template.len()))?;
    let mut argument = fmt_arg + 1;
    let mut rest = &template[..];
    loop {
        let (lit, directive) =
            next_format_piece(&mut rest).map_err(|bad| vm.error(format_invalid_option(bad)))?;
        if !lit.is_empty() {
            out.extend(vm, lit)?;
        }
        match directive {
            None => return Ok(()),
            Some(FormatDirective::Percent) => out.push(vm, b'%')?,
            Some(FormatDirective::Item { spec, conversion }) => {
                if argument >= args.count {
                    return Err(vm.arg_error(args, argument, "value expected"));
                }
                format_item(vm, args, out, argument, conversion, &spec)?;
                argument += 1;
            }
        }
    }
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
            vm.charge_fuel(fuel::string_format_pointer())?;
            return out.extend(vm, value.pointer_identity().as_bytes());
        }
        _ => {}
    }
    let n = vm.check_number(args, argument)?;
    let price = fuel::string_format_number(n, conversion, spec);
    // The rendered text may be short even when correctly rounding the value is expensive.
    vm.charge_fuel(price)?;
    crate::work::visit(crate::work::Work::Steps, price as usize);
    if conversion == b'c' {
        let byte = [format_char_byte(n)];
        return write_padded(vm, out, spec, b"", &byte, false);
    }
    let text = render_number(n, conversion, spec);
    write_padded(vm, out, spec, text.prefix(), text.body(), text.numeric)
}

fn format_string(
    vm: &mut Vm,
    out: &mut VmBuf,
    value: SlotVal,
    spec: &Spec,
) -> Result<(), LuaError> {
    vm.charge_fuel(fuel::string_format_string())?;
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
    let plan = PadPlan::compute(spec, prefix.len(), body.len(), numeric);
    let spaces = [b' '; 99];
    let zeros = [b'0'; 99];
    let parts: [&[u8]; 3] = if plan.right_spaces > 0 {
        [prefix, body, &spaces[..plan.right_spaces]]
    } else if plan.zeros > 0 {
        [prefix, &zeros[..plan.zeros], body]
    } else {
        [&spaces[..plan.left_spaces], prefix, body]
    };
    out.extend_parts(vm, &parts)
}

/// `%q`: quote LuaJIT's string rendering, including non-strings, charging incrementally through `VmBuf`.
fn quote(vm: &mut Vm, value: SlotVal, out: &mut VmBuf) -> Result<(), LuaError> {
    let shown = format_value(vm, value)?;
    let SlotVal::String(id) = shown else {
        return Err(vm.error("string expected"));
    };
    let bytes = vm.heap.string_arc(id);
    vm.charge_fuel(fuel::string_format_quote(bytes.len()))?;
    out.push(vm, b'"')?;
    for (i, &byte) in bytes.iter().enumerate() {
        let (escaped, length) = quoted_byte(byte, bytes.get(i + 1));
        out.extend(vm, &escaped[..length])?;
    }
    out.push(vm, b'"')
}

#[cfg(test)]
mod tests {
    #[test]
    fn prefilter_capture_overflow_and_trailing_percent_gsub_match_lua_5_1() {
        let mut lua = crate::Lua::new(
            crate::Limits::DEFAULT,
            crate::Keys {
                hash: [1, 2],
                random: 3,
            },
        )
        .expect("lua");
        lua.exec(
            "pattern_edge_cases",
            br#"
                -- Position capture at pattern start must not be treated as literal '(' by prefilter.
                local p1, cap, p2 = string.match("hello world", "()(%w+)()")
                assert(p1 == 1 and cap == "hello" and p2 == 6)

                -- Trailing '%' in gsub replacement stands for NUL byte without out-of-bounds slice.
                local out, n = string.gsub("ab", "a", "%")
                assert(out == "\0b" and n == 1)

                -- >8 captures spill cleanly out of the inline capture buffer.
                local c1,c2,c3,c4,c5,c6,c7,c8,c9,c10 = string.match(
                    "abcdefghij",
                    "(a)(b)(c)(d)(e)(f)(g)(h)(i)(j)"
                )
                assert(c1=="a" and c8=="h" and c9=="i" and c10=="j")

                -- Character set ranges spanning 64-bit word boundaries and negated classes.
                assert(string.match("123?@AZ[`az{\255", "[?-\255]+") == "?@AZ[`az{\255")
                assert(string.match("  \t\nabc", "[^%s]+") == "abc")
                assert(string.gsub("abc", "[x]", "y") == "abc")
            "#,
        )
        .expect("pattern edge cases pass");
    }

    #[test]
    fn large_and_inline_adversarial_patterns_stay_bounded_in_memory_and_fuel() {
        let keys = crate::Keys {
            hash: [1, 2],
            random: 3,
        };

        // 1. 600 suspended gsub coroutines on a huge multi-set pattern must NOT hold gigabytes of uncounted heap.
        // Because oversized patterns exceed the inline analyzed bound, each continuation falls back to Matcher
        // and runs out of fuel (or stays cleanly under Limits::memory) with zero uncounted pattern heap.
        let mut lua = crate::Lua::new(crate::Limits::DEFAULT, keys).expect("lua");
        let outcome = lua.exec(
            "gsub_coroutine_hold",
            br#"
                local N = 200000
                local p, s = "()" .. ("[ab]"):rep(N), ("a"):rep(N)
                held = {}
                for i = 1, 600 do
                    held[i] = coroutine.wrap(function() string.gsub(s, p, coroutine.yield) end)
                    held[i]()
                end
            "#,
        );
        assert!(
            matches!(
                outcome,
                Err(crate::Error::Limit(
                    crate::Limit::FuelPerCall | crate::Limit::Memory
                ))
            ),
            "expected fuel or memory limit on 600 suspended huge-pattern gsubs, got: {outcome:?}"
        );
        assert!(
            lua.memory() <= crate::Limits::DEFAULT.memory,
            "counted memory exceeded limit: {}",
            lua.memory()
        );

        // 2. Huge class-chain pattern fails promptly with FuelPerCall under default limits.
        let mut lua = crate::Lua::new(crate::Limits::DEFAULT, keys).expect("lua");
        let outcome = lua.exec(
            "huge_class_chain",
            br#"
                return string.find(("a"):rep(200000), ("%a"):rep(150000) .. "1")
            "#,
        );
        assert!(
            matches!(outcome, Err(crate::Error::Limit(crate::Limit::FuelPerCall))),
            "expected FuelPerCall on huge class chain, got: {outcome:?}"
        );

        // 3. Matching empty string against 250,000 short sets finishes in O(1) work and bounded fuel.
        let mut lua = crate::Lua::new(crate::Limits::DEFAULT, keys).expect("lua");
        let prep = lua
            .exec(
                "many_short_sets_prep",
                br#"
                    local p = ("[ab]"):rep(250000)
                    return function() return string.match("", p) end
                "#,
            )
            .expect("prepare");
        lua.begin_tick();
        let before = lua.tick_fuel_left();
        let res = lua.call(prep[0], &[]).expect("empty match succeeds");
        let spent = before - lua.tick_fuel_left();
        assert_eq!(res, vec![crate::Value::Nil]);
        assert!(
            spent < 100,
            "expected O(1) fuel for empty match on 250k sets, spent {spent}"
        );

        // 4. Adversarial 31-class inline pattern charges 8 steps per full position attempt (32 ops / 4)
        // and runs out of fuel promptly on a large subject instead of charging 1 step per 32 ops.
        let mut lua = crate::Lua::new(crate::Limits::DEFAULT, keys).expect("lua");
        let outcome = lua.exec(
            "inline_31_classes",
            br#"
                local p, s = ("%a"):rep(31) .. "1", ("a"):rep(100000)
                return string.match(s, p)
            "#,
        );
        assert!(
            matches!(outcome, Err(crate::Error::Limit(crate::Limit::FuelPerCall))),
            "expected FuelPerCall on 100k subject with 31-class inline pattern (~800k steps), got: {outcome:?}"
        );
    }

    #[test]
    fn pattern_set_out_of_fuel_sweeps_without_panicking() {
        let keys = crate::Keys {
            hash: [1, 2],
            random: 3,
        };

        // Sweep 0..=60 loop padding counts at default limits (500,000 fuel) with 15 prefix bytes
        // carried right before a `[ab]` set, plus a `pcall`-wrapped sweep and adjacent fuel budgets.
        for pad in 0..=60usize {
            let script = format!(
                r#"
                    local p = ("a"):rep(15) .. "[ab]" .. ("a"):rep(60)
                    for i = 1, {pad} do end
                    while true do string.match("x", p) end
                "#
            );
            let mut lua = crate::Lua::new(crate::Limits::DEFAULT, keys).expect("lua");
            let outcome = lua.exec("set_fuel_pad", script.as_bytes());
            assert!(
                matches!(outcome, Err(crate::Error::Limit(crate::Limit::FuelPerCall))),
                "pad={pad}: expected FuelPerCall, got {outcome:?}"
            );
        }

        for pad in 0..=60usize {
            let script = format!(
                r#"
                    local p = ("a"):rep(15) .. "[ab]" .. ("a"):rep(60)
                    for i = 1, {pad} do end
                    pcall(function()
                        while true do string.match("x", p) end
                    end)
                "#
            );
            let limits = crate::Limits::DEFAULT.with_fuel_per_call(4_000);
            let mut lua = crate::Lua::new(limits, keys).expect("lua");
            let outcome = lua.exec("set_fuel_pcall_pad", script.as_bytes());
            assert!(
                matches!(outcome, Err(crate::Error::Limit(crate::Limit::FuelPerCall))),
                "pcall pad={pad}: expected FuelPerCall, got {outcome:?}"
            );
        }

        let base_script = br#"
            local p = ("a"):rep(15) .. "[ab]" .. ("a"):rep(60)
            while true do string.match("x", p) end
        "#;
        for budget in 500_000u64..500_060 {
            let limits = crate::Limits::DEFAULT.with_fuel_per_call(budget);
            let mut lua = crate::Lua::new(limits, keys).expect("lua");
            let outcome = lua.exec("set_fuel_budget", base_script);
            assert!(
                matches!(outcome, Err(crate::Error::Limit(crate::Limit::FuelPerCall))),
                "budget={budget}: expected FuelPerCall, got {outcome:?}"
            );
        }

        // Cache-evicting short patterns whose sets follow 15 carried prefix bytes.
        for pad in 0..=60usize {
            let script = format!(
                r#"
                    local pats = {{}}
                    for k = 1, 20 do
                        pats[k] = ("a"):rep(15) .. "[a" .. string.char(96 + k) .. "]"
                    end
                    for i = 1, {pad} do end
                    local i = 1
                    while true do
                        string.match("x", pats[i])
                        i = (i % 20) + 1
                    end
                "#
            );
            let limits = crate::Limits::DEFAULT.with_fuel_per_call(4_000);
            let mut lua = crate::Lua::new(limits, keys).expect("lua");
            let outcome = lua.exec("set_fuel_evict", script.as_bytes());
            assert!(
                matches!(outcome, Err(crate::Error::Limit(crate::Limit::FuelPerCall))),
                "evict pad={pad}: expected FuelPerCall, got {outcome:?}"
            );
        }
    }
}
