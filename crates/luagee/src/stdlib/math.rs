//! The math library: every function through `number::math`, `number::by_mode`, and `luagee_core::math`;
//! `random` from the host-seeded stream.

use luagee_core::fuel;
use luagee_core::math as core_math;

use crate::MathMode;
use crate::heap::FastBuiltin;
use crate::number::{by_mode, math};
use crate::value::{LocalHandle, SlotVal};
use crate::vm::{Args, LuaError, Vm};

pub(super) fn open(vm: &mut Vm) -> Result<LocalHandle, LuaError> {
    let table = vm.library_with_fast(
        "math",
        &[
            ("acos", |vm, a| unary_by_mode(vm, a, by_mode::acos)),
            ("asin", |vm, a| unary_by_mode(vm, a, by_mode::asin)),
            ("atan", |vm, a| unary_by_mode(vm, a, by_mode::atan)),
            ("atan2", |vm, a| binary_by_mode(vm, a, by_mode::atan2)),
            ("cosh", |vm, a| unary_by_mode(vm, a, by_mode::cosh)),
            ("exp", |vm, a| unary_by_mode(vm, a, by_mode::exp)),
            ("fmod", fmod),
            ("frexp", frexp),
            ("ldexp", ldexp),
            ("log", log),
            ("log10", |vm, a| unary_by_mode(vm, a, by_mode::log10)),
            ("modf", modf),
            ("pow", |vm, a| binary_by_mode(vm, a, by_mode::pow)),
            ("random", random),
            ("randomseed", randomseed),
            ("sinh", |vm, a| unary_by_mode(vm, a, by_mode::sinh)),
            ("tan", |vm, a| unary_by_mode(vm, a, by_mode::tan)),
            ("tanh", |vm, a| unary_by_mode(vm, a, by_mode::tanh)),
        ],
        &[
            ("abs", FastBuiltin::MathAbs, |vm, a| unary(vm, a, math::abs)),
            ("ceil", FastBuiltin::MathCeil, |vm, a| {
                unary(vm, a, math::ceil)
            }),
            ("cos", FastBuiltin::MathCos, |vm, a| {
                unary_by_mode(vm, a, by_mode::cos)
            }),
            ("deg", FastBuiltin::MathDeg, |vm, a| unary(vm, a, math::deg)),
            ("floor", FastBuiltin::MathFloor, |vm, a| {
                unary(vm, a, math::floor)
            }),
            ("max", FastBuiltin::MathMax, |vm, a| {
                extremum(vm, a, core_math::max)
            }),
            ("min", FastBuiltin::MathMin, |vm, a| {
                extremum(vm, a, core_math::min)
            }),
            ("rad", FastBuiltin::MathRad, |vm, a| unary(vm, a, math::rad)),
            ("sin", FastBuiltin::MathSin, |vm, a| {
                unary_by_mode(vm, a, by_mode::sin)
            }),
            ("sqrt", FastBuiltin::MathSqrt, |vm, a| {
                unary(vm, a, math::sqrt)
            }),
        ],
        &[],
    )?;
    vm.set_field(table, "pi", SlotVal::number(std::f64::consts::PI))?;
    vm.set_field(table, "huge", SlotVal::number(f64::INFINITY))?;
    Ok(table)
}

fn unary(vm: &mut Vm, args: Args, f: fn(f64) -> f64) -> Result<usize, LuaError> {
    let x = vm.check_number(args, 0)?;
    vm.results_slots(&[SlotVal::canonical_number(f(x))])
}

#[inline(always)]
fn unary_by_mode(vm: &mut Vm, args: Args, f: fn(MathMode, f64) -> f64) -> Result<usize, LuaError> {
    let x = vm.check_number(args, 0)?;
    vm.results_slots(&[SlotVal::canonical_number(f(vm.limits.math_mode, x))])
}

fn binary_by_mode(
    vm: &mut Vm,
    args: Args,
    f: fn(MathMode, f64, f64) -> f64,
) -> Result<usize, LuaError> {
    let a = vm.check_number(args, 0)?;
    let b = vm.check_number(args, 1)?;
    vm.results_slots(&[SlotVal::canonical_number(f(vm.limits.math_mode, a, b))])
}

fn fmod(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let a = vm.check_number(args, 0)?;
    let b = vm.check_number(args, 1)?;
    vm.charge_fuel(fuel::math_fmod(a, b))?;
    vm.results_slots(&[SlotVal::canonical_number(math::fmod(a, b))])
}

fn log(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let x = vm.check_number(args, 0)?;
    let base = if vm.arg_slot(args, 1).is_nil() {
        None
    } else {
        Some(vm.check_number(args, 1)?)
    };
    let value = core_math::log_with_base(vm.limits.math_mode, x, base);
    vm.results_slots(&[SlotVal::canonical_number(value)])
}

fn modf(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let x = vm.check_number(args, 0)?;
    let (integer, fraction) = math::modf(x);
    vm.results_slots(&[
        SlotVal::canonical_number(integer),
        SlotVal::canonical_number(fraction),
    ])
}

fn frexp(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let x = vm.check_number(args, 0)?;
    let (mantissa, exponent) = math::frexp(x);
    vm.results_slots(&[
        SlotVal::canonical_number(mantissa),
        SlotVal::number(f64::from(exponent)),
    ])
}

fn ldexp(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let m = vm.check_number(args, 0)?;
    let e = vm.check_integer(args, 1)?;
    vm.results_slots(&[SlotVal::canonical_number(core_math::ldexp_clamped(m, e))])
}

fn extremum(vm: &mut Vm, args: Args, combine: fn(f64, f64) -> f64) -> Result<usize, LuaError> {
    vm.charge_fuel(fuel::arg_loop(args.count))?;
    let mut best = vm.check_number(args, 0)?;
    for i in 1..args.count {
        best = combine(best, vm.check_number(args, i)?);
    }
    vm.results_slots(&[SlotVal::canonical_number(best)])
}

fn random(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let unit = math::unit(vm.random.draw());
    let value = match args.count {
        0 => unit,
        1 | 2 => {
            let (low, high) = if args.count == 1 {
                (1.0, vm.check_number(args, 0)?)
            } else {
                (vm.check_number(args, 0)?, vm.check_number(args, 1)?)
            };
            core_math::random_in_range(unit, low, high)
                .map_err(|msg| vm.arg_error(args, args.count - 1, msg))?
        }
        _ => return Err(vm.error(core_math::ERR_WRONG_ARGS)),
    };
    vm.results_slots(&[SlotVal::canonical_number(value)])
}

fn randomseed(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let seed = vm.check_number(args, 0)?;
    vm.random.seed(core_math::random_seed_bits(seed));
    Ok(0)
}
