//! The `math` and `bit` libraries over `luagee_core`'s kernels and fuel formulas.

use luagee_core::{bit as core_bit, fuel, math as core_math};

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
    ("fmod", fmod),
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
    ("max", |vm, _, a| fold(vm, a, core_math::max)),
    ("min", |vm, _, a| fold(vm, a, core_math::min)),
    ("rad", |vm, _, a| unary(vm, a, math::rad)),
    ("sin", |vm, _, a| unary_by_mode(vm, a, by_mode::sin)),
    ("sqrt", |vm, _, a| unary(vm, a, math::sqrt)),
];

pub const BIT: &[(&str, Entry)] = &[
    ("tohex", tohex),
    ("tobit", |vm, _, a| bits1(vm, a, core_bit::tobit)),
    ("bnot", |vm, _, a| bits1(vm, a, core_bit::bnot)),
    ("band", |vm, _, a| bits_all(vm, a, core_bit::band)),
    ("bor", |vm, _, a| bits_all(vm, a, core_bit::bor)),
    ("bxor", |vm, _, a| bits_all(vm, a, core_bit::bxor)),
    ("lshift", |vm, _, a| shift(vm, a, core_bit::lshift)),
    ("rshift", |vm, _, a| shift(vm, a, core_bit::rshift)),
    ("arshift", |vm, _, a| shift(vm, a, core_bit::arshift)),
    ("rol", |vm, _, a| shift(vm, a, core_bit::rol)),
    ("ror", |vm, _, a| shift(vm, a, core_bit::ror)),
    ("bswap", |vm, _, a| bits1(vm, a, core_bit::bswap)),
];

fn unary(vm: &mut Vm, a: Args, f: fn(f64) -> f64) -> R<usize> {
    let x = vm.check_num(a, 0)?;
    vm.ret(a, &[Value::num(f(x))])
}

fn unary_by_mode(vm: &mut Vm, a: Args, f: fn(MathMode, f64) -> f64) -> R<usize> {
    let x = vm.check_num(a, 0)?;
    vm.ret(a, &[Value::num(f(vm.x.math, x))])
}

fn binary_by_mode(vm: &mut Vm, a: Args, f: fn(MathMode, f64, f64) -> f64) -> R<usize> {
    let (x, y) = (vm.check_num(a, 0)?, vm.check_num(a, 1)?);
    vm.ret(a, &[Value::num(f(vm.x.math, x, y))])
}

fn fmod(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let (x, y) = (vm.check_num(a, 0)?, vm.check_num(a, 1)?);
    let r = vm.math_fmod(x, y)?;
    vm.ret(a, &[Value::num(r)])
}

fn fold(vm: &mut Vm, a: Args, f: fn(f64, f64) -> f64) -> R<usize> {
    vm.pay(fuel::arg_loop(a.n))?;
    let mut best = vm.check_num(a, 0)?;
    for i in 1..a.n {
        best = f(best, vm.check_num(a, i)?);
    }
    vm.ret(a, &[Value::num(best)])
}

fn log(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let x = vm.check_num(a, 0)?;
    let base = match vm.arg(a, 1) {
        NIL => None,
        _ => Some(vm.check_num(a, 1)?),
    };
    let value = core_math::log_with_base(vm.x.math, x, base);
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
    vm.ret(a, &[Value::num(core_math::ldexp_clamped(m, e))])
}

impl Vm {
    /// `math.fmod(a, b)` paying exponent-separation fuel when counting fuel.
    #[inline]
    pub fn math_fmod(&mut self, a: f64, b: f64) -> R<f64> {
        self.pay(fuel::math_fmod(a, b))?;
        Ok(math::fmod(a, b))
    }

    /// `math.random()`.
    #[inline]
    pub fn random(&mut self) -> f64 {
        math::unit(self.x.random.draw())
    }

    /// `math.random(low, high)` of a range that is not empty.
    #[inline]
    pub fn random_in(&mut self, low: f64, high: f64) -> f64 {
        core_math::random_in_floored(self.random(), low, high)
    }
}

fn random(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let unit = vm.random();
    let value = match a.n {
        0 => unit,
        1 | 2 => {
            let (low, high) = if a.n == 1 {
                (1.0, vm.check_num(a, 0)?)
            } else {
                (vm.check_num(a, 0)?, vm.check_num(a, 1)?)
            };
            core_math::random_in_range(unit, low, high).map_err(|msg| vm.arg_error(a.n - 1, msg))?
        }
        _ => return Err(vm.error(core_math::ERR_WRONG_ARGS)),
    };
    vm.ret(a, &[Value::num(value)])
}

fn randomseed(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let seed = vm.check_num(a, 0)?;
    vm.x.random.seed(core_math::random_seed_bits(seed));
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
    vm.pay(fuel::arg_loop(a.n))?;
    let mut x = check_bits(vm, a, 0)?;
    for i in 1..a.n {
        x = f(x, check_bits(vm, a, i)?);
    }
    vm.ret(a, &[Value::int(i64::from(x))])
}

fn shift(vm: &mut Vm, a: Args, f: fn(i32, i32) -> i32) -> R<usize> {
    let (x, n) = (check_bits(vm, a, 0)?, check_bits(vm, a, 1)?);
    vm.ret(a, &[Value::int(i64::from(f(x, n)))])
}

fn tohex(vm: &mut Vm, _: Value, a: Args) -> R<usize> {
    let x = check_bits(vm, a, 0)? as u32;
    let n = match vm.arg(a, 1) {
        NIL => 8,
        _ => check_bits(vm, a, 1)?,
    };
    let (digits, upper) = core_bit::tohex_spec(n);
    if digits == 0 {
        return vm.ret_str(a, b"");
    }
    vm.pay(fuel::bit_tohex(digits))?;
    let mut buf = [0u8; core_bit::MAX_HEX_DIGITS];
    let text = core_bit::format_tohex(x, digits, upper, &mut buf);
    vm.ret_str(a, text)
}
