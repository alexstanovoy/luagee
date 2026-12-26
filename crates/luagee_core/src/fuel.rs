//! The fuel a call has left, which limit ends it, and shared dynamic fuel-price formulas used by both the interpreter
//! and the ahead-of-time runtime.

use crate::Limit;
use crate::format::Spec;
use crate::number;

/// Bytes copied, scanned, or hashed per unit of fuel.
pub const BYTES_PER_FUEL: usize = 16;

/// Stack/table values moved or inspected per unit of fuel.
pub const VALUES_PER_FUEL: usize = 8;

/// Variadic native arguments processed per unit of fuel.
const ARGS_PER_FUEL: usize = 4;

/// Source bytes loaded/compiled per unit of fuel.
pub const SOURCE_BYTES_PER_FUEL: usize = 4;

/// Fuel charged per upvalue captured when compiling or checking nested functions.
pub const CAPTURE_FUEL: u64 = 4;

/// Bytes of a `goto` label name per unit of fuel when propagating across blocks.
const GOTO_NAME_BYTES_PER_FUEL: usize = 8;

/// The fuel left and which limit runs out with it.
#[derive(Clone, Copy, Debug)]
pub struct Fuel {
    pub left: u64,
    /// Which limit runs out when `left` does.
    pub limit: Limit,
}

impl Fuel {
    /// Spends `amount`, or spends everything and fails when less is left.
    #[inline]
    pub fn spend(&mut self, amount: u64) -> Result<(), Limit> {
        if self.left < amount {
            return Err(self.exhaust());
        }
        self.left -= amount;
        Ok(())
    }

    /// The units of work, at `per_fuel` units a fuel, that the fuel left pays for, the part of a fuel that a price of
    /// `units / per_fuel` (rounded down) leaves free included.
    #[inline]
    #[must_use]
    pub fn affordable(&self, per_fuel: usize) -> usize {
        usize::try_from(self.left).map_or(usize::MAX, |left| {
            left.saturating_mul(per_fuel).saturating_add(per_fuel - 1)
        })
    }

    /// Ends the call: nothing is left.
    pub fn exhaust(&mut self) -> Limit {
        self.left = 0;
        self.limit
    }
}

/// Fuel for copying or scanning `bytes` bytes (`bytes / 16`).
#[inline]
#[must_use]
pub const fn copy_bytes(bytes: usize) -> u64 {
    (bytes / BYTES_PER_FUEL) as u64
}

/// Fuel for moving or scanning `count` values or slots (`count / 8`).
#[inline]
#[must_use]
pub const fn copy_values(count: usize) -> u64 {
    (count / VALUES_PER_FUEL) as u64
}

/// Fuel for looping over `count` variadic native arguments (`count / 4`).
#[inline]
#[must_use]
pub const fn arg_loop(count: usize) -> u64 {
    (count / ARGS_PER_FUEL) as u64
}

/// Fuel for `math.fmod(a, b)` proportional to exponent separation.
#[inline]
#[must_use]
pub fn math_fmod(a: f64, b: f64) -> u64 {
    number::fmod_fuel(a, b)
}

/// Fuel for `bit.tohex` digit rendering (`digits / 8`).
#[inline]
#[must_use]
pub const fn bit_tohex(digits: usize) -> u64 {
    (digits / 8) as u64
}

/// Fuel for returning `count` byte results from `string.byte`.
#[inline]
#[must_use]
pub const fn string_byte(count: usize) -> u64 {
    count as u64
}

/// Fuel for scanning a pattern to determine whether it is plain (`pattern_len / 16`).
#[inline]
#[must_use]
pub const fn string_plain_scan(pattern_len: usize) -> u64 {
    copy_bytes(pattern_len)
}

/// Fuel for plain substring search (`(haystack_len + needle_len) / 16`).
#[inline]
#[must_use]
pub const fn string_plain_find(haystack_len: usize, needle_len: usize) -> u64 {
    copy_bytes(haystack_len.saturating_add(needle_len))
}

/// Fuel for scanning a `string.format` template (`template_len / 16`).
#[inline]
#[must_use]
pub const fn string_format_template(template_len: usize) -> u64 {
    copy_bytes(template_len)
}

/// Fuel for formatting one numeric item in `string.format` (decimal/fixed exponent work + width/precision padding).
#[inline]
#[must_use]
pub fn string_format_number(n: f64, conversion: u8, spec: &Spec) -> u64 {
    let rendering = spec.width.max(spec.precision.unwrap_or(0)) as u64 / 8;
    let conversion_fuel = match conversion {
        b'd' | b'i' | b'u' | b'o' | b'x' | b'X' | b'c' => 4,
        b'a' | b'A' => 7,
        b'f' | b'F' if n.is_finite() => {
            5 + number::fixed_format_fuel(n, spec.precision.unwrap_or(6))
        }
        b'e' | b'E' if n.is_finite() => {
            8 + number::decimal_format_fuel(n, spec.precision.unwrap_or(6))
        }
        b'g' | b'G' if n.is_finite() => {
            10 + number::decimal_format_fuel(n, spec.precision.unwrap_or(6))
        }
        _ => 4,
    };
    conversion_fuel + rendering
}

/// Fuel for `%q` escaping in `string.format` (`3 + len / 4`).
#[inline]
#[must_use]
pub const fn string_format_quote(len: usize) -> u64 {
    3 + (len as u64 / 4)
}

/// Fuel for `%p` formatting in `string.format`.
#[inline]
#[must_use]
pub const fn string_format_pointer() -> u64 {
    4
}

