//! LuaJIT's `bit` library: 32-bit operations on the doubles' integer values.

use crate::heap::FastBuiltin;
use crate::number::to_bit;
use crate::value::{LocalHandle, SlotVal};
use crate::vm::{Args, LuaError, Vm};

pub(super) fn open(vm: &mut Vm) -> Result<LocalHandle, LuaError> {
    vm.library_with_fast(
        "bit",
        &[("tohex", tohex)],
        &[
            ("tobit", FastBuiltin::BitToBit, |vm, a| unary(vm, a, |x| x)),
            ("bnot", FastBuiltin::BitBnot, |vm, a| unary(vm, a, |x| !x)),
            ("band", FastBuiltin::BitBand, |vm, a| {
                fold(vm, a, |x, y| x & y)
            }),
            ("bor", FastBuiltin::BitBor, |vm, a| {
                fold(vm, a, |x, y| x | y)
            }),
            ("bxor", FastBuiltin::BitBxor, |vm, a| {
                fold(vm, a, |x, y| x ^ y)
            }),
            ("lshift", FastBuiltin::BitLshift, |vm, a| {
                shift(vm, a, |x, n| ((x as u32) << n) as i32)
            }),
            ("rshift", FastBuiltin::BitRshift, |vm, a| {
                shift(vm, a, |x, n| ((x as u32) >> n) as i32)
            }),
            ("arshift", FastBuiltin::BitArshift, |vm, a| {
                shift(vm, a, |x, n| x >> n)
            }),
            ("rol", FastBuiltin::BitRol, |vm, a| {
                shift(vm, a, |x, n| (x as u32).rotate_left(n) as i32)
            }),
            ("ror", FastBuiltin::BitRor, |vm, a| {
                shift(vm, a, |x, n| (x as u32).rotate_right(n) as i32)
            }),
            ("bswap", FastBuiltin::BitBswap, |vm, a| {
                unary(vm, a, i32::swap_bytes)
            }),
        ],
        &[],
    )
}

fn bits(vm: &mut Vm, args: Args, i: usize) -> Result<i32, LuaError> {
    Ok(to_bit(vm.check_number(args, i)?))
}

fn result(vm: &mut Vm, x: i32) -> Result<usize, LuaError> {
    vm.results_slots(&[SlotVal::Number(f64::from(x))])
}

fn unary(vm: &mut Vm, args: Args, op: fn(i32) -> i32) -> Result<usize, LuaError> {
    let x = bits(vm, args, 0)?;
    result(vm, op(x))
}

fn fold(vm: &mut Vm, args: Args, op: fn(i32, i32) -> i32) -> Result<usize, LuaError> {
    vm.charge_fuel(args.count as u64 / 4)?;
    let mut x = bits(vm, args, 0)?;
    for i in 1..args.count {
        let y = bits(vm, args, i)?;
        x = op(x, y);
    }
    result(vm, x)
}

fn shift(vm: &mut Vm, args: Args, op: fn(i32, u32) -> i32) -> Result<usize, LuaError> {
    let x = bits(vm, args, 0)?;
    let n = (bits(vm, args, 1)? & 31) as u32;
    result(vm, op(x, n))
}

fn tohex(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let x = bits(vm, args, 0)? as u32;
    let n = match vm.arg_slot(args, 1) {
        SlotVal::Nil => 8,
        _ => bits(vm, args, 1)?,
    };
    let (upper, digits) = if n < 0 {
        (true, n.unsigned_abs())
    } else {
        (false, n as u32)
    };
    // LuaJIT gives up to 254 digits, the value zero-extended past its 8.
    let digits = digits.min(254) as usize;
    if digits == 0 {
        return vm.push_string(b"");
    }
    vm.charge_fuel((digits / 8) as u64)?;
    let masked = x & u32::MAX
        .checked_shr(32usize.saturating_sub(digits * 4) as u32)
        .unwrap_or(0);
    let text = if upper {
        format!("{masked:0digits$X}")
    } else {
        format!("{masked:0digits$x}")
    };
    vm.push_string(text.as_bytes())
}
