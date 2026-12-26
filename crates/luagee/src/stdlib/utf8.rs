//! Lua 5.3 `utf8` library (`char`, `charpattern`, `codes`, `codepoint`, `len`, `offset`) over `luagee_core::utf8`.

use luagee_core::base::MAX_RESULTS;
use luagee_core::fuel;
use luagee_core::utf8::{
    CHAR_PATTERN, ERR_SLICE_TOO_LONG, Utf8Error, codepoint_bounds, codes_next, decode_codepoint_at,
    encode_codepoint, utf8_len, utf8_offset,
};

use crate::value::{LocalHandle, SlotVal};
use crate::vm::{Args, LuaError, Vm};
use crate::work::WorkRecorder;

pub(super) fn open(vm: &mut Vm) -> Result<LocalHandle, LuaError> {
    let library = vm.library(
        "utf8",
        &[
            ("char", utf8_char),
            ("codepoint", codepoint),
            ("len", len),
            ("offset", offset),
        ],
    )?;
    let aux = vm.native("codes_aux", codes_aux, Vec::new())?;
    let codes_fn = vm.native("codes", codes, vec![aux])?;
    vm.set_field(library, "codes", codes_fn)?;
    let pattern = vm.new_string_slot(CHAR_PATTERN)?;
    vm.set_field(library, "charpattern", pattern)?;
    Ok(library)
}

fn utf8_error(vm: &mut Vm, args: Args, error: Utf8Error) -> LuaError {
    match error {
        Utf8Error::Arg(i, msg) => vm.arg_error(args, i, msg),
        Utf8Error::Message(msg) => vm.error(msg),
        Utf8Error::Limit(limit) => LuaError::Limit(limit),
    }
}

fn utf8_char(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    vm.charge_fuel(fuel::arg_loop(args.count))?;
    vm.with_buf(|vm, out| {
        for i in 0..args.count {
            let n = vm.check_number(args, i)?;
            let (bytes, width) = encode_codepoint(n).map_err(|msg| vm.arg_error(args, i, msg))?;
            out.extend(vm, &bytes[..width])?;
        }
        vm.push_string(out.as_slice())
    })
}

fn codes(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let s = vm.check_string_local(args, 0)?;
    let aux = vm.native_upvalue(args, 0);
    vm.results_slots(&[aux, SlotVal::String(s), SlotVal::Nil])
}

fn codes_aux(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let s = vm.check_string_arc(args, 0)?;
    let raw_n = vm.opt_integer(args, 1, 0)?;
    let mut work = WorkRecorder;
    match codes_next(&s, raw_n, &mut vm.heap.fuel, &mut work) {
        Ok(Some((pos, cp))) => {
            vm.results_slots(&[SlotVal::Number(pos as f64), SlotVal::Number(f64::from(cp))])
        }
        Ok(None) => Ok(0),
        Err(err) => Err(utf8_error(vm, args, err)),
    }
}

fn codepoint(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let s = vm.check_string_arc(args, 0)?;
    let raw_i = vm.opt_integer(args, 1, 1)?;
    let raw_j = match vm.arg_slot(args, 2) {
        SlotVal::Nil => None,
        _ => Some(vm.check_integer(args, 2)?),
    };
    let Some((mut idx, end)) =
        codepoint_bounds(s.len(), raw_i, raw_j).map_err(|e| utf8_error(vm, args, e))?
    else {
        return Ok(0);
    };
    let mut count = 0usize;
    while idx < end {
        let (cp, width) =
            decode_codepoint_at(&s, idx, &mut vm.heap.fuel).map_err(|e| utf8_error(vm, args, e))?;
        if count >= MAX_RESULTS {
            return Err(vm.error(ERR_SLICE_TOO_LONG));
        }
        vm.push(SlotVal::Number(f64::from(cp)))?;
        count += 1;
        idx += width;
    }
    Ok(count)
}

fn len(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let s = vm.check_string_arc(args, 0)?;
    let raw_i = vm.opt_integer(args, 1, 1)?;
    let raw_j = vm.opt_integer(args, 2, -1)?;
    let mut work = WorkRecorder;
    match utf8_len(&s, raw_i, raw_j, &mut vm.heap.fuel, &mut work) {
        Ok(Ok(count)) => vm.results_slots(&[SlotVal::Number(count as f64)]),
        Ok(Err(bad_pos)) => vm.results_slots(&[SlotVal::Nil, SlotVal::Number(bad_pos as f64)]),
        Err(err) => Err(utf8_error(vm, args, err)),
    }
}

fn offset(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let s = vm.check_string_arc(args, 0)?;
    let n = vm.check_integer(args, 1)?;
    let raw_i = match vm.arg_slot(args, 2) {
        SlotVal::Nil => None,
        _ => Some(vm.check_integer(args, 2)?),
    };
    let mut work = WorkRecorder;
    match utf8_offset(&s, n, raw_i, &mut vm.heap.fuel, &mut work) {
        Ok(Some(pos)) => vm.results_slots(&[SlotVal::Number(pos as f64)]),
        Ok(None) => vm.results_slots(&[SlotVal::Nil]),
        Err(err) => Err(utf8_error(vm, args, err)),
    }
}

#[cfg(test)]
use luagee_core::utf8::utf8_decode;
#[cfg(test)]
mod tests;
