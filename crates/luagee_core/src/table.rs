//! Shared pure `table` library planning, index clamping, bounds checks, and error messages.

use crate::{fuel, number};

/// Maximum array or hash preallocation hint accepted by `table.new(narray, nhash)`.
const NEW_HINT: i64 = 1 << 12;

/// Minimum hash capacity at which rehash growth enforces 25% free-slot headroom.
pub const REHASH_SLACK_MIN_CAP: usize = 64;

/// Minimum power-of-two hash capacity after a rehash that will hold `needed` live entries
/// (the surviving entries plus the pending insert(s)).
///
/// Tables with 64 or more hash slots double whenever more than 3/4 of capacity would be live,
/// leaving at least 25% free slots after every rehash so delete+insert churn at power-of-two
/// occupancy stays amortized O(1).
#[inline]
#[must_use]
pub const fn rehash_hash_capacity(needed: usize, current_cap: usize) -> Option<usize> {
    let Some(min_cap) = needed.checked_next_power_of_two() else {
        return None;
    };
    let mut cap = if min_cap < 4 { 4 } else { min_cap };
    if cap < current_cap {
        cap = current_cap;
    }
    if cap >= REHASH_SLACK_MIN_CAP && needed > cap - cap / 4 {
        cap = match cap.checked_mul(2) {
            Some(doubled) => doubled,
            None => return None,
        };
    }
    Some(cap)
}

pub const ERR_TABLE_EXPECTED_NIL: &str = "table expected, got nil";
pub const ERR_INSERT_ARGC: &str = "wrong number of arguments to 'insert'";
pub const ERR_INVALID_ORDER: &str = "invalid order function for sorting";
pub const ERR_UNPACK_TOO_MANY: &str = "too many results to unpack";
pub const ERR_MOVE_NUM_EXPECTED_NIL: &str = "number expected, got nil";

/// Clamps one `table.new` capacity hint into `0..=NEW_HINT`.
#[inline]
#[must_use]
pub fn clamp_new_hint(n: i64) -> usize {
    n.clamp(0, NEW_HINT) as usize
}

/// Validates and counts the result length of `unpack(t [, i [, j]])`.
#[inline]
pub fn plan_unpack(first: i64, last: i64, max_results: usize) -> Result<usize, &'static str> {
    if first > last {
        return Ok(0);
    }
    let count = (last as i128 - first as i128 + 1) as u128;
    if count >= max_results as u128 {
        return Err(ERR_UNPACK_TOO_MANY);
    }
    Ok(count as usize)
}

/// Precomputed array indices and fuel charge for `table.remove(t [, pos])`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RemovePlan {
    pub pos_idx: usize,
    pub n_idx: usize,
    pub moves: u64,
    pub fuel: u64,
}

/// Plans `table.remove(t, position)` over a table with border `len`; returns `None` outside `1..=len`.
#[inline]
#[must_use]
pub const fn plan_remove(len: i64, position: i64) -> Option<RemovePlan> {
    if position < 1 || position > len {
        return None;
    }
    let moves = (len - position) as u64;
    Some(RemovePlan {
        pos_idx: (position - 1) as usize,
        n_idx: len as usize,
        moves,
        fuel: fuel::table_remove_shifts(moves),
    })
}

/// Whether `table.move(a1, first, last, target, a2)` requires comparing `a1 == a2` for overlap.
#[inline]
#[must_use]
pub fn move_needs_overlap_check(first: f64, last: f64, target: f64) -> bool {
    last >= first && target > first && target <= last
}

/// Bounded copy plan for `table.move` once direction (`backward`) is known.
#[derive(Clone, Copy, Debug)]
pub struct MovePlan {
    pub start: f64,
    pub step: f64,
    pub difference: f64,
    pub backward: bool,
    pub work: u64,
}

/// Computes the direction, step, offset, and upfront fuel charge for `table.move`.
#[inline]
#[must_use]
pub fn plan_move(first: f64, last: f64, target: f64, backward: bool) -> MovePlan {
    let step = if backward { -1.0 } else { 1.0 };
    // One extra step covers rounding when a fractional control crosses an integer binade.
    let count = number::add(number::math::floor(number::sub(last, first)), 2.0);
    // A control that cannot advance would loop forever in the reference: exhaust fuel before writing.
    let work = if !count.is_finite()
        || number::add(first, step) == first
        || number::add(last, step) == last
    {
        u64::MAX
    } else {
        count as u64
    };
    MovePlan {
        start: if backward { last } else { first },
        step,
        difference: number::sub(target, first),
        backward,
        work,
    }
}

/// Converts a `table.move` floating-point control value into its LuaJIT 32-bit integer table key.
#[inline(always)]
#[must_use]
pub fn move_key(index: f64) -> i64 {
    i64::from(number::to_int32_indefinite(index))
}

/// Formats `table.concat`'s invalid-element error message.
#[must_use]
pub fn format_concat_invalid_value(type_name: &str, index: i64) -> String {
    format!("invalid value ({type_name}) at index {index} in table for 'concat'")
}

#[cfg(test)]
mod tests {
    use super::rehash_hash_capacity;

    #[test]
    fn rehash_hash_capacity_enforces_quarter_slack_from_64_slots() {
        // Below 64 slots, exact power-of-two growth keeps small tables compact.
        assert_eq!(rehash_hash_capacity(1, 0), Some(4));
        assert_eq!(rehash_hash_capacity(4, 0), Some(4));
        assert_eq!(rehash_hash_capacity(5, 4), Some(8));
        assert_eq!(rehash_hash_capacity(32, 32), Some(32));
        assert_eq!(rehash_hash_capacity(33, 32), Some(64));

        // At 64 slots: <= 48 (3/4) stays at 64; 49..=64 doubles to 128.
        assert_eq!(rehash_hash_capacity(48, 64), Some(64));
        assert_eq!(rehash_hash_capacity(49, 64), Some(128));
        assert_eq!(rehash_hash_capacity(63, 64), Some(128));
        assert_eq!(rehash_hash_capacity(64, 64), Some(128));
        assert_eq!(rehash_hash_capacity(65, 64), Some(128));

        // At 128 slots: <= 96 (3/4) stays at 128; 97..=128 doubles to 256.
        assert_eq!(rehash_hash_capacity(96, 128), Some(128));
        assert_eq!(rehash_hash_capacity(97, 128), Some(256));

        // Full 2^k - 1 delete+insert: live = 2^k - 1 -> needed = 2^k doubles to 2^(k+1),
        // then stabilizes at 2^(k+1) on subsequent compactions (50% free!).
        for k in [6u32, 12, 16, 20] {
            let cap = 1usize << k;
            assert_eq!(rehash_hash_capacity(cap, cap), Some(cap * 2));
            assert_eq!(rehash_hash_capacity(cap, cap * 2), Some(cap * 2));
        }

        // Overflow returns None instead of wrapping.
        assert_eq!(rehash_hash_capacity(usize::MAX, 0), None);
        assert_eq!(
            rehash_hash_capacity((usize::MAX >> 1) + 1, 0),
            None,
            "doubling top power of two must overflow cleanly"
        );
    }
}
