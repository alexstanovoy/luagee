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

/// Canonical creation cost of a Lua table (independent of Rust `size_of`).
pub const TABLE_COST: u64 = 4;

/// Canonical creation cost of a Lua closure (independent of Rust `size_of`).
pub const CLOSURE_COST: u64 = 4;

/// Canonical creation cost of one captured-local upvalue cell (charged statically from the shared AST).
pub const CELL_COST: u64 = 1;

/// Canonical creation cost of a coroutine thread and its initial stack (independent of Rust `size_of`).
pub const THREAD_COST: u64 = 16;

/// Canonical creation cost of a `string.buffer` userdata (independent of Rust `size_of`).
pub const BUFFER_COST: u64 = 10;

/// Canonical creation cost of a userdata or proxy object (independent of Rust `size_of`).
pub const USERDATA_COST: u64 = 8;

/// Canonical creation cost of a host-allocated string (`Vm::new_string`).
pub const STRING_COST: u64 = 4;

/// Canonical call cost of `error(value [, level])`.
pub const ERROR_COST: u64 = 4;

/// Canonical cost of `debug.getinfo` (frame/function inspection plus 7-key result table).
pub const DEBUG_GETINFO_COST: u64 = 16;

/// Byte length above which string `==` / `~=` / `rawequal` comparisons pay `copy_bytes(len)` (even for identical
/// objects, so interning/pointer identity never leaks through fuel).
pub const LONG_STRING_THRESHOLD: usize = 38;

/// Incremental byte-copy fuel accumulator (`BYTES_PER_FUEL = 16` bytes per fuel), shared across `VmBuf` and `Text`.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct ByteFuel {
    uncharged: usize,
}

impl ByteFuel {
    #[inline]
    #[must_use]
    pub const fn new() -> Self {
        Self { uncharged: 0 }
    }

    /// Accumulates `added` bytes and returns the whole fuel units now due (keeping the remainder `< 16`).
    #[inline]
    pub fn add(&mut self, added: usize) -> u64 {
        let acc = self.uncharged.saturating_add(added);
        self.uncharged = acc % BYTES_PER_FUEL;
        (acc / BYTES_PER_FUEL) as u64
    }

    /// Resets the uncharged remainder to zero.
    #[inline]
    pub fn reset(&mut self) {
        self.uncharged = 0;
    }
}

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