/// Fuel for `%s` formatting in `string.format`.
#[inline]
#[must_use]
pub const fn string_format_string() -> u64 {
    1
}

/// Fuel for scanning a `string.gsub` replacement template (`len / 4`).
#[inline]
#[must_use]
pub const fn string_gsub_replacement(len: usize) -> u64 {
    (len / 4) as u64
}

/// Fuel for scanning `slots` table slots (`table.clear`, `nkeys`, `isempty`, `isarray`, `maxn`, `clone`).
#[inline]
#[must_use]
pub const fn table_slots_scan(slots: usize) -> u64 {
    copy_values(slots)
}

/// Upfront shift fuel for `table.insert(t, position, value)` when `position <= len`.
#[inline]
#[must_use]
pub const fn table_insert_shifts(len: i64, position: i64) -> u64 {
    let span = len as i128 - position as i128 + 1;
    if span <= 0 {
        0
    } else if span > u64::MAX as i128 {
        u64::MAX
    } else {
        span as u64
    }
}

/// Total shift + write fuel for `table.remove` shifting `moves` elements plus clearing the tail slot.
#[inline]
#[must_use]
pub(crate) const fn table_remove_shifts(moves: u64) -> u64 {
    moves.saturating_mul(2).saturating_add(1)
}

/// Fuel for `unpack` pushing `count` values.
#[inline]
#[must_use]
pub const fn table_unpack(count: usize) -> u64 {
    count as u64
}

/// Per-item fuel for `table.concat`.
#[inline]
#[must_use]
pub const fn table_concat_item() -> u64 {
    1
}

/// Fuel for `tonumber(s, base)` with explicit base (`len / 16`).
#[inline]
#[must_use]
pub const fn base_tonumber_base(len: usize) -> u64 {
    copy_bytes(len)
}

/// Fuel for validating/looking up a module name (`1 + len / 16`).
#[inline]
#[must_use]
pub const fn base_module_name(len: usize) -> u64 {
    1 + copy_bytes(len)
}

/// Fuel for loading `len` bytes of Lua source (`len / 4`).
#[inline]
#[must_use]
pub const fn base_load_source(len: usize) -> u64 {
    (len / SOURCE_BYTES_PER_FUEL) as u64
}

/// Fuel for relocating `live_len` bytes in a `string.buffer` (`1 + live_len / 16`).
#[inline]
#[must_use]
pub const fn buffer_relocate(live_len: usize) -> u64 {
    1 + copy_bytes(live_len)
}

/// Upfront header fuel for building a `string.buffer` dictionary of `len` entries (`1 + len / 8`).
#[inline]
#[must_use]
pub const fn buffer_dict_header(len: usize) -> u64 {
    1 + copy_values(len)
}

/// Fuel for returning `count` values from `select` (`count / 8`).
#[inline]
#[must_use]
pub const fn select_results(count: usize) -> u64 {
    copy_values(count)
}

/// Fuel for propagating `goto_count` pending gotos for a label of `name_len` bytes across a block boundary.
#[inline]
#[must_use]
pub const fn compile_goto_propagate(goto_count: usize, name_len: usize) -> u64 {
    (goto_count + name_len / GOTO_NAME_BYTES_PER_FUEL) as u64
}

/// Fuel for capturing one upvalue across a nested function boundary.
#[inline]
#[must_use]
pub const fn compile_capture() -> u64 {
    CAPTURE_FUEL
}

#[cfg(test)]
mod tests {
    use super::{
        Fuel, arg_loop, base_load_source, base_module_name, bit_tohex, compile_capture,
        compile_goto_propagate, copy_bytes, copy_values, string_format_quote, table_insert_shifts,
        table_remove_shifts,
    };
    use crate::Limit;

    /// The units the fuel left pays for are exactly those whose price, rounded down, the fuel left covers.
    #[test]
    fn affordable_work_is_what_a_rounded_down_price_pays_for() {
        for left in 0..10 {
            for per_fuel in [1, 4, 8, 16] {
                let fuel = Fuel {
                    left,
                    limit: Limit::FuelPerCall,
                };
                let units = fuel.affordable(per_fuel);
                assert!(
                    (units / per_fuel) as u64 <= left,
                    "{left} fuel, {per_fuel} a fuel: {units} units"
                );
                assert!(
                    ((units + 1) / per_fuel) as u64 > left,
                    "{left} fuel, {per_fuel} a fuel: {units} units"
                );
            }
        }
    }

    #[test]
    fn dynamic_fuel_formulas_handle_boundaries() {
        assert_eq!(copy_bytes(15), 0);
        assert_eq!(copy_bytes(16), 1);
        assert_eq!(copy_values(7), 0);
        assert_eq!(copy_values(8), 1);
        assert_eq!(arg_loop(3), 0);
        assert_eq!(arg_loop(4), 1);
        assert_eq!(bit_tohex(254), 31);
        assert_eq!(string_format_quote(0), 3);
        assert_eq!(string_format_quote(256), 67);
        assert_eq!(table_insert_shifts(10, 11), 0);
        assert_eq!(table_insert_shifts(10, 10), 1);
        assert_eq!(
            table_insert_shifts(0, -1_000_000_000_000_000),
            1_000_000_000_000_001
        );
        assert_eq!(table_insert_shifts(i64::MAX, i64::MIN), u64::MAX);
        assert_eq!(table_remove_shifts(0), 1);
        assert_eq!(table_remove_shifts(5), 11);
        assert_eq!(base_module_name(0), 1);
        assert_eq!(base_load_source(100), 25);
        assert_eq!(compile_capture(), 4);
        assert_eq!(compile_goto_propagate(10, 16), 12);
    }
}
