//! Lua 5.3's `utf8` library over `luagee_core::utf8`.

use luagee_core::base::MAX_RESULTS;
use luagee_core::fuel;
use luagee_core::utf8::{
    ERR_SLICE_TOO_LONG, Utf8Error, codepoint_bounds, codes_next, decode_codepoint_at,
    encode_codepoint, utf8_len, utf8_offset,
};
use luagee_core::work::NoWork;

use super::super::Vm;
use super::super::call::{Args, Entry};
use super::super::error::{R, Thrown};
use super::super::value::{NIL, Value};

pub const FUNCTIONS: &[(&str, Entry)] = &[
    ("char", char),
    ("codepoint", codepoint),
    ("len", len),
    ("offset", offset),
    ("codes", codes),
];

#[cold]
#[inline(never)]
fn utf8_error(vm: &mut Vm, error: Utf8Error) -> Thrown {
    match error {
        Utf8Error::Arg(i, msg) => vm.arg_error(i, msg),
        Utf8Error::Message(msg) => vm.error(msg),
        Utf8Error::Limit(limit) => vm.end(limit),
    }
}

fn char(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    vm.pay(fuel::arg_loop(a.n))?;
    let text = vm.built(|vm, out| {
        for i in 0..a.n {
            let n = vm.check_num(a, i)?;
            let (bytes, length) = encode_codepoint(n).map_err(|msg| vm.arg_error(i, msg))?;
            vm.add(out, &bytes[..length])?;
        }
        Ok(())
    })?;
    vm.ret(a, &[text])
}

fn codes(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let s = vm.check_str(a, 0)?;
    let step = super::function("", "codes_aux").unwrap_or(NIL);
    vm.ret(a, &[step, s, NIL])
}

pub fn codes_step(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let s = vm.check_str(a, 0)?;
    let at = vm.opt_int(a, 1, 0)?;
    let outcome = {
        let mut scratch = [0; 8];
        let bytes = vm.bytes(s, &mut scratch);
        vm.with_core_fuel(|fuel| codes_next(bytes, at, fuel, &mut NoWork))
    };
    match outcome {
        Ok(Some((pos, cp))) => vm.ret(a, &[Value::int(pos as i64), Value::int(i64::from(cp))]),
        Ok(None) => Ok(0),
        Err(err) => Err(utf8_error(vm, err)),
    }
}

fn codepoint(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let s = vm.check_str(a, 0)?;
    let size = vm.str_len(s);
    let raw_i = vm.opt_int(a, 1, 1)?;
    let raw_j = match vm.arg(a, 2) {
        NIL => None,
        _ => Some(vm.check_int(a, 2)?),
    };
    let Some((mut idx, end)) =
        codepoint_bounds(size, raw_i, raw_j).map_err(|e| utf8_error(vm, e))?
    else {
        return Ok(0);
    };
    // Fast single-codepoint path avoids Vec construction and drop glue on the common `utf8.codepoint(s, i)` call.
    let (first_cp, first_width) = {
        let mut scratch = [0; 8];
        let bytes = vm.bytes(s, &mut scratch);
        vm.with_core_fuel(|fuel| decode_codepoint_at(bytes, idx, fuel))
            .map_err(|e| utf8_error(vm, e))?
    };
    let first_val = Value::int(i64::from(first_cp));
    idx += first_width;
    if idx >= end {
        return vm.ret(a, &[first_val]);
    }
    let mut out = vec![first_val];
    let result = {
        let mut scratch = [0; 8];
        let bytes = vm.bytes(s, &mut scratch);
        vm.with_core_fuel(|fuel| -> Result<(), Utf8Error> {
            while idx < end {
                let (cp, width) = decode_codepoint_at(bytes, idx, fuel)?;
                idx += width;
                if out.len() >= MAX_RESULTS {
                    return Err(Utf8Error::Message(ERR_SLICE_TOO_LONG));
                }
                out.push(Value::int(i64::from(cp)));
            }
            Ok(())
        })
    };
    match result {
        Ok(()) => vm.ret_many(a, &out),
        Err(err) => Err(utf8_error(vm, err)),
    }
}

fn len(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let s = vm.check_str(a, 0)?;
    let raw_i = vm.opt_int(a, 1, 1)?;
    let raw_j = vm.opt_int(a, 2, -1)?;
    let outcome = {
        let mut scratch = [0; 8];
        let bytes = vm.bytes(s, &mut scratch);
        vm.with_core_fuel(|fuel| utf8_len(bytes, raw_i, raw_j, fuel, &mut NoWork))
    };
    match outcome {
        Ok(Ok(count)) => vm.ret(a, &[Value::int(count as i64)]),
        Ok(Err(bad_pos)) => vm.ret(a, &[NIL, Value::int(bad_pos as i64)]),
        Err(err) => Err(utf8_error(vm, err)),
    }
}

fn offset(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let s = vm.check_str(a, 0)?;
    let n = vm.check_int(a, 1)?;
    let raw_i = match vm.arg(a, 2) {
        NIL => None,
        _ => Some(vm.check_int(a, 2)?),
    };
    let outcome = {
        let mut scratch = [0; 8];
        let bytes = vm.bytes(s, &mut scratch);
        vm.with_core_fuel(|fuel| utf8_offset(bytes, n, raw_i, fuel, &mut NoWork))
    };
    match outcome {
        Ok(Some(pos)) => vm.ret(a, &[Value::int(pos as i64)]),
        Ok(None) => vm.ret(a, &[NIL]),
        Err(err) => Err(utf8_error(vm, err)),
    }
}
