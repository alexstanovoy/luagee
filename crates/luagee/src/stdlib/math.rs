//! The math library: every function through `number::math` (or `number::det` under [`MathMode::Deterministic`]),
//! the numeric rule's one table; `random` from the host-seeded stream.

use crate::MathMode;
use crate::number::{self, det, math};
use crate::value::SlotVal;
use crate::vm::{Args, LuaError, Vm};

macro_rules! unary_mode {
    ($deterministic:expr, $function:ident) => {
        (
            stringify!($function),
            if $deterministic {
                |vm, args| unary(vm, args, det::$function)
            } else {
                |vm, args| unary(vm, args, math::$function)
            },
        )
    };
}

pub(super) fn open(vm: &mut Vm) -> Result<(), LuaError> {
    let deterministic = vm.limits.math_mode == MathMode::Deterministic;
    let table = vm.library(
        "math",
        &[
            ("abs", |vm, a| unary(vm, a, math::abs)),
            unary_mode!(deterministic, acos),
            unary_mode!(deterministic, asin),
            unary_mode!(deterministic, atan),
            ("atan2", if deterministic { atan2_det } else { atan2 }),
            ("ceil", |vm, a| unary(vm, a, math::ceil)),
            unary_mode!(deterministic, cos),
            unary_mode!(deterministic, cosh),
            ("deg", |vm, a| unary(vm, a, math::deg)),
            unary_mode!(deterministic, exp),
            ("floor", |vm, a| unary(vm, a, math::floor)),
            ("fmod", fmod),
            ("frexp", frexp),
            ("ldexp", ldexp),
            ("log", if deterministic { log_det } else { log }),
            unary_mode!(deterministic, log10),
            ("max", max),
            ("min", min),
            ("modf", modf),
            ("pow", if deterministic { pow_det } else { pow }),
            ("rad", |vm, a| unary(vm, a, math::rad)),
            ("random", random),
            ("randomseed", randomseed),
            unary_mode!(deterministic, sin),
            unary_mode!(deterministic, sinh),
            ("sqrt", |vm, a| unary(vm, a, math::sqrt)),
            unary_mode!(deterministic, tan),
            unary_mode!(deterministic, tanh),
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

fn atan2(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let y = vm.check_number(args, 0)?;
    let x = vm.check_number(args, 1)?;
    vm.results_slots(&[SlotVal::Number(math::atan2(y, x))])
}

fn atan2_det(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let y = vm.check_number(args, 0)?;
    let x = vm.check_number(args, 1)?;
    vm.results_slots(&[SlotVal::Number(det::atan2(y, x))])
}

fn fmod(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let a = vm.check_number(args, 0)?;
    let b = vm.check_number(args, 1)?;
    vm.charge_fuel(number::fmod_fuel(a, b))?;
    vm.results_slots(&[SlotVal::Number(math::fmod(a, b))])
}

fn pow(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let a = vm.check_number(args, 0)?;
    let b = vm.check_number(args, 1)?;
    vm.results_slots(&[SlotVal::Number(number::pow(a, b))])
}

fn pow_det(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    let a = vm.check_number(args, 0)?;
    let b = vm.check_number(args, 1)?;
    vm.results_slots(&[SlotVal::Number(det::pow(a, b))])
}

fn log(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    log_with(vm, args, math::ln)
}

fn log_det(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    log_with(vm, args, det::ln)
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

fn max(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    vm.charge_fuel(args.count as u64 / 4)?;
    let mut best = vm.check_number(args, 0)?;
    for i in 1..args.count {
        let x = vm.check_number(args, i)?;
        if x > best {
            best = x;
        }
    }
    vm.results_slots(&[SlotVal::Number(best)])
}

fn min(vm: &mut Vm, args: Args) -> Result<usize, LuaError> {
    vm.charge_fuel(args.count as u64 / 4)?;
    let mut best = vm.check_number(args, 0)?;
    for i in 1..args.count {
        let x = vm.check_number(args, i)?;
        if x < best {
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