/// Fuel for extending a table constructor with an open trailing multi-result (`count / 2`).
#[inline]
#[must_use]
pub const fn open_table_extend(count: usize) -> u64 {
    (count / 2) as u64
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

/// Dynamic fuel for copying `captures` upvalue cells when instantiating a closure (`captures / 8`).
#[inline]
#[must_use]
pub const fn closure_captures(captures: usize) -> u64 {
    copy_values(captures)
}

/// Fuel for comparing two Lua strings for equality (`==`, `~=`, `rawequal`).
/// Equal-length strings longer than `LONG_STRING_THRESHOLD` (38 bytes) always pay `copy_bytes(len)`, including
/// when both operands refer to the exact same object.
#[inline]
#[must_use]
pub const fn string_long_eq(len_a: usize, len_b: usize) -> u64 {
    if len_a == len_b && len_a > LONG_STRING_THRESHOLD {
        copy_bytes(len_a)
    } else {
        0
    }
}

/// Canonical fuel for `table.new(array, hash)` using clamped logical slot hints (zero Rust `size_of` dependence).
#[inline]
#[must_use]
pub fn table_new(array: usize, hash: usize) -> u64 {
    let hash_cap = if hash == 0 {
        0
    } else {
        hash.next_power_of_two().max(4)
    };
    TABLE_COST
        .saturating_add(array as u64)
        .saturating_add((hash_cap as u64).saturating_mul(2))
}

/// Canonical allocation/copy fuel for `table.clone` after scanning slots (zero Rust `size_of` dependence).
#[inline]
#[must_use]
pub fn table_clone(array_end: usize, live_hash: usize) -> u64 {
    let hash_cap = if live_hash == 0 {
        0
    } else {
        crate::table::rehash_hash_capacity(live_hash, 0).unwrap_or(live_hash)
    };
    TABLE_COST
        .saturating_add(array_end as u64)
        .saturating_add((hash_cap as u64).saturating_mul(2))
}

/// Fuel for parsing/coercing a string of `len` bytes as a decimal/hex Lua number (`1 + len / 16`).
#[inline]
#[must_use]
pub const fn coerce_number(len: usize) -> u64 {
    1 + copy_bytes(len)
}

/// Fuel for prepending a `chunk:line: ` location prefix onto an error string of `len` bytes (`len / 16`).
#[inline]
#[must_use]
pub const fn error_prefix(len: usize) -> u64 {
    copy_bytes(len)
}

/// Fuel for formatting an operand or callee identifier of `name_len` bytes into an error message (`name_len / 16`).
#[inline]
#[must_use]
pub const fn error_name(name_len: usize) -> u64 {
    copy_bytes(name_len)
}

/// Per-frame fuel for `debug.traceback`.
#[inline]
#[must_use]
pub const fn debug_traceback_frame() -> u64 {
    8
}

/// Canonical fuel for `string.buffer.new` with effective initial capacity `hint` bytes.
#[inline]
#[must_use]
pub const fn buffer_new(hint: usize) -> u64 {
    BUFFER_COST.saturating_add(copy_bytes(hint))
}

/// Fuel charged when host code invokes a Lua/native entry point with `argc` arguments (`1 + argc / 8`).
#[inline]
#[must_use]
pub const fn host_call_entry(argc: usize) -> u64 {
    1 + copy_values(argc)
}

/// Fuel charged when reentrant host `call` exports `count` results (`1 + count / 8`).
#[inline]
#[must_use]
pub const fn host_call_results(count: usize) -> u64 {
    1 + copy_values(count)
}

/// Fuel for transferring `count` values across a coroutine `resume` / `yield` boundary (`count / 8`).
#[inline]
#[must_use]
pub const fn coroutine_transfer(count: usize) -> u64 {
    copy_values(count)
}

/// Fuel for scanning a string written to a table's `__mode` field (`len / 16`).
#[inline]
#[must_use]
pub const fn weak_mode_cost(len: usize) -> u64 {
    copy_bytes(len)
}

/// Objects swept, and bytes marked, for one unit of fuel.
const COLLECTED_OBJECTS: usize = 4;
const COLLECTED_BYTES: usize = 256;

/// A whole collection that a program asks for, before it begins: it looks at every slot and at the values in use.
#[inline]
#[must_use]
pub const fn collection(slots: usize, bytes: usize) -> u64 {
    (slots / COLLECTED_OBJECTS + bytes / COLLECTED_BYTES) as u64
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

    #[test]
    fn canonical_wave5_formulas_and_byte_accumulator() {
        use super::{
            BUFFER_COST, ByteFuel, LONG_STRING_THRESHOLD, TABLE_COST, buffer_new, closure_captures,
            coerce_number, coroutine_transfer, host_call_entry, host_call_results, string_long_eq,
            table_clone, table_new,
        };

        assert_eq!(
            string_long_eq(LONG_STRING_THRESHOLD, LONG_STRING_THRESHOLD),
            0
        );
        assert_eq!(
            string_long_eq(LONG_STRING_THRESHOLD + 1, LONG_STRING_THRESHOLD + 1),
            2
        );
        assert_eq!(
            string_long_eq(LONG_STRING_THRESHOLD + 1, LONG_STRING_THRESHOLD + 2),
            0
        );
        assert_eq!(string_long_eq(160, 160), 10);

        let mut acc = ByteFuel::new();
        assert_eq!(acc.add(10), 0);
        assert_eq!(acc.add(6), 1);
        assert_eq!(acc.add(33), 2);
        assert_eq!(acc.add(15), 1);
        acc.reset();
        assert_eq!(acc.add(15), 0);

        assert_eq!(table_new(0, 0), TABLE_COST);
        assert_eq!(table_new(10, 0), TABLE_COST + 10);
        assert_eq!(table_new(0, 1), TABLE_COST + 8);
        assert_eq!(table_new(0, 4096), TABLE_COST + 8192);
        assert_eq!(table_clone(0, 0), TABLE_COST);
        assert_eq!(table_clone(10, 4), TABLE_COST + 10 + 8);
        assert_eq!(buffer_new(0), BUFFER_COST);
        assert_eq!(buffer_new(4096), BUFFER_COST + 256);
        assert_eq!(coerce_number(0), 1);
        assert_eq!(coerce_number(32), 3);
        assert_eq!(closure_captures(56), 7);
        assert_eq!(host_call_entry(0), 1);
        assert_eq!(host_call_entry(16), 3);
        assert_eq!(host_call_results(16), 3);
        assert_eq!(coroutine_transfer(16), 2);
        assert_eq!(super::weak_mode_cost(0), 0);
        assert_eq!(super::weak_mode_cost(15), 0);
        assert_eq!(super::weak_mode_cost(16), 1);
        assert_eq!(super::weak_mode_cost(48), 3);
        assert_eq!(super::collection(0, 0), 0);
        assert_eq!(super::collection(3, 255), 0);
        assert_eq!(super::collection(4, 0), 1);
        assert_eq!(super::collection(0, 256), 1);
        assert_eq!(super::collection(40, 2560), 20);
    }
}
