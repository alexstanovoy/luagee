//! LuaJIT's `bit` library: 32-bit operations over `luagee_core::bit`.

use luagee_core::{bit as core_bit, fuel};

use crate::heap::FastBuiltin;
use crate::number::to_bit;
use crate::value::{LocalHandle, SlotVal};
use crate::vm::{Args, LuaError, Vm};

pub(super) fn open(vm: &mut Vm) -> Result<LocalHandle, LuaError> {
    vm.library_with_fast(
        "bit",
        &[("tohex", tohex)],
        &[
            ("tobit", FastBuiltin::BitToBit, |vm, a| {
                unary(vm, a, core_bit::tobit)
            }),
            ("bnot", FastBuiltin::BitBnot, |vm, a| {
                unary(vm, a, core_bit::bnot)
            }),
            ("band", FastBuiltin::BitBand, |vm, a| {
                fold(vm, a, core_bit::band)
            }),
            ("bor", FastBuiltin::BitBor, |vm, a| {
                fold(vm, a, core_bit::bor)
            }),
            ("bxor", FastBuiltin::BitBxor, |vm, a| {
                fold(vm, a, core_bit::bxor)
            }),
            ("lshift", FastBuiltin::BitLshift, |vm, a| {
                shift(vm, a, core_bit::lshift)
            }),
            ("rshift", FastBuiltin::BitRshift, |vm, a| {
                shift(vm, a, core_bit::rshift)
            }),
            ("arshift", FastBuiltin::BitArshift, |vm, a| {
                shift(vm, a, core_bit::arshift)
            }),
            ("rol", FastBuiltin::BitRol, |vm, a| {
                shift(vm, a, core_bit::rol)
            }),
            ("ror", FastBuiltin::BitRor, |vm, a| {
                shift(vm, a, core_bit::ror)
            }),
            ("bswap", FastBuiltin::BitBswap, |vm, a| {
                unary(vm, a, core_bit::bswap)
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
    vm.charge_fuel(fuel::arg_loop(args.count))?;
    let mut x = bits(vm, args, 0)?;
    for i in 1..args.count {
        x = op(x, bits(vm, args, i)?);
    }
    result(vm, x)
}

fn shift(vm: &mut Vm, args: Args, op: fn(i32, i32) -> i32) -> Result<usize, LuaError> {
    let x = bits(vm, args, 0)?;
    let n = bits(vm, args, 1)?;
    result(vm, op(x, n))
}

fn tohex(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let x = bits(vm, args, 0)? as u32;
    let n = match vm.arg_slot(args, 1) {
        SlotVal::Nil => 8,
        _ => bits(vm, args, 1)?,
    };
    let (digits, upper) = core_bit::tohex_spec(n);
    if digits == 0 {
        return vm.push_string(b"");
    }
    vm.charge_fuel(fuel::bit_tohex(digits))?;
    let mut buf = [0u8; core_bit::MAX_HEX_DIGITS];
    let text = core_bit::format_tohex(x, digits, upper, &mut buf);
    vm.push_string(text)
}
