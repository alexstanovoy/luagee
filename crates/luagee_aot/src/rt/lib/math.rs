//! The `math` and `bit` libraries, over the interpreter's kernels.

use super::super::call::{Args, Entry};
use super::super::error::R;
use super::super::num::by_mode;
use super::super::num::number::math;
use super::super::value::{NIL, Value};
use super::super::{MathMode, Vm, num};

pub const FUNCTIONS: &[(&str, Entry)] = &[
    ("acos", |vm, _, a| unary_by_mode(vm, a, by_mode::acos)),
    ("asin", |vm, _, a| unary_by_mode(vm, a, by_mode::asin)),
    ("atan", |vm, _, a| unary_by_mode(vm, a, by_mode::atan)),
    ("atan2", |vm, _, a| binary_by_mode(vm, a, by_mode::atan2)),
    ("cosh", |vm, _, a| unary_by_mode(vm, a, by_mode::cosh)),
    ("exp", |vm, _, a| unary_by_mode(vm, a, by_mode::exp)),
    ("fmod", |vm, _, a| binary(vm, a, math::fmod)),
    ("frexp", frexp),
    ("ldexp", ldexp),
    ("log", log),
    ("log10", |vm, _, a| unary_by_mode(vm, a, by_mode::log10)),
    ("modf", modf),
    ("pow", |vm, _, a| binary_by_mode(vm, a, by_mode::pow)),
    ("random", random),
    ("randomseed", randomseed),
    ("sinh", |vm, _, a| unary_by_mode(vm, a, by_mode::sinh)),
    ("tan", |vm, _, a| unary_by_mode(vm, a, by_mode::tan)),
    ("tanh", |vm, _, a| unary_by_mode(vm, a, by_mode::tanh)),
    ("abs", |vm, _, a| unary(vm, a, math::abs)),
    ("ceil", |vm, _, a| unary(vm, a, math::ceil)),
    ("cos", |vm, _, a| unary_by_mode(vm, a, by_mode::cos)),
    ("deg", |vm, _, a| unary(vm, a, math::deg)),
    ("floor", |vm, _, a| unary(vm, a, math::floor)),
    ("max", |vm, _, a| fold(vm, a, num::max)),
    ("min", |vm, _, a| fold(vm, a, num::min)),
    ("rad", |vm, _, a| unary(vm, a, math::rad)),
    ("sin", |vm, _, a| unary_by_mode(vm, a, by_mode::sin)),
    ("sqrt", |vm, _, a| unary(vm, a, math::sqrt)),
];

pub const BIT: &[(&str, Entry)] = &[
    ("tohex", tohex),
    ("tobit", |vm, _, a| bits1(vm, a, |x| x)),
    ("bnot", |vm, _, a| bits1(vm, a, |x| !x)),
    ("band", |vm, _, a| bits_all(vm, a, |x, y| x & y)),
    ("bor", |vm, _, a| bits_all(vm, a, |x, y| x | y)),
    ("bxor", |vm, _, a| bits_all(vm, a, |x, y| x ^ y)),
    ("lshift", |vm, _, a| {
        shift(vm, a, |x, n| ((x as u32) << n) as i32)
    }),
    ("rshift", |vm, _, a| {
        shift(vm, a, |x, n| ((x as u32) >> n) as i32)
    }),
    ("arshift", |vm, _, a| shift(vm, a, |x, n| x >> n)),
    ("rol", |vm, _, a| shift(vm, a, i32::rotate_left)),
    ("ror", |vm, _, a| shift(vm, a, i32::rotate_right)),
    ("bswap", |vm, _, a| bits1(vm, a, i32::swap_bytes)),
];

fn unary(vm: &mut Vm, a: Args, f: fn(f64) -> f64) -> R<usize> {
    let x = vm.check_num(a, 0)?;
    vm.ret(a, &[Value::num(f(x))])
}

fn binary(vm: &mut Vm, a: Args, f: fn(f64, f64) -> f64) -> R<usize> {
    let (x, y) = (vm.check_num(a, 0)?, vm.check_num(a, 1)?);
    vm.ret(a, &[Value::num(f(x, y))])
}

fn unary_by_mode(vm: &mut Vm, a: Args, f: fn(MathMode, f64) -> f64) -> R<usize> {
    let x = vm.check_num(a, 0)?;
    vm.ret(a, &[Value::num(f(vm.x.math, x))])
}

fn binary_by_mode(vm: &mut Vm, a: Args, f: fn(MathMode, f64, f64) -> f64) -> R<usize> {
    let (x, y) = (vm.check_num(a, 0)?, vm.check_num(a, 1)?);
    vm.ret(a, &[Value::num(f(vm.x.math, x, y))])
}

