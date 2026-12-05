//! The math library: every function through `number::math` (or `number::det` under [`MathMode::Deterministic`]),
//! the numeric rule's one table; `random` from the host-seeded stream.

use crate::MathMode;
use crate::heap::FastBuiltin;
use crate::number::{self, det, math};
use crate::value::{LocalHandle, SlotVal};
use crate::vm::{Args, LuaError, Vm};

macro_rules! mode_fn {
    ($name:expr, $wrap:ident, $det:path, $native:path) => {
        (
            $name,
            (|vm: &mut Vm, args: Args| {
                if vm.limits.math_mode == MathMode::Deterministic {
                    $wrap(vm, args, $det)
                } else {
                    $wrap(vm, args, $native)
                }
            }) as super::Native,
        )
    };
    ($function:ident) => {
        mode_fn!(
            stringify!($function),
            unary,
            det::$function,
            math::$function
        )
    };
}

pub(super) fn open(vm: &mut Vm) -> Result<LocalHandle, LuaError> {
    let table = vm.library_with_fast(
        "math",
        &[
            mode_fn!(acos),
            mode_fn!(asin),
            mode_fn!(atan),
            mode_fn!("atan2", binary, det::atan2, math::atan2),
            mode_fn!(cosh),
            mode_fn!(exp),
            ("fmod", fmod),
            ("frexp", frexp),
            ("ldexp", ldexp),
            mode_fn!("log", log_with, det::ln, math::ln),
            mode_fn!(log10),
            ("modf", modf),
            mode_fn!("pow", binary, det::pow, number::pow),
            ("random", random),
            ("randomseed", randomseed),
            mode_fn!(sinh),
            mode_fn!(tan),
            mode_fn!(tanh),
        ],
        &[
            ("abs", FastBuiltin::MathAbs, |vm, a| unary(vm, a, math::abs)),
            ("ceil", FastBuiltin::MathCeil, |vm, a| {
                unary(vm, a, math::ceil)
            }),
            ("cos", FastBuiltin::MathCos, mode_fn!(cos).1),
            ("deg", FastBuiltin::MathDeg, |vm, a| unary(vm, a, math::deg)),
            ("floor", FastBuiltin::MathFloor, |vm, a| {
                unary(vm, a, math::floor)
            }),
            ("max", FastBuiltin::MathMax, |vm, a| {
                extremum(vm, a, |x, best| x > best)
            }),
            ("min", FastBuiltin::MathMin, |vm, a| {
                extremum(vm, a, |x, best| x < best)
            }),
            ("rad", FastBuiltin::MathRad, |vm, a| unary(vm, a, math::rad)),
            ("sin", FastBuiltin::MathSin, mode_fn!(sin).1),
            ("sqrt", FastBuiltin::MathSqrt, |vm, a| {
                unary(vm, a, math::sqrt)
            }),
        ],
        &[],
    )?;
    vm.set_field(table, "pi", SlotVal::Number(std::f64::consts::PI))?;
    vm.set_field(table, "huge", SlotVal::Number(f64::INFINITY))?;
    Ok(table)
}

fn unary(vm: &mut Vm, args: Args, f: fn(f64) -> f64) -> Result<usize, LuaError> {
    let x = vm.check_number(args, 0)?;
    vm.results_slots(&[SlotVal::Number(f(x))])
}

fn binary(vm: &mut Vm, args: Args, f: fn(f64, f64) -> f64) -> Result<usize, LuaError> {
    let a = vm.check_number(args, 0)?;
    let b = vm.check_number(args, 1)?;
    vm.results_slots(&[SlotVal::Number(f(a, b))])
}

fn fmod(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let a = vm.check_number(args, 0)?;
    let b = vm.check_number(args, 1)?;
    vm.charge_fuel(number::fmod_fuel(a, b))?;
    vm.results_slots(&[SlotVal::Number(math::fmod(a, b))])
}

fn log_with(vm: &mut Vm, args: Args, ln: fn(f64) -> f64) -> Result<usize, LuaError> {
    let x = vm.check_number(args, 0)?;
    let value = match vm.arg_slot(args, 1) {
        SlotVal::Nil => ln(x),
        _ => {
            let base = vm.check_number(args, 1)?;
            number::div(ln(x), ln(base))
        }
    };
    vm.results_slots(&[SlotVal::Number(value)])
}

fn modf(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let x = vm.check_number(args, 0)?;
    let (integer, fraction) = math::modf(x);
    vm.results_slots(&[SlotVal::Number(integer), SlotVal::Number(fraction)])
}

fn frexp(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let x = vm.check_number(args, 0)?;
    let (mantissa, exponent) = math::frexp(x);
    vm.results_slots(&[
        SlotVal::Number(mantissa),
        SlotVal::Number(f64::from(exponent)),
    ])
}

fn ldexp(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let m = vm.check_number(args, 0)?;
    let e = vm.check_integer(args, 1)?;
    let e = i32::try_from(e.clamp(-100_000, 100_000)).expect("clamped into i32");
    vm.results_slots(&[SlotVal::Number(math::ldexp(m, e))])
}

fn extremum(vm: &mut Vm, args: Args, better: fn(f64, f64) -> bool) -> Result<usize, LuaError> {
    vm.charge_fuel(args.count as u64 / 4)?;
    let mut best = vm.check_number(args, 0)?;
    for i in 1..args.count {
        let x = vm.check_number(args, i)?;
        if better(x, best) {
            best = x;
        }
    }
    vm.results_slots(&[SlotVal::Number(best)])
}

fn random(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let unit = math::unit(vm.random.next());
    let value = match args.count {
        0 => unit,
        1 | 2 => {
            let (low, high) = if args.count == 1 {
                (1.0, vm.check_number(args, 0)?)
            } else {
                (vm.check_number(args, 0)?, vm.check_number(args, 1)?)
            };
            let (low, high) = (math::floor(low), math::floor(high));
            if low > high {
                return Err(vm.arg_error(args, args.count - 1, "interval is empty"));
            }
            // floor(unit * (high - low + 1)) + low
            let span = number::add(number::sub(high, low), 1.0);
            number::add(math::floor(number::mul(unit, span)), low)
        }
        _ => return Err(vm.error("wrong number of arguments")),
    };
    vm.results_slots(&[SlotVal::Number(value)])
}

fn randomseed(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let seed = vm.check_number(args, 0)?;
    let bits = if seed.is_nan() {
        det::CANON_NAN.to_bits()
    } else {
        seed.to_bits()
    };
    vm.random.seed(bits);
    Ok(0)
}
