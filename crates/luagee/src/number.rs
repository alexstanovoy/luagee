//! Lua's numbers: IEEE-754 doubles, re-exported from `luagee_core::number`.

pub use luagee_core::number::{
    add, by_mode, div, for_in_range, format, format_int_bytes, math, modulo, mul, neg, parse, pow,
    pow_with, square_root, sub, to_array_index, to_bit, to_int32_indefinite, to_int64, to_integer,
    to_uint64, truncate,
};

pub(crate) use luagee_core::number::{
    decimal_format_fuel, default_format_fuel, fixed_format_fuel, fmod_fuel,
};

/// Pure-Rust portable IEEE 754 binary64 transcendental math routines for
/// [`crate::MathMode::Deterministic`].
pub mod det {
    pub(crate) use luagee_core::number::det::CANON_NAN;
    pub use luagee_core::number::det::{
        acos, asin, atan, atan2, cos, cosh, exp, ln, log10, pow, sin, sin_cos, sinh, tan, tanh,
    };
}

#[cfg(test)]
#[path = "number/tests_lua.rs"]
mod tests;
