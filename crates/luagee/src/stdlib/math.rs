//! The math library: every function through `number::math` (or `number::det` under [`MathMode::Deterministic`]),
//! the numeric rule's one table; `random` from the host-seeded stream.

use crate::MathMode;
use crate::number::{self, det, math};
use crate::value::SlotVal;
use crate::vm::{Args, LuaError, Vm};

macro_rules! mode_fn {
    ($deterministic:expr, $name:expr, $wrap:ident, $det:path, $native:path) => {
        (
            $name,
            if $deterministic {
                |vm, args| $wrap(vm, args, $det)
            } else {
                |vm, args| $wrap(vm, args, $native)
            },
        )
    };
    ($deterministic:expr, $function:ident) => {
        mode_fn!(
            $deterministic,
            stringify!($function),
            unary,
            det::$function,
            math::$function
        )
    };
}

pub(super) fn open(vm: &mut Vm) -> Result<(), LuaError> {
    let deterministic = vm.limits.math_mode == MathMode::Deterministic;
    let table = vm.library(
        "math",
        &[
            ("abs", |vm, a| unary(vm, a, math::abs)),
            mode_fn!(deterministic, acos),
            mode_fn!(deterministic, asin),
            mode_fn!(deterministic, atan),
            mode_fn!(deterministic, "atan2", binary, det::atan2, math::atan2),
            ("ceil", |vm, a| unary(vm, a, math::ceil)),
            mode_fn!(deterministic, cos),
            mode_fn!(deterministic, cosh),
            ("deg", |vm, a| unary(vm, a, math::deg)),
            mode_fn!(deterministic, exp),
            ("floor", |vm, a| unary(vm, a, math::floor)),
            ("fmod", fmod),
            ("frexp", frexp),
            ("ldexp", ldexp),
            mode_fn!(deterministic, "log", log_with, det::ln, math::ln),
            mode_fn!(deterministic, log10),
            ("max", |vm, a| extremum(vm, a, |x, best| x > best)),
            ("min", |vm, a| extremum(vm, a, |x, best| x < best)),
            ("modf", modf),
            mode_fn!(deterministic, "pow", binary, det::pow, number::pow),
            ("rad", |vm, a| unary(vm, a, math::rad)),
            ("random", random),
            ("randomseed", randomseed),
            mode_fn!(deterministic, sin),
            mode_fn!(deterministic, sinh),
            ("sqrt", |vm, a| unary(vm, a, math::sqrt)),
            mode_fn!(deterministic, tan),
            mode_fn!(deterministic, tanh),
        ],
    )?;
    vm.set_field(table, "pi", SlotVal::Number(std::f64::consts::PI))?;
    vm.set_field(table, "huge", SlotVal::Number(f64::INFINITY))?;
    Ok(())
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
    let bits = if vm.limits.math_mode == MathMode::Deterministic && seed.is_nan() {
        det::CANON_NAN.to_bits()
    } else {
        seed.to_bits()
    };
    vm.random.seed(bits);
    Ok(0)
}