fn fold(vm: &mut Vm, a: Args, f: fn(f64, f64) -> f64) -> R<usize> {
    let mut best = vm.check_num(a, 0)?;
    for i in 1..a.n {
        best = f(best, vm.check_num(a, i)?);
    }
    vm.ret(a, &[Value::num(best)])
}

fn log(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let x = by_mode::ln(vm.x.math, vm.check_num(a, 0)?);
    let value = match vm.arg(a, 1) {
        NIL => x,
        _ => num::div(x, by_mode::ln(vm.x.math, vm.check_num(a, 1)?)),
    };
    vm.ret(a, &[Value::num(value)])
}

fn modf(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let (integer, fraction) = math::modf(vm.check_num(a, 0)?);
    vm.ret(a, &[Value::num(integer), Value::num(fraction)])
}

fn frexp(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let (mantissa, exponent) = math::frexp(vm.check_num(a, 0)?);
    vm.ret(a, &[Value::num(mantissa), Value::int(i64::from(exponent))])
}

fn ldexp(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let (m, e) = (vm.check_num(a, 0)?, vm.check_int(a, 1)?);
    vm.ret(
        a,
        &[Value::num(math::ldexp(
            m,
            e.clamp(-100_000, 100_000) as i32,
        ))],
    )
}

impl Vm {
    /// `math.random()`.
    #[inline]
    pub fn random(&mut self) -> f64 {
        math::unit(self.x.random.draw())
    }

    /// `math.random(low, high)` of a range that is not empty.
    #[inline]
    pub fn random_in(&mut self, low: f64, high: f64) -> f64 {
        let span = num::add(num::sub(high, low), 1.0);
        num::add(math::floor(num::mul(self.random(), span)), low)
    }
}

fn random(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let (low, high) = match a.n {
        0 => {
            let unit = vm.random();
            return vm.ret(a, &[Value::num(unit)]);
        }
        1 => (1.0, vm.check_num(a, 0)?),
        2 => (vm.check_num(a, 0)?, vm.check_num(a, 1)?),
        _ => {
            vm.random();
            return Err(vm.error("wrong number of arguments"));
        }
    };
    let (low, high) = (math::floor(low), math::floor(high));
    if low > high {
        vm.random();
        return Err(vm.arg_error(a.n - 1, "interval is empty"));
    }
    let n = vm.random_in(low, high);
    vm.ret(a, &[Value::num(n)])
}

fn randomseed(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let seed = vm.check_num(a, 0)?;
    let seed = if seed.is_nan() { num::NAN } else { seed };
    vm.x.random.seed(seed.to_bits());
    Ok(0)
}

// --- bit -----------------------------------------------------------------------------------------------------

fn check_bits(vm: &mut Vm, a: Args, i: usize) -> R<i32> {
    Ok(num::bits(vm.check_num(a, i)?))
}

fn bits1(vm: &mut Vm, a: Args, f: fn(i32) -> i32) -> R<usize> {
    let x = check_bits(vm, a, 0)?;
    vm.ret(a, &[Value::int(i64::from(f(x)))])
}

fn bits_all(vm: &mut Vm, a: Args, f: fn(i32, i32) -> i32) -> R<usize> {
    let mut x = check_bits(vm, a, 0)?;
    for i in 1..a.n {
        x = f(x, check_bits(vm, a, i)?);
    }
    vm.ret(a, &[Value::int(i64::from(x))])
}

fn shift(vm: &mut Vm, a: Args, f: fn(i32, u32) -> i32) -> R<usize> {
    let (x, n) = (check_bits(vm, a, 0)?, check_bits(vm, a, 1)? & 31);
    vm.ret(a, &[Value::int(i64::from(f(x, n as u32)))])
}

fn tohex(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let x = check_bits(vm, a, 0)? as u32;
    let n = match vm.arg(a, 1) {
        NIL => 8,
        _ => check_bits(vm, a, 1)?,
    };
    let digits = n.unsigned_abs().min(254) as usize;
    if digits == 0 {
        return vm.ret_str(a, b"");
    }
    vm.check_length(digits)?;
    let kept = x & u32::MAX
        .checked_shr(32usize.saturating_sub(digits * 4) as u32)
        .unwrap_or(0);
    let mut text = format!("{kept:0digits$x}");
    if n < 0 {
        text.make_ascii_uppercase();
    }
    vm.ret_str(a, text.as_bytes())
}
